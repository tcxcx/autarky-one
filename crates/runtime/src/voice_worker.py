import argparse
import base64
import json
import os
import sys
from pathlib import Path

import numpy as np
import onnxruntime as ort
import sherpa_onnx
from kokoro_onnx import Kokoro


def emit(proto_out, payload: dict) -> None:
    proto_out.write(json.dumps(payload, separators=(",", ":")) + "\n")
    proto_out.flush()


def decode_pcm_f32(b64: str) -> np.ndarray:
    raw = base64.b64decode(b64)
    if len(raw) % 4 != 0:
        raise ValueError(f"pcm_f32_b64 byte length {len(raw)} is not divisible by 4")
    return np.frombuffer(raw, dtype="<f4").copy()


def encode_pcm_f32(samples: np.ndarray) -> str:
    arr = np.asarray(samples, dtype="<f4")
    return base64.b64encode(arr.tobytes()).decode("ascii")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--parakeet-dir", required=True)
    parser.add_argument("--kokoro-model", required=True)
    parser.add_argument("--kokoro-voices", required=True)
    parser.add_argument("--stt-threads", type=int, default=4)
    parser.add_argument("--en-voice", default="af_heart")
    parser.add_argument("--es-voice", default="ef_dora")
    args = parser.parse_args()

    proto_out = os.fdopen(os.dup(sys.stdout.fileno()), "w", encoding="utf-8", buffering=1)
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    parakeet_dir = Path(args.parakeet_dir)
    recognizer = sherpa_onnx.OfflineRecognizer.from_transducer(
        encoder=str(parakeet_dir / "encoder.int8.onnx"),
        decoder=str(parakeet_dir / "decoder.int8.onnx"),
        joiner=str(parakeet_dir / "joiner.int8.onnx"),
        tokens=str(parakeet_dir / "tokens.txt"),
        num_threads=args.stt_threads,
        sample_rate=16000,
        feature_dim=80,
        decoding_method="greedy_search",
        model_type="nemo_transducer",
        provider="cpu",
    )
    session = ort.InferenceSession(args.kokoro_model, providers=["CPUExecutionProvider"])
    kokoro = Kokoro.from_session(session, args.kokoro_voices)
    providers = list(session.get_providers())

    silero_session = None
    silero_path = os.environ.get("AUTARKY_SILERO_VAD_PATH")
    if silero_path and Path(silero_path).is_file():
        try:
            silero_session = ort.InferenceSession(silero_path, providers=["CPUExecutionProvider"])
        except Exception:
            silero_session = None

    emit(
        proto_out,
        {
            "event": "ready",
            "stt_threads": args.stt_threads,
            "sample_rate_in": 16000,
            "sample_rate_out": 24000,
            "kokoro_providers": providers,
            "silero_vad": silero_session is not None,
        },
    )

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        req_id = None
        try:
            req = json.loads(line)
            req_id = req.get("id")
            op = req.get("op") if req.get("op") is not None else req.get("cmd")
            if op == "shutdown":
                emit(proto_out, {"id": req_id, "ok": True})
                return 0
            if op in ("stt", "stt_partial"):
                sr = int(req.get("sample_rate", 16000))
                b64 = req.get("pcm_f32_b64")
                if b64 is None:
                    b64 = req.get("audio_f32_b64")
                if b64 is None:
                    raise ValueError("missing pcm_f32_b64/audio_f32_b64")
                pcm = decode_pcm_f32(b64)
                stream = recognizer.create_stream()
                stream.accept_waveform(sr, pcm)
                recognizer.decode_stream(stream)
                payload = {"id": req_id, "ok": True, "text": stream.result.text.strip()}
                if op == "stt_partial":
                    payload["partial"] = True
                emit(proto_out, payload)
            elif op == "vad":
                b64 = req.get("pcm_f32_b64")
                if b64 is None:
                    b64 = req.get("audio_f32_b64")
                if b64 is None:
                    raise ValueError("missing pcm_f32_b64/audio_f32_b64")
                pcm = decode_pcm_f32(b64)
                if silero_session is not None:
                    sr_arr = np.array([int(req.get("sample_rate", 16000))], dtype=np.int64)
                    state = np.zeros((2, 1, 128), dtype=np.float32)
                    audio = pcm.reshape(1, -1).astype(np.float32)
                    out = silero_session.run(
                        None, {"input": audio, "state": state, "sr": sr_arr}
                    )
                    prob = float(np.squeeze(out[0]))
                    emit(proto_out, {"id": req_id, "ok": True, "speech_prob": prob, "backend": "silero"})
                else:
                    rms = float(np.sqrt(np.mean(np.square(pcm)))) if pcm.size else 0.0
                    emit(proto_out, {"id": req_id, "ok": True, "speech_prob": min(1.0, rms * 10.0), "backend": "rms"})
            elif op == "tts":
                text = str(req["text"])
                lang = str(req.get("lang", "en"))
                if lang == "es":
                    voice = args.es_voice
                    kokoro_lang = "es"
                else:
                    voice = args.en_voice
                    kokoro_lang = "en-us"
                samples, sr = kokoro.create(text, voice=voice, speed=1.0, lang=kokoro_lang)
                emit(
                    proto_out,
                    {
                        "id": req_id,
                        "ok": True,
                        "sample_rate": int(sr),
                        "pcm_f32_b64": encode_pcm_f32(samples),
                    },
                )
            else:
                emit(proto_out, {"id": req_id, "ok": False, "error": f"unknown op {op!r}"})
        except Exception as exc:
            emit(proto_out, {"id": req_id, "ok": False, "error": str(exc)})

    return 0


if __name__ == "__main__":
    raise SystemExit(main())

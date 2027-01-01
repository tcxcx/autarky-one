use autarky_core::{
    HaltSource, KillSwitchLatch, ScrubbedText, SecretRedactor, SpokenLang, SttThreads, TurnId,
};
use autarky_runtime::voice::{
    downsample_to_16k_mono, AudioPlaybackSink, MockVoiceBackend, ResampleState, VadAction,
    VadConfig, VadUtteranceDetector, VoiceEvent, VoiceRuntime, VoiceWorkerConfig,
    DEFAULT_PLAYBACK_CAPACITY_SAMPLES, KOKORO_SAMPLE_RATE_HZ, PARAKEET_SAMPLE_RATE_HZ,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

fn load_wav_mono_f32(path: &Path) -> (Vec<f32>, u32) {
    let bytes = std::fs::read(path).expect("read wav fixture");
    assert!(bytes.len() >= 44, "wav too short");
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");

    let mut pos = 12usize;
    let mut sample_rate = 0u32;
    let mut channels = 1u16;
    let mut bits_per_sample = 16u16;
    let mut audio_format = 1u16;
    let mut pcm_bytes: &[u8] = &[];

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(chunk_len).min(bytes.len());
        match chunk_id {
            b"fmt " => {
                audio_format = u16::from_le_bytes([bytes[data_start], bytes[data_start + 1]]);
                channels = u16::from_le_bytes([bytes[data_start + 2], bytes[data_start + 3]]);
                sample_rate = u32::from_le_bytes([
                    bytes[data_start + 4],
                    bytes[data_start + 5],
                    bytes[data_start + 6],
                    bytes[data_start + 7],
                ]);
                bits_per_sample =
                    u16::from_le_bytes([bytes[data_start + 14], bytes[data_start + 15]]);
            }
            b"data" => {
                pcm_bytes = &bytes[data_start..data_end];
                break;
            }
            _ => {}
        }
        pos = data_end + (chunk_len % 2);
    }

    let mut out = Vec::new();
    match (audio_format, bits_per_sample) {
        (1, 16) => {
            let stride = 2 * channels as usize;
            for frame in pcm_bytes.chunks_exact(stride) {
                let mut sum = 0.0f32;
                for ch in 0..channels as usize {
                    let s = i16::from_le_bytes([frame[ch * 2], frame[ch * 2 + 1]]);
                    sum += s as f32 / 32768.0;
                }
                out.push(sum / channels as f32);
            }
        }
        (3, 32) => {
            let stride = 4 * channels as usize;
            for frame in pcm_bytes.chunks_exact(stride) {
                let mut sum = 0.0f32;
                for ch in 0..channels as usize {
                    let off = ch * 4;
                    let s = f32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    sum += s;
                }
                out.push(sum / channels as f32);
            }
        }
        other => panic!("unsupported wav format: {other:?}"),
    }
    (out, sample_rate)
}

#[test]
fn ring_buffer_barge_in_and_kill_switch_silence_under_1ms() {
    let kill_switch = KillSwitchLatch::new();
    let (sink, mut ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch.clone())
            .expect("headless playback ring");

    let turn1_pcm = vec![0.4f32; 4_096];
    let pushed = sink.push_pcm(TurnId(1), &turn1_pcm);
    assert_eq!(pushed, turn1_pcm.len(), "turn 1 pcm pushed");

    let mut frame1 = vec![0.0f32; 512];
    let stats1 = ring.render_audio_frame(&mut frame1);
    assert_eq!(stats1.samples_written, 512);
    assert!(!stats1.halted);
    let rms1 = rms(&frame1);
    assert!(rms1 > 0.35, "first frame must be non-silent (rms={rms1})");

    let mut frame2 = vec![9.0f32; 512];
    let t0 = Instant::now();
    let active = sink.interrupt_barge_in(TurnId(2));
    let stats2 = ring.render_audio_frame(&mut frame2);
    let elapsed = t0.elapsed();

    println!(
        "barge_in_latency_us={} stale_dropped={} rms_before={:.4} rms_after={:.4}",
        elapsed.as_micros(),
        stats2.stale_dropped,
        rms1,
        rms(&frame2)
    );
    assert_eq!(active, 2);
    let max_latency = if cfg!(debug_assertions) {
        Duration::from_millis(5)
    } else {
        Duration::from_millis(1)
    };
    assert!(
        elapsed < max_latency,
        "barge-in must silence in <{max_latency:?}, got {elapsed:?}"
    );
    assert_eq!(stats2.samples_written, 0);
    assert_eq!(stats2.stale_dropped, turn1_pcm.len() - 512);
    assert!(frame2.iter().all(|&s| s == 0.0), "frame after barge-in must be all zeros");

    assert_eq!(
        sink.push_pcm(TurnId(1), &[0.5f32; 128]),
        0,
        "stale turn push must be rejected"
    );

    let turn2_pcm = vec![0.25f32; 1_024];
    assert_eq!(sink.push_pcm(TurnId(2), &turn2_pcm), 1_024);
    let mut frame3 = vec![0.0f32; 512];
    let stats3 = ring.render_audio_frame(&mut frame3);
    assert_eq!(stats3.samples_written, 512);
    assert!(rms(&frame3) > 0.2, "turn 2 must play normally before kill switch");

    kill_switch.trip(HaltSource::LocalHotkey);
    let mut frame4 = vec![1.0f32; 512];
    let stats4 = ring.render_audio_frame(&mut frame4);
    assert!(stats4.halted);
    assert_eq!(stats4.samples_written, 0);
    assert_eq!(stats4.stale_dropped, 512);
    assert!(frame4.iter().all(|&s| s == 0.0), "kill switch must zero next frame");

    kill_switch.reset();
    let mut frame5 = vec![1.0f32; 256];
    let stats5 = ring.render_audio_frame(&mut frame5);
    assert!(!stats5.halted);
    assert_eq!(stats5.samples_written, 0);
    assert!(frame5.iter().all(|&s| s == 0.0), "reset must not replay drained audio");
}

#[test]
fn stale_clause_drop_halts_mid_synthesis_without_pushing_audio() {
    let kill_switch = KillSwitchLatch::new();
    let (sink, mut ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
            .expect("headless playback ring");
    let sink_for_hook = sink.clone();

    let mock = MockVoiceBackend::with_synth_hook("ok", move |clause| {
        if clause.index == 0 {
            sink_for_hook.interrupt_barge_in(TurnId(2));
        }
        vec![0.6f32; 256]
    });

    let mut runtime = VoiceRuntime::with_mock(mock, sink, SecretRedactor::with_default_blocklist());
    let reply = ScrubbedText::from_static(
        "All tests passed on node two, and every mesh link stays healthy with zero errors.",
    );
    let report = runtime
        .speak(TurnId(1), SpokenLang::En, &reply)
        .expect("speak succeeds cleanly");

    println!(
        "stale_clause_drop total_clauses={} synthesized={} pushed_clauses={} pushed_samples={} cancelled={}",
        report.clauses.len(),
        report.synthesized_clauses,
        report.pushed_clauses,
        report.pushed_samples,
        report.cancelled
    );
    assert!(report.clauses.len() >= 2);
    let first_words = report.clauses[0].split_whitespace().count();
    assert!((5..=8).contains(&first_words), "first clause must be 5..=8 words");
    assert_eq!(report.synthesized_clauses, 1, "later clauses must not synthesize");
    assert_eq!(report.pushed_clauses, 0, "interrupted clause must not push");
    assert_eq!(report.pushed_samples, 0);
    assert!(report.cancelled);

    let mut frame = vec![0.0f32; 256];
    let stats = ring.render_audio_frame(&mut frame);
    assert_eq!(stats.samples_written, 0);
    assert!(frame.iter().all(|&s| s == 0.0));
}

#[test]
fn transcribe_scrubs_secrets_before_emitting_event() {
    let kill_switch = KillSwitchLatch::new();
    let (sink, _ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
            .expect("headless playback ring");
    let mock = MockVoiceBackend::new(
        "Evaristo use token ops_live_secret_123 right now",
        vec![0.2f32; 64],
    );
    let mut runtime = VoiceRuntime::with_mock(mock, sink, SecretRedactor::with_default_blocklist());

    let event = runtime
        .transcribe(TurnId(1), SpokenLang::En, &[0.0f32; 1_600])
        .expect("transcribe succeeds");

    match event {
        VoiceEvent::UtteranceReady {
            turn_id,
            lang,
            transcript,
        } => {
            assert_eq!(turn_id, TurnId(1));
            assert_eq!(lang, SpokenLang::En);
            println!("scrubbed_transcript={:?}", transcript.as_str());
            assert!(!transcript.as_str().contains("ops_live_secret_123"));
            assert!(transcript.as_str().contains("[REDACTED]"));
        }
        other => panic!("expected UtteranceReady, got {other:?}"),
    }
}

fn voice_python_ready(python: &Path) -> bool {
    std::process::Command::new(python)
        .args(["-c", "import sherpa_onnx, kokoro_onnx, onnxruntime"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
#[ignore = "requires local Parakeet/Kokoro ONNX models and fixtures"]
fn live_warm_parakeet_and_kokoro_int8_bilingual_roundtrip() {
    let Some(python) = VoiceWorkerConfig::resolve_python_from_env() else {
        println!("skipping live voice test: python3 not found");
        return;
    };
    let models_dir = std::env::var_os("AUTARKY_VOICE_MODELS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".cache/autarky-one/models"))
        });
    let Some(models_dir) = models_dir else {
        println!("skipping live voice test: neither AUTARKY_VOICE_MODELS_DIR nor HOME is set");
        return;
    };
    let Some(fixtures_dir) = std::env::var_os("AUTARKY_VOICE_FIXTURES_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    else {
        println!("skipping live voice test: AUTARKY_VOICE_FIXTURES_DIR is not set");
        return;
    };

    let parakeet_dir = models_dir.join("sherpa/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8");
    let kokoro_model = models_dir.join("kokoro/kokoro-v1.0.int8.onnx");
    let kokoro_voices = models_dir.join("kokoro/voices-v1.0.bin");
    let en_wav = fixtures_dir.join("en_cmd.wav");
    let es_wav = fixtures_dir.join("es_cmd.wav");

    if !parakeet_dir.is_dir()
        || !kokoro_model.is_file()
        || !kokoro_voices.is_file()
        || !en_wav.is_file()
        || !es_wav.is_file()
        || !voice_python_ready(&python)
    {
        println!(
            "skipping live voice test: missing python voice packages, cached models, or wav fixtures"
        );
        return;
    }

    let (en_pcm, en_sr) = load_wav_mono_f32(&en_wav);
    let (es_pcm, es_sr) = load_wav_mono_f32(&es_wav);
    assert_eq!(en_sr, PARAKEET_SAMPLE_RATE_HZ);
    assert_eq!(es_sr, PARAKEET_SAMPLE_RATE_HZ);

    let mut config =
        VoiceWorkerConfig::new(python, parakeet_dir, kokoro_model, kokoro_voices);
    config.stt_threads = SttThreads::PARAKEET_DEFAULT;

    let kill_switch = KillSwitchLatch::new();
    let (sink, mut ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
            .expect("headless playback ring");

    let t_boot = Instant::now();
    let mut runtime =
        VoiceRuntime::with_persistent_onnx(config, sink, SecretRedactor::with_default_blocklist())
            .expect("spawn persistent onnx worker");
    println!("live_worker_cold_start_ms={}", t_boot.elapsed().as_millis());

    let t_en = Instant::now();
    let en_event = runtime
        .transcribe(TurnId(1), SpokenLang::En, &en_pcm)
        .expect("en transcribe");
    let en_stt_ms = t_en.elapsed().as_millis();
    let en_text = match en_event {
        VoiceEvent::UtteranceReady { transcript, .. } => transcript.as_str().to_string(),
        other => panic!("expected UtteranceReady for EN, got {other:?}"),
    };
    println!("live_en_stt_ms={en_stt_ms} text={en_text:?}");
    assert!(
        en_text.contains("Evaristo"),
        "expected Evaristo in EN transcript, got {en_text:?}"
    );

    let t_es = Instant::now();
    let es_event = runtime
        .transcribe(TurnId(2), SpokenLang::Es, &es_pcm)
        .expect("es transcribe");
    let es_stt_ms = t_es.elapsed().as_millis();
    let es_text = match es_event {
        VoiceEvent::UtteranceReady { transcript, .. } => transcript.as_str().to_string(),
        other => panic!("expected UtteranceReady for ES, got {other:?}"),
    };
    println!("live_es_stt_ms={es_stt_ms} text={es_text:?}");
    assert!(
        es_text.contains("Evaristo"),
        "expected Evaristo in ES transcript, got {es_text:?}"
    );

    let en_reply = ScrubbedText::from_static("Tests passed on node two, ready for next step.");
    let t_tts_en = Instant::now();
    let en_report = runtime
        .speak(TurnId(3), SpokenLang::En, &en_reply)
        .expect("en speak");
    let en_tts_ms = t_tts_en.elapsed().as_millis();
    assert_eq!(en_report.pushed_clauses, en_report.clauses.len());
    assert!(en_report.pushed_samples > KOKORO_SAMPLE_RATE_HZ as usize / 2);

    let mut en_out = vec![0.0f32; en_report.pushed_samples];
    let en_stats = ring.render_audio_frame(&mut en_out);
    assert_eq!(en_stats.samples_written, en_report.pushed_samples);
    let en_rms = rms(&en_out);
    println!(
        "live_en_tts_ms={en_tts_ms} clauses={} samples={} rms={en_rms:.4}",
        en_report.clauses.len(),
        en_report.pushed_samples
    );
    assert!(en_rms > 0.01, "EN Kokoro output must be non-silent (rms={en_rms})");

    let es_reply = ScrubbedText::from_static("Listo, revise los registros en el nodo tres.");
    let t_tts_es = Instant::now();
    let es_report = runtime
        .speak(TurnId(4), SpokenLang::Es, &es_reply)
        .expect("es speak");
    let es_tts_ms = t_tts_es.elapsed().as_millis();
    assert_eq!(es_report.pushed_clauses, es_report.clauses.len());

    let mut es_out = vec![0.0f32; es_report.pushed_samples];
    let es_stats = ring.render_audio_frame(&mut es_out);
    assert_eq!(es_stats.samples_written, es_report.pushed_samples);
    let es_rms = rms(&es_out);
    println!(
        "live_es_tts_ms={es_tts_ms} clauses={} samples={} rms={es_rms:.4}",
        es_report.clauses.len(),
        es_report.pushed_samples
    );
    assert!(es_rms > 0.01, "ES Kokoro output must be non-silent (rms={es_rms})");

    runtime.shutdown().expect("clean worker shutdown");
}

#[test]
fn concurrent_barge_in_plays_new_turn_without_dropping_it_as_stale() {
    let kill_switch = KillSwitchLatch::new();
    let (sink, mut ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
            .expect("headless playback ring");

    let turn1_len = 256usize;
    let turn2_len = 128usize;
    assert_eq!(sink.push_pcm(TurnId(1), &vec![0.3f32; turn1_len]), turn1_len);

    let mut frame_before = vec![0.0f32; 64];
    let stats_before = ring.render_audio_frame(&mut frame_before);
    assert_eq!(stats_before.samples_written, 64);

    let mut total_turn2_seen = 0usize;
    let mut total_stale_dropped = 0usize;

    std::thread::scope(|s| {
        let sink_thread = sink.clone();
        let producer = s.spawn(move || {
            assert_eq!(sink_thread.interrupt_barge_in(TurnId(2)), 2);
            sink_thread.push_pcm(TurnId(2), &vec![0.75f32; turn2_len])
        });

        let mut buf = vec![0.0f32; 64];
        for _ in 0..8 {
            let stats = ring.render_audio_frame(&mut buf);
            total_stale_dropped += stats.stale_dropped;
            for &sample in &buf[..stats.samples_written] {
                if (sample - 0.75).abs() < 1e-6 {
                    total_turn2_seen += 1;
                }
            }
            if total_turn2_seen >= turn2_len {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(producer.join().expect("producer thread ok"), turn2_len);
    });

    let mut drain = vec![0.0f32; turn2_len];
    while total_turn2_seen < turn2_len {
        let stats = ring.render_audio_frame(&mut drain);
        total_stale_dropped += stats.stale_dropped;
        if stats.samples_written == 0 && stats.stale_dropped == 0 {
            break;
        }
        for &sample in &drain[..stats.samples_written] {
            if (sample - 0.75).abs() < 1e-6 {
                total_turn2_seen += 1;
            }
        }
    }

    assert_eq!(
        total_turn2_seen, turn2_len,
        "expected all {turn2_len} turn-2 samples played, got {total_turn2_seen}"
    );
    assert!(
        total_stale_dropped <= turn1_len - 64,
        "turn-2 samples must never be dropped as stale (stale_dropped={total_stale_dropped})"
    );
}

#[cfg(unix)]
#[test]
fn persistent_onnx_worker_base64_ipc_roundtrip() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "autarky-voice-ipc-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let parakeet_dir = dir.join("parakeet");
    std::fs::create_dir_all(&parakeet_dir).expect("create parakeet dir");
    for file in [
        "encoder.int8.onnx",
        "decoder.int8.onnx",
        "joiner.int8.onnx",
        "tokens.txt",
    ] {
        std::fs::write(parakeet_dir.join(file), b"").expect("write dummy parakeet file");
    }
    let kokoro_model = dir.join("kokoro.onnx");
    let kokoro_voices = dir.join("voices.bin");
    std::fs::write(&kokoro_model, b"").expect("write dummy kokoro model");
    std::fs::write(&kokoro_voices, b"").expect("write dummy kokoro voices");

    let expected_tts: [f32; 6] = [0.25, -0.5, 0.75, -0.125, 0.0, 0.333_333_34];
    let mock_py = dir.join("mock-voice-python");
    let script = r#"#!/usr/bin/env python3
import base64
import json
import struct
import sys

print(json.dumps({"event": "ready"}), flush=True)
expected_tts = [0.25, -0.5, 0.75, -0.125, 0.0, 0.33333334]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    op = req["op"]
    if op == "shutdown":
        print(json.dumps({"id": rid, "ok": True}), flush=True)
        break
    if op == "stt":
        raw = base64.b64decode(req["pcm_f32_b64"])
        count = len(raw) // 4
        samples = struct.unpack(f"<{count}f", raw) if count else ()
        first = f"{samples[0]:.3f}" if samples else "none"
        print(json.dumps({"id": rid, "ok": True, "text": f"count={count} first={first}"}), flush=True)
    elif op == "tts":
        raw = struct.pack(f"<{len(expected_tts)}f", *expected_tts)
        encoded = base64.b64encode(raw).decode("ascii")
        print(json.dumps({"id": rid, "ok": True, "pcm_f32_b64": encoded}), flush=True)
    else:
        print(json.dumps({"id": rid, "ok": False, "error": f"unknown {op}"}), flush=True)
"#;
    std::fs::write(&mock_py, script).expect("write mock python worker");
    let mut perms = std::fs::metadata(&mock_py).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_py, perms).expect("chmod mock worker");

    let config = VoiceWorkerConfig::new(mock_py, parakeet_dir, kokoro_model, kokoro_voices);
    let kill_switch = KillSwitchLatch::new();
    let (sink, mut ring) =
        AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
            .expect("headless ring");

    let mut runtime =
        VoiceRuntime::with_persistent_onnx(config, sink, SecretRedactor::with_default_blocklist())
            .expect("spawn mock persistent worker");

    let stt_input = [0.125f32, -0.25, 0.5, 0.75];
    let ev = runtime
        .transcribe(TurnId(1), SpokenLang::En, &stt_input)
        .expect("stt roundtrip");
    assert_eq!(
        ev,
        VoiceEvent::UtteranceReady {
            turn_id: TurnId(1),
            lang: SpokenLang::En,
            transcript: ScrubbedText::from_static("count=4 first=0.125"),
        }
    );

    let report = runtime
        .speak(
            TurnId(2),
            SpokenLang::En,
            &ScrubbedText::from_static("Hello."),
        )
        .expect("tts roundtrip");
    assert_eq!(report.pushed_clauses, 1);
    assert_eq!(report.pushed_samples, expected_tts.len());

    let mut out = vec![0.0f32; expected_tts.len()];
    let stats = ring.render_audio_frame(&mut out);
    assert_eq!(stats.samples_written, expected_tts.len());
    for (got, want) in out.iter().zip(expected_tts.iter()) {
        assert!(
            (got - want).abs() < 1e-6,
            "sample mismatch: got {got}, want {want}"
        );
    }

    runtime.shutdown().expect("clean shutdown");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vad_detector_ignores_silence_triggers_speech_started_and_finalizes_utterance() {
    let config = VadConfig {
        speech_threshold: 0.05,
        silence_hangover_ms: 200,
        min_speech_ms: 200,
        pre_roll_ms: 100,
        max_utterance_secs: 5,
    };
    let mut vad = VadUtteranceDetector::new(config);
    let silence = vec![0.0f32; 1_600];
    let speech = vec![0.25f32; 1_600];

    assert_eq!(vad.push_chunk(&silence), VadAction::None);
    assert_eq!(vad.push_chunk(&silence), VadAction::None);
    assert!(!vad.is_in_speech());

    assert_eq!(vad.push_chunk(&speech), VadAction::SpeechStarted);
    assert!(vad.is_in_speech());
    assert_eq!(vad.push_chunk(&speech), VadAction::None);
    assert_eq!(vad.push_chunk(&speech), VadAction::None);
    assert_eq!(vad.push_chunk(&silence), VadAction::None);

    let finalized = vad.push_chunk(&silence);
    match finalized {
        VadAction::UtteranceReady(pcm) => {
            assert_eq!(pcm.len(), 1_600 * 6);
            assert!(pcm[..1_600].iter().all(|&s| s == 0.0));
            assert!((pcm[1_600] - 0.25).abs() < 1e-6);
        }
        other => panic!("expected UtteranceReady, got {other:?}"),
    }
    assert!(!vad.is_in_speech());

    assert_eq!(vad.push_chunk(&speech), VadAction::SpeechStarted);
    assert_eq!(vad.push_chunk(&silence), VadAction::None);
    assert_eq!(vad.push_chunk(&silence), VadAction::None);
}

#[test]
fn vad_detector_caps_long_speech_at_max_duration() {
    let config = VadConfig {
        speech_threshold: 0.05,
        silence_hangover_ms: 500,
        min_speech_ms: 100,
        pre_roll_ms: 0,
        max_utterance_secs: 1,
    };
    let mut vad = VadUtteranceDetector::new(config);
    let speech = vec![0.3f32; 4_000];

    assert_eq!(vad.push_chunk(&speech), VadAction::SpeechStarted);
    assert_eq!(vad.push_chunk(&speech), VadAction::None);
    assert_eq!(vad.push_chunk(&speech), VadAction::None);
    match vad.push_chunk(&speech) {
        VadAction::UtteranceReady(pcm) => {
            assert_eq!(pcm.len(), PARAKEET_SAMPLE_RATE_HZ as usize);
        }
        other => panic!("expected capped UtteranceReady, got {other:?}"),
    }
    assert!(!vad.is_in_speech());
}

#[test]
fn downsample_to_16k_mono_mixes_stereo_48khz_accurately() {
    assert!(downsample_to_16k_mono(&[], 2, 48_000).is_empty());
    assert!(downsample_to_16k_mono(&[0.5; 4], 0, 48_000).is_empty());

    let frames_48k = 480usize;
    let mut stereo_48k = Vec::with_capacity(frames_48k * 2);
    for _ in 0..frames_48k {
        stereo_48k.push(0.2);
        stereo_48k.push(0.6);
    }
    let out = downsample_to_16k_mono(&stereo_48k, 2, 48_000);
    assert_eq!(out.len(), 160);
    for &sample in &out {
        assert!((sample - 0.4).abs() < 1e-6, "got {sample}");
    }

    let mut ramp_48k = Vec::with_capacity(frames_48k * 2);
    for i in 0..frames_48k {
        let v = i as f32 / frames_48k as f32;
        ramp_48k.push(v);
        ramp_48k.push(v);
    }
    let ramp_out = downsample_to_16k_mono(&ramp_48k, 2, 48_000);
    assert_eq!(ramp_out.len(), 160);
    assert!((ramp_out[0] - 0.0).abs() < 1e-6);
    assert!((ramp_out[80] - (240.0 / 480.0)).abs() < 1e-5);
    assert!((ramp_out[159] - (477.0 / 480.0)).abs() < 1e-5);

    let mono_44k = vec![0.5f32; 4_410];
    let out_44k = downsample_to_16k_mono(&mono_44k, 1, 44_100);
    assert_eq!(out_44k.len(), 1_600);
    assert!((out_44k[0] - 0.5).abs() < 1e-6);

    let non_finite = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5, 0.5, 0.5];
    let sanitized = downsample_to_16k_mono(&non_finite, 1, 48_000);
    assert_eq!(sanitized.len(), 2);
    assert!(sanitized.iter().all(|s| s.is_finite()));
    assert_eq!(sanitized[0], 0.0);
    assert!((sanitized[1] - 0.5).abs() < 1e-6);
}

#[test]
fn vad_detector_sanitizes_non_finite_samples_without_false_onset() {
    let config = VadConfig {
        speech_threshold: 0.05,
        silence_hangover_ms: 200,
        min_speech_ms: 100,
        pre_roll_ms: 100,
        max_utterance_secs: 5,
    };
    let mut vad = VadUtteranceDetector::new(config);
    let mut bad = vec![f32::NAN; 800];
    bad.extend(std::iter::repeat_n(f32::INFINITY, 400));
    bad.extend(std::iter::repeat_n(f32::NEG_INFINITY, 400));

    assert_eq!(vad.push_chunk(&bad), VadAction::None);
    assert!(!vad.is_in_speech());

    let speech = vec![0.25f32; 1_600];
    let silence = vec![0.0f32; 3_200];
    assert_eq!(vad.push_chunk(&speech), VadAction::SpeechStarted);
    assert_eq!(vad.push_chunk(&bad), VadAction::None);
    assert_eq!(vad.push_chunk(&speech), VadAction::None);
    match vad.push_chunk(&silence) {
        VadAction::UtteranceReady(pcm) => {
            assert!(
                pcm.iter().all(|s| s.is_finite()),
                "non-finite sample leaked into utterance"
            );
        }
        other => panic!("expected UtteranceReady, got {other:?}"),
    }
}

#[test]
fn vad_detector_handles_zero_hangover_and_clamps_pre_roll() {
    let zero_hangover_cfg = VadConfig {
        speech_threshold: 0.05,
        silence_hangover_ms: 0,
        min_speech_ms: 200,
        pre_roll_ms: 100,
        max_utterance_secs: 2,
    };
    let mut vad = VadUtteranceDetector::new(zero_hangover_cfg);
    let speech = vec![0.25f32; 1_600];
    assert_eq!(vad.push_chunk(&speech), VadAction::SpeechStarted);
    assert!(vad.is_in_speech(), "zero hangover must not finalize mid-speech");
    assert_eq!(vad.push_chunk(&speech), VadAction::None);
    assert!(vad.is_in_speech(), "zero hangover must keep collecting continuous speech");
    match vad.push_chunk(&vec![0.0f32; 160]) {
        VadAction::UtteranceReady(pcm) => assert_eq!(pcm.len(), 3_360),
        other => panic!("expected UtteranceReady on first silence chunk, got {other:?}"),
    }
    assert!(!vad.is_in_speech());

    let clamped_pre_roll_cfg = VadConfig {
        speech_threshold: 0.05,
        silence_hangover_ms: 0,
        min_speech_ms: 200,
        pre_roll_ms: 5_000,
        max_utterance_secs: 1,
    };
    let mut clamped_vad = VadUtteranceDetector::new(clamped_pre_roll_cfg);
    let silence_long = vec![0.0f32; 16_000];
    assert_eq!(clamped_vad.push_chunk(&silence_long), VadAction::None);
    assert_eq!(clamped_vad.push_chunk(&speech), VadAction::SpeechStarted);
    assert!(clamped_vad.is_in_speech());
    match clamped_vad.push_chunk(&speech) {
        VadAction::UtteranceReady(pcm) => {
            assert_eq!(pcm.len(), 12_800 + 3_200);
        }
        other => panic!("expected UtteranceReady after clamped pre-roll, got {other:?}"),
    }
    assert!(!clamped_vad.is_in_speech());
}

#[test]
fn resampler_44100hz_has_zero_cumulative_drift_across_chunk_sizes() {
    let input = vec![0.25f32; 44_100];
    for chunk_size in [512usize, 100, 3] {
        let mut resampler = ResampleState::new(44_100);
        let mut out = Vec::new();
        for chunk in input.chunks(chunk_size) {
            resampler.push_and_drain(chunk, &mut out);
        }
        let drift = out.len().abs_diff(PARAKEET_SAMPLE_RATE_HZ as usize);
        assert!(
            drift <= 2,
            "chunk_size={chunk_size} produced {} samples (drift={drift})",
            out.len()
        );
    }
}

use autarky_core::{
    ClauseSplitter, KillSwitchLatch, ScrubbedText, SecretRedactor, SpeechClause, SpokenLang,
    SttThreads, TurnId,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, PartialEq, Default)]
pub struct ZeroizingPcm(Vec<f32>);

impl ZeroizingPcm {
    pub fn new(samples: Vec<f32>) -> Self {
        Self(samples)
    }

    pub fn as_slice(&self) -> &[f32] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear_zeroize(&mut self) {
        self.0.zeroize();
        self.0.clear();
    }

    pub fn zeroize_in_place(&mut self) {
        self.0.zeroize();
    }

    pub fn push(&mut self, sample: f32) {
        self.0.push(sample);
    }

    pub fn extend_from_iter(&mut self, iter: impl IntoIterator<Item = f32>) {
        self.0.extend(iter);
    }

    pub fn take_vec(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.0)
    }
}

impl std::ops::Deref for ZeroizingPcm {
    type Target = [f32];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<Vec<f32>> for ZeroizingPcm {
    fn from(value: Vec<f32>) -> Self {
        Self(value)
    }
}

impl std::fmt::Debug for ZeroizingPcm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ZeroizingPcm")
            .field(&format_args!("len={}", self.0.len()))
            .finish()
    }
}

impl Drop for ZeroizingPcm {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

pub const PARAKEET_SAMPLE_RATE_HZ: u32 = 16_000;
pub const KOKORO_SAMPLE_RATE_HZ: u32 = 24_000;
pub const DEFAULT_PLAYBACK_CAPACITY_SAMPLES: usize = KOKORO_SAMPLE_RATE_HZ as usize * 12;

const WORKER_SCRIPT: &str = include_str!("voice_worker.py");
const MAX_STDERR_TAIL_BYTES: usize = 4_096;
const SHUTDOWN_GRACE_TIMEOUT: Duration = Duration::from_millis(1_500);

#[derive(Debug, Error)]
pub enum VoiceRuntimeError {
    #[error("playback ring capacity must be greater than zero")]
    InvalidRingCapacity,
    #[error("voice worker python executable not found: {0}")]
    PythonNotFound(PathBuf),
    #[error("voice model path missing: {0}")]
    ModelMissing(PathBuf),
    #[error("failed to spawn voice worker: {0}")]
    WorkerSpawn(String),
    #[error("voice worker protocol error: {0}")]
    WorkerProtocol(String),
    #[error("voice worker error: {0}")]
    WorkerFailed(String),
    #[error("voice worker exited unexpectedly (stderr: {0})")]
    WorkerExited(String),
    #[error("no default audio input device available")]
    NoInputDevice,
    #[error("no default audio output device available")]
    NoOutputDevice,
    #[error("unsupported audio sample format: {0:?}")]
    UnsupportedSampleFormat(SampleFormat),
    #[error("audio device error: {0}")]
    AudioDevice(String),
}

#[derive(Clone, Copy, Debug)]
struct TaggedSample {
    epoch: u64,
    sample: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRenderStats {
    pub samples_written: usize,
    pub stale_dropped: usize,
    pub halted: bool,
}

#[derive(Clone)]
pub struct AudioPlaybackSink {
    active_epoch: Arc<AtomicU64>,
    kill_switch: KillSwitchLatch,
    producer: Arc<Mutex<HeapProd<TaggedSample>>>,
    dropped_stale: Arc<AtomicU64>,
    interrupt_count: Arc<AtomicU64>,
    sample_rate_hz: u32,
}

pub struct PlaybackRing {
    active_epoch: Arc<AtomicU64>,
    kill_switch: KillSwitchLatch,
    consumer: HeapCons<TaggedSample>,
    dropped_stale: Arc<AtomicU64>,
    sample_rate_hz: u32,
}

fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() {
        s
    } else {
        0.0
    }
}

pub fn downsample_to_16k_mono(input: &[f32], channels: usize, sample_rate_hz: u32) -> Vec<f32> {
    if input.is_empty() || channels == 0 || sample_rate_hz == 0 {
        return Vec::new();
    }
    let frames = input.len() / channels;
    if frames == 0 {
        return Vec::new();
    }
    let mut mono = Vec::with_capacity(frames);
    let inv_channels = 1.0f32 / channels as f32;
    for frame in input.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().map(sanitize_sample).sum();
        mono.push(sum * inv_channels);
    }
    if sample_rate_hz == PARAKEET_SAMPLE_RATE_HZ {
        return mono;
    }
    let out_len = ((mono.len() as u64) * (PARAKEET_SAMPLE_RATE_HZ as u64))
        / (sample_rate_hz as u64);
    if out_len == 0 {
        return Vec::new();
    }
    let ratio = (sample_rate_hz as f64) / (PARAKEET_SAMPLE_RATE_HZ as f64);
    let last_idx = mono.len() - 1;
    let mut out = Vec::with_capacity(out_len as usize);
    for i in 0..out_len as usize {
        let src_pos = (i as f64) * ratio;
        let idx = src_pos.floor() as usize;
        let frac = (src_pos - idx as f64) as f32;
        let s0 = mono[idx.min(last_idx)];
        let s1 = mono[(idx + 1).min(last_idx)];
        out.push(s0 + (s1 - s0) * frac);
    }
    out
}

pub const DEFAULT_BARGE_IN_RMS_THRESHOLD: f32 = 0.12;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VadConfig {
    pub speech_threshold: f32,
    pub silence_hangover_ms: u32,
    pub min_speech_ms: u32,
    pub pre_roll_ms: u32,
    pub max_utterance_secs: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            speech_threshold: 0.02,
            silence_hangover_ms: 600,
            min_speech_ms: 200,
            pre_roll_ms: 200,
            max_utterance_secs: 15,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum VadAction {
    None,
    SpeechStarted,
    UtteranceReady(Vec<f32>),
}

pub struct VadUtteranceDetector {
    config: VadConfig,
    hangover_samples: usize,
    min_speech_samples: usize,
    pre_roll_capacity: usize,
    max_utterance_samples: usize,
    pre_roll: VecDeque<f32>,
    in_speech: bool,
    active_samples: ZeroizingPcm,
    speech_samples: usize,
    trailing_silence_samples: usize,
}

impl VadUtteranceDetector {
    pub fn new(config: VadConfig) -> Self {
        let max_utterance_samples = (PARAKEET_SAMPLE_RATE_HZ as usize)
            .saturating_mul(config.max_utterance_secs.max(1) as usize);
        let min_speech_samples = ms_to_samples_16k(config.min_speech_ms);
        let pre_roll_capacity = ms_to_samples_16k(config.pre_roll_ms)
            .min(max_utterance_samples.saturating_sub(min_speech_samples));
        Self {
            config,
            hangover_samples: ms_to_samples_16k(config.silence_hangover_ms),
            min_speech_samples,
            pre_roll_capacity,
            max_utterance_samples,
            pre_roll: VecDeque::with_capacity(pre_roll_capacity),
            in_speech: false,
            active_samples: ZeroizingPcm::default(),
            speech_samples: 0,
            trailing_silence_samples: 0,
        }
    }

    pub fn is_in_speech(&self) -> bool {
        self.in_speech
    }

    pub fn active_speech_snapshot(&self, max_samples: usize) -> Option<ZeroizingPcm> {
        if !self.in_speech || self.active_samples.is_empty() || max_samples == 0 {
            return None;
        }
        let slice = self.active_samples.as_slice();
        let start = slice.len().saturating_sub(max_samples);
        Some(ZeroizingPcm::new(slice[start..].to_vec()))
    }

    pub fn reset(&mut self) {
        for sample in self.pre_roll.iter_mut() {
            sample.zeroize();
        }
        self.pre_roll.clear();
        self.active_samples.clear_zeroize();
        self.in_speech = false;
        self.speech_samples = 0;
        self.trailing_silence_samples = 0;
    }

    pub fn push_chunk(&mut self, chunk_16k: &[f32]) -> VadAction {
        if chunk_16k.is_empty() {
            return VadAction::None;
        }
        let rms = chunk_rms(chunk_16k);
        let is_speech = rms >= self.config.speech_threshold;

        if !self.in_speech {
            if is_speech {
                self.in_speech = true;
                self.active_samples.clear_zeroize();
                self.active_samples.extend_from_iter(self.pre_roll.drain(..));
                let remaining = self
                    .max_utterance_samples
                    .saturating_sub(self.active_samples.len());
                let take = remaining.min(chunk_16k.len());
                self.active_samples
                    .extend_from_iter(chunk_16k[..take].iter().copied().map(sanitize_sample));
                self.speech_samples = take;
                self.trailing_silence_samples = 0;
                if self.active_samples.len() >= self.max_utterance_samples {
                    return self.finalize_utterance();
                }
                return VadAction::SpeechStarted;
            }
            self.push_pre_roll(chunk_16k);
            return VadAction::None;
        }

        let remaining = self
            .max_utterance_samples
            .saturating_sub(self.active_samples.len());
        let take = remaining.min(chunk_16k.len());
        self.active_samples
            .extend_from_iter(chunk_16k[..take].iter().copied().map(sanitize_sample));
        if is_speech {
            self.speech_samples = self.speech_samples.saturating_add(take);
            self.trailing_silence_samples = 0;
        } else {
            self.trailing_silence_samples =
                self.trailing_silence_samples.saturating_add(chunk_16k.len());
        }

        if self.active_samples.len() >= self.max_utterance_samples
            || (!is_speech && self.trailing_silence_samples >= self.hangover_samples)
        {
            return self.finalize_utterance();
        }
        VadAction::None
    }

    fn push_pre_roll(&mut self, samples: &[f32]) {
        if self.pre_roll_capacity == 0 {
            return;
        }
        if samples.len() >= self.pre_roll_capacity {
            self.pre_roll.clear();
            let start = samples.len() - self.pre_roll_capacity;
            self.pre_roll
                .extend(samples[start..].iter().copied().map(sanitize_sample));
            return;
        }
        let overflow = (self.pre_roll.len() + samples.len()).saturating_sub(self.pre_roll_capacity);
        for _ in 0..overflow {
            self.pre_roll.pop_front();
        }
        self.pre_roll
            .extend(samples.iter().copied().map(sanitize_sample));
    }

    fn finalize_utterance(&mut self) -> VadAction {
        self.in_speech = false;
        self.trailing_silence_samples = 0;
        let speech = std::mem::take(&mut self.speech_samples);
        if speech >= self.min_speech_samples {
            VadAction::UtteranceReady(self.active_samples.take_vec())
        } else {
            self.active_samples.clear_zeroize();
            VadAction::None
        }
    }
}

fn ms_to_samples_16k(ms: u32) -> usize {
    ((PARAKEET_SAMPLE_RATE_HZ as usize) * (ms as usize)) / 1000
}

pub fn chunk_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let x = f64::from(sanitize_sample(s));
            x * x
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

pub struct ResampleState {
    sample_rate_hz: u32,
    phase: f64,
    buf: Vec<f32>,
}

impl ResampleState {
    pub fn new(sample_rate_hz: u32) -> Self {
        Self {
            sample_rate_hz,
            phase: 0.0,
            buf: Vec::with_capacity(4_096),
        }
    }

    pub fn push_and_drain(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() || self.sample_rate_hz == 0 {
            return;
        }
        if self.sample_rate_hz == PARAKEET_SAMPLE_RATE_HZ {
            out.extend(input.iter().copied().map(sanitize_sample));
            return;
        }
        self.buf.extend(input.iter().copied().map(sanitize_sample));
        let step = (self.sample_rate_hz as f64) / (PARAKEET_SAMPLE_RATE_HZ as f64);
        while self.phase + 1.0 < self.buf.len() as f64 {
            let idx = self.phase.floor() as usize;
            let frac = (self.phase - idx as f64) as f32;
            let s0 = self.buf[idx];
            let s1 = self.buf[idx + 1];
            out.push(s0 + (s1 - s0) * frac);
            self.phase += step;
        }
        let consume = self.phase.floor() as usize;
        if consume > 0 {
            let drop_count = consume.min(self.buf.len());
            self.buf.drain(..drop_count);
            self.phase -= drop_count as f64;
        }
    }

    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }
}

pub struct MicCaptureStream {
    _stream: cpal::Stream,
    consumer: HeapCons<f32>,
    input_errors: Arc<AtomicU64>,
    sample_rate_hz: u32,
    channels: u16,
    drain_buf: Vec<f32>,
    resampler: ResampleState,
}

impl MicCaptureStream {
    pub fn start_cpal_input() -> Result<Self, VoiceRuntimeError> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or(VoiceRuntimeError::NoInputDevice)?;
        let supported = device
            .default_input_config()
            .map_err(|e| VoiceRuntimeError::AudioDevice(e.to_string()))?;
        let sample_rate_hz = supported.sample_rate();
        let channels = supported.channels();
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();

        let capacity = (sample_rate_hz as usize).max(PARAKEET_SAMPLE_RATE_HZ as usize) * 4;
        let rb = HeapRb::<f32>::new(capacity);
        let (producer, consumer) = rb.split();
        let input_errors = Arc::new(AtomicU64::new(0));

        let stream = match format {
            SampleFormat::F32 => {
                build_cpal_input_stream::<f32>(device, config, producer, Arc::clone(&input_errors))?
            }
            SampleFormat::I16 => {
                build_cpal_input_stream::<i16>(device, config, producer, Arc::clone(&input_errors))?
            }
            SampleFormat::U16 => {
                build_cpal_input_stream::<u16>(device, config, producer, Arc::clone(&input_errors))?
            }
            other => return Err(VoiceRuntimeError::UnsupportedSampleFormat(other)),
        };
        stream
            .play()
            .map_err(|e| VoiceRuntimeError::AudioDevice(e.to_string()))?;

        Ok(Self {
            _stream: stream,
            consumer,
            input_errors,
            sample_rate_hz,
            channels,
            drain_buf: Vec::with_capacity(4_096),
            resampler: ResampleState::new(sample_rate_hz),
        })
    }

    pub fn device_sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn input_errors(&self) -> u64 {
        self.input_errors.load(Ordering::Relaxed)
    }

    pub fn drain_samples(&mut self, out: &mut Vec<f32>) {
        self.drain_buf.clear();
        while let Some(sample) = self.consumer.try_pop() {
            self.drain_buf.push(sample);
        }
        self.resampler.push_and_drain(&self.drain_buf, out);
    }
}

fn build_cpal_input_stream<T>(
    device: cpal::Device,
    config: StreamConfig,
    mut producer: HeapProd<f32>,
    input_errors: Arc<AtomicU64>,
) -> Result<cpal::Stream, VoiceRuntimeError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let inv_channels = 1.0f32 / channels as f32;
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                for frame in data.chunks_exact(channels) {
                    let mut sum = 0.0f32;
                    for &sample in frame {
                        sum += sanitize_sample(f32::from_sample(sample));
                    }
                    let _ = producer.try_push(sum * inv_channels);
                }
            },
            move |_err| {
                input_errors.fetch_add(1, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| VoiceRuntimeError::AudioDevice(e.to_string()))
}

pub struct CpalOutputHandle {
    _stream: cpal::Stream,
    device_sample_rate_hz: u32,
    channels: u16,
}

impl CpalOutputHandle {
    pub fn device_sample_rate_hz(&self) -> u32 {
        self.device_sample_rate_hz
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }
}

impl AudioPlaybackSink {
    pub fn new_headless(
        capacity_samples: usize,
        kill_switch: KillSwitchLatch,
    ) -> Result<(Self, PlaybackRing), VoiceRuntimeError> {
        if capacity_samples == 0 {
            return Err(VoiceRuntimeError::InvalidRingCapacity);
        }
        let rb = HeapRb::<TaggedSample>::new(capacity_samples);
        let (producer, consumer) = rb.split();
        let active_epoch = Arc::new(AtomicU64::new(0));
        let dropped_stale = Arc::new(AtomicU64::new(0));
        let interrupt_count = Arc::new(AtomicU64::new(0));

        let sink = Self {
            active_epoch: Arc::clone(&active_epoch),
            kill_switch: kill_switch.clone(),
            producer: Arc::new(Mutex::new(producer)),
            dropped_stale: Arc::clone(&dropped_stale),
            interrupt_count,
            sample_rate_hz: KOKORO_SAMPLE_RATE_HZ,
        };
        let ring = PlaybackRing {
            active_epoch,
            kill_switch,
            consumer,
            dropped_stale,
            sample_rate_hz: KOKORO_SAMPLE_RATE_HZ,
        };
        Ok((sink, ring))
    }

    pub fn new_with_cpal(
        capacity_samples: usize,
        kill_switch: KillSwitchLatch,
    ) -> Result<(Self, CpalOutputHandle), VoiceRuntimeError> {
        let (sink, ring) = Self::new_headless(capacity_samples, kill_switch)?;
        let handle = ring.start_cpal_output()?;
        Ok((sink, handle))
    }

    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    pub fn active_turn(&self) -> TurnId {
        TurnId(self.active_epoch.load(Ordering::Acquire))
    }

    pub fn kill_switch(&self) -> &KillSwitchLatch {
        &self.kill_switch
    }

    pub fn dropped_stale_samples(&self) -> u64 {
        self.dropped_stale.load(Ordering::Relaxed)
    }

    pub fn interrupt_count(&self) -> u64 {
        self.interrupt_count.load(Ordering::Relaxed)
    }

    pub fn interrupt_barge_in(&self, next_turn: TurnId) -> u64 {
        let prev = self.active_epoch.fetch_max(next_turn.0, Ordering::AcqRel);
        if next_turn.0 > prev {
            self.interrupt_count.fetch_add(1, Ordering::Relaxed);
            next_turn.0
        } else {
            prev
        }
    }

    pub fn is_turn_current(&self, turn_id: TurnId) -> bool {
        !self.kill_switch.is_halted()
            && turn_id.0 != 0
            && self.active_epoch.load(Ordering::Acquire) == turn_id.0
    }

    pub fn push_pcm(&self, turn_id: TurnId, samples: &[f32]) -> usize {
        if samples.is_empty() || turn_id.0 == 0 || self.kill_switch.is_halted() {
            return 0;
        }
        let mut current = self.active_epoch.load(Ordering::Acquire);
        if current == 0 {
            match self.active_epoch.compare_exchange(
                0,
                turn_id.0,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => current = turn_id.0,
                Err(observed) => current = observed,
            }
        }
        if current != turn_id.0 {
            return 0;
        }

        let Ok(mut prod) = self.producer.lock() else {
            return 0;
        };
        let mut pushed = 0usize;
        for &sample in samples {
            if self.kill_switch.is_halted()
                || self.active_epoch.load(Ordering::Acquire) != turn_id.0
            {
                break;
            }
            if prod
                .try_push(TaggedSample {
                    epoch: turn_id.0,
                    sample,
                })
                .is_err()
            {
                break;
            }
            pushed += 1;
        }
        pushed
    }

    fn advance_for_turn(&self, turn_id: TurnId) -> bool {
        if turn_id.0 == 0 || self.kill_switch.is_halted() {
            return false;
        }
        let prev = self.active_epoch.fetch_max(turn_id.0, Ordering::AcqRel);
        if turn_id.0 > prev {
            if prev != 0 {
                self.interrupt_count.fetch_add(1, Ordering::Relaxed);
            }
            true
        } else {
            prev == turn_id.0
        }
    }
}

impl PlaybackRing {
    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    pub fn render_audio_frame(&mut self, out: &mut [f32]) -> FrameRenderStats {
        if self.kill_switch.is_halted() {
            out.fill(0.0);
            let mut dropped = 0usize;
            while self.consumer.try_pop().is_some() {
                dropped += 1;
            }
            if dropped > 0 {
                self.dropped_stale
                    .fetch_add(dropped as u64, Ordering::Relaxed);
            }
            return FrameRenderStats {
                samples_written: 0,
                stale_dropped: dropped,
                halted: true,
            };
        }

        let mut stale_dropped = 0usize;
        let mut samples_written = 0usize;

        for (idx, slot) in out.iter_mut().enumerate() {
            if self.kill_switch.is_halted() {
                out[idx..].fill(0.0);
                break;
            }

            let mut effective_epoch = self.active_epoch.load(Ordering::Acquire);
            let mut selected = None;
            while let Some(item) = self.consumer.try_pop() {
                if item.epoch > effective_epoch {
                    effective_epoch = self.active_epoch.load(Ordering::Acquire);
                }
                if item.epoch == effective_epoch {
                    selected = Some(item.sample);
                    samples_written += 1;
                    break;
                }
                stale_dropped += 1;
            }
            if let Some(sample) = selected {
                *slot = sample;
            } else {
                out[idx..].fill(0.0);
                break;
            }
        }

        if stale_dropped > 0 {
            self.dropped_stale
                .fetch_add(stale_dropped as u64, Ordering::Relaxed);
        }

        FrameRenderStats {
            samples_written,
            stale_dropped,
            halted: self.kill_switch.is_halted(),
        }
    }

    pub fn start_cpal_output(self) -> Result<CpalOutputHandle, VoiceRuntimeError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or(VoiceRuntimeError::NoOutputDevice)?;
        let supported = device
            .default_output_config()
            .map_err(|e| VoiceRuntimeError::AudioDevice(e.to_string()))?;
        let device_sample_rate_hz = supported.sample_rate();
        let channels = supported.channels();
        let format = supported.sample_format();
        let config: StreamConfig = supported.into();

        let stream = match format {
            SampleFormat::F32 => build_cpal_stream::<f32>(device, config, self)?,
            SampleFormat::I16 => build_cpal_stream::<i16>(device, config, self)?,
            SampleFormat::U16 => build_cpal_stream::<u16>(device, config, self)?,
            other => return Err(VoiceRuntimeError::UnsupportedSampleFormat(other)),
        };
        stream
            .play()
            .map_err(|e| VoiceRuntimeError::AudioDevice(e.to_string()))?;

        Ok(CpalOutputHandle {
            _stream: stream,
            device_sample_rate_hz,
            channels,
        })
    }
}

fn build_cpal_stream<T>(
    device: cpal::Device,
    config: StreamConfig,
    mut ring: PlaybackRing,
) -> Result<cpal::Stream, VoiceRuntimeError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    let src_rate = ring.sample_rate_hz as f64;
    let dst_rate = config.sample_rate.max(1) as f64;
    let step = src_rate / dst_rate;
    let mut phase = 0.0f64;
    let mut current_sample = [0.0f32; 1];
    let mut has_sample = false;
    let mut last_epoch = ring.active_epoch.load(Ordering::Acquire);

    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                if ring.kill_switch.is_halted() {
                    let _ = ring.render_audio_frame(&mut current_sample);
                    current_sample[0] = 0.0;
                    has_sample = false;
                    phase = 0.0;
                    data.fill(T::from_sample(0.0));
                    return;
                }
                for frame in data.chunks_mut(channels) {
                    let epoch = ring.active_epoch.load(Ordering::Acquire);
                    if epoch != last_epoch {
                        last_epoch = epoch;
                        current_sample[0] = 0.0;
                        has_sample = false;
                        phase = 0.0;
                    }
                    if !has_sample {
                        let stats = ring.render_audio_frame(&mut current_sample);
                        has_sample = stats.samples_written > 0;
                    }
                    let sample = current_sample[0];
                    let converted = T::from_sample(sample);
                    for ch in frame.iter_mut() {
                        *ch = converted;
                    }
                    phase += step;
                    while phase >= 1.0 {
                        phase -= 1.0;
                        let stats = ring.render_audio_frame(&mut current_sample);
                        has_sample = stats.samples_written > 0;
                    }
                }
            },
            |_err| {},
            None,
        )
        .map_err(|e| VoiceRuntimeError::AudioDevice(e.to_string()))
}

struct RawTranscript {
    text: String,
}

struct Pcm24k {
    samples: Vec<f32>,
}

trait VoiceBackend: Send {
    fn transcribe_pcm16k(&mut self, pcm: &[f32]) -> Result<RawTranscript, VoiceRuntimeError>;
    fn transcribe_partial_pcm16k(
        &mut self,
        pcm: &[f32],
    ) -> Result<RawTranscript, VoiceRuntimeError> {
        self.transcribe_pcm16k(pcm)
    }
    fn synthesize_clause(&mut self, clause: &SpeechClause) -> Result<Pcm24k, VoiceRuntimeError>;
    fn shutdown(&mut self) -> Result<(), VoiceRuntimeError> {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceEvent {
    UtteranceReady {
        turn_id: TurnId,
        lang: SpokenLang,
        transcript: ScrubbedText,
    },
    Halted {
        turn_id: TurnId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeakReport {
    pub turn_id: TurnId,
    pub clauses: Vec<String>,
    pub synthesized_clauses: usize,
    pub pushed_clauses: usize,
    pub pushed_samples: usize,
    pub cancelled: bool,
    pub halted: bool,
}

#[derive(Clone)]
pub struct VoiceHandle {
    sink: AudioPlaybackSink,
}

impl VoiceHandle {
    pub fn interrupt_barge_in(&self, next_turn: TurnId) -> u64 {
        self.sink.interrupt_barge_in(next_turn)
    }

    pub fn active_turn(&self) -> TurnId {
        self.sink.active_turn()
    }

    pub fn is_halted(&self) -> bool {
        self.sink.kill_switch().is_halted()
    }

    pub fn sink(&self) -> &AudioPlaybackSink {
        &self.sink
    }

    pub fn kill_switch(&self) -> &KillSwitchLatch {
        self.sink.kill_switch()
    }
}

#[derive(Clone, Debug)]
pub struct VoiceWorkerConfig {
    pub python_executable: PathBuf,
    pub parakeet_model_dir: PathBuf,
    pub kokoro_model_path: PathBuf,
    pub kokoro_voices_path: PathBuf,
    pub stt_threads: SttThreads,
    pub en_voice: String,
    pub es_voice: String,
}

impl VoiceWorkerConfig {
    pub fn new(
        python_executable: PathBuf,
        parakeet_model_dir: PathBuf,
        kokoro_model_path: PathBuf,
        kokoro_voices_path: PathBuf,
    ) -> Self {
        Self {
            python_executable,
            parakeet_model_dir,
            kokoro_model_path,
            kokoro_voices_path,
            stt_threads: SttThreads::PARAKEET_DEFAULT,
            en_voice: "af_heart".to_string(),
            es_voice: "ef_dora".to_string(),
        }
    }

    pub fn validate(&self) -> Result<(), VoiceRuntimeError> {
        if !self.python_executable.is_file() {
            return Err(VoiceRuntimeError::PythonNotFound(
                self.python_executable.clone(),
            ));
        }
        for file in [
            "encoder.int8.onnx",
            "decoder.int8.onnx",
            "joiner.int8.onnx",
            "tokens.txt",
        ] {
            let path = self.parakeet_model_dir.join(file);
            if !path.is_file() {
                return Err(VoiceRuntimeError::ModelMissing(path));
            }
        }
        if !self.kokoro_model_path.is_file() {
            return Err(VoiceRuntimeError::ModelMissing(
                self.kokoro_model_path.clone(),
            ));
        }
        if !self.kokoro_voices_path.is_file() {
            return Err(VoiceRuntimeError::ModelMissing(
                self.kokoro_voices_path.clone(),
            ));
        }
        Ok(())
    }

    pub fn resolve_python_from_env() -> Option<PathBuf> {
        resolve_python_with_path(
            std::env::var_os("AUTARKY_VOICE_PYTHON").as_deref(),
            std::env::var_os("PATH").as_deref(),
        )
    }
}

type MockSynthHook = Box<dyn FnMut(&SpeechClause) -> Vec<f32> + Send>;

pub struct MockVoiceBackend {
    transcript: String,
    synth_hook: MockSynthHook,
}

impl MockVoiceBackend {
    pub fn new(transcript: impl Into<String>, samples_per_clause: Vec<f32>) -> Self {
        Self {
            transcript: transcript.into(),
            synth_hook: Box::new(move |_| samples_per_clause.clone()),
        }
    }

    pub fn with_synth_hook<F>(transcript: impl Into<String>, synth_hook: F) -> Self
    where
        F: FnMut(&SpeechClause) -> Vec<f32> + Send + 'static,
    {
        Self {
            transcript: transcript.into(),
            synth_hook: Box::new(synth_hook),
        }
    }
}

impl VoiceBackend for MockVoiceBackend {
    fn transcribe_pcm16k(&mut self, _pcm: &[f32]) -> Result<RawTranscript, VoiceRuntimeError> {
        Ok(RawTranscript {
            text: self.transcript.clone(),
        })
    }

    fn synthesize_clause(&mut self, clause: &SpeechClause) -> Result<Pcm24k, VoiceRuntimeError> {
        Ok(Pcm24k {
            samples: (self.synth_hook)(clause),
        })
    }
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum WorkerRequest<'a> {
    Stt {
        id: u64,
        sample_rate: u32,
        pcm_f32_b64: &'a str,
    },
    SttPartial {
        id: u64,
        sample_rate: u32,
        audio_f32_b64: &'a str,
    },
    Tts {
        id: u64,
        text: &'a str,
        lang: &'a str,
    },
    Shutdown {
        id: u64,
    },
}

#[derive(Deserialize)]
struct WorkerReady {
    event: String,
}

#[derive(Deserialize)]
struct WorkerResponse {
    id: Option<u64>,
    ok: bool,
    text: Option<String>,
    pcm_f32_b64: Option<String>,
    error: Option<String>,
}

struct PersistentOnnxVoiceWorker {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_tail: Arc<Mutex<String>>,
    stderr_thread: Option<JoinHandle<()>>,
    next_id: u64,
}

impl PersistentOnnxVoiceWorker {
    fn spawn(config: &VoiceWorkerConfig) -> Result<Self, VoiceRuntimeError> {
        config.validate()?;
        let mut child = Command::new(&config.python_executable)
            .arg("-u")
            .arg("-c")
            .arg(WORKER_SCRIPT)
            .arg("--parakeet-dir")
            .arg(&config.parakeet_model_dir)
            .arg("--kokoro-model")
            .arg(&config.kokoro_model_path)
            .arg("--kokoro-voices")
            .arg(&config.kokoro_voices_path)
            .arg("--stt-threads")
            .arg(config.stt_threads.get().to_string())
            .arg("--en-voice")
            .arg(&config.en_voice)
            .arg("--es-voice")
            .arg(&config.es_voice)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| VoiceRuntimeError::WorkerSpawn(e.to_string()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| VoiceRuntimeError::WorkerSpawn("missing stdin pipe".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| VoiceRuntimeError::WorkerSpawn("missing stdout pipe".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| VoiceRuntimeError::WorkerSpawn("missing stderr pipe".to_string()))?;

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let tail_clone = Arc::clone(&stderr_tail);
        let stderr_thread = std::thread::Builder::new()
            .name("autarky-voice-stderr".to_string())
            .spawn(move || drain_stderr_tail(stderr, tail_clone))
            .ok();

        let mut worker = Self {
            child: Some(child),
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            stderr_tail,
            stderr_thread,
            next_id: 1,
        };

        let mut ready_line = String::new();
        let bytes = worker
            .stdout
            .read_line(&mut ready_line)
            .map_err(|e| VoiceRuntimeError::WorkerProtocol(e.to_string()))?;
        if bytes == 0 {
            return Err(VoiceRuntimeError::WorkerExited(worker.stderr_snapshot()));
        }
        let ready: WorkerReady = serde_json::from_str(ready_line.trim()).map_err(|e| {
            VoiceRuntimeError::WorkerProtocol(format!(
                "invalid ready frame {ready_line:?}: {e} (stderr: {})",
                worker.stderr_snapshot()
            ))
        })?;
        if ready.event != "ready" {
            return Err(VoiceRuntimeError::WorkerProtocol(format!(
                "unexpected startup event {:?}",
                ready.event
            )));
        }

        Ok(worker)
    }

    fn stderr_snapshot(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    fn call(&mut self, req: &WorkerRequest<'_>, expected_id: u64) -> Result<WorkerResponse, VoiceRuntimeError> {
        let encoded = Zeroizing::new(
            serde_json::to_string(req)
                .map_err(|e| VoiceRuntimeError::WorkerProtocol(e.to_string()))?,
        );
        let write_ok = match self.stdin.as_mut() {
            Some(stdin) => writeln!(stdin, "{}", encoded.as_str())
                .and_then(|_| stdin.flush())
                .is_ok(),
            None => false,
        };
        drop(encoded);
        if !write_ok {
            return Err(VoiceRuntimeError::WorkerExited(self.stderr_snapshot()));
        }

        let mut line = String::new();
        let bytes = self
            .stdout
            .read_line(&mut line)
            .map_err(|e| VoiceRuntimeError::WorkerProtocol(e.to_string()))?;
        if bytes == 0 {
            return Err(VoiceRuntimeError::WorkerExited(self.stderr_snapshot()));
        }
        let resp: WorkerResponse = serde_json::from_str(line.trim()).map_err(|e| {
            VoiceRuntimeError::WorkerProtocol(format!("invalid response {line:?}: {e}"))
        })?;
        if resp.id != Some(expected_id) {
            return Err(VoiceRuntimeError::WorkerProtocol(format!(
                "response id mismatch: expected {expected_id}, got {:?}",
                resp.id
            )));
        }
        if !resp.ok {
            return Err(VoiceRuntimeError::WorkerFailed(
                resp.error.unwrap_or_else(|| "unknown error".to_string()),
            ));
        }
        Ok(resp)
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn reap(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let id = self.alloc_id();
            if let Ok(line) = serde_json::to_string(&WorkerRequest::Shutdown { id }) {
                let _ = writeln!(stdin, "{line}");
                let _ = stdin.flush();
            }
            drop(stdin);
        }
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + SHUTDOWN_GRACE_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PersistentOnnxVoiceWorker {
    fn drop(&mut self) {
        self.reap();
    }
}

impl VoiceBackend for PersistentOnnxVoiceWorker {
    fn transcribe_pcm16k(&mut self, pcm: &[f32]) -> Result<RawTranscript, VoiceRuntimeError> {
        let id = self.alloc_id();
        let pcm_f32_b64 = encode_pcm_zeroizing(pcm);
        let resp = self.call(
            &WorkerRequest::Stt {
                id,
                sample_rate: PARAKEET_SAMPLE_RATE_HZ,
                pcm_f32_b64: pcm_f32_b64.as_str(),
            },
            id,
        )?;
        let text = resp
            .text
            .ok_or_else(|| VoiceRuntimeError::WorkerProtocol("missing stt text".to_string()))?;
        Ok(RawTranscript { text })
    }

    fn transcribe_partial_pcm16k(
        &mut self,
        pcm: &[f32],
    ) -> Result<RawTranscript, VoiceRuntimeError> {
        let id = self.alloc_id();
        let audio_f32_b64 = encode_pcm_zeroizing(pcm);
        let resp = self.call(
            &WorkerRequest::SttPartial {
                id,
                sample_rate: PARAKEET_SAMPLE_RATE_HZ,
                audio_f32_b64: audio_f32_b64.as_str(),
            },
            id,
        )?;
        let text = resp.text.ok_or_else(|| {
            VoiceRuntimeError::WorkerProtocol("missing stt_partial text".to_string())
        })?;
        Ok(RawTranscript { text })
    }

    fn synthesize_clause(&mut self, clause: &SpeechClause) -> Result<Pcm24k, VoiceRuntimeError> {
        let id = self.alloc_id();
        let lang = match clause.lang {
            SpokenLang::En => "en",
            SpokenLang::Es => "es",
        };
        let resp = self.call(
            &WorkerRequest::Tts {
                id,
                text: &clause.text,
                lang,
            },
            id,
        )?;
        let encoded = resp.pcm_f32_b64.ok_or_else(|| {
            VoiceRuntimeError::WorkerProtocol("missing tts pcm_f32_b64".to_string())
        })?;
        let samples = {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&encoded)
                .map_err(|e| VoiceRuntimeError::WorkerProtocol(format!("invalid base64: {e}")))?;
            if !bytes.len().is_multiple_of(4) {
                return Err(VoiceRuntimeError::WorkerProtocol(format!(
                    "decoded pcm length {} is not divisible by 4",
                    bytes.len()
                )));
            }
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|chunk| f32::from_le_bytes(*chunk))
                .collect::<Vec<f32>>()
        };
        Ok(Pcm24k { samples })
    }

    fn shutdown(&mut self) -> Result<(), VoiceRuntimeError> {
        self.reap();
        Ok(())
    }
}

pub struct VoiceRuntime {
    backend: Box<dyn VoiceBackend>,
    sink: AudioPlaybackSink,
    redactor: SecretRedactor,
}

impl VoiceRuntime {
    pub fn with_persistent_onnx(
        config: VoiceWorkerConfig,
        sink: AudioPlaybackSink,
        redactor: SecretRedactor,
    ) -> Result<Self, VoiceRuntimeError> {
        let worker = PersistentOnnxVoiceWorker::spawn(&config)?;
        Ok(Self {
            backend: Box::new(worker),
            sink,
            redactor,
        })
    }

    pub fn with_mock(
        mock: MockVoiceBackend,
        sink: AudioPlaybackSink,
        redactor: SecretRedactor,
    ) -> Self {
        Self {
            backend: Box::new(mock),
            sink,
            redactor,
        }
    }

    pub fn handle(&self) -> VoiceHandle {
        VoiceHandle {
            sink: self.sink.clone(),
        }
    }

    pub fn transcribe(
        &mut self,
        turn_id: TurnId,
        lang: SpokenLang,
        pcm16k: &[f32],
    ) -> Result<VoiceEvent, VoiceRuntimeError> {
        if self.sink.kill_switch().is_halted() {
            return Ok(VoiceEvent::Halted { turn_id });
        }
        let raw = self.backend.transcribe_pcm16k(pcm16k)?;
        if self.sink.kill_switch().is_halted() {
            return Ok(VoiceEvent::Halted { turn_id });
        }
        let transcript = self.redactor.scrub(&raw.text);
        Ok(VoiceEvent::UtteranceReady {
            turn_id,
            lang,
            transcript,
        })
    }

    pub fn transcribe_partial(
        &mut self,
        pcm_16k: &[f32],
    ) -> Result<ScrubbedText, VoiceRuntimeError> {
        if self.sink.kill_switch().is_halted() {
            return Ok(ScrubbedText::from_static(""));
        }
        let raw = self.backend.transcribe_partial_pcm16k(pcm_16k)?;
        if self.sink.kill_switch().is_halted() {
            return Ok(ScrubbedText::from_static(""));
        }
        Ok(self.redactor.scrub(&raw.text))
    }

    pub fn speak(
        &mut self,
        turn_id: TurnId,
        lang: SpokenLang,
        reply: &ScrubbedText,
    ) -> Result<SpeakReport, VoiceRuntimeError> {
        let clauses = ClauseSplitter::split(reply.as_str(), lang);
        let clause_texts: Vec<String> = clauses.iter().map(|c| c.text.clone()).collect();
        let mut report = SpeakReport {
            turn_id,
            clauses: clause_texts,
            synthesized_clauses: 0,
            pushed_clauses: 0,
            pushed_samples: 0,
            cancelled: false,
            halted: false,
        };

        if self.sink.kill_switch().is_halted() {
            report.halted = true;
            return Ok(report);
        }
        if !self.sink.advance_for_turn(turn_id) {
            report.cancelled = true;
            return Ok(report);
        }

        for clause in &clauses {
            if self.sink.kill_switch().is_halted() {
                report.halted = true;
                break;
            }
            if !self.sink.is_turn_current(turn_id) {
                report.cancelled = true;
                break;
            }
            let pcm = self.backend.synthesize_clause(clause)?;
            report.synthesized_clauses += 1;

            if self.sink.kill_switch().is_halted() {
                report.halted = true;
                break;
            }
            if !self.sink.is_turn_current(turn_id) {
                report.cancelled = true;
                break;
            }
            let pushed = self.sink.push_pcm(turn_id, &pcm.samples);
            if pushed > 0 {
                report.pushed_clauses += 1;
                report.pushed_samples += pushed;
            }
        }

        Ok(report)
    }

    pub fn shutdown(mut self) -> Result<(), VoiceRuntimeError> {
        self.backend.shutdown()
    }
}

fn encode_pcm_zeroizing(pcm: &[f32]) -> Zeroizing<String> {
    use base64::Engine as _;
    let mut bytes = Zeroizing::new(Vec::with_capacity(pcm.len() * 4));
    for &sample in pcm {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(bytes.as_slice()))
}

fn drain_stderr_tail(mut stderr: impl Read, tail: Arc<Mutex<String>>) {
    let mut buf = [0u8; 1024];
    while let Ok(n) = stderr.read(&mut buf) {
        if n == 0 {
            break;
        }
        let chunk = String::from_utf8_lossy(&buf[..n]);
        if let Ok(mut guard) = tail.lock() {
            guard.push_str(&chunk);
            if guard.len() > MAX_STDERR_TAIL_BYTES {
                let mut trim_at = guard.len() - MAX_STDERR_TAIL_BYTES;
                while !guard.is_char_boundary(trim_at) {
                    trim_at += 1;
                }
                guard.drain(..trim_at);
            }
        }
    }
}

fn find_in_path(name: &Path, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_python_with_path(
    env_val: Option<&std::ffi::OsStr>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(raw) = env_val.filter(|v| !v.is_empty() && !v.to_string_lossy().trim().is_empty()) {
        let p = PathBuf::from(raw);
        if p.components().count() > 1 {
            return p.is_file().then_some(p);
        }
        return find_in_path(&p, path_var);
    }
    if let Some(found) = find_in_path(Path::new("python3"), path_var) {
        return Some(found);
    }
    for candidate in ["/opt/homebrew/bin/python3", "/usr/bin/python3"] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_python_with_path_resolves_bare_names_and_ignores_blank_env() {
        let dir = std::env::temp_dir().join(format!("autarky-py-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let fake_py = dir.join("python3");
        std::fs::write(&fake_py, b"").expect("write fake python3");

        let path_env = dir.as_os_str();
        assert_eq!(
            resolve_python_with_path(Some(std::ffi::OsStr::new("python3")), Some(path_env)),
            Some(fake_py.clone())
        );
        assert_eq!(
            resolve_python_with_path(Some(std::ffi::OsStr::new("")), Some(path_env)),
            Some(fake_py.clone())
        );
        assert_eq!(
            resolve_python_with_path(Some(std::ffi::OsStr::new("   ")), Some(path_env)),
            Some(fake_py.clone())
        );
        assert_eq!(
            resolve_python_with_path(Some(fake_py.as_os_str()), Some(path_env)),
            Some(fake_py)
        );
        assert_eq!(
            resolve_python_with_path(
                Some(std::ffi::OsStr::new("/nonexistent/autarky-missing-py")),
                Some(path_env)
            ),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resampler_retains_fractional_remainder_across_polls() {
        let mut resampler = ResampleState::new(48_000);
        let mut out = Vec::new();

        resampler.push_and_drain(&vec![0.25f32; 512], &mut out);
        assert_eq!(out.len(), 171);
        assert_eq!(resampler.buffered_len(), 0);

        resampler.push_and_drain(&vec![0.25f32; 512], &mut out);
        assert_eq!(out.len(), 341);
        assert_eq!(resampler.buffered_len(), 1);

        resampler.push_and_drain(&vec![0.25f32; 512], &mut out);
        assert_eq!(out.len(), 512);
        assert_eq!(resampler.buffered_len(), 0);

        resampler.push_and_drain(&[0.5], &mut out);
        assert_eq!(out.len(), 512);
        assert_eq!(resampler.buffered_len(), 1);

        resampler.push_and_drain(&[0.5], &mut out);
        assert_eq!(out.len(), 513);
        assert_eq!(resampler.buffered_len(), 0);
    }

    #[test]
    fn transcribe_halts_if_kill_switch_trips_during_stt() {
        let kill_switch = KillSwitchLatch::new();
        let (sink, _ring) =
            AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch.clone())
                .expect("headless ring");

        struct TripOnTranscribe(KillSwitchLatch);
        impl VoiceBackend for TripOnTranscribe {
            fn transcribe_pcm16k(
                &mut self,
                _pcm: &[f32],
            ) -> Result<RawTranscript, VoiceRuntimeError> {
                self.0.trip(autarky_core::HaltSource::LocalHotkey);
                Ok(RawTranscript {
                    text: "should not emit".to_string(),
                })
            }

            fn synthesize_clause(
                &mut self,
                _clause: &SpeechClause,
            ) -> Result<Pcm24k, VoiceRuntimeError> {
                Ok(Pcm24k { samples: vec![] })
            }
        }

        let mut runtime = VoiceRuntime {
            backend: Box::new(TripOnTranscribe(kill_switch)),
            sink,
            redactor: SecretRedactor::with_default_blocklist(),
        };
        let event = runtime
            .transcribe(TurnId(1), SpokenLang::En, &[0.0; 160])
            .expect("transcribe returns halted event");
        assert_eq!(event, VoiceEvent::Halted { turn_id: TurnId(1) });
    }

    #[test]
    fn zeroizing_pcm_wipes_samples_and_transcribe_partial_scrubs_secrets() {
        let mut buf = ZeroizingPcm::new(vec![0.25, -0.5, 0.75, 1.0]);
        assert_eq!(buf.len(), 4);
        assert!(!buf.is_empty());
        assert!(format!("{buf:?}").contains("len=4"));
        assert!(!format!("{buf:?}").contains("0.75"));
        buf.zeroize_in_place();
        assert!(buf.as_slice().iter().all(|&s| s == 0.0));
        buf.push(0.5);
        buf.clear_zeroize();
        assert!(buf.is_empty());

        let kill_switch = KillSwitchLatch::new();
        let (sink, _ring) =
            AudioPlaybackSink::new_headless(DEFAULT_PLAYBACK_CAPACITY_SAMPLES, kill_switch)
                .expect("headless ring");
        let mock = MockVoiceBackend::new("wait stop token ops_secret123", vec![]);
        let mut runtime =
            VoiceRuntime::with_mock(mock, sink, SecretRedactor::with_default_blocklist());
        let partial = runtime
            .transcribe_partial(&[0.1; 320])
            .expect("transcribe partial");
        assert!(partial.as_str().contains("wait stop"));
        assert!(!partial.as_str().contains("ops_secret123"));
    }
}

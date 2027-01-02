//! Shared real-time audio DSP pipeline:
//! - Lock-free `ringbuf::HeapRb` SPSC bridges (zero alloc/log/lock/block in OS audio callbacks)
//! - Dedicated `aec3` thread (`enable_gain_controller2(false)`, mutually exclusive with Native AEC)
//! - `rubato` continuous non-FFT sample-rate conversion tracking algorithmic delay & remainder
//! - Continuous `10 ms` -> `16 ms` (`256`-sample @ `16 kHz`) ring bridge (never zero-pads)
//! - `earshot` 2.1.0 VAD + honest `PlaybackCursor` + `World` loopback isolation.

use aec3::nodes::audio::AudioFormat;
use aec3::pipelines::linear;
use deskdive_core::{AudioError, AudioOrigin, EchoCancellation, PlaybackCursor, PositionSource};
use earshot::{Detector, FRAME_SIZE as VAD_FRAME_SAMPLES};
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, PolynomialDegree, Resampler};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use crate::linux::audio::ActiveAudio;
#[cfg(target_os = "macos")]
use crate::macos::audio::ActiveAudio;
#[cfg(target_os = "windows")]
use crate::windows::audio::ActiveAudio;
use deskdive_core::{AudioConfig, AudioDevice, AudioHandles};

type RunningAudio = (ActiveAudio, Arc<AudioPipelineController>);

#[derive(Default)]
pub struct NativeAudioDevice {
    active: Mutex<Option<RunningAudio>>,
}

impl NativeAudioDevice {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn controller(&self) -> Option<Arc<AudioPipelineController>> {
        self.active
            .lock()
            .ok()?
            .as_ref()
            .map(|(_, controller)| controller.clone())
    }
}

impl AudioDevice for NativeAudioDevice {
    fn open_duplex(&self, cfg: AudioConfig) -> Result<AudioHandles, AudioError> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| AudioError::StreamFailed("audio device lock poisoned".into()))?;
        *active = None;
        let (handles, streams, controller) = ActiveAudio::open(cfg)?;
        *active = Some((streams, controller));
        Ok(handles)
    }

    fn echo_cancellation(&self) -> EchoCancellation {
        self.controller()
            .map_or(EchoCancellation::Software, |c| c.echo_cancellation)
    }
}

pub const DSP_SAMPLE_RATE_HZ: u32 = 16_000;
pub const TEN_MS_SAMPLES_16K: usize = 160;
pub const VAD_FRAME_SAMPLES_16K: usize = VAD_FRAME_SAMPLES; // 256 samples = 16 ms @ 16 kHz

/// Processed audio chunk emitted from the DSP worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessedAudioChunk {
    pub origin: AudioOrigin,
    pub pcm16: Vec<i16>,
    pub sample_rate_hz: u32,
    pub mono_us: u64,
    pub vad_active: bool,
    pub has_command_authority: bool,
}

impl ProcessedAudioChunk {
    /// Builds a chunk while strictly enforcing that only `AudioOrigin::Operator`
    /// grants command/stop authority (`World` loopback `"Stop"` grants zero authority).
    pub fn new(
        origin: AudioOrigin,
        pcm16: Vec<i16>,
        sample_rate_hz: u32,
        mono_us: u64,
        vad_active: bool,
    ) -> Self {
        Self {
            origin,
            pcm16,
            sample_rate_hz,
            mono_us,
            vad_active,
            has_command_authority: origin.has_command_authority(),
        }
    }
}

/// Lock-free producer/consumer endpoints touched inside real-time OS audio callbacks.
/// No heap allocation, logging, mutex locking, or blocking may occur on these handles.
pub struct RtCallbackHandles {
    pub mic_prod: HeapProd<f32>,
    pub world_prod: HeapProd<f32>,
    pub playback_cons: HeapCons<f32>,
    pub render_ref_prod: HeapProd<f32>,
    pub clock_state: Arc<PlaybackClockState>,
    pub callback_underruns: Arc<AtomicU64>,
    pub ring_drops: Arc<AtomicU64>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod streams {
    use super::*;
    use cpal::traits::{DeviceTrait, StreamTrait};
    use cpal::{Device, SampleFormat, Stream, SupportedStreamConfig};
    use std::convert::identity;

    fn push_input<T: Copy>(
        prod: &mut HeapProd<f32>,
        drops: &AtomicU64,
        samples: &[T],
        channels: usize,
        convert: impl Fn(T) -> f32,
    ) {
        let channels = channels.max(1);
        let gain = 1.0 / channels as f32;
        for frame in samples.chunks_exact(channels) {
            let sum: f32 = frame.iter().copied().map(&convert).sum();
            if prod.try_push(sum * gain).is_err() {
                drops.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    struct Speaker<'a> {
        samples: &'a mut HeapCons<f32>,
        reference: &'a mut HeapProd<f32>,
        clock: &'a PlaybackClockState,
        underruns: &'a AtomicU64,
    }

    impl Speaker<'_> {
        /// Tap the post-gain reference including silence, but count only played samples.
        fn render<T: Copy>(
            &mut self,
            out: &mut [T],
            channels: usize,
            volume: f32,
            convert: impl Fn(f32) -> T,
        ) {
            let generation = self.clock.generation.load(Ordering::Acquire);
            let halted = self.clock.halted.load(Ordering::Acquire);
            if halted {
                self.samples.clear();
            }
            let gain = volume.clamp(0.0, 1.0);
            let mut played = 0;
            for frame in out.chunks_exact_mut(channels.max(1)) {
                let sample = if halted {
                    0.0
                } else if let Some(s) = self.samples.try_pop() {
                    played += 1;
                    (s * gain).clamp(-1.0, 1.0)
                } else {
                    self.underruns.fetch_add(1, Ordering::Relaxed);
                    0.0
                };
                frame.fill(convert(sample));
                let _ = self.reference.try_push(sample);
            }
            if played > 0 && self.clock.generation.load(Ordering::Acquire) == generation {
                self.clock
                    .played_device_samples
                    .fetch_add(played, Ordering::Release);
            }
        }
    }

    fn start(stream: Result<Stream, cpal::Error>, role: &str) -> Result<Stream, AudioError> {
        let failed = |e| AudioError::StreamFailed(format!("{role} stream: {e}"));
        let stream = stream.map_err(failed)?;
        stream.play().map_err(failed)?;
        Ok(stream)
    }

    pub fn input(
        device: &Device,
        config: SupportedStreamConfig,
        mut prod: HeapProd<f32>,
        drops: Arc<AtomicU64>,
        role: &str,
    ) -> Result<Stream, AudioError> {
        let channels = config.channels() as usize;
        let fmt = config.sample_format();
        if !matches!(fmt, SampleFormat::F32 | SampleFormat::I16) {
            return Err(AudioError::UnsupportedConfig(format!(
                "{role} format {fmt:?}"
            )));
        }
        start(
            device.build_input_stream_raw(
                config.into(),
                fmt,
                move |data, _| {
                    if let Some(samples) = data.as_slice::<f32>() {
                        push_input(&mut prod, &drops, samples, channels, identity);
                    } else if let Some(samples) = data.as_slice::<i16>() {
                        push_input(&mut prod, &drops, samples, channels, |s| {
                            f32::from(s) / 32768.0
                        });
                    }
                },
                |_| {},
                None,
            ),
            role,
        )
    }

    pub fn duplex(
        mic: &Device,
        mic_cfg: SupportedStreamConfig,
        output: &Device,
        out_cfg: SupportedStreamConfig,
        mut rt: RtCallbackHandles,
    ) -> Result<(Stream, Stream, HeapProd<f32>), AudioError> {
        let mic = input(mic, mic_cfg, rt.mic_prod, rt.ring_drops, "mic")?;
        let channels = out_cfg.channels() as usize;
        let fmt = out_cfg.sample_format();
        if !matches!(fmt, SampleFormat::F32 | SampleFormat::I16) {
            return Err(AudioError::UnsupportedConfig(format!(
                "output format {fmt:?}"
            )));
        }
        let output = start(
            output.build_output_stream_raw(
                out_cfg.into(),
                fmt,
                move |data, _| {
                    let mut speaker = Speaker {
                        samples: &mut rt.playback_cons,
                        reference: &mut rt.render_ref_prod,
                        clock: &rt.clock_state,
                        underruns: &rt.callback_underruns,
                    };
                    if let Some(samples) = data.as_slice_mut::<f32>() {
                        speaker.render(samples, channels, 1.0, identity);
                    } else if let Some(samples) = data.as_slice_mut::<i16>() {
                        speaker.render(samples, channels, 1.0, |s| (s * 32767.0).round() as i16);
                    }
                },
                |_| {},
                None,
            ),
            "output",
        )?;
        Ok((mic, output, rt.world_prod))
    }
}

/// Shared atomic playback clock state updated by hardware/OS backends and read honestly
/// by the runtime for `PlaybackCursor` and `barge_in_to_silence_ms`.
#[derive(Debug)]
pub struct PlaybackClockState {
    pub item_id: AtomicU64,
    pub generation: AtomicU64,
    pub halted: AtomicBool,
    pub device_rate_hz: AtomicU64,
    pub total_ms: AtomicU64, // u64::MAX = None
    pub has_total_ms: AtomicBool,
    pub played_device_samples: AtomicU64,
    pub device_clock_frames_played: AtomicU64,
    pub has_device_clock: AtomicBool,
    pub hardware_tail_ms: AtomicU64,
    pub resampler_delay_samples: AtomicU64,
    pub source_tag: AtomicU8, // 0 = Unknown, 1 = Estimated, 2 = DeviceClock
}

impl PlaybackClockState {
    pub fn new(device_rate_hz: u32, source: PositionSource) -> Self {
        Self {
            item_id: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            halted: AtomicBool::new(false),
            device_rate_hz: AtomicU64::new(u64::from(device_rate_hz.max(1))),
            total_ms: AtomicU64::new(0),
            has_total_ms: AtomicBool::new(false),
            played_device_samples: AtomicU64::new(0),
            device_clock_frames_played: AtomicU64::new(0),
            has_device_clock: AtomicBool::new(matches!(source, PositionSource::DeviceClock)),
            hardware_tail_ms: AtomicU64::new(0),
            resampler_delay_samples: AtomicU64::new(0),
            source_tag: AtomicU8::new(Self::encode_source(source)),
        }
    }

    const fn encode_source(source: PositionSource) -> u8 {
        match source {
            PositionSource::Unknown => 0,
            PositionSource::Estimated => 1,
            PositionSource::DeviceClock => 2,
        }
    }

    const fn decode_source(tag: u8) -> PositionSource {
        match tag {
            2 => PositionSource::DeviceClock,
            1 => PositionSource::Estimated,
            _ => PositionSource::Unknown,
        }
    }

    pub fn set_position_source(&self, source: PositionSource) {
        self.has_device_clock.store(
            matches!(source, PositionSource::DeviceClock),
            Ordering::Release,
        );
        self.source_tag
            .store(Self::encode_source(source), Ordering::Release);
    }

    pub fn begin_item(&self, item_id: u64, total_ms: Option<u64>) {
        self.halted.store(false, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.item_id.store(item_id, Ordering::Release);
        self.played_device_samples.store(0, Ordering::Release);
        self.device_clock_frames_played.store(0, Ordering::Release);
        match total_ms {
            Some(ms) => {
                self.total_ms.store(ms, Ordering::Release);
                self.has_total_ms.store(true, Ordering::Release);
            }
            None => {
                self.has_total_ms.store(false, Ordering::Release);
            }
        }
    }

    pub fn record_device_clock_position(&self, frames_played: u64, hardware_tail_ms: u64) {
        self.device_clock_frames_played
            .store(frames_played, Ordering::Release);
        self.hardware_tail_ms
            .store(hardware_tail_ms, Ordering::Release);
        self.set_position_source(PositionSource::DeviceClock);
    }

    pub fn halt(&self) {
        self.halted.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn snapshot(&self) -> PlaybackCursor {
        let rate = self.device_rate_hz.load(Ordering::Acquire).max(1);
        let source = Self::decode_source(self.source_tag.load(Ordering::Acquire));
        let delay = self.resampler_delay_samples.load(Ordering::Acquire);
        let raw_samples = if matches!(source, PositionSource::DeviceClock)
            && self.has_device_clock.load(Ordering::Acquire)
        {
            self.device_clock_frames_played
                .load(Ordering::Acquire)
                .max(self.played_device_samples.load(Ordering::Acquire))
        } else {
            self.played_device_samples.load(Ordering::Acquire)
        };
        let effective_samples = raw_samples.saturating_sub(delay);
        let played_ms = effective_samples.saturating_mul(1000) / rate;
        let total_ms = if self.has_total_ms.load(Ordering::Acquire) {
            Some(self.total_ms.load(Ordering::Acquire))
        } else {
            None
        };
        PlaybackCursor {
            item_id: self.item_id.load(Ordering::Acquire),
            played_ms,
            total_ms,
            position_source: source,
            hardware_tail_ms: self.hardware_tail_ms.load(Ordering::Acquire),
        }
    }
}

/// Non-FFT `rubato` mono stream resampler tracking exact algorithmic delay & sample remainder.
pub struct ContinuousResampler {
    inner: Option<Async<f32>>,
    src_rate_hz: u32,
    dst_rate_hz: u32,
    in_buf: VecDeque<f32>,
    scratch_in: Vec<f32>,
    scratch_out: Vec<f32>,
    algorithmic_delay_samples: usize,
    integer_remainder_samples: usize,
}

impl ContinuousResampler {
    pub fn new(src_rate_hz: u32, dst_rate_hz: u32) -> Result<Self, AudioError> {
        if src_rate_hz == 0 || dst_rate_hz == 0 {
            return Err(AudioError::UnsupportedConfig(
                "sample rate must be > 0".to_string(),
            ));
        }
        if src_rate_hz == dst_rate_hz {
            return Ok(Self {
                inner: None,
                src_rate_hz,
                dst_rate_hz,
                in_buf: VecDeque::with_capacity(4096),
                scratch_in: Vec::new(),
                scratch_out: Vec::new(),
                algorithmic_delay_samples: 0,
                integer_remainder_samples: 0,
            });
        }
        let ratio = f64::from(dst_rate_hz) / f64::from(src_rate_hz);
        let chunk_size = (src_rate_hz as usize / 100).max(64);
        let resampler = Async::<f32>::new_poly(
            ratio,
            1.1,
            PolynomialDegree::Cubic,
            chunk_size,
            1,
            FixedAsync::Input,
        )
        .map_err(|e| AudioError::UnsupportedConfig(format!("rubato resampler init: {e}")))?;

        let delay = resampler.output_delay();
        let max_in = resampler.input_frames_max();
        let max_out = resampler.output_frames_max();
        Ok(Self {
            inner: Some(resampler),
            src_rate_hz,
            dst_rate_hz,
            in_buf: VecDeque::with_capacity(max_in * 4),
            scratch_in: vec![0.0; max_in],
            scratch_out: vec![0.0; max_out],
            algorithmic_delay_samples: delay,
            integer_remainder_samples: 0,
        })
    }

    pub fn algorithmic_delay_samples(&self) -> usize {
        self.algorithmic_delay_samples
    }

    pub fn integer_remainder_samples(&self) -> usize {
        self.integer_remainder_samples
    }

    pub fn push_and_resample(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        if self.inner.is_none() || self.src_rate_hz == self.dst_rate_hz {
            out.extend_from_slice(samples);
            self.integer_remainder_samples = 0;
            return;
        }
        self.in_buf.extend(samples.iter().copied());
        if let Some(resampler) = &mut self.inner {
            loop {
                let needed = resampler.input_frames_next();
                if self.in_buf.len() < needed {
                    break;
                }
                for slot in &mut self.scratch_in[..needed] {
                    *slot = self.in_buf.pop_front().unwrap_or(0.0);
                }
                let out_cap = resampler.output_frames_next();
                if self.scratch_out.len() < out_cap {
                    self.scratch_out.resize(out_cap, 0.0);
                }
                if let (Ok(in_adapter), Ok(mut out_adapter)) = (
                    InterleavedSlice::new(&self.scratch_in[..needed], 1, needed),
                    InterleavedSlice::new_mut(&mut self.scratch_out[..out_cap], 1, out_cap),
                ) && let Ok((_used, produced)) =
                    resampler.process_into_buffer(&in_adapter, &mut out_adapter, None)
                {
                    out.extend_from_slice(&self.scratch_out[..produced]);
                }
            }
        }
        self.integer_remainder_samples = self.in_buf.len();
    }
}

/// Continuous `10 ms` -> `16 ms` (`256`-sample @ `16 kHz`) ring bridge for `earshot` VAD.
/// Never zero-pads partial frames.
pub struct VadFrameBridge {
    ring: VecDeque<f32>,
    pcm16_frame: [i16; VAD_FRAME_SAMPLES_16K],
}

impl Default for VadFrameBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl VadFrameBridge {
    pub fn new() -> Self {
        Self {
            ring: VecDeque::with_capacity(VAD_FRAME_SAMPLES_16K * 4),
            pcm16_frame: [0; VAD_FRAME_SAMPLES_16K],
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.ring.extend(samples.iter().copied());
    }

    pub fn pop_vad_frame(&mut self) -> Option<&[i16; VAD_FRAME_SAMPLES_16K]> {
        if self.ring.len() < VAD_FRAME_SAMPLES_16K {
            return None;
        }
        for slot in &mut self.pcm16_frame {
            let s = self.ring.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0);
            *slot = (s * 32767.0).round() as i16;
        }
        Some(&self.pcm16_frame)
    }

    pub fn buffered_len(&self) -> usize {
        self.ring.len()
    }
}

/// Runtime control & consumption handles for the shared audio DSP pipeline.
pub struct AudioPipelineController {
    pub echo_cancellation: EchoCancellation,
    pub clock_state: Arc<PlaybackClockState>,
    pub callback_underruns: Arc<AtomicU64>,
    pub ring_drops: Arc<AtomicU64>,
    playback_prod: Mutex<HeapProd<f32>>,
    playback_resampler: Mutex<ContinuousResampler>,
    playback_rate_hz: u32,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    processed_rx: Mutex<tokio::sync::mpsc::Receiver<ProcessedAudioChunk>>,
}

impl AudioPipelineController {
    /// Spawns the dedicated DSP thread owning `aec3`, `rubato`, and `earshot`, and returns
    /// both the runtime controller and the lock-free `RtCallbackHandles` for OS callbacks.
    pub fn spawn(
        mic_rate_hz: u32,
        speaker_rate_hz: u32,
        world_rate_hz: u32,
        echo_cancellation: EchoCancellation,
        position_source: PositionSource,
    ) -> Result<(Self, RtCallbackHandles), AudioError> {
        let mic_rb = HeapRb::<f32>::new((mic_rate_hz as usize).max(16_000) * 3);
        let world_rb = HeapRb::<f32>::new((world_rate_hz as usize).max(16_000) * 3);
        let playback_rb = HeapRb::<f32>::new((speaker_rate_hz as usize).max(16_000) * 4);
        let render_ref_rb = HeapRb::<f32>::new((speaker_rate_hz as usize).max(16_000) * 3);

        let (mic_prod, mut mic_cons) = mic_rb.split();
        let (world_prod, mut world_cons) = world_rb.split();
        let (playback_prod, playback_cons) = playback_rb.split();
        let (render_ref_prod, mut render_ref_cons) = render_ref_rb.split();

        let clock_state = Arc::new(PlaybackClockState::new(speaker_rate_hz, position_source));
        let callback_underruns = Arc::new(AtomicU64::new(0));
        let ring_drops = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = tokio::sync::mpsc::channel::<ProcessedAudioChunk>(256);

        let mut mic_resampler = ContinuousResampler::new(mic_rate_hz, DSP_SAMPLE_RATE_HZ)?;
        let mut ref_resampler = ContinuousResampler::new(speaker_rate_hz, DSP_SAMPLE_RATE_HZ)?;
        let mut world_resampler = ContinuousResampler::new(world_rate_hz, DSP_SAMPLE_RATE_HZ)?;
        let playback_resampler = ContinuousResampler::new(DSP_SAMPLE_RATE_HZ, speaker_rate_hz)?;
        clock_state.resampler_delay_samples.store(
            playback_resampler.algorithmic_delay_samples() as u64,
            Ordering::Release,
        );

        let worker_stop = Arc::clone(&stop);
        let start_instant = Instant::now();

        let worker = thread::Builder::new()
            .name("deskdive-audio-dsp".to_string())
            .spawn(move || {
                let mut aec = if matches!(echo_cancellation, EchoCancellation::Software) {
                    let fmt = AudioFormat::ten_ms(DSP_SAMPLE_RATE_HZ, 1);
                    linear::builder(fmt, fmt)
                        .enable_gain_controller2(false)
                        .initial_delay_ms(40)
                        .build()
                        .ok()
                } else {
                    // Mutually exclusive: Native or Unavailable MUST NOT run software AEC3!
                    None
                };

                let mut vad = Detector::default_boxed();
                let mut vad_bridge = VadFrameBridge::new();
                let mut world_bridge = VadFrameBridge::new();

                let mut raw_scratch = [0.0f32; 4096];
                let mut mic_16k = Vec::<f32>::with_capacity(4096);
                let mut ref_16k = Vec::<f32>::with_capacity(4096);
                let mut world_16k = Vec::<f32>::with_capacity(4096);
                let mut mic_10ms_q = VecDeque::<f32>::with_capacity(4096);
                let mut ref_10ms_q = VecDeque::<f32>::with_capacity(4096);
                let mut aec_out = [0.0f32; TEN_MS_SAMPLES_16K];

                while !worker_stop.load(Ordering::Acquire) {
                    let mut did_work = false;

                    let n_ref = render_ref_cons.pop_slice(&mut raw_scratch);
                    if n_ref > 0 {
                        did_work = true;
                        ref_16k.clear();
                        ref_resampler.push_and_resample(&raw_scratch[..n_ref], &mut ref_16k);
                        ref_10ms_q.extend(ref_16k.iter().copied());
                    }

                    let n_mic = mic_cons.pop_slice(&mut raw_scratch);
                    if n_mic > 0 {
                        did_work = true;
                        mic_16k.clear();
                        mic_resampler.push_and_resample(&raw_scratch[..n_mic], &mut mic_16k);
                        mic_10ms_q.extend(mic_16k.iter().copied());
                    }

                    if let Some(pipeline) = aec.as_mut() {
                        while ref_10ms_q.len() >= TEN_MS_SAMPLES_16K {
                            let mut frame = [0.0f32; TEN_MS_SAMPLES_16K];
                            for slot in &mut frame {
                                *slot = ref_10ms_q.pop_front().unwrap_or(0.0);
                            }
                            let _ = pipeline.handle_render_frame(&frame);
                        }
                        while mic_10ms_q.len() >= TEN_MS_SAMPLES_16K {
                            let mut frame = [0.0f32; TEN_MS_SAMPLES_16K];
                            for slot in &mut frame {
                                *slot = mic_10ms_q.pop_front().unwrap_or(0.0);
                            }
                            match pipeline.process_capture_frame(&frame, &mut aec_out) {
                                Ok(true) => vad_bridge.push(&aec_out),
                                Ok(false) => vad_bridge.push(&frame),
                                Err(_) => vad_bridge.push(&frame),
                            }
                        }
                    } else {
                        while mic_10ms_q.len() >= TEN_MS_SAMPLES_16K {
                            let mut frame = [0.0f32; TEN_MS_SAMPLES_16K];
                            for slot in &mut frame {
                                *slot = mic_10ms_q.pop_front().unwrap_or(0.0);
                            }
                            vad_bridge.push(&frame);
                        }
                    }

                    while let Some(vad_frame) = vad_bridge.pop_vad_frame() {
                        let score = vad.predict(vad_frame.as_slice());
                        let mono_us =
                            u64::try_from(start_instant.elapsed().as_micros()).unwrap_or(u64::MAX);
                        let _ = tx.try_send(ProcessedAudioChunk::new(
                            AudioOrigin::Operator,
                            vad_frame.to_vec(),
                            DSP_SAMPLE_RATE_HZ,
                            mono_us,
                            score.is_voice(),
                        ));
                    }

                    let n_world = world_cons.pop_slice(&mut raw_scratch);
                    if n_world > 0 {
                        did_work = true;
                        world_16k.clear();
                        world_resampler.push_and_resample(&raw_scratch[..n_world], &mut world_16k);
                        world_bridge.push(&world_16k);
                        while let Some(world_frame) = world_bridge.pop_vad_frame() {
                            let mono_us = u64::try_from(start_instant.elapsed().as_micros())
                                .unwrap_or(u64::MAX);
                            let _ = tx.try_send(ProcessedAudioChunk::new(
                                AudioOrigin::World,
                                world_frame.to_vec(),
                                DSP_SAMPLE_RATE_HZ,
                                mono_us,
                                false,
                            ));
                        }
                    }

                    if !did_work {
                        thread::sleep(Duration::from_millis(2));
                    }
                }
            })
            .map_err(|e| AudioError::StreamFailed(format!("spawn DSP thread: {e}")))?;

        let controller = Self {
            echo_cancellation,
            clock_state: Arc::clone(&clock_state),
            callback_underruns: Arc::clone(&callback_underruns),
            ring_drops: Arc::clone(&ring_drops),
            playback_prod: Mutex::new(playback_prod),
            playback_resampler: Mutex::new(playback_resampler),
            playback_rate_hz: speaker_rate_hz,
            stop,
            worker: Some(worker),
            processed_rx: Mutex::new(rx),
        };

        let rt_handles = RtCallbackHandles {
            mic_prod,
            world_prod,
            playback_cons,
            render_ref_prod,
            clock_state,
            callback_underruns,
            ring_drops,
        };

        Ok((controller, rt_handles))
    }

    pub fn enqueue_playback_pcm16(&self, item_id: u64, pcm16: &[i16], src_rate_hz: u32) {
        if self.clock_state.item_id.load(Ordering::Acquire) != item_id {
            let total_ms = if src_rate_hz > 0 {
                Some((pcm16.len() as u64).saturating_mul(1000) / u64::from(src_rate_hz))
            } else {
                None
            };
            self.clock_state.begin_item(item_id, total_ms);
        }

        let mut float_in = Vec::with_capacity(pcm16.len());
        for &s in pcm16 {
            float_in.push(f32::from(s) / 32768.0);
        }

        let mut resampled = Vec::with_capacity(float_in.len() * 3);
        if src_rate_hz == self.playback_rate_hz {
            resampled.extend_from_slice(&float_in);
        } else if let Ok(mut resampler) = self.playback_resampler.lock() {
            if resampler.src_rate_hz != src_rate_hz
                && let Ok(new_r) = ContinuousResampler::new(src_rate_hz, self.playback_rate_hz)
            {
                *resampler = new_r;
                self.clock_state.resampler_delay_samples.store(
                    resampler.algorithmic_delay_samples() as u64,
                    Ordering::Release,
                );
            }
            resampler.push_and_resample(&float_in, &mut resampled);
        }

        if let Ok(mut prod) = self.playback_prod.lock() {
            let _ = prod.push_slice(&resampled);
        }
    }

    pub fn halt_playback(&self) {
        self.clock_state.halt();
    }

    pub fn playback_cursor(&self) -> PlaybackCursor {
        self.clock_state.snapshot()
    }

    pub fn try_recv_processed(&self) -> Option<ProcessedAudioChunk> {
        self.processed_rx.lock().ok()?.try_recv().ok()
    }
}

impl Drop for AudioPipelineController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

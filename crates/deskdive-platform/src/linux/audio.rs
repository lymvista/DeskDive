//! Linux AudioDevice (`cpal 0.18.2` PulseAudio backend ONLY — avoids Ubuntu 22.04
//! PipeWire `0.3.48` missing `pw_stream_get_time_n`), PulseAudio `.monitor` `World` loopback,
//! `PositionSource::Estimated` cursor, and shared RT `aec3` / `rubato` / `earshot` pipeline.
//!
//! Zero locks, zero allocations, zero logs, and zero blocking in OS audio callbacks.

use crate::audio::AudioPipelineController;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{HostId, SampleFormat, Stream, StreamConfig};
use deskdive_core::{
    AudioConfig, AudioDevice, AudioError, AudioHandles, EchoCancellation, PositionSource,
};
use ringbuf::traits::{Consumer, Producer};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

pub struct LinuxAudioDevice {
    active: Mutex<Option<ActiveLinuxAudio>>,
}

struct ActiveLinuxAudio {
    _mic_stream: Stream,
    _out_stream: Stream,
    _world_stream: Option<Stream>,
    controller: Arc<AudioPipelineController>,
}

unsafe impl Send for ActiveLinuxAudio {}
unsafe impl Sync for ActiveLinuxAudio {}

impl Default for LinuxAudioDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxAudioDevice {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
        }
    }

    pub fn controller(&self) -> Option<Arc<AudioPipelineController>> {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| Arc::clone(&a.controller)))
    }
}

impl AudioDevice for LinuxAudioDevice {
    fn open_duplex(&self, cfg: AudioConfig) -> Result<AudioHandles, AudioError> {
        let host = cpal::host_from_id(HostId::PulseAudio).map_err(|e| {
            AudioError::DeviceUnavailable(format!("PulseAudio host unavailable: {e}"))
        })?;

        let mic_dev = host.default_input_device().ok_or_else(|| {
            AudioError::DeviceUnavailable("no PulseAudio input device".to_string())
        })?;
        let out_dev = host.default_output_device().ok_or_else(|| {
            AudioError::DeviceUnavailable("no PulseAudio output device".to_string())
        })?;

        let mic_default = mic_dev
            .default_input_config()
            .map_err(|e| AudioError::StreamFailed(format!("mic default config: {e}")))?;
        let out_default = out_dev
            .default_output_config()
            .map_err(|e| AudioError::StreamFailed(format!("output default config: {e}")))?;

        let _ = (cfg.mic_rate_hz, cfg.speaker_rate_hz);
        let mic_rate_hz = mic_default.sample_rate();
        let speaker_rate_hz = out_default.sample_rate();

        let world_device = if cfg.enable_world_loopback {
            let out_desc = out_dev
                .description()
                .ok()
                .map(|d| d.name().to_string())
                .unwrap_or_default();
            host.input_devices().ok().and_then(|mut devs| {
                devs.find(|d| {
                    d.description().ok().is_some_and(|desc| {
                        let name = desc.name();
                        name.contains(".monitor")
                            || name.to_ascii_lowercase().contains("monitor of")
                            || (!out_desc.is_empty() && name.contains(&out_desc))
                    })
                })
            })
        } else {
            None
        };

        let world_rate_hz = world_device
            .as_ref()
            .and_then(|d| d.default_input_config().ok())
            .map(|c| c.sample_rate())
            .unwrap_or(speaker_rate_hz);

        let echo = EchoCancellation::Software;
        let (controller, rt) = AudioPipelineController::spawn(
            mic_rate_hz,
            speaker_rate_hz,
            world_rate_hz,
            echo,
            PositionSource::Estimated,
        )?;
        let controller = Arc::new(controller);

        let mic_channels = (mic_default.channels() as usize).max(1);
        let mic_fmt = mic_default.sample_format();
        let mic_cfg: StreamConfig = mic_default.into();
        let mut mic_prod = rt.mic_prod;
        let mic_drops = Arc::clone(&rt.ring_drops);

        let mic_stream = build_f32_input_stream(&mic_dev, &mic_cfg, mic_fmt, move |samples| {
            if mic_channels <= 1 {
                let pushed = mic_prod.push_slice(samples);
                if pushed < samples.len() {
                    mic_drops.fetch_add((samples.len() - pushed) as u64, Ordering::Relaxed);
                }
            } else {
                let inv = 1.0 / (mic_channels as f32);
                for frame in samples.chunks_exact(mic_channels) {
                    let sum: f32 = frame.iter().copied().sum();
                    if mic_prod.try_push(sum * inv).is_err() {
                        mic_drops.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        })?;

        let out_channels = (out_default.channels() as usize).max(1);
        let out_fmt = out_default.sample_format();
        let out_cfg: StreamConfig = out_default.into();
        let mut playback_cons = rt.playback_cons;
        let mut render_ref_prod = rt.render_ref_prod;
        let clock_state = Arc::clone(&rt.clock_state);
        let underruns = Arc::clone(&rt.callback_underruns);

        let out_stream = match out_fmt {
            SampleFormat::F32 => out_dev
                .build_output_stream(
                    out_cfg,
                    move |data: &mut [f32], _| {
                        let halted = clock_state.halted.load(Ordering::Acquire);
                        let gen_id = clock_state.generation.load(Ordering::Acquire);
                        if halted {
                            data.fill(0.0);
                            playback_cons.clear();
                            for _ in 0..(data.len() / out_channels) {
                                let _ = render_ref_prod.try_push(0.0);
                            }
                            return;
                        }
                        let mut played = 0u64;
                        for frame in data.chunks_exact_mut(out_channels) {
                            if let Some(s) = playback_cons.try_pop() {
                                let clamped = s.clamp(-1.0, 1.0);
                                frame.fill(clamped);
                                let _ = render_ref_prod.try_push(clamped);
                                played += 1;
                            } else {
                                frame.fill(0.0);
                                let _ = render_ref_prod.try_push(0.0);
                                underruns.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        if played > 0 && clock_state.generation.load(Ordering::Acquire) == gen_id {
                            clock_state
                                .played_device_samples
                                .fetch_add(played, Ordering::Release);
                        }
                    },
                    |_err| {},
                    None,
                )
                .map_err(|e| AudioError::StreamFailed(format!("build PA output stream: {e}")))?,
            SampleFormat::I16 => out_dev
                .build_output_stream(
                    out_cfg,
                    move |data: &mut [i16], _| {
                        let halted = clock_state.halted.load(Ordering::Acquire);
                        let gen_id = clock_state.generation.load(Ordering::Acquire);
                        if halted {
                            data.fill(0);
                            playback_cons.clear();
                            for _ in 0..(data.len() / out_channels) {
                                let _ = render_ref_prod.try_push(0.0);
                            }
                            return;
                        }
                        let mut played = 0u64;
                        for frame in data.chunks_exact_mut(out_channels) {
                            if let Some(s) = playback_cons.try_pop() {
                                let clamped = s.clamp(-1.0, 1.0);
                                let q = (clamped * 32767.0).round() as i16;
                                frame.fill(q);
                                let _ = render_ref_prod.try_push(clamped);
                                played += 1;
                            } else {
                                frame.fill(0);
                                let _ = render_ref_prod.try_push(0.0);
                                underruns.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        if played > 0 && clock_state.generation.load(Ordering::Acquire) == gen_id {
                            clock_state
                                .played_device_samples
                                .fetch_add(played, Ordering::Release);
                        }
                    },
                    |_err| {},
                    None,
                )
                .map_err(|e| {
                    AudioError::StreamFailed(format!("build PA i16 output stream: {e}"))
                })?,
            other => {
                return Err(AudioError::UnsupportedConfig(format!(
                    "unsupported PA output format {other:?}"
                )));
            }
        };

        let world_stream = if let Some(wdev) = world_device {
            if let Ok(wcfg_supported) = wdev.default_input_config() {
                let w_ch = (wcfg_supported.channels() as usize).max(1);
                let w_fmt = wcfg_supported.sample_format();
                let w_cfg: StreamConfig = wcfg_supported.into();
                let mut world_prod = rt.world_prod;
                build_f32_input_stream(&wdev, &w_cfg, w_fmt, move |samples| {
                    let inv = 1.0 / (w_ch as f32);
                    for frame in samples.chunks_exact(w_ch) {
                        let sum: f32 = frame.iter().copied().sum();
                        let _ = world_prod.try_push(sum * inv);
                    }
                })
                .ok()
            } else {
                None
            }
        } else {
            None
        };

        let has_world_loopback = world_stream.is_some();
        mic_stream
            .play()
            .map_err(|e| AudioError::StreamFailed(format!("start mic stream: {e}")))?;
        out_stream
            .play()
            .map_err(|e| AudioError::StreamFailed(format!("start output stream: {e}")))?;
        if let Some(ws) = &world_stream {
            let _ = ws.play();
        }

        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(ActiveLinuxAudio {
                _mic_stream: mic_stream,
                _out_stream: out_stream,
                _world_stream: world_stream,
                controller,
            });
        }

        Ok(AudioHandles {
            echo_cancellation: echo,
            mic_rate_hz,
            speaker_rate_hz,
            has_world_loopback,
        })
    }

    fn echo_cancellation(&self) -> EchoCancellation {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.controller.echo_cancellation))
            .unwrap_or(EchoCancellation::Software)
    }
}

fn build_f32_input_stream<F>(
    dev: &cpal::Device,
    cfg: &StreamConfig,
    fmt: SampleFormat,
    mut on_f32: F,
) -> Result<Stream, AudioError>
where
    F: FnMut(&[f32]) + Send + 'static,
{
    match fmt {
        SampleFormat::F32 => dev
            .build_input_stream(*cfg, move |data: &[f32], _| on_f32(data), |_err| {}, None)
            .map_err(|e| AudioError::StreamFailed(format!("build f32 input: {e}"))),
        SampleFormat::I16 => {
            let mut scratch = [0.0f32; 4096];
            dev.build_input_stream(
                *cfg,
                move |data: &[i16], _| {
                    let n = data.len().min(scratch.len());
                    for (dst, &src) in scratch[..n].iter_mut().zip(&data[..n]) {
                        *dst = f32::from(src) / 32768.0;
                    }
                    on_f32(&scratch[..n]);
                },
                |_err| {},
                None,
            )
            .map_err(|e| AudioError::StreamFailed(format!("build i16 input: {e}")))
        }
        other => Err(AudioError::UnsupportedConfig(format!(
            "unsupported input format {other:?}"
        ))),
    }
}

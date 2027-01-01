//! macOS `AudioDevice`:
//! - Verifies `VoiceProcessingIO` active via `is_running() && vp_bypass_voice_processing() == Ok(false)`
//! - Mutually exclusive `EchoCancellation::{Native, Software}` (never runs `aec3` if Native VP is active;
//!   never calls `cidre::at::au::Output::render` on clock-critical paths!)
//! - Runs `cpal 0.18.2` CoreAudio duplex streams feeding shared RT DSP (`ringbuf`, `aec3`, `rubato`, `earshot`).

use crate::audio::AudioPipelineController;
use cidre::at::au;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use deskdive_core::{
    AudioConfig, AudioDevice, AudioError, AudioHandles, EchoCancellation, PositionSource,
};
use ringbuf::traits::{Consumer, Producer};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

pub struct MacOsAudioDevice {
    active: Mutex<Option<ActiveMacOsAudio>>,
}

struct ActiveMacOsAudio {
    _mic_stream: Stream,
    _out_stream: Stream,
    _vp_unit: Option<au::Output<cidre::at::audio::component::InitializedState>>,
    controller: Arc<AudioPipelineController>,
}

unsafe impl Send for ActiveMacOsAudio {}
unsafe impl Sync for ActiveMacOsAudio {}

impl Default for MacOsAudioDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsAudioDevice {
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

fn probe_voice_processing_active()
-> Option<au::Output<cidre::at::audio::component::InitializedState>> {
    let mut vp = au::Output::new_apple_vp().ok()?;
    let _ = vp.set_io_enabled(au::Scope::INPUT, 1, true);
    let mut vp_init = vp.allocate_resources().ok()?;
    if vp_init.start().is_err() {
        return None;
    }
    let running = vp_init.is_running().unwrap_or(false);
    let bypass = vp_init.vp_bypass_voice_processing();
    if running && matches!(bypass, Ok(false)) {
        Some(vp_init)
    } else {
        let _ = vp_init.stop();
        None
    }
}

fn map_cpal_config_err(role: &str, err: cpal::Error) -> AudioError {
    match err.kind() {
        cpal::ErrorKind::DeviceNotAvailable
        | cpal::ErrorKind::HostUnavailable
        | cpal::ErrorKind::UnsupportedOperation => {
            AudioError::DeviceUnavailable(format!("macOS {role} unavailable: {err}"))
        }
        cpal::ErrorKind::PermissionDenied => {
            AudioError::PermissionDenied(format!("macOS {role} permission denied: {err}"))
        }
        cpal::ErrorKind::UnsupportedConfig => {
            AudioError::UnsupportedConfig(format!("macOS {role} unsupported config: {err}"))
        }
        _ if err.to_string().contains("560947818") => {
            AudioError::DeviceUnavailable(format!("macOS {role} unavailable (no hardware): {err}"))
        }
        _ => AudioError::StreamFailed(format!("macOS {role} config: {err}")),
    }
}

impl AudioDevice for MacOsAudioDevice {
    fn open_duplex(&self, _cfg: AudioConfig) -> Result<AudioHandles, AudioError> {
        let host = cpal::default_host();
        let mic_dev = host
            .default_input_device()
            .ok_or_else(|| AudioError::DeviceUnavailable("no macOS input device".to_string()))?;
        let out_dev = host
            .default_output_device()
            .ok_or_else(|| AudioError::DeviceUnavailable("no macOS output device".to_string()))?;

        let mic_default = mic_dev
            .default_input_config()
            .map_err(|e| map_cpal_config_err("mic", e))?;
        let out_default = out_dev
            .default_output_config()
            .map_err(|e| map_cpal_config_err("output", e))?;

        let mic_rate_hz = mic_default.sample_rate();
        let speaker_rate_hz = out_default.sample_rate();

        let vp_unit = probe_voice_processing_active();
        let echo = if vp_unit.is_some() {
            EchoCancellation::Native
        } else {
            EchoCancellation::Software
        };

        let (controller, rt) = AudioPipelineController::spawn(
            mic_rate_hz,
            speaker_rate_hz,
            speaker_rate_hz,
            echo,
            PositionSource::Estimated,
        )?;
        let controller = Arc::new(controller);

        let mic_channels = (mic_default.channels() as usize).max(1);
        let mic_fmt = mic_default.sample_format();
        let mic_cfg: StreamConfig = mic_default.into();
        let mut mic_prod = rt.mic_prod;
        let mic_drops = Arc::clone(&rt.ring_drops);

        let mic_stream = match mic_fmt {
            SampleFormat::F32 => mic_dev
                .build_input_stream(
                    mic_cfg,
                    move |samples: &[f32], _| {
                        if mic_channels <= 1 {
                            let pushed = mic_prod.push_slice(samples);
                            if pushed < samples.len() {
                                mic_drops
                                    .fetch_add((samples.len() - pushed) as u64, Ordering::Relaxed);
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
                    },
                    |_| {},
                    None,
                )
                .map_err(|e| AudioError::StreamFailed(format!("macOS f32 mic stream: {e}")))?,
            SampleFormat::I16 => mic_dev
                .build_input_stream(
                    mic_cfg,
                    move |samples: &[i16], _| {
                        let inv = 1.0 / (mic_channels as f32);
                        for frame in samples.chunks_exact(mic_channels) {
                            let sum: f32 = frame.iter().map(|&s| f32::from(s) / 32768.0).sum();
                            if mic_prod.try_push(sum * inv).is_err() {
                                mic_drops.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    },
                    |_| {},
                    None,
                )
                .map_err(|e| AudioError::StreamFailed(format!("macOS i16 mic stream: {e}")))?,
            other => {
                return Err(AudioError::UnsupportedConfig(format!(
                    "unsupported macOS mic format {other:?}"
                )));
            }
        };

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
                    |_| {},
                    None,
                )
                .map_err(|e| AudioError::StreamFailed(format!("macOS f32 out stream: {e}")))?,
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
                    |_| {},
                    None,
                )
                .map_err(|e| AudioError::StreamFailed(format!("macOS i16 out stream: {e}")))?,
            other => {
                return Err(AudioError::UnsupportedConfig(format!(
                    "unsupported macOS output format {other:?}"
                )));
            }
        };

        mic_stream
            .play()
            .map_err(|e| AudioError::StreamFailed(format!("start macOS mic stream: {e}")))?;
        out_stream
            .play()
            .map_err(|e| AudioError::StreamFailed(format!("start macOS out stream: {e}")))?;

        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(ActiveMacOsAudio {
                _mic_stream: mic_stream,
                _out_stream: out_stream,
                _vp_unit: vp_unit,
                controller,
            });
        }

        Ok(AudioHandles {
            echo_cancellation: echo,
            mic_rate_hz,
            speaker_rate_hz,
            has_world_loopback: false,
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

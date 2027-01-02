//! macOS `AudioDevice`:
//! - Verifies `VoiceProcessingIO` active via `is_running() && vp_bypass_voice_processing() == Ok(false)`
//! - Mutually exclusive `EchoCancellation::{Native, Software}` (never runs `aec3` if Native VP is active;
//!   never calls `cidre::at::au::Output::render` on clock-critical paths!)
//! - Runs `cpal 0.18.2` CoreAudio duplex streams feeding shared RT DSP (`ringbuf`, `aec3`, `rubato`, `earshot`).

use crate::audio::AudioPipelineController;
use cidre::at::au;
use cpal::Stream;
use cpal::traits::{DeviceTrait, HostTrait};
use deskdive_core::{AudioConfig, AudioError, AudioHandles, EchoCancellation, PositionSource};
use std::sync::Arc;

pub use crate::audio::NativeAudioDevice as MacOsAudioDevice;

pub(crate) struct ActiveAudio {
    _mic_stream: Stream,
    _out_stream: Stream,
    _vp_unit: Option<au::Output<cidre::at::audio::component::InitializedState>>,
}

unsafe impl Send for ActiveAudio {}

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

impl ActiveAudio {
    pub(crate) fn open(
        _cfg: AudioConfig,
    ) -> Result<(AudioHandles, Self, Arc<AudioPipelineController>), AudioError> {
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

        let (mic_stream, out_stream, _) =
            crate::audio::streams::duplex(&mic_dev, mic_default, &out_dev, out_default, rt)?;
        let streams = Self {
            _mic_stream: mic_stream,
            _out_stream: out_stream,
            _vp_unit: vp_unit,
        };
        Ok((
            AudioHandles {
                echo_cancellation: echo,
                mic_rate_hz,
                speaker_rate_hz,
                has_world_loopback: false,
            },
            streams,
            controller,
        ))
    }
}

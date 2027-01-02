//! Linux AudioDevice (`cpal 0.18.2` PulseAudio backend ONLY — avoids Ubuntu 22.04
//! PipeWire `0.3.48` missing `pw_stream_get_time_n`), PulseAudio `.monitor` `World` loopback,
//! `PositionSource::Estimated` cursor, and shared RT `aec3` / `rubato` / `earshot` pipeline.
//!
//! Zero locks, zero allocations, zero logs, and zero blocking in OS audio callbacks.

use crate::audio::AudioPipelineController;
use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, Host, HostId, Stream};
use deskdive_core::{AudioConfig, AudioError, AudioHandles, EchoCancellation, PositionSource};
use std::sync::Arc;

pub use crate::audio::NativeAudioDevice as LinuxAudioDevice;

pub(crate) struct ActiveAudio {
    _mic_stream: Stream,
    _out_stream: Stream,
    _world_stream: Option<Stream>,
}

unsafe impl Send for ActiveAudio {}

fn world_device(
    host: &Host,
    output: &Device,
    want: Option<&str>,
) -> Result<Option<Device>, AudioError> {
    let devices = match host.input_devices() {
        Ok(devices) => devices,
        Err(_) if want.is_none() => return Ok(None),
        Err(e) => {
            return Err(AudioError::DeviceUnavailable(format!(
                "enumerate PulseAudio inputs: {e}"
            )));
        }
    };
    let output = output.description().ok();
    let mut available = Vec::new();
    let mut best = None;
    for device in devices {
        let desc = device.description().ok();
        let name = desc.as_ref().map_or("", |d| d.name());
        let id = device.id().ok();
        let Some(want) = want else {
            if name.to_ascii_lowercase().contains("monitor")
                || id.is_some_and(|id| id.id().ends_with(".monitor"))
                || output
                    .as_ref()
                    .is_some_and(|o| !o.name().is_empty() && name.contains(o.name()))
            {
                return Ok(Some(device));
            }
            continue;
        };
        available.push(format!("{name} ({})", id.as_ref().map_or("", |i| i.id())));
        let rank = if want.trim().is_empty() {
            continue;
        } else if name == want {
            0
        } else if id.is_some_and(|id| id.id() == want || id.to_string() == want) {
            1
        } else if let Some(stem) = want.strip_suffix(".monitor")
            && !stem.is_empty()
            && let Some((prefix, source)) = name.split_at_checked("monitor of ".len())
            && prefix.eq_ignore_ascii_case("monitor of ")
            && source == stem
        {
            2
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(prev, _)| rank < *prev) {
            best = Some((rank, device));
        }
    }
    match (best, want) {
        (Some((_, device)), _) => Ok(Some(device)),
        (None, None) => Ok(None),
        (None, Some(want)) => Err(AudioError::DeviceUnavailable(format!(
            "no PulseAudio input matching {want:?}, available inputs: {available:?}"
        ))),
    }
}

impl ActiveAudio {
    pub(crate) fn open(
        cfg: AudioConfig,
    ) -> Result<(AudioHandles, Self, Arc<AudioPipelineController>), AudioError> {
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

        let mic_rate_hz = mic_default.sample_rate();
        let speaker_rate_hz = out_default.sample_rate();
        let world_override = std::env::var_os("DESKDIVE_WORLD_AUDIO_SOURCE");
        let world = if cfg.enable_world_loopback {
            let want = world_override.as_ref().map(|s| s.to_string_lossy());
            world_device(&host, &out_dev, want.as_deref())?
        } else {
            None
        };
        let world = world
            .and_then(|dev| match dev.default_input_config() {
                Ok(cfg) => Some(Ok((dev, cfg))),
                Err(e) if world_override.is_some() => {
                    Some(Err(AudioError::StreamFailed(format!("world config: {e}"))))
                }
                Err(_) => None,
            })
            .transpose()?;
        let world_rate_hz = world
            .as_ref()
            .map_or(speaker_rate_hz, |(_, cfg)| cfg.sample_rate());

        let echo = EchoCancellation::Software;
        let (controller, rt) = AudioPipelineController::spawn(
            mic_rate_hz,
            speaker_rate_hz,
            world_rate_hz,
            echo,
            PositionSource::Estimated,
        )?;
        let controller = Arc::new(controller);

        let (mic_stream, out_stream, prod) =
            crate::audio::streams::duplex(&mic_dev, mic_default, &out_dev, out_default, rt)?;
        let world_stream = if let Some((dev, cfg)) = world {
            match crate::audio::streams::input(
                &dev,
                cfg,
                prod,
                controller.ring_drops.clone(),
                "world",
            ) {
                Ok(stream) => Some(stream),
                Err(e) if world_override.is_some() => {
                    return Err(AudioError::StreamFailed(format!("world: {e}")));
                }
                Err(_) => None,
            }
        } else {
            None
        };
        let has_world_loopback = world_stream.is_some();
        let streams = Self {
            _mic_stream: mic_stream,
            _out_stream: out_stream,
            _world_stream: world_stream,
        };
        Ok((
            AudioHandles {
                echo_cancellation: echo,
                mic_rate_hz,
                speaker_rate_hz,
                has_world_loopback,
            },
            streams,
            controller,
        ))
    }
}

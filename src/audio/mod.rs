use std::{sync::Arc, time::Duration};

use futures::{future::BoxFuture, stream::BoxStream};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until, timeout},
};

use crate::models::{PlaybackKey, PlaybackPrecision};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::LinuxAudio;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native;
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
mod rate;
pub mod tap;

mod mock;
pub use mock::MockAudio;
pub use tap::{AudioTap, AudioTapFrame, TAP_MIC_RATE_HZ, TAP_PLAYBACK_RATE_HZ, TapSource};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceDeviceState {
    #[default]
    Healthy,
    Recovering {
        attempt: u8,
    },
    Degraded {
        reason: String,
    },
}

const QUEUE_DEPTH: usize = 8;
const CAPTURE_SAMPLES: usize = 320;
const PACKET_TIMEOUT: Duration = Duration::from_secs(2);

fn packet_timeout(first: bool) -> &'static str {
    if first {
        "Timed out waiting 2 s for the first microphone packet"
    } else {
        "Microphone stalled for 2 s"
    }
}

fn capture_stream(
    mut receiver: mpsc::Receiver<Result<Pcm, AudioError>>,
) -> BoxStream<'static, Result<Pcm, AudioError>> {
    Box::pin(futures::stream::poll_fn(move |cx| receiver.poll_recv(cx)))
}

pub use crate::models::Pcm;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Microphone {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MicrophoneStatus {
    NoPackets,
    Stalled,
    Silent,
    Active,
}

#[derive(Debug, Serialize)]
pub struct MicrophoneTest {
    pub device: Microphone,
    /// Rate of the mono PCM delivered to speech input.
    pub sample_rate_hz: u32,
    pub packets: usize,
    pub peak: u16,
    pub status: MicrophoneStatus,
}

/// Enumerate local inputs without starting capture.
pub async fn list_microphones() -> Result<Vec<Microphone>, AudioError> {
    #[cfg(target_os = "linux")]
    let devices = linux::list_microphones();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let devices = native::list_microphones();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let devices = async { Err(AudioError::Unavailable(std::env::consts::OS.into())) };
    timeout(PACKET_TIMEOUT, devices)
        .await
        .map_err(|_| AudioError::Unavailable("Microphone enumeration timed out".into()))?
}

async fn resolve_microphone(id: &str) -> Result<Microphone, AudioError> {
    let mut matches = list_microphones()
        .await?
        .into_iter()
        .filter(|mic| mic.id == id);
    let device = matches
        .next()
        .ok_or_else(|| AudioError::Unavailable("Microphone ID not found".into()))?;
    if matches.next().is_some() {
        return Err(AudioError::Unavailable("Microphone ID is ambiguous".into()));
    }
    Ok(device)
}

/// Validate an explicit ID before binding. The system default stays lazy.
pub async fn platform_audio_with_microphone(
    device: Option<&str>,
    tap: Option<Arc<AudioTap>>,
) -> Result<Arc<dyn AudioBackend>, AudioError> {
    match device {
        Some(id) => platform_audio_for(Some(resolve_microphone(id).await?.id), tap),
        None => platform_audio_with_tap(tap),
    }
}

/// Measure complete packets locally for at most 30 seconds, without a tap.
pub async fn test_microphone(
    device: Option<&str>,
    duration: Duration,
) -> Result<MicrophoneTest, AudioError> {
    let input = match device {
        Some(id) => resolve_microphone(id).await?,
        #[cfg(target_os = "linux")]
        None => Microphone {
            id: "default".into(),
            name: "System default".into(),
        },
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        None => native::default_microphone().await?,
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        None => return Err(AudioError::Unavailable(std::env::consts::OS.into())),
    };
    let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
    #[cfg(target_os = "linux")]
    let capture = linux::capture(
        "arecord".into(),
        device.map(str::to_owned),
        tx,
        None,
        Arc::default(),
    );
    // Pin even the default endpoint for the duration of the test so the
    // reported ID always refers to the device that supplied the samples.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let capture = native::capture(tx, Some(input.id.clone()), None, Arc::default());
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let capture = async move { drop(tx) };

    // Closing the receiver cancels capture. Wait for the stream or recorder
    // to finish shutting down before returning the diagnostic.
    let (report, ()) = tokio::join!(biased; measure(input, duration, rx), capture);
    report
}

async fn measure(
    input: Microphone,
    duration: Duration,
    mut frames: mpsc::Receiver<Result<Pcm, AudioError>>,
) -> Result<MicrophoneTest, AudioError> {
    let mut report = MicrophoneTest {
        device: input,
        sample_rate_hz: TAP_MIC_RATE_HZ,
        packets: 0,
        peak: 0,
        status: MicrophoneStatus::NoPackets,
    };
    let mut last = Instant::now();
    let end = last + duration.min(Duration::from_secs(30));
    loop {
        // A diagnostic must also time out while WASAPI is recovering.
        let deadline = last + PACKET_TIMEOUT;
        tokio::select! {
            biased;
            _ = sleep_until(end.min(deadline)) => {
                if deadline <= end && report.packets > 0 {
                    report.status = MicrophoneStatus::Stalled;
                }
                break;
            }
            frame = frames.recv() => {
                let Some(samples) = frame.transpose()? else { break };
                if samples.len() == CAPTURE_SAMPLES {
                    last = Instant::now();
                    report.packets += 1;
                    report.peak = report.peak.max(samples.iter().map(|s| s.unsigned_abs()).max().unwrap());
                    report.status = if report.peak == 0 {
                        MicrophoneStatus::Silent
                    } else {
                        MicrophoneStatus::Active
                    };
                }
            }
        }
    }
    Ok(report)
}

/// Open devices lazily, when a capture stream or playback is requested.
pub fn platform_audio() -> Result<Arc<dyn AudioBackend>, AudioError> {
    platform_audio_with_tap(None)
}

/// Open platform audio with an optional passive nonblocking tap observer.
pub fn platform_audio_with_tap(
    tap: Option<Arc<AudioTap>>,
) -> Result<Arc<dyn AudioBackend>, AudioError> {
    platform_audio_for(None, tap)
}

fn platform_audio_for(
    microphone: Option<String>,
    tap: Option<Arc<AudioTap>>,
) -> Result<Arc<dyn AudioBackend>, AudioError> {
    #[cfg(target_os = "linux")]
    {
        let mut audio = LinuxAudio::with_tap(tap);
        audio.microphone = microphone;
        Ok(Arc::new(audio))
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        Ok(Arc::new(native::CpalAudio::new(microphone, tap)))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (microphone, tap);
        Err(AudioError::Unavailable(std::env::consts::OS.into()))
    }
}

/// Number of mono 24 kHz samples rendered for one output. There is no
/// word timing in BrainEvent, so this never guesses a substring of TextDelta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaybackPosition {
    pub key: PlaybackKey,
    pub samples: usize,
    pub precision: PlaybackPrecision,
}

pub fn heard_prefix(
    key: PlaybackKey,
    submitted: usize,
    position: Option<PlaybackPosition>,
) -> PlaybackPosition {
    match position {
        Some(pos) if pos.key == key && pos.precision != PlaybackPrecision::Unknown => {
            PlaybackPosition {
                samples: pos.samples.min(submitted),
                ..pos
            }
        }
        _ => PlaybackPosition {
            key,
            samples: 0,
            precision: PlaybackPrecision::Unknown,
        },
    }
}

pub trait AudioBackend: Send + Sync {
    fn capture_16k(&self) -> BoxStream<'static, Result<Pcm, AudioError>>;
    fn play_24k(&self, pcm: Pcm) -> BoxFuture<'_, Result<(), AudioError>>;
    fn play_keyed_24k(&self, _key: PlaybackKey, pcm: Pcm) -> BoxFuture<'_, Result<(), AudioError>> {
        self.play_24k(pcm)
    }
    fn playback_position(&self) -> Option<PlaybackPosition> {
        None
    }
    /// Capability at route binding, before any output has been queued.
    fn playback_precision(&self) -> PlaybackPrecision {
        PlaybackPrecision::Unknown
    }
    /// Called before flushing the device, while its position is still valid.
    fn interrupted(&self, _heard_prefix: PlaybackPosition) {}
    /// Discard both queued and currently playing samples on interruption.
    fn flush_playback(&self) -> BoxFuture<'_, Result<(), AudioError>>;
    fn is_playing(&self) -> bool;
    fn voice_device_state(&self) -> VoiceDeviceState {
        VoiceDeviceState::Healthy
    }
}

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("Audio unavailable: {0}")]
    Unavailable(String),
    #[error("Audio capture failed: {0}")]
    Capture(String),
    #[error("Audio playback failed: {0}")]
    Playback(String),
}

#[cfg(test)]
mod tests;

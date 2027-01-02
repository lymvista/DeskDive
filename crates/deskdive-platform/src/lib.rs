//! Platform OS adapters (`DesktopInput`, `DesktopPerception`, `AudioDevice`),
//! real-time audio DSP, and vision processing for DeskDive.

pub mod audio;
pub mod overlay;
pub mod vision;
pub mod wayland_portal;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

use std::sync::Arc;

pub use audio::AudioPipelineController;
pub use deskdive_core::{AudioDevice, DesktopInput, DesktopPerception, SessionClock};

/// Strictly orthogonal OS seams (never merged into a single god-trait).
pub struct PlatformPorts {
    pub input: Arc<dyn DesktopInput>,
    pub perception: Arc<dyn DesktopPerception>,
    pub audio: Arc<dyn AudioDevice>,
    audio_controller_fn: Arc<dyn Fn() -> Option<Arc<audio::AudioPipelineController>> + Send + Sync>,
}

impl PlatformPorts {
    /// Returns the active real-time audio DSP controller once `audio.open_duplex(...)` has succeeded.
    pub fn audio_controller(&self) -> Option<Arc<audio::AudioPipelineController>> {
        (self.audio_controller_fn)()
    }
}

/// Construct the active OS orthogonal seams for the current platform.
pub fn create_platform_ports(native_wayland: bool, clock: SessionClock) -> PlatformPorts {
    #[cfg(target_os = "linux")]
    {
        let wayland_shared = if native_wayland {
            Some(Arc::new(linux::wayland::WaylandBackend::new(clock.clone())))
        } else {
            None
        };
        let input: Arc<dyn DesktopInput> = Arc::new(linux::LinuxDesktopInput::new(
            native_wayland,
            clock.clone(),
            wayland_shared.clone(),
        ));
        let perception: Arc<dyn DesktopPerception> = Arc::new(linux::LinuxDesktopPerception::new(
            native_wayland,
            clock,
            wayland_shared,
        ));
        let audio_concrete = Arc::new(linux::audio::LinuxAudioDevice::new());
        let audio_ref = Arc::clone(&audio_concrete);
        let audio: Arc<dyn AudioDevice> = audio_concrete;
        PlatformPorts {
            input,
            perception,
            audio,
            audio_controller_fn: Arc::new(move || audio_ref.controller()),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = native_wayland;
        let input: Arc<dyn DesktopInput> =
            Arc::new(windows::WindowsDesktopInput::new(clock.clone()));
        let perception: Arc<dyn DesktopPerception> =
            Arc::new(windows::WindowsDesktopPerception::new(clock));
        let audio_concrete = Arc::new(windows::audio::WindowsAudioDevice::new());
        let audio_ref = Arc::clone(&audio_concrete);
        let audio: Arc<dyn AudioDevice> = audio_concrete;
        PlatformPorts {
            input,
            perception,
            audio,
            audio_controller_fn: Arc::new(move || audio_ref.controller()),
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = native_wayland;
        let input: Arc<dyn DesktopInput> = Arc::new(macos::MacOsDesktopInput::new(clock.clone()));
        let perception: Arc<dyn DesktopPerception> =
            Arc::new(macos::MacOsDesktopPerception::new(clock));
        let audio_concrete = Arc::new(macos::audio::MacOsAudioDevice::new());
        let audio_ref = Arc::clone(&audio_concrete);
        let audio: Arc<dyn AudioDevice> = audio_concrete;
        PlatformPorts {
            input,
            perception,
            audio,
            audio_controller_fn: Arc::new(move || audio_ref.controller()),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = (native_wayland, clock);
        unimplemented!("unsupported OS target")
    }
}

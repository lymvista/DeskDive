//! Platform OS adapters (`DesktopInput`, `DesktopPerception`, `AudioDevice`),
//! real-time audio DSP, and vision processing for DeskDive.

pub mod audio;
pub mod keys;
pub mod overlay;
pub mod takeover;
pub mod vision;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

use deskdive_core::{
    Action, InputCommand, InputOutcome, LogicalEffectId, SemanticAction, SemanticIntent,
};
use std::process::{Command, Stdio};
use std::sync::{Arc, atomic::Ordering};
use takeover::Takeover;

pub use audio::AudioPipelineController;
pub use deskdive_core::{AudioDevice, DesktopInput, DesktopPerception, SessionClock};

/// Strictly orthogonal OS seams (never merged into a single god-trait).
pub struct PlatformPorts {
    pub input: Arc<dyn DesktopInput>,
    pub perception: Arc<dyn DesktopPerception>,
    pub audio: Arc<dyn AudioDevice>,
    audio_device: Arc<audio::NativeAudioDevice>,
}

impl PlatformPorts {
    /// Returns the active real-time audio DSP controller once `audio.open_duplex(...)` has succeeded.
    pub fn audio_controller(&self) -> Option<Arc<audio::AudioPipelineController>> {
        self.audio_device.controller()
    }
}

/// Construct the active OS orthogonal seams for the current platform.
pub fn create_platform_ports(native_wayland: bool, clock: SessionClock) -> PlatformPorts {
    #[cfg(target_os = "linux")]
    let (input, perception) = {
        let shared =
            native_wayland.then(|| Arc::new(linux::wayland::WaylandBackend::new(clock.clone())));
        (
            linux::LinuxDesktopInput::new(native_wayland, clock.clone(), shared.clone()),
            linux::LinuxDesktopPerception::new(native_wayland, clock, shared),
        )
    };
    #[cfg(not(target_os = "linux"))]
    let _ = native_wayland;
    #[cfg(target_os = "windows")]
    let (input, perception) = (
        windows::WindowsDesktopInput::new(clock.clone()),
        windows::WindowsDesktopPerception::new(clock),
    );
    #[cfg(target_os = "macos")]
    let (input, perception) = (
        macos::MacOsDesktopInput::new(clock.clone()),
        macos::MacOsDesktopPerception::new(clock),
    );
    let audio_device = Arc::new(audio::NativeAudioDevice::new());
    PlatformPorts {
        input: Arc::new(input),
        perception: Arc::new(perception),
        audio: audio_device.clone(),
        audio_device,
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
type IdleState = (
    std::sync::Mutex<(Option<std::time::Instant>, bool, u64)>,
    std::sync::Condvar,
);

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) struct IdleReleaser {
    state: Arc<IdleState>,
    idle_after: std::time::Duration,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl IdleReleaser {
    pub(crate) fn new(
        name: &str,
        idle_after: std::time::Duration,
        on_idle: impl Fn(&dyn Fn() -> bool) + Send + 'static,
    ) -> Self {
        let state = Arc::new((
            std::sync::Mutex::new((None, false, 0u64)),
            std::sync::Condvar::new(),
        ));
        let bg = Arc::clone(&state);
        let handle = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let (lock, cv) = &*bg;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                loop {
                    if guard.1 {
                        break;
                    }
                    let Some(deadline) = guard.0 else {
                        guard = match cv.wait(guard) {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        continue;
                    };
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        guard.0 = None;
                        let fired_gen = guard.2;
                        drop(guard);
                        let still_expired = || {
                            let g = match lock.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            g.0.is_none() && g.2 == fired_gen
                        };
                        on_idle(&still_expired);
                        guard = match lock.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        continue;
                    }
                    let (next, _) = match cv.wait_timeout(guard, deadline - now) {
                        Ok(r) => r,
                        Err(e) => e.into_inner(),
                    };
                    guard = next;
                }
            })
            .ok();
        Self {
            state,
            idle_after,
            handle,
        }
    }

    pub(crate) fn touch(&self) {
        let (lock, cv) = &*self.state;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        if !guard.1 {
            guard.0 = Some(std::time::Instant::now() + self.idle_after);
            guard.2 = guard.2.wrapping_add(1);
            cv.notify_one();
        }
    }

    pub(crate) fn disarm(&self) {
        let (lock, cv) = &*self.state;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        guard.0 = None;
        guard.2 = guard.2.wrapping_add(1);
        cv.notify_one();
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl Drop for IdleReleaser {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        {
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            guard.1 = true;
            guard.0 = None;
            cv.notify_one();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub(crate) fn validate_semantic_action(action: &SemanticAction) -> Result<(), String> {
    action
        .valid_target()
        .then_some(())
        .ok_or_else(|| "invalid semantic action target".into())
}

fn semantic(
    input: &dyn DesktopInput,
    monitor: &Takeover,
    action: &SemanticAction,
    focus: impl FnOnce(&str) -> Result<InputOutcome, String>,
    clipboard: impl FnOnce(&str) -> Result<Option<u64>, String>,
) -> InputOutcome {
    let epoch = monitor.interrupts.load(Ordering::Acquire);
    let target = action.target.as_str();
    let dispatched = |()| InputOutcome::Uncertain {
        reason: format!("{:?} dispatched; target effect unverified", action.intent),
    };
    validate_semantic_action(action)
        .and_then(|()| match action.intent {
            SemanticIntent::FocusWindow => focus(target),
            SemanticIntent::OpenUrl => open_url(target).map(dispatched),
            SemanticIntent::LaunchApp => launch(target).map(dispatched),
            SemanticIntent::ClipboardPaste => {
                let observation_mono_us = clipboard(target)?;
                if epoch != monitor.interrupts.load(Ordering::Acquire) {
                    return Ok(InputOutcome::Uncertain {
                        reason: "paste interrupted after clipboard write".into(),
                    });
                }
                let modifier = if cfg!(target_os = "macos") {
                    "cmd"
                } else {
                    "ctrl"
                };
                Ok(input.inject(InputCommand {
                    effect_id: LogicalEffectId(0),
                    action: Action::Key {
                        chord: vec![modifier.into(), "v".into()],
                    },
                    transform: None,
                    observation_mono_us,
                    foreground_pin: false,
                }))
            }
        })
        .unwrap_or_else(|reason| InputOutcome::Rejected { reason })
}

#[cfg(target_os = "macos")]
use macos::input::{launch, open_url};
#[cfg(target_os = "windows")]
use windows::input::open_url;

#[cfg(target_os = "linux")]
fn open_url(url: &str) -> Result<(), String> {
    run_helper("xdg-open", &[url], None, false).map(drop)
}

#[cfg(not(target_os = "macos"))]
use launch_executable as launch;

pub(crate) fn launch_executable(exe: &str) -> Result<(), String> {
    let path = std::path::Path::new(exe);
    if !path.is_absolute() && path.file_name() != Some(path.as_os_str()) {
        return Err("expected an executable name or absolute path".into());
    }
    #[cfg(target_os = "windows")]
    if path
        .extension()
        .is_some_and(|ext| !ext.eq_ignore_ascii_case("exe"))
    {
        return Err("expected an executable application".into());
    }
    // Keep spaces literal. The OS resolves bare names and checks execute permission.
    let mut child = Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("launch application: {e}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if !status.success() => {
                return Err(format!("application exited with {status}"));
            }
            Some(_) => return Ok(()),
            None if std::time::Instant::now() >= deadline => {
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            None => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
}

#[cfg(unix)]
fn run_helper(
    exe: &str,
    args: &[&str],
    input: Option<&str>,
    capture: bool,
) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let pipe = |yes| if yes { Stdio::piped() } else { Stdio::null() };
    let mut child = Command::new(exe)
        .args(args)
        .stdin(pipe(input.is_some()))
        .stdout(pipe(capture))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{exe}: {e}"))?;
    let written = child
        .stdin
        .take()
        .map(|mut stdin| stdin.write_all(input.unwrap_or_default().as_bytes()));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{exe}: {e}"))?;
    written.transpose().map_err(|e| format!("{exe}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{exe} exited with {}", out.status));
    }
    Ok(out.stdout)
}

#[cfg(unix)]
fn copy_verified(text: &str, write: (&str, &[&str]), read: (&str, &[&str])) -> Result<(), String> {
    run_helper(write.0, write.1, Some(text), false)?;
    if run_helper(read.0, read.1, None, true)? != text.as_bytes() {
        return Err("clipboard read-back mismatch".into());
    }
    Ok(())
}

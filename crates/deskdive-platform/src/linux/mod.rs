//! Linux OS seams (`DesktopInput`, `DesktopPerception`, `AudioDevice`),
//! cleanly dispatching between X11 (`x11rb`) and Wayland (`ashpd` + `pipewire-sys` + `evdev`).

pub mod atspi_ax;
pub mod audio;
pub mod wayland;
pub mod x11;

use crate::vision::VisionPipeline;
use deskdive_core::{
    CaptureOutcome, CaptureRequest, DesktopInput, DesktopPerception, InputCommand, InputOutcome,
    ReleaseOutcome, SemanticsOutcome, SemanticsRequest, SessionClock, TakeoverReceiver,
};
use std::sync::{Arc, Mutex};

enum InputBackend {
    X11(Box<x11::X11Input>),
    Wayland(Arc<wayland::WaylandBackend>),
    Headless,
}

/// Orthogonal Linux `DesktopInput` seam.
pub struct LinuxDesktopInput {
    backend: InputBackend,
    takeover_tx: deskdive_core::TakeoverSender,
}

impl LinuxDesktopInput {
    pub fn new(
        native_wayland: bool,
        clock: SessionClock,
        wayland_shared: Option<Arc<wayland::WaylandBackend>>,
    ) -> Self {
        let (takeover_tx, _rx) = TakeoverReceiver::channel(64);
        let backend = if native_wayland {
            let wl =
                wayland_shared.unwrap_or_else(|| Arc::new(wayland::WaylandBackend::new(clock)));
            InputBackend::Wayland(wl)
        } else if let Ok(x11_in) = x11::X11Input::new(clock) {
            InputBackend::X11(Box::new(x11_in))
        } else {
            InputBackend::Headless
        };
        Self {
            backend,
            takeover_tx,
        }
    }
}

impl DesktopInput for LinuxDesktopInput {
    fn inject(&self, cmd: InputCommand) -> InputOutcome {
        match &self.backend {
            InputBackend::X11(x) => x.inject(cmd),
            InputBackend::Wayland(w) => w.inject(cmd),
            InputBackend::Headless => {
                if cmd.foreground_pin {
                    InputOutcome::UnsupportedWayland {
                        reason: "headless backend cannot guarantee foreground window pinning"
                            .to_string(),
                    }
                } else {
                    InputOutcome::Rejected {
                        reason: "no active Linux X11 or Wayland display server".to_string(),
                    }
                }
            }
        }
    }

    fn emergency_release(&self) -> ReleaseOutcome {
        match &self.backend {
            InputBackend::X11(x) => x.emergency_release(),
            InputBackend::Wayland(w) => w.emergency_release(),
            InputBackend::Headless => ReleaseOutcome {
                held_after: 0,
                elapsed_ms: 0,
                error: None,
            },
        }
    }

    fn release_owned_holds(&self) -> ReleaseOutcome {
        match &self.backend {
            InputBackend::X11(x) => x.release_owned_holds(),
            InputBackend::Wayland(w) => w.release_owned_holds(),
            InputBackend::Headless => ReleaseOutcome {
                held_after: 0,
                elapsed_ms: 0,
                error: None,
            },
        }
    }

    fn subscribe_takeover(&self) -> TakeoverReceiver {
        match &self.backend {
            InputBackend::X11(x) => x.subscribe_takeover(),
            InputBackend::Wayland(w) => w.subscribe_takeover(),
            InputBackend::Headless => self.takeover_tx.subscribe(),
        }
    }

    fn set_takeover_armed(&self, armed: bool) {
        match &self.backend {
            InputBackend::X11(x) => x.set_takeover_armed(armed),
            InputBackend::Wayland(w) => w.set_takeover_armed(armed),
            InputBackend::Headless => {}
        }
    }
}

enum CaptureBackend {
    X11(Box<x11::X11Capture>),
    Wayland(Arc<wayland::WaylandBackend>),
    Unavailable(String),
}

/// Orthogonal Linux `DesktopPerception` seam.
pub struct LinuxDesktopPerception {
    backend: CaptureBackend,
    vision: Mutex<VisionPipeline>,
    clock: SessionClock,
}

impl LinuxDesktopPerception {
    pub fn new(
        native_wayland: bool,
        clock: SessionClock,
        wayland_shared: Option<Arc<wayland::WaylandBackend>>,
    ) -> Self {
        let backend = if native_wayland {
            let wl = wayland_shared
                .unwrap_or_else(|| Arc::new(wayland::WaylandBackend::new(clock.clone())));
            CaptureBackend::Wayland(wl)
        } else {
            match x11::X11Capture::new(clock.clone()) {
                Ok(cap) => CaptureBackend::X11(Box::new(cap)),
                Err(err) => CaptureBackend::Unavailable(err),
            }
        };
        Self {
            backend,
            vision: Mutex::new(VisionPipeline::new(1)),
            clock,
        }
    }
}

impl DesktopPerception for LinuxDesktopPerception {
    fn capture(&self, req: CaptureRequest) -> CaptureOutcome {
        let raw = match &self.backend {
            CaptureBackend::X11(x) => x.capture_raw(&req),
            CaptureBackend::Wayland(w) => w.capture_raw(&req),
            CaptureBackend::Unavailable(reason) => Err(reason.clone()),
        };
        match raw {
            Ok(frame) => match self.vision.lock() {
                Ok(mut v) => v.process_frame(&frame, &req),
                Err(_) => CaptureOutcome::Failed {
                    reason: "vision pipeline lock poisoned".to_string(),
                },
            },
            Err(reason) => CaptureOutcome::Failed { reason },
        }
    }

    fn semantics(&self, req: SemanticsRequest) -> SemanticsOutcome {
        atspi_ax::query_semantics(&req, &self.clock)
    }
}

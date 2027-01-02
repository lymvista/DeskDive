//! Linux OS seams (`DesktopInput`, `DesktopPerception`, `AudioDevice`),
//! cleanly dispatching between X11 (`x11rb`) and Wayland (`ashpd` + `pipewire-sys` + `evdev`).

pub mod atspi_ax;
pub mod audio;
pub mod wayland;
pub mod x11;

use crate::vision::VisionPipeline;
use deskdive_core::{
    CaptureOutcome, CaptureRequest, DesktopInput, DesktopPerception, ForegroundPin, InputCommand,
    InputOutcome, ReleaseOutcome, SemanticsOutcome, SemanticsRequest, SessionClock,
    TakeoverReceiver,
};
use std::sync::{Arc, Mutex};

/// Delegate to the active backend. A headless session keeps a live, idle takeover channel.
pub struct LinuxDesktopInput {
    backend: Option<Arc<dyn DesktopInput>>,
    takeover_tx: deskdive_core::TakeoverSender,
}

impl LinuxDesktopInput {
    pub fn new(
        native_wayland: bool,
        clock: SessionClock,
        wayland_shared: Option<Arc<wayland::WaylandBackend>>,
    ) -> Self {
        let backend: Option<Arc<dyn DesktopInput>> = if native_wayland {
            Some(wayland_shared.unwrap_or_else(|| Arc::new(wayland::WaylandBackend::new(clock))))
        } else {
            x11::X11Input::new(clock)
                .ok()
                .map(|x| Arc::new(x) as Arc<dyn DesktopInput>)
        };
        Self {
            backend,
            takeover_tx: TakeoverReceiver::channel(64).0,
        }
    }
}

impl DesktopInput for LinuxDesktopInput {
    fn foreground_pin(&self) -> ForegroundPin {
        self.backend
            .as_deref()
            .map_or(ForegroundPin::Unsupported, DesktopInput::foreground_pin)
    }

    fn execute_semantic(&self, action: &deskdive_core::SemanticAction) -> InputOutcome {
        match &self.backend {
            Some(input) => input.execute_semantic(action),
            None => InputOutcome::Rejected {
                reason: "no active Linux desktop".into(),
            },
        }
    }

    fn inject(&self, cmd: InputCommand) -> InputOutcome {
        match &self.backend {
            Some(input) => input.inject(cmd),
            None if cmd.foreground_pin => InputOutcome::UnsupportedForegroundPin {
                reason: "headless backend cannot guarantee foreground window pinning".into(),
            },
            None => InputOutcome::Rejected {
                reason: "no active Linux X11 or Wayland display server".into(),
            },
        }
    }

    fn emergency_release(&self) -> ReleaseOutcome {
        self.backend
            .as_deref()
            .map_or(ReleaseOutcome::FIXTURE_OK, DesktopInput::emergency_release)
    }

    fn release_owned_holds(&self) -> ReleaseOutcome {
        self.backend.as_deref().map_or(
            ReleaseOutcome::FIXTURE_OK,
            DesktopInput::release_owned_holds,
        )
    }

    fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.backend.as_deref().map_or_else(
            || self.takeover_tx.subscribe(),
            DesktopInput::subscribe_takeover,
        )
    }

    fn set_takeover_armed(&self, armed: bool) {
        if let Some(input) = &self.backend {
            input.set_takeover_armed(armed);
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
        let (foreground, expected_pid) = match &self.backend {
            CaptureBackend::X11(x) => match x.active_window_with_pid() {
                Some((info, pid)) => (Some(info), pid),
                None => (None, None),
            },
            CaptureBackend::Wayland(_) | CaptureBackend::Unavailable(_) => (None, None),
        };
        let before_surface = foreground.as_ref().and_then(|w| w.surface_id.clone());
        let mut outcome = atspi_ax::query_semantics(&req, foreground, expected_pid, &self.clock);
        if let CaptureBackend::X11(x) = &self.backend {
            let after = x.active_window_with_pid().map(|(info, _)| info);
            let after_surface = after.as_ref().and_then(|w| w.surface_id.clone());
            if before_surface != after_surface {
                outcome.nodes.clear();
                outcome.partial = true;
                outcome.active_window = after;
            }
        }
        outcome
    }

    fn release_resources(&self) {
        if let CaptureBackend::Wayland(w) = &self.backend {
            w.release_capture_session();
        }
    }
}

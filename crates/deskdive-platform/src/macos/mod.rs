//! macOS OS seams (`DesktopInput`, `DesktopPerception`, `AudioDevice`).

pub mod audio;
pub mod capture;
pub mod input;

use crate::vision::VisionPipeline;
use deskdive_core::{
    CaptureOutcome, CaptureRequest, DesktopInput, DesktopPerception, InputCommand, InputOutcome,
    ReleaseOutcome, SemanticsOutcome, SemanticsRequest, SessionClock, TakeoverReceiver,
};
use std::sync::Mutex;

/// Orthogonal macOS `DesktopInput` seam (`cidre::cg` + `CGEventTap` takeover monitor).
pub struct MacOsDesktopInput {
    inner: input::MacOsInput,
}

impl MacOsDesktopInput {
    pub fn new(clock: SessionClock) -> Self {
        Self {
            inner: input::MacOsInput::new(clock),
        }
    }
}

impl DesktopInput for MacOsDesktopInput {
    fn inject(&self, cmd: InputCommand) -> InputOutcome {
        self.inner.inject(cmd)
    }

    fn emergency_release(&self) -> ReleaseOutcome {
        self.inner.emergency_release()
    }

    fn release_owned_holds(&self) -> ReleaseOutcome {
        self.inner.release_owned_holds()
    }

    fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.inner.subscribe_takeover()
    }

    fn set_takeover_armed(&self, armed: bool) {
        self.inner.set_takeover_armed(armed);
    }
}

/// Orthogonal macOS `DesktopPerception` seam (`cidre::sc` + `cidre::ax`).
pub struct MacOsDesktopPerception {
    backend: capture::MacOsPerceptionBackend,
    vision: Mutex<VisionPipeline>,
}

impl MacOsDesktopPerception {
    pub fn new(clock: SessionClock) -> Self {
        Self {
            backend: capture::MacOsPerceptionBackend::new(clock),
            vision: Mutex::new(VisionPipeline::new(1)),
        }
    }
}

impl DesktopPerception for MacOsDesktopPerception {
    fn capture(&self, req: CaptureRequest) -> CaptureOutcome {
        match self.backend.capture_raw(&req) {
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
        self.backend.query_semantics(&req)
    }
}

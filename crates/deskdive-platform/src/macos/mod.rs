//! macOS OS seams (`DesktopInput`, `DesktopPerception`, `AudioDevice`).

pub mod audio;
pub mod capture;
pub mod input;

use crate::vision::VisionPipeline;
use deskdive_core::{
    CaptureOutcome, CaptureRequest, DesktopPerception, SemanticsOutcome, SemanticsRequest,
    SessionClock,
};
use std::sync::Mutex;

pub use input::MacOsInput as MacOsDesktopInput;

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

    fn release_resources(&self) {
        self.backend.release_resources();
    }
}

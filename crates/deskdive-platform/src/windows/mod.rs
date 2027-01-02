//! Windows OS seams (`DesktopInput`, `DesktopPerception`, `AudioDevice`).

pub mod audio;
pub mod capture;
pub mod input;
pub mod uia;
pub mod win32_ffi;

use crate::vision::VisionPipeline;
use deskdive_core::{
    CaptureOutcome, CaptureRequest, DesktopPerception, SemanticsOutcome, SemanticsRequest,
    SessionClock,
};
use std::sync::Mutex;

pub use input::Win32Input as WindowsDesktopInput;

/// Orthogonal Windows `DesktopPerception` seam (`windows-capture` WGC + GDI fallback + UIA).
pub struct WindowsDesktopPerception {
    capture: capture::WindowsCapture,
    uia: uia::UiaWorker,
    vision: Mutex<VisionPipeline>,
    clock: SessionClock,
}

impl WindowsDesktopPerception {
    pub fn new(clock: SessionClock) -> Self {
        Self {
            capture: capture::WindowsCapture::new(clock.clone()),
            uia: uia::UiaWorker::spawn(),
            vision: Mutex::new(VisionPipeline::new(1)),
            clock,
        }
    }
}

impl DesktopPerception for WindowsDesktopPerception {
    fn capture(&self, req: CaptureRequest) -> CaptureOutcome {
        match self.capture.capture_raw(&req) {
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
        self.uia.query(&req, &self.clock)
    }

    fn release_resources(&self) {
        self.capture.release_resources();
    }
}

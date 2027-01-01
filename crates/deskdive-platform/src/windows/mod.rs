//! Windows OS seams (`DesktopInput`, `DesktopPerception`, `AudioDevice`).

pub mod audio;
pub mod capture;
pub mod input;
pub mod uia;
pub mod win32_ffi;

use crate::vision::VisionPipeline;
use deskdive_core::{
    CaptureOutcome, CaptureRequest, DesktopInput, DesktopPerception, InputCommand, InputOutcome,
    ReleaseOutcome, SemanticsOutcome, SemanticsRequest, SessionClock, TakeoverReceiver,
};
use std::sync::Mutex;

/// Orthogonal Windows `DesktopInput` seam (`SendInput` + physical takeover monitor).
pub struct WindowsDesktopInput {
    inner: input::Win32Input,
}

impl WindowsDesktopInput {
    pub fn new(clock: SessionClock) -> Self {
        Self {
            inner: input::Win32Input::new(clock),
        }
    }
}

impl DesktopInput for WindowsDesktopInput {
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
}

//! Windows desktop capture via `windows-capture` (WGC + QPC `SystemRelativeTime`),
//! with lean Win32 GDI `BitBlt` fallback for headless/VM/RDP sessions lacking WGC.

use crate::vision::{RawFrame, RawPixelFormat};
use crate::windows::win32_ffi;
use deskdive_core::{
    ActiveWindowInfo, CaptureRequest, CaptureTimestamp, PositionSource, SessionClock,
    ViewportTransform,
};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};

struct WgcSink {
    latest: Arc<Mutex<Option<RawFrame>>>,
    monitor_id: String,
    monitor_w: u32,
    monitor_h: u32,
    clock: SessionClock,
    qpc_offset_signed: i128,
}

struct WgcHandler {
    sink: Arc<WgcSink>,
    scratch: Vec<u8>,
}

impl GraphicsCaptureApiHandler for WgcHandler {
    type Flags = Arc<WgcSink>;
    type Error = String;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self {
            sink: ctx.flags,
            scratch: Vec::new(),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _capture_control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let w = frame.width();
        let h = frame.height();
        let (mono_us, source) = match frame.timestamp() {
            Ok(ts) => {
                // TimeSpan.Duration is in 100-ns units relative to system boot (QPC).
                let frame_qpc_us = (ts.duration / 10) as i128;
                let mapped = frame_qpc_us + self.sink.qpc_offset_signed;
                let mapped_us = if mapped >= 0 {
                    mapped as u64
                } else {
                    self.sink.clock.now_us()
                };
                (mapped_us, PositionSource::DeviceClock)
            }
            Err(_) => (self.sink.clock.now_us(), PositionSource::Estimated),
        };

        let buf = frame
            .buffer()
            .map_err(|e| format!("WGC frame buffer: {e}"))?;
        let data = buf.as_nopadding_buffer(&mut self.scratch).to_vec();
        let (title, _pid) = win32_ffi::foreground_window_title_pid();

        let transform = ViewportTransform {
            monitor_id: self.sink.monitor_id.clone(),
            virtual_x: 0,
            virtual_y: 0,
            width: self.sink.monitor_w.max(w),
            height: self.sink.monitor_h.max(h),
            scale_factor: 1.0,
        };

        if let Ok(mut guard) = self.sink.latest.lock() {
            *guard = Some(RawFrame {
                width: w,
                height: h,
                stride_bytes: w as usize * 4,
                pixel_format: RawPixelFormat::Bgra8,
                data,
                acquired: CaptureTimestamp {
                    mono_us,
                    bracket_end_us: None,
                    source,
                },
                transform,
                active_window: if title.is_empty() {
                    None
                } else {
                    Some(ActiveWindowInfo {
                        app_id: None,
                        title: Some(title),
                        surface_id: Some("wgc".to_string()),
                        bounds: None,
                    })
                },
            });
        }
        Ok(())
    }
}

struct ActiveWgc {
    monitor_id: String,
    latest: Arc<Mutex<Option<RawFrame>>>,
    control: Option<CaptureControl<WgcHandler, String>>,
}

impl Drop for ActiveWgc {
    fn drop(&mut self) {
        if let Some(ctrl) = self.control.take() {
            let _ = ctrl.stop();
        }
    }
}

pub struct WindowsCapture {
    clock: SessionClock,
    wgc: Mutex<Option<ActiveWgc>>,
}

impl WindowsCapture {
    pub fn new(clock: SessionClock) -> Self {
        Self {
            clock,
            wgc: Mutex::new(None),
        }
    }

    pub fn capture_raw(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        if let Ok(frame) = self.capture_wgc(req) {
            return Ok(frame);
        }
        self.capture_gdi(req)
    }

    fn capture_wgc(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        let monitors = Monitor::enumerate().map_err(|e| format!("WGC enumerate monitors: {e}"))?;
        let target = req
            .monitor_id
            .as_deref()
            .and_then(|wanted| {
                monitors
                    .iter()
                    .find(|m| m.device_name().ok().as_deref() == Some(wanted))
                    .cloned()
            })
            .or_else(|| Monitor::primary().ok())
            .or_else(|| monitors.into_iter().next())
            .ok_or_else(|| "no active Windows monitor".to_string())?;

        let mon_id = target
            .device_name()
            .unwrap_or_else(|_| "DISPLAY1".to_string());
        let mon_w = target.width().unwrap_or(1920);
        let mon_h = target.height().unwrap_or(1080);

        let latest_arc = {
            let mut guard = self
                .wgc
                .lock()
                .map_err(|_| "WGC lock poisoned".to_string())?;
            let need_restart = guard.as_ref().is_none_or(|a| a.monitor_id != mon_id);
            if need_restart {
                *guard = None;
                let latest = Arc::new(Mutex::new(None));
                let qpc_us = win32_ffi::qpc_now_us().unwrap_or(0) as i128;
                let session_us = self.clock.now_us() as i128;
                let sink = Arc::new(WgcSink {
                    latest: Arc::clone(&latest),
                    monitor_id: mon_id.clone(),
                    monitor_w: mon_w,
                    monitor_h: mon_h,
                    clock: self.clock.clone(),
                    qpc_offset_signed: session_us - qpc_us,
                });
                let settings = Settings::new(
                    target,
                    CursorCaptureSettings::Default,
                    DrawBorderSettings::Default,
                    SecondaryWindowSettings::Exclude,
                    MinimumUpdateIntervalSettings::Default,
                    DirtyRegionSettings::Default,
                    ColorFormat::Bgra8,
                    sink,
                );
                let control = WgcHandler::start_free_threaded(settings)
                    .map_err(|e| format!("WGC start_free_threaded: {e}"))?;
                *guard = Some(ActiveWgc {
                    monitor_id: mon_id,
                    latest: Arc::clone(&latest),
                    control: Some(control),
                });
            }
            Arc::clone(&guard.as_ref().expect("just inserted").latest)
        };

        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            if let Ok(guard) = latest_arc.lock()
                && let Some(frame) = guard.as_ref()
            {
                let fresh = req
                    .min_acquired_at_us
                    .is_none_or(|min_us| frame.acquired.mono_us >= min_us);
                if fresh {
                    return Ok(frame.clone());
                }
            }
            if Instant::now() >= deadline {
                return Err("WGC capture timed out waiting for fresh frame".to_string());
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    fn capture_gdi(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        let pre_us = self.clock.now_us();
        let (vx, vy, vw, vh) = unsafe {
            let cx_virt = win32_ffi::GetSystemMetrics(win32_ffi::SM_CXVIRTUALSCREEN);
            let cy_virt = win32_ffi::GetSystemMetrics(win32_ffi::SM_CYVIRTUALSCREEN);
            if cx_virt > 0 && cy_virt > 0 {
                (
                    win32_ffi::GetSystemMetrics(win32_ffi::SM_XVIRTUALSCREEN),
                    win32_ffi::GetSystemMetrics(win32_ffi::SM_YVIRTUALSCREEN),
                    cx_virt,
                    cy_virt,
                )
            } else {
                (
                    0,
                    0,
                    win32_ffi::GetSystemMetrics(win32_ffi::SM_CXSCREEN).max(1),
                    win32_ffi::GetSystemMetrics(win32_ffi::SM_CYSCREEN).max(1),
                )
            }
        };

        let w = vw as u32;
        let h = vh as u32;
        let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];

        unsafe {
            let hdc_screen = win32_ffi::GetDC(0);
            if hdc_screen == 0 {
                return Err("Win32 GetDC(0) failed".to_string());
            }
            let hdc_mem = win32_ffi::CreateCompatibleDC(hdc_screen);
            let hbm = win32_ffi::CreateCompatibleBitmap(hdc_screen, vw, vh);
            if hdc_mem == 0 || hbm == 0 {
                if hbm != 0 {
                    win32_ffi::DeleteObject(hbm);
                }
                if hdc_mem != 0 {
                    win32_ffi::DeleteDC(hdc_mem);
                }
                win32_ffi::ReleaseDC(0, hdc_screen);
                return Err("Win32 CreateCompatibleDC/Bitmap failed".to_string());
            }

            let old_obj = win32_ffi::SelectObject(hdc_mem, hbm);
            let blt_ok = win32_ffi::BitBlt(
                hdc_mem,
                0,
                0,
                vw,
                vh,
                hdc_screen,
                vx,
                vy,
                win32_ffi::SRCCOPY,
            );
            if blt_ok == 0 {
                win32_ffi::SelectObject(hdc_mem, old_obj);
                win32_ffi::DeleteObject(hbm);
                win32_ffi::DeleteDC(hdc_mem);
                win32_ffi::ReleaseDC(0, hdc_screen);
                return Err("Win32 BitBlt failed".to_string());
            }

            let mut bmi = win32_ffi::BITMAPINFO::default();
            bmi.bmiHeader.biSize = size_of::<win32_ffi::BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = vw;
            bmi.bmiHeader.biHeight = -vh;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = win32_ffi::BI_RGB;

            let copied = win32_ffi::GetDIBits(
                hdc_mem,
                hbm,
                0,
                h,
                pixels.as_mut_ptr().cast::<c_void>(),
                &mut bmi,
                win32_ffi::DIB_RGB_COLORS,
            );
            win32_ffi::SelectObject(hdc_mem, old_obj);
            win32_ffi::DeleteObject(hbm);
            win32_ffi::DeleteDC(hdc_mem);
            win32_ffi::ReleaseDC(0, hdc_screen);
            if copied == 0 {
                return Err("Win32 GetDIBits failed".to_string());
            }
        }

        let post_us = self.clock.now_us();
        let (title, _pid) = win32_ffi::foreground_window_title_pid();
        let mon_id = req
            .monitor_id
            .clone()
            .unwrap_or_else(|| "win32-virtual-screen".to_string());

        Ok(RawFrame {
            width: w,
            height: h,
            stride_bytes: w as usize * 4,
            pixel_format: RawPixelFormat::Bgra8,
            data: pixels,
            acquired: CaptureTimestamp {
                mono_us: pre_us,
                bracket_end_us: Some(post_us),
                source: PositionSource::Estimated,
            },
            transform: ViewportTransform {
                monitor_id: mon_id,
                virtual_x: vx,
                virtual_y: vy,
                width: w,
                height: h,
                scale_factor: 1.0,
            },
            active_window: if title.is_empty() {
                None
            } else {
                Some(ActiveWindowInfo {
                    app_id: None,
                    title: Some(title),
                    surface_id: Some("win32-gdi".to_string()),
                    bounds: None,
                })
            },
        })
    }
}

//! Windows desktop capture via `windows-capture` (WGC + QPC `SystemRelativeTime`),
//! with lean Win32 GDI `BitBlt` fallback for headless/VM/RDP sessions lacking WGC.

use crate::IdleReleaser;
use crate::vision::{RawFrame, RawPixelFormat};
use crate::windows::win32_ffi;
use deskdive_core::{
    CaptureRequest, CaptureTimestamp, PositionSource, SessionClock, ViewportTransform,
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
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings, UnsupportedOptionPolicy,
};

struct WgcSink {
    latest: Arc<Mutex<Option<RawFrame>>>,
    transform: ViewportTransform,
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
        let active_window = win32_ffi::foreground_active_window();

        let mut transform = self.sink.transform.clone();
        transform.width = transform.width.max(w);
        transform.height = transform.height.max(h);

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
                active_window,
            });
        }
        Ok(())
    }
}

struct ActiveWgc {
    transform: ViewportTransform,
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
    wgc: Arc<Mutex<Option<ActiveWgc>>>,
    idle: IdleReleaser,
}

impl Drop for WindowsCapture {
    fn drop(&mut self) {
        self.idle.disarm();
        self.release_resources();
    }
}

fn resolve_windows_monitor(
    wanted: Option<&str>,
    allow_virtual_fallback: bool,
) -> Result<(Option<Monitor>, ViewportTransform), String> {
    let monitors = Monitor::enumerate().unwrap_or_default();
    if let Some(name) = wanted {
        for m in monitors {
            let Some(vt) = win32_ffi::monitor_info_from_handle(m.as_raw_hmonitor() as isize) else {
                continue;
            };
            if win32_ffi::device_name_matches(&vt.monitor_id, name) {
                return Ok((Some(m), vt));
            }
        }
        return Err(format!("requested Windows monitor '{name}' not found"));
    }
    if let Some((hmon, vt)) = win32_ffi::foreground_monitor_handle_and_transform() {
        return Ok((Some(Monitor::from_raw_hmonitor(hmon as *mut c_void)), vt));
    }
    if let Some(m) = Monitor::primary()
        .ok()
        .or_else(|| monitors.first().copied())
    {
        let vt = win32_ffi::monitor_info_from_handle(m.as_raw_hmonitor() as isize).unwrap_or_else(
            || ViewportTransform {
                monitor_id: m.device_name().unwrap_or_else(|_| "DISPLAY1".to_string()),
                virtual_x: 0,
                virtual_y: 0,
                width: m.width().unwrap_or(1920),
                height: m.height().unwrap_or(1080),
                scale_factor: 1.0,
            },
        );
        return Ok((Some(m), vt));
    }
    if !allow_virtual_fallback {
        return Err("no active Windows monitor".to_string());
    }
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
    Ok((
        None,
        ViewportTransform {
            monitor_id: "win32-virtual-screen".to_string(),
            virtual_x: vx,
            virtual_y: vy,
            width: vw.max(1) as u32,
            height: vh.max(1) as u32,
            scale_factor: 1.0,
        },
    ))
}

impl WindowsCapture {
    pub fn new(clock: SessionClock) -> Self {
        win32_ffi::enable_dpi_awareness();
        let wgc: Arc<Mutex<Option<ActiveWgc>>> = Arc::new(Mutex::new(None));
        let wgc_bg = Arc::clone(&wgc);
        let idle = IdleReleaser::new(
            "deskdive-wgc-idle",
            Duration::from_secs(5),
            move |still_expired| {
                if let Ok(mut guard) = wgc_bg.lock()
                    && still_expired()
                {
                    *guard = None;
                }
            },
        );
        Self { clock, wgc, idle }
    }

    pub fn release_resources(&self) {
        if let Ok(mut guard) = self.wgc.lock() {
            *guard = None;
            self.idle.disarm();
        }
    }

    pub fn capture_raw(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        match self.capture_wgc(req) {
            Ok(frame) => Ok(frame),
            Err(err) => {
                eprintln!("WGC capture failed; falling back to Win32 GDI: {err}");
                self.capture_gdi(req)
            }
        }
    }

    fn capture_wgc(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        let (Some(target), transform) = resolve_windows_monitor(req.monitor_id.as_deref(), false)?
        else {
            return Err("no active Windows monitor".to_string());
        };

        let latest_arc = {
            let mut guard = self
                .wgc
                .lock()
                .map_err(|_| "WGC lock poisoned".to_string())?;
            let need_restart = guard.as_ref().is_none_or(|a| a.transform != transform);
            if need_restart {
                *guard = None;
                let latest = Arc::new(Mutex::new(None));
                let qpc_us = win32_ffi::qpc_now_us().unwrap_or(0) as i128;
                let session_us = self.clock.now_us() as i128;
                let sink = Arc::new(WgcSink {
                    latest: Arc::clone(&latest),
                    transform: transform.clone(),
                    clock: self.clock.clone(),
                    qpc_offset_signed: session_us - qpc_us,
                });
                let start_with = |border| {
                    let settings = Settings::new(
                        target,
                        CursorCaptureSettings::Default,
                        border,
                        SecondaryWindowSettings::Exclude,
                        MinimumUpdateIntervalSettings::Default,
                        DirtyRegionSettings::Default,
                        ColorFormat::Bgra8,
                        Arc::clone(&sink),
                    )
                    .unsupported_option_policy(UnsupportedOptionPolicy::Skip);
                    WgcHandler::start_free_threaded(settings)
                };
                let control = start_with(DrawBorderSettings::WithoutBorder)
                    .or_else(|_| start_with(DrawBorderSettings::Default))
                    .map_err(|e| format!("WGC start_free_threaded: {e}"))?;
                *guard = Some(ActiveWgc {
                    transform,
                    latest: Arc::clone(&latest),
                    control: Some(control),
                });
            }
            self.idle.touch();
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
        let (_, transform) = resolve_windows_monitor(req.monitor_id.as_deref(), true)?;
        let (vx, vy) = (transform.virtual_x, transform.virtual_y);
        let vw = i32::try_from(transform.width).unwrap_or(1).max(1);
        let vh = i32::try_from(transform.height).unwrap_or(1).max(1);
        let (w, h) = (vw as u32, vh as u32);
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
        let active_window = win32_ffi::foreground_active_window();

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
                width: w,
                height: h,
                ..transform
            },
            active_window,
        })
    }
}

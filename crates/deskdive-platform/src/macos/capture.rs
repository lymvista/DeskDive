//! macOS ScreenCaptureKit (`cidre::sc`) capture + Accessibility (`cidre::ax`) semantics.

use crate::IdleReleaser;
use crate::vision::{RawFrame, RawPixelFormat};
use cidre::{
    arc, ax, cf, cg, cm, cv, define_obj_type, dispatch, ns, objc, sc,
    sc::stream::{Output, OutputImpl},
};
use deskdive_core::{
    ActiveWindowInfo, CaptureRequest, CaptureTimestamp, PixelRect, PositionSource, SemanticsNode,
    SemanticsOutcome, SemanticsRequest, SessionClock, ViewportTransform,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn CGDisplayCopyDisplayMode(display: cg::DirectDisplayId) -> *mut std::ffi::c_void;
    fn CGDisplayModeGetWidth(mode: *mut std::ffi::c_void) -> usize;
    fn CGDisplayModeGetHeight(mode: *mut std::ffi::c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *mut std::ffi::c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *mut std::ffi::c_void) -> usize;
    fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
}

struct FrameSinkState {
    latest: Option<RawFrame>,
    clock: SessionClock,
    monitor_id: String,
    logical_width: f64,
    virtual_x: i32,
    virtual_y: i32,
}

#[repr(transparent)]
struct FrameSinkInner(Arc<Mutex<FrameSinkState>>);

define_obj_type!(
    FrameSink + OutputImpl,
    FrameSinkInner,
    DESKDIVE_SC_FRAME_SINK_CLS
);

impl Output for FrameSink {}

#[objc::add_methods]
impl OutputImpl for FrameSink {
    extern "C" fn impl_stream_did_output_sample_buf(
        &mut self,
        _cmd: Option<&objc::Sel>,
        _stream: &sc::Stream,
        sample_buf: &mut cm::SampleBuf,
        kind: sc::OutputType,
    ) {
        if kind != sc::OutputType::Screen {
            return;
        }
        let pts = sample_buf.pts();
        let Some(img) = sample_buf.image_buf_mut() else {
            return;
        };
        let width = img.width() as u32;
        let height = img.height() as u32;
        let stride_bytes = img.bytes_per_row();
        if width == 0 || height == 0 || stride_bytes < (width as usize * 4) {
            return;
        }

        let lock_flags = cv::pixel_buffer::LockFlags::READ_ONLY;
        if unsafe { img.lock_base_addr(lock_flags) }.result().is_err() {
            return;
        }
        let base_ptr = unsafe { img.base_address() }.cast::<u8>();
        let data = if !base_ptr.is_null() {
            let total = stride_bytes.saturating_mul(height as usize);
            Some(unsafe { std::slice::from_raw_parts(base_ptr, total) }.to_vec())
        } else {
            None
        };
        let _ = unsafe { img.unlock_lock_base_addr(lock_flags) };
        let Some(data) = data else {
            return;
        };

        let inner = Arc::clone(&self.inner().0);
        if let Ok(mut st) = inner.lock() {
            let (mono_us, source) = if pts.is_valid() {
                (st.clock.now_us(), PositionSource::DeviceClock)
            } else {
                (st.clock.now_us(), PositionSource::Estimated)
            };
            let active_window = focused_window_info();
            let scale_factor = (f64::from(width) / st.logical_width).clamp(1.0, 4.0);
            st.latest = Some(RawFrame {
                width,
                height,
                stride_bytes,
                pixel_format: RawPixelFormat::Bgra8,
                data,
                acquired: CaptureTimestamp {
                    mono_us,
                    bracket_end_us: None,
                    source,
                },
                transform: ViewportTransform {
                    monitor_id: st.monitor_id.clone(),
                    virtual_x: st.virtual_x,
                    virtual_y: st.virtual_y,
                    width,
                    height,
                    scale_factor,
                },
                active_window,
            });
        }
    }
}

struct ActiveScStream {
    monitor_id: String,
    stream: arc::R<sc::Stream>,
    delegate: arc::R<FrameSink>,
    state: Arc<Mutex<FrameSinkState>>,
}

unsafe impl Send for ActiveScStream {}

impl Drop for ActiveScStream {
    fn drop(&mut self) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        self.stream.stop_with_ch(move |_| {
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(Duration::from_millis(500));
        let _ = self
            .stream
            .remove_stream_output(self.delegate.as_ref(), sc::OutputType::Screen);
    }
}

pub struct MacOsPerceptionBackend {
    clock: SessionClock,
    stream: Arc<Mutex<Option<ActiveScStream>>>,
    idle: IdleReleaser,
}

impl Drop for MacOsPerceptionBackend {
    fn drop(&mut self) {
        self.idle.disarm();
        self.release_resources();
    }
}

impl MacOsPerceptionBackend {
    pub fn new(clock: SessionClock) -> Self {
        let stream: Arc<Mutex<Option<ActiveScStream>>> = Arc::new(Mutex::new(None));
        let stream_bg = Arc::clone(&stream);
        let idle = IdleReleaser::new(
            "deskdive-sc-idle",
            Duration::from_secs(5),
            move |still_expired| {
                if let Ok(mut guard) = stream_bg.lock()
                    && still_expired()
                {
                    *guard = None;
                }
            },
        );
        Self {
            clock,
            stream,
            idle,
        }
    }

    pub fn release_resources(&self) {
        if let Ok(mut guard) = self.stream.lock() {
            *guard = None;
            self.idle.disarm();
        }
    }

    pub fn capture_raw(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        let state_arc = {
            let mut guard = self
                .stream
                .lock()
                .map_err(|_| "ScreenCaptureKit stream lock poisoned".to_string())?;
            let wanted = req.monitor_id.as_deref();
            let need_init = guard
                .as_ref()
                .is_none_or(|a| wanted.is_some_and(|w| w != a.monitor_id));
            if need_init {
                *guard = None;
                let active = start_sc_stream(wanted, self.clock.clone())?;
                *guard = Some(active);
            }
            self.idle.touch();
            Arc::clone(&guard.as_ref().expect("just inserted").state)
        };

        let deadline = Instant::now() + Duration::from_millis(450);
        loop {
            if let Ok(st) = state_arc.lock()
                && let Some(frame) = st.latest.as_ref()
            {
                let fresh = req
                    .min_acquired_at_us
                    .is_none_or(|min_us| frame.acquired.mono_us >= min_us);
                if fresh {
                    return Ok(frame.clone());
                }
            }
            if Instant::now() >= deadline {
                return Err("ScreenCaptureKit timed out waiting for fresh frame".to_string());
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    pub fn query_semantics(&self, req: &SemanticsRequest) -> SemanticsOutcome {
        let sampled_mono_us = self.clock.now_us();
        if !ax::is_process_trusted() {
            return SemanticsOutcome {
                sampled_mono_us,
                active_window: None,
                nodes: Vec::new(),
                partial: true,
                error: Some("macOS Accessibility permission not granted".to_string()),
            };
        }

        let timeout = Duration::from_millis(req.timeout_ms.clamp(50, 5_000));
        let deadline = Instant::now() + timeout;
        let max_candidates = req.max_candidates.clamp(1, 128);
        let filter_lower = req.task_reference.as_deref().map(str::to_ascii_lowercase);

        let mut nodes = Vec::new();
        let mut next_id = 1u64;
        let mut partial = false;

        let active_window = if let Some(cand) = frontmost_window_candidate() {
            let app = ax::UiElement::with_app_pid(cand.pid);
            let _ = app.set_messaging_timeout(Duration::from_millis(300));
            let win = first_ax_window(&app);
            let info = active_window_from_ax(&cand, &app, win.as_deref());

            if let Some(ref w) = win {
                walk_ax_element(
                    w,
                    filter_lower.as_deref(),
                    max_candidates,
                    deadline,
                    0,
                    &mut next_id,
                    &mut nodes,
                    &mut partial,
                );
            }
            if nodes.is_empty() && Instant::now() < deadline {
                let root = app.focused_ui_element().unwrap_or(app);
                walk_ax_element(
                    &root,
                    filter_lower.as_deref(),
                    max_candidates,
                    deadline,
                    0,
                    &mut next_id,
                    &mut nodes,
                    &mut partial,
                );
            }
            Some(info)
        } else {
            partial = true;
            None
        };

        SemanticsOutcome {
            sampled_mono_us,
            active_window,
            nodes,
            partial,
            error: None,
        }
    }
}

fn start_sc_stream(
    wanted_monitor: Option<&str>,
    clock: SessionClock,
) -> Result<ActiveScStream, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<arc::R<sc::ShareableContent>, String>>(1);
    sc::ShareableContent::current_with_ch(move |content, err| {
        if let Some(c) = content {
            let _ = tx.send(Ok(c.retained()));
        } else {
            let msg = err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "SCShareableContent returned None".to_string());
            let _ = tx.send(Err(msg));
        }
    });

    let content = rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| "SCShareableContent timed out (Screen Recording permission?)".to_string())??;
    let displays = content.displays();
    let display = match wanted_monitor {
        Some(w) => displays
            .iter()
            .find(|d| d.display_id().0.to_string() == w)
            .ok_or_else(|| format!("requested macOS display '{w}' not found"))?,
        None => displays
            .first()
            .ok_or_else(|| "no macOS SCDisplay available".to_string())?,
    };

    let display_id = display.display_id();
    let frame_pts = display.frame();

    let empty_windows = ns::Array::<sc::Window>::new();
    let filter = sc::ContentFilter::with_display_excluding_windows(display, &empty_windows);
    let (w, h, logical_width) = display_backing_metrics(display_id, display, &filter);

    let mut cfg = sc::StreamCfg::new();
    cfg.set_width(w);
    cfg.set_height(h);
    cfg.set_pixel_format(cv::PixelFormat::_32_BGRA);
    cfg.set_shows_cursor(true);
    cfg.set_scales_to_fit(false);
    cfg.set_minimum_frame_interval(cm::Time::new(1, 30));

    let mon_id = display_id.0.to_string();
    let state = Arc::new(Mutex::new(FrameSinkState {
        latest: None,
        clock,
        monitor_id: mon_id.clone(),
        logical_width,
        virtual_x: frame_pts.origin.x as i32,
        virtual_y: frame_pts.origin.y as i32,
    }));

    let delegate = FrameSink::with(FrameSinkInner(Arc::clone(&state)));
    let stream = sc::Stream::new(&filter, &cfg);
    let queue = dispatch::Queue::serial_with_ar_pool();
    stream
        .add_stream_output(delegate.as_ref(), sc::OutputType::Screen, Some(&queue))
        .map_err(|e| format!("SCStream add_stream_output: {e}"))?;

    let (stx, srx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    stream.start_with_ch(move |err| {
        if let Some(e) = err {
            let _ = stx.send(Err(e.to_string()));
        } else {
            let _ = stx.send(Ok(()));
        }
    });
    srx.recv_timeout(Duration::from_secs(3))
        .map_err(|_| "SCStream startCapture timed out".to_string())??;

    Ok(ActiveScStream {
        monitor_id: mon_id,
        stream,
        delegate,
        state,
    })
}

fn display_backing_metrics(
    display_id: cg::DirectDisplayId,
    display: &sc::Display,
    filter: &sc::ContentFilter,
) -> (usize, usize, f64) {
    let frame_pts = display.frame();
    let logical_w = if frame_pts.size.width > 0.0 {
        frame_pts.size.width
    } else {
        display.width().max(1) as f64
    };
    let logical_h = if frame_pts.size.height > 0.0 {
        frame_pts.size.height
    } else {
        display.height().max(1) as f64
    };
    let scaled_dims = |scale: f64| {
        let s = scale.clamp(1.0, 4.0);
        (
            (logical_w * s).round().max(1.0) as usize,
            (logical_h * s).round().max(1.0) as usize,
            logical_w,
        )
    };

    let mode = unsafe { CGDisplayCopyDisplayMode(display_id) };
    if !mode.is_null() {
        let mw = unsafe { CGDisplayModeGetWidth(mode) };
        let mh = unsafe { CGDisplayModeGetHeight(mode) };
        let pw = unsafe { CGDisplayModeGetPixelWidth(mode) };
        let ph = unsafe { CGDisplayModeGetPixelHeight(mode) };
        unsafe { CGDisplayModeRelease(mode) };
        if pw > 0 && ph > 0 {
            if mw > 0
                && mh > 0
                && (mw != logical_w.round() as usize || mh != logical_h.round() as usize)
            {
                return scaled_dims(pw as f64 / mw as f64);
            }
            return (pw, ph, logical_w);
        }
    }

    if cidre::api::macos_available("14.0") {
        let scale = f64::from(filter.point_pixel_scale());
        if scale.is_finite() && scale >= 1.0 {
            return scaled_dims(scale);
        }
    }

    (
        display.width().max(1) as usize,
        display.height().max(1) as usize,
        logical_w,
    )
}

struct FrontmostWindow {
    window_id: Option<u32>,
    pid: cidre::sys::Pid,
    owner_name: Option<String>,
    window_name: Option<String>,
    bounds: Option<PixelRect>,
}

fn frontmost_window_candidate() -> Option<FrontmostWindow> {
    let opts = cg::WindowListOpt::ON_SCREEN_ONLY | cg::WindowListOpt::EXCLUDE_DESKTOP_ELEMENTS;
    let infos = cg::WindowList::info(opts, cg::WINDOW_ID_NULL)?;
    for dict in infos.iter() {
        let layer = dict
            .get(cg::window_keys::layer())
            .and_then(|v| v.try_as_number())
            .and_then(|n| n.to_i32())
            .unwrap_or(-1);
        if layer != 0 {
            continue;
        }
        let Some(pid) = dict
            .get(cg::window_keys::owner_pid())
            .and_then(|v| v.try_as_number())
            .and_then(|n| n.to_i32())
            .filter(|&p| p > 0)
        else {
            continue;
        };
        let alpha = dict
            .get(cg::window_keys::alpha())
            .and_then(|v| v.try_as_number())
            .and_then(|n| n.to_f64())
            .unwrap_or(1.0);
        if alpha <= 0.0 {
            continue;
        }
        let bounds = dict
            .get(cg::window_keys::bounds())
            .and_then(|v| v.try_as_dictionary())
            .and_then(cg::Rect::from_dictionary_representation)
            .filter(|r| r.size.width > 1.0 && r.size.height > 1.0)
            .map(|r| PixelRect {
                x: r.origin.x as i32,
                y: r.origin.y as i32,
                width: r.size.width as u32,
                height: r.size.height as u32,
            });
        if bounds.is_none() {
            continue;
        }
        let owner_name = dict
            .get(cg::window_keys::owner_name())
            .and_then(|v| v.try_as_string())
            .map(|s| s.to_string());
        let window_name = dict
            .get(cg::window_keys::name())
            .and_then(|v| v.try_as_string())
            .map(|s| s.to_string());
        let window_id = dict
            .get(cg::window_keys::number())
            .and_then(|v| v.try_as_number())
            .and_then(|n| n.to_i32())
            .and_then(|n| u32::try_from(n).ok());
        return Some(FrontmostWindow {
            window_id,
            pid,
            owner_name,
            window_name,
            bounds,
        });
    }
    None
}

fn try_as_ui_element(val: &cf::Type) -> Option<arc::R<ax::UiElement>> {
    if val.get_type_id() == ax::UiElement::type_id() {
        Some(unsafe { cf::Type::retain::<ax::UiElement>(val) })
    } else {
        None
    }
}

fn first_ax_window(app: &ax::UiElement) -> Option<arc::R<ax::UiElement>> {
    if let Ok(val) = app.attr_value(ax::attr::focused_window())
        && let Some(win) = try_as_ui_element(&val)
    {
        return Some(win);
    }
    if let Ok(val) = app.attr_value(ax::attr::main_window())
        && let Some(win) = try_as_ui_element(&val)
    {
        return Some(win);
    }
    if let Ok(val) = app.attr_value(ax::attr::windows())
        && val.get_type_id() == cf::Array::type_id()
    {
        let arr: &cf::Array = unsafe { &*(val.as_type_ptr() as *const cf::Array) };
        if !arr.is_empty() {
            let elem_ptr = unsafe { arr.get(0) };
            if !elem_ptr.is_null() {
                let cf_ref: &cf::Type = unsafe { &*(elem_ptr as *const cf::Type) };
                if let Some(win) = try_as_ui_element(cf_ref) {
                    return Some(win);
                }
            }
        }
    }
    None
}

fn active_window_from_ax(
    cand: &FrontmostWindow,
    app: &ax::UiElement,
    win: Option<&ax::UiElement>,
) -> ActiveWindowInfo {
    let app_title = app
        .attr_value(ax::attr::title())
        .ok()
        .and_then(|v| v.try_as_string().map(|s| s.to_string()))
        .or_else(|| cand.owner_name.clone());
    let win_title = win
        .and_then(|w| w.attr_value(ax::attr::title()).ok())
        .and_then(|v| v.try_as_string().map(|s| s.to_string()))
        .or_else(|| cand.window_name.clone());
    let bounds = win
        .and_then(|w| w.frame().ok())
        .and_then(|v| v.cg_rect())
        .filter(|r| r.size.width > 0.0 && r.size.height > 0.0)
        .map(|r| PixelRect {
            x: r.origin.x as i32,
            y: r.origin.y as i32,
            width: r.size.width as u32,
            height: r.size.height as u32,
        })
        .or(cand.bounds);

    ActiveWindowInfo {
        app_id: app_title,
        title: win_title,
        surface_id: Some(
            cand.window_id
                .map_or_else(|| "macos-ax".to_string(), |id| format!("cgwin:{id}")),
        ),
        bounds,
    }
}

fn focused_window_info() -> Option<ActiveWindowInfo> {
    if !ax::is_process_trusted() {
        return None;
    }
    let cand = frontmost_window_candidate()?;
    let app = ax::UiElement::with_app_pid(cand.pid);
    let _ = app.set_messaging_timeout(Duration::from_millis(100));
    let win = first_ax_window(&app);
    Some(active_window_from_ax(&cand, &app, win.as_deref()))
}

#[allow(clippy::too_many_arguments)]
fn walk_ax_element(
    el: &ax::UiElement,
    filter_lower: Option<&str>,
    max_candidates: usize,
    deadline: Instant,
    depth: usize,
    next_id: &mut u64,
    out: &mut Vec<SemanticsNode>,
    partial: &mut bool,
) {
    if depth > 4 || Instant::now() >= deadline || out.len() >= max_candidates {
        if Instant::now() >= deadline || out.len() >= max_candidates {
            *partial = true;
        }
        return;
    }

    let name = el
        .attr_value(ax::attr::title())
        .ok()
        .and_then(|v| v.try_as_string().map(|s| s.to_string()))
        .or_else(|| {
            el.attr_value(ax::attr::desc())
                .ok()
                .and_then(|v| v.try_as_string().map(|s| s.to_string()))
        })
        .unwrap_or_default();
    let role = el
        .role_desc()
        .ok()
        .map(|s| s.to_string())
        .or_else(|| el.role().ok().map(|s| s.to_string()))
        .unwrap_or_default();
    let matches = filter_lower.is_none_or(|f| {
        name.to_ascii_lowercase().contains(f) || role.to_ascii_lowercase().contains(f)
    });
    if matches && (!name.trim().is_empty() || !role.trim().is_empty()) {
        let bounds = el
            .frame()
            .ok()
            .and_then(|v| v.cg_rect())
            .filter(|r| r.size.width > 0.0 && r.size.height > 0.0)
            .map(|r| PixelRect {
                x: r.origin.x as i32,
                y: r.origin.y as i32,
                width: r.size.width as u32,
                height: r.size.height as u32,
            });
        let id = *next_id;
        *next_id = next_id.saturating_add(1);
        out.push(SemanticsNode {
            node_id: id,
            name,
            role,
            bounds,
        });
    }

    if let Ok(children) = el.children() {
        for child in children.iter().take(16) {
            if Instant::now() >= deadline || out.len() >= max_candidates {
                *partial = true;
                break;
            }
            walk_ax_element(
                child,
                filter_lower,
                max_candidates,
                deadline,
                depth + 1,
                next_id,
                out,
                partial,
            );
        }
    }
}

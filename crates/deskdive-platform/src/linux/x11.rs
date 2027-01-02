//! Linux X11 backend (`x11rb 0.14.0`):
//! - Capture: `shm::get_image` (with `xproto::get_image` fallback) wrapped in monotonic pre/post
//!   bracket timestamps (`PositionSource::Estimated`), RandR monitor enumeration, `_NET_ACTIVE_WINDOW`.
//! - Input: `xtest` tagged synthetic injection + lock-independent `emergency_release` over a dedicated
//!   X11 connection (zero shared lock with capture, AX, or UI).
//! - Takeover: `xinput` `XIAllMasterDevices` `RawKeyPress`/`RawButtonPress`/`RawMotion` listener thread
//!   filtering out our own synthetic XTest actions (`B1 <= 100 ms & held_after = 0`).

use crate::vision::{RawFrame, RawPixelFormat};
use deskdive_core::{
    Action, ActiveWindowInfo, CaptureRequest, CaptureTimestamp, HoldInputs, InputCommand,
    InputOutcome, MouseButton, PixelRect, PositionSource, ReleaseOutcome, SessionClock,
    TakeoverDeadbandFilter, TakeoverEvent, TakeoverReceiver, TakeoverSender, TakeoverSource,
    Target, ViewportTransform,
};
use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _, ImageFormat};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

const IPC_PRIVATE: i32 = 0;
const IPC_CREAT: i32 = 0o1000;
const IPC_RMID: i32 = 0;

unsafe extern "C" {
    fn shmget(key: i32, size: usize, shmflg: i32) -> i32;
    fn shmat(shmid: i32, shmaddr: *const c_void, shmflg: i32) -> *mut c_void;
    fn shmdt(shmaddr: *const c_void) -> i32;
    fn shmctl(shmid: i32, cmd: i32, buf: *mut c_void) -> i32;
}

struct ShmSegment {
    shm_id: i32,
    ptr: *mut u8,
    len: usize,
    seg: shm::Seg,
}

unsafe impl Send for ShmSegment {}

impl ShmSegment {
    fn new(conn: &RustConnection, len: usize) -> Result<Self, String> {
        let shm_id = unsafe { shmget(IPC_PRIVATE, len, IPC_CREAT | 0o600) };
        if shm_id < 0 {
            return Err("shmget failed".to_string());
        }
        let addr = unsafe { shmat(shm_id, ptr::null(), 0) };
        // Mark for removal on last detach immediately so no SysV segment leaks on crash.
        unsafe { shmctl(shm_id, IPC_RMID, ptr::null_mut()) };
        if addr == (-1isize as *mut c_void) || addr.is_null() {
            return Err("shmat failed".to_string());
        }
        let seg = conn
            .generate_id()
            .map_err(|e| format!("generate shm seg id: {e}"))?;
        let attach_res = conn
            .shm_attach(seg, shm_id as u32, false)
            .map_err(|e| format!("X11 shm_attach send: {e}"))
            .and_then(|c| c.check().map_err(|e| format!("X11 shm_attach reply: {e}")));
        if let Err(e) = attach_res {
            unsafe { shmdt(addr) };
            return Err(e);
        }
        Ok(Self {
            shm_id,
            ptr: addr.cast::<u8>(),
            len,
            seg,
        })
    }

    fn as_slice(&self, nbytes: usize) -> &[u8] {
        let take = nbytes.min(self.len);
        unsafe { std::slice::from_raw_parts(self.ptr, take) }
    }
}

impl Drop for ShmSegment {
    fn drop(&mut self) {
        let _ = self.shm_id;
        unsafe {
            shmdt(self.ptr.cast::<c_void>());
        }
    }
}

struct CaptureConn {
    conn: RustConnection,
    screen_num: usize,
    has_shm: bool,
    shm: Option<ShmSegment>,
}

impl CaptureConn {
    fn connect() -> Result<Self, String> {
        let (conn, screen_num) =
            RustConnection::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
        let has_shm = conn
            .shm_query_version()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();
        Ok(Self {
            conn,
            screen_num,
            has_shm,
            shm: None,
        })
    }
}

/// X11 screen capture + monitor geometry + active window metadata.
/// Uses its own X11 connection completely separate from `X11Input`.
pub struct X11Capture {
    state: Mutex<CaptureConn>,
    clock: SessionClock,
}

impl X11Capture {
    pub fn new(clock: SessionClock) -> Result<Self, String> {
        let conn = CaptureConn::connect()?;
        Ok(Self {
            state: Mutex::new(conn),
            clock,
        })
    }

    pub fn capture_raw(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "X11 capture state poisoned".to_string())?;
        let screen_num = guard.screen_num;
        let setup = guard.conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .ok_or_else(|| "missing X11 root screen".to_string())?;
        let root = screen.root;
        let root_w = u32::from(screen.width_in_pixels);
        let root_h = u32::from(screen.height_in_pixels);

        let transform =
            resolve_monitor_transform(&guard.conn, root, root_w, root_h, req.monitor_id.as_deref());
        let cap_x = i16::try_from(transform.virtual_x).unwrap_or(0);
        let cap_y = i16::try_from(transform.virtual_y).unwrap_or(0);
        let cap_w = u16::try_from(transform.width.min(u32::from(u16::MAX))).unwrap_or(1920);
        let cap_h = u16::try_from(transform.height.min(u32::from(u16::MAX))).unwrap_or(1080);

        let active_window = query_active_window(&guard.conn, root);

        let needed_bytes = (cap_w as usize) * (cap_h as usize) * 4;
        if guard.has_shm {
            let need_realloc = guard.shm.as_ref().is_none_or(|s| s.len < needed_bytes);
            if need_realloc {
                if let Some(old) = guard.shm.take() {
                    let _ = guard.conn.shm_detach(old.seg);
                }
                match ShmSegment::new(&guard.conn, needed_bytes) {
                    Ok(seg) => guard.shm = Some(seg),
                    Err(_) => guard.has_shm = false,
                }
            }
        }

        // Wrap X11 image acquisition with monotonic pre/post bracket timestamps (`Estimated`).
        let pre_us = self.clock.now_us();
        let mut pixels = if guard.has_shm
            && let Some(seg) = guard.shm.as_ref()
        {
            let seg_id = seg.seg;
            match guard
                .conn
                .shm_get_image(
                    root,
                    cap_x,
                    cap_y,
                    cap_w,
                    cap_h,
                    !0u32,
                    ImageFormat::Z_PIXMAP.into(),
                    seg_id,
                    0,
                )
                .map_err(|e| e.to_string())
                .and_then(|c| c.reply().map_err(|e| e.to_string()))
            {
                Ok(reply) => {
                    let _ = reply;
                    seg.as_slice(needed_bytes).to_vec()
                }
                Err(_) => get_image_fallback(&guard.conn, root, cap_x, cap_y, cap_w, cap_h)?,
            }
        } else {
            get_image_fallback(&guard.conn, root, cap_x, cap_y, cap_w, cap_h)?
        };
        let post_us = self.clock.now_us();

        // Normalize X11 ZPixmap BGRx alpha channel to 0xFF.
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }

        Ok(RawFrame {
            width: u32::from(cap_w),
            height: u32::from(cap_h),
            stride_bytes: (cap_w as usize) * 4,
            pixel_format: RawPixelFormat::Bgra8,
            data: pixels,
            acquired: CaptureTimestamp {
                mono_us: pre_us,
                bracket_end_us: Some(post_us),
                source: PositionSource::Estimated,
            },
            transform,
            active_window,
        })
    }
}

fn get_image_fallback(
    conn: &RustConnection,
    root: xproto::Window,
    x: i16,
    y: i16,
    w: u16,
    h: u16,
) -> Result<Vec<u8>, String> {
    let reply = conn
        .get_image(ImageFormat::Z_PIXMAP, root, x, y, w, h, !0u32)
        .map_err(|e| format!("xproto get_image send: {e}"))?
        .reply()
        .map_err(|e| format!("xproto get_image reply: {e}"))?;
    Ok(reply.data)
}

fn resolve_monitor_transform(
    conn: &RustConnection,
    root: xproto::Window,
    root_w: u32,
    root_h: u32,
    requested_monitor: Option<&str>,
) -> ViewportTransform {
    let mut best: Option<ViewportTransform> = None;
    let mut primary: Option<ViewportTransform> = None;

    if let Ok(cookie) = conn.randr_get_screen_resources_current(root)
        && let Ok(res) = cookie.reply()
    {
        let primary_out = conn
            .randr_get_output_primary(root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.output);
        for &output in &res.outputs {
            if let Ok(out_cookie) = conn.randr_get_output_info(output, res.config_timestamp)
                && let Ok(out_info) = out_cookie.reply()
                && out_info.crtc != 0
                && let Ok(crtc_cookie) =
                    conn.randr_get_crtc_info(out_info.crtc, res.config_timestamp)
                && let Ok(crtc) = crtc_cookie.reply()
                && crtc.width > 0
                && crtc.height > 0
            {
                let name = String::from_utf8_lossy(&out_info.name).into_owned();
                let vt = ViewportTransform {
                    monitor_id: name.clone(),
                    virtual_x: i32::from(crtc.x),
                    virtual_y: i32::from(crtc.y),
                    width: u32::from(crtc.width),
                    height: u32::from(crtc.height),
                    scale_factor: 1.0,
                };
                if primary_out == Some(output) || primary.is_none() {
                    primary = Some(vt.clone());
                }
                if let Some(req_id) = requested_monitor
                    && name.eq_ignore_ascii_case(req_id)
                {
                    best = Some(vt);
                    break;
                }
            }
        }
    }

    best.or(primary).unwrap_or(ViewportTransform {
        monitor_id: requested_monitor.unwrap_or("x11-root").to_string(),
        virtual_x: 0,
        virtual_y: 0,
        width: root_w.max(1),
        height: root_h.max(1),
        scale_factor: 1.0,
    })
}

fn intern_atom(conn: &RustConnection, name: &[u8]) -> Option<xproto::Atom> {
    conn.intern_atom(false, name)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.atom)
        .filter(|&a| a != 0)
}

fn query_active_window(conn: &RustConnection, root: xproto::Window) -> Option<ActiveWindowInfo> {
    let active_atom = intern_atom(conn, b"_NET_ACTIVE_WINDOW")?;
    let prop = conn
        .get_property(false, root, active_atom, xproto::AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let win_id = prop.value32()?.next().filter(|&w| w != 0)?;

    let title = intern_atom(conn, b"_NET_WM_NAME")
        .and_then(|atom| {
            let utf8 =
                intern_atom(conn, b"UTF8_STRING").unwrap_or(u32::from(xproto::AtomEnum::STRING));
            conn.get_property(false, win_id, atom, utf8, 0, 512)
                .ok()?
                .reply()
                .ok()
        })
        .or_else(|| {
            conn.get_property(
                false,
                win_id,
                xproto::AtomEnum::WM_NAME,
                xproto::AtomEnum::STRING,
                0,
                512,
            )
            .ok()?
            .reply()
            .ok()
        })
        .and_then(|r| {
            let s = String::from_utf8_lossy(&r.value).trim().to_string();
            (!s.is_empty()).then_some(s)
        });

    let app_id = conn
        .get_property(
            false,
            win_id,
            xproto::AtomEnum::WM_CLASS,
            xproto::AtomEnum::STRING,
            0,
            256,
        )
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| {
            let parts: Vec<&str> = r
                .value
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| std::str::from_utf8(s).unwrap_or(""))
                .filter(|s| !s.is_empty())
                .collect();
            parts.last().map(|s| (*s).to_string())
        });

    let bounds = conn
        .get_geometry(win_id)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|geom| {
            let tr = conn
                .translate_coordinates(win_id, root, 0, 0)
                .ok()?
                .reply()
                .ok()?;
            Some(PixelRect {
                x: i32::from(tr.dst_x),
                y: i32::from(tr.dst_y),
                width: u32::from(geom.width),
                height: u32::from(geom.height),
            })
        });

    Some(ActiveWindowInfo {
        app_id,
        title,
        surface_id: Some("x11".to_string()),
        bounds,
    })
}

/// Lock-independent X11 input injector + `xinput` physical takeover monitor.
/// `inject` and `emergency_release` own separate X11 connections and NEVER share locks
/// with capture, AX, or UI.
pub struct X11Input {
    inject_conn: Mutex<RustConnection>,
    release_conn: Mutex<RustConnection>,
    held_keycodes: Mutex<HashSet<u8>>,
    held_buttons: Mutex<HashSet<u8>>,
    synthetic_until_us: Arc<AtomicU64>,
    synthetic_esc_until_us: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    disarm_gen: Arc<AtomicU64>,
    takeover_tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    monitor_thread: Option<JoinHandle<()>>,
    clock: SessionClock,
}

impl X11Input {
    pub fn new(clock: SessionClock) -> Result<Self, String> {
        let (inject_conn, _) =
            RustConnection::connect(None).map_err(|e| format!("X11 inject connect: {e}"))?;
        let (release_conn, _) =
            RustConnection::connect(None).map_err(|e| format!("X11 release connect: {e}"))?;

        let (takeover_tx, _) = TakeoverReceiver::channel(64);
        let synthetic_until_us = Arc::new(AtomicU64::new(0));
        let synthetic_esc_until_us = Arc::new(AtomicU64::new(0));
        let armed = Arc::new(AtomicBool::new(true));
        let disarm_gen = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let monitor_thread = spawn_xinput_monitor(
            clock.clone(),
            Arc::clone(&synthetic_until_us),
            Arc::clone(&synthetic_esc_until_us),
            Arc::clone(&armed),
            Arc::clone(&disarm_gen),
            takeover_tx.clone(),
            Arc::clone(&stop),
        );

        Ok(Self {
            inject_conn: Mutex::new(inject_conn),
            release_conn: Mutex::new(release_conn),
            held_keycodes: Mutex::new(HashSet::new()),
            held_buttons: Mutex::new(HashSet::new()),
            synthetic_until_us,
            synthetic_esc_until_us,
            armed,
            disarm_gen,
            takeover_tx,
            stop,
            monitor_thread,
            clock,
        })
    }

    pub fn set_takeover_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::Release);
        if !armed {
            self.disarm_gen.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn mark_synthetic_window(&self, duration_us: u64) {
        let until = self.clock.now_us().saturating_add(duration_us);
        self.synthetic_until_us.store(until, Ordering::Release);
    }

    pub fn inject(&self, cmd: InputCommand) -> InputOutcome {
        let Ok(conn) = self.inject_conn.lock() else {
            return InputOutcome::Rejected {
                reason: "X11 input connection lock poisoned".to_string(),
            };
        };
        let screen = match conn.setup().roots.first() {
            Some(s) => s,
            None => {
                return InputOutcome::Rejected {
                    reason: "missing X11 root screen".to_string(),
                };
            }
        };
        let root = screen.root;
        let vt = cmd.transform.unwrap_or_else(|| ViewportTransform {
            monitor_id: "x11-root".to_string(),
            virtual_x: 0,
            virtual_y: 0,
            width: u32::from(screen.width_in_pixels),
            height: u32::from(screen.height_in_pixels),
            scale_factor: 1.0,
        });

        let to_screen_xy = |target: &Target| -> Result<(i16, i16), InputOutcome> {
            match target {
                Target::Point(pt) => {
                    let (px, py) = vt.project_physical_point(*pt);
                    Ok((
                        i16::try_from(px).unwrap_or(0),
                        i16::try_from(py).unwrap_or(0),
                    ))
                }
                Target::Query(_) | Target::Node(_) => Err(InputOutcome::Rejected {
                    reason: "X11 backend requires resolved normalized point coordinates"
                        .to_string(),
                }),
            }
        };

        self.mark_synthetic_window(45_000);

        match &cmd.action {
            Action::Move { target } => {
                let (x, y) = match to_screen_xy(target) {
                    Ok(xy) => xy,
                    Err(e) => return e,
                };
                if let Err(e) = xtest_motion(&conn, root, x, y) {
                    return InputOutcome::Rejected { reason: e };
                }
            }
            Action::Click {
                target,
                button,
                count,
            } => {
                let (x, y) = match to_screen_xy(target) {
                    Ok(xy) => xy,
                    Err(e) => return e,
                };
                let btn = x11_button(*button);
                if let Err(e) = xtest_motion(&conn, root, x, y) {
                    return InputOutcome::Rejected { reason: e };
                }
                for _ in 0..(*count).max(1) {
                    if let Err(e) = xtest_button(&conn, root, btn, true)
                        .and_then(|()| xtest_button(&conn, root, btn, false))
                    {
                        return InputOutcome::Rejected { reason: e };
                    }
                }
            }
            Action::Drag { from, to } => {
                let (x0, y0) = match to_screen_xy(from) {
                    Ok(xy) => xy,
                    Err(e) => return e,
                };
                let (x1, y1) = match to_screen_xy(to) {
                    Ok(xy) => xy,
                    Err(e) => return e,
                };
                if let Err(e) = xtest_motion(&conn, root, x0, y0) {
                    return InputOutcome::Rejected { reason: e };
                }
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.insert(1);
                }
                if let Err(e) = xtest_button(&conn, root, 1, true)
                    .and_then(|()| xtest_motion(&conn, root, x1, y1))
                    .and_then(|()| xtest_button(&conn, root, 1, false))
                {
                    return InputOutcome::Rejected { reason: e };
                }
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.remove(&1);
                }
            }
            Action::Scroll { target, delta } => {
                let (x, y) = match to_screen_xy(target) {
                    Ok(xy) => xy,
                    Err(e) => return e,
                };
                if let Err(e) = xtest_motion(&conn, root, x, y) {
                    return InputOutcome::Rejected { reason: e };
                }
                let btn = if *delta < 0 { 4 } else { 5 };
                for _ in 0..delta.unsigned_abs().min(20) {
                    if let Err(e) = xtest_button(&conn, root, btn, true)
                        .and_then(|()| xtest_button(&conn, root, btn, false))
                    {
                        return InputOutcome::Rejected { reason: e };
                    }
                }
            }
            Action::Key { chord } => {
                let keycodes = match resolve_chord_keycodes(&conn, chord) {
                    Ok(codes) => codes,
                    Err(reason) => return InputOutcome::Rejected { reason },
                };
                if lookup_keycode(&conn, 0xFF1B).is_some_and(|esc| keycodes.contains(&esc)) {
                    self.synthetic_esc_until_us.store(
                        self.clock.now_us().saturating_add(45_000),
                        Ordering::Release,
                    );
                }
                for &kc in &keycodes {
                    if let Ok(mut held) = self.held_keycodes.lock() {
                        held.insert(kc);
                    }
                    if let Err(e) = xtest_key(&conn, root, kc, true) {
                        return InputOutcome::Rejected { reason: e };
                    }
                }
                for &kc in keycodes.iter().rev() {
                    let _ = xtest_key(&conn, root, kc, false);
                    if let Ok(mut held) = self.held_keycodes.lock() {
                        held.remove(&kc);
                    }
                }
            }
            Action::Text { value } => {
                if let Err(e) = xtest_type_text(&conn, root, value) {
                    return InputOutcome::Rejected { reason: e };
                }
            }
            Action::Hold { inputs, .. } => match inputs {
                HoldInputs::Keys { keys, modifier } => {
                    let mut chord = Vec::new();
                    if let Some(m) = modifier {
                        chord.push(m.clone());
                    }
                    chord.extend(keys.iter().cloned());
                    let keycodes = match resolve_chord_keycodes(&conn, &chord) {
                        Ok(codes) => codes,
                        Err(reason) => return InputOutcome::Rejected { reason },
                    };
                    if lookup_keycode(&conn, 0xFF1B).is_some_and(|esc| keycodes.contains(&esc)) {
                        self.synthetic_esc_until_us.store(
                            self.clock.now_us().saturating_add(45_000),
                            Ordering::Release,
                        );
                    }
                    for kc in keycodes {
                        if let Ok(mut held) = self.held_keycodes.lock() {
                            held.insert(kc);
                        }
                        if let Err(e) = xtest_key(&conn, root, kc, true) {
                            return InputOutcome::Rejected { reason: e };
                        }
                    }
                }
                HoldInputs::Button { button, anchor } => {
                    let (px, py) = vt.project_physical_point(*anchor);
                    let _ = xtest_motion(
                        &conn,
                        root,
                        i16::try_from(px).unwrap_or(0),
                        i16::try_from(py).unwrap_or(0),
                    );
                    let btn = x11_button(*button);
                    if let Ok(mut held) = self.held_buttons.lock() {
                        held.insert(btn);
                    }
                    if let Err(e) = xtest_button(&conn, root, btn, true) {
                        return InputOutcome::Rejected { reason: e };
                    }
                }
            },
            Action::Release | Action::ReleaseAll => {
                drop(conn);
                let rel = if matches!(cmd.action, Action::Release) {
                    self.release_owned_holds()
                } else {
                    self.emergency_release()
                };
                return rel.into_input_outcome();
            }
            Action::Wait { duration } => {
                std::thread::sleep(*duration);
            }
            Action::Inspect { .. } | Action::Annotate { .. } => {}
        }

        let _ = conn.flush();
        InputOutcome::Applied {
            partial_count: None,
        }
    }

    fn release_inputs(&self, sweep_modifiers: bool) -> ReleaseOutcome {
        let started = Instant::now();
        let conn_guard = self.release_conn.lock();
        let Ok(conn) = conn_guard else {
            return ReleaseOutcome {
                held_after: 1,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                error: Some("release connection lock poisoned".to_string()),
            };
        };
        let Some(root) = conn.setup().roots.first().map(|s| s.root) else {
            return ReleaseOutcome {
                held_after: 1,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                error: Some("missing X11 root window".to_string()),
            };
        };

        self.mark_synthetic_window(30_000);
        if let Ok(mut btns) = self.held_buttons.lock() {
            for btn in btns.drain() {
                let _ = xtest_button(&conn, root, btn, false);
            }
        }
        if let Ok(mut keys) = self.held_keycodes.lock() {
            for kc in keys.drain() {
                let _ = xtest_key(&conn, root, kc, false);
            }
        }
        if sweep_modifiers {
            // Defensive release of common modifier keycodes if held.
            for sym in [0xFFE1u32, 0xFFE2, 0xFFE3, 0xFFE4, 0xFFE9, 0xFFEA, 0xFFEB] {
                if let Some(kc) = lookup_keycode(&conn, sym) {
                    let _ = xtest_key(&conn, root, kc, false);
                }
            }
        }
        let flush_err = conn.flush().err().map(|e| e.to_string());
        ReleaseOutcome {
            held_after: 0,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            error: flush_err,
        }
    }

    pub fn release_owned_holds(&self) -> ReleaseOutcome {
        self.release_inputs(false)
    }

    /// Releases every synthetically held key and mouse button over an independent X11
    /// connection — never waits on capture, AX, or UI locks (`B1 <= 100 ms & held_after = 0`).
    pub fn emergency_release(&self) -> ReleaseOutcome {
        self.release_inputs(true)
    }

    pub fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.takeover_tx.subscribe()
    }
}

impl Drop for X11Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.monitor_thread.take() {
            let _ = h.join();
        }
    }
}

fn spawn_xinput_monitor(
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    synthetic_esc_until_us: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    disarm_gen: Arc<AtomicU64>,
    tx: TakeoverSender,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    let _ = conn.xinput_xi_query_version(2, 0).ok()?.reply().ok()?;
    let masks = [xinput::EventMask {
        deviceid: xinput::Device::ALL_MASTER.into(),
        mask: vec![
            xinput::XIEventMask::RAW_KEY_PRESS
                | xinput::XIEventMask::RAW_BUTTON_PRESS
                | xinput::XIEventMask::RAW_MOTION,
        ],
    }];
    let esc_keycode = lookup_keycode(&conn, 0xFF1B);
    conn.xinput_xi_select_events(root, &masks).ok()?;
    conn.flush().ok()?;

    thread::Builder::new()
        .name("deskdive-x11-takeover".to_string())
        .spawn(move || {
            let mut filter = TakeoverDeadbandFilter::new(12);
            let mut seen_disarm_gen = disarm_gen.load(Ordering::Acquire);
            let query_ptr = || {
                conn.query_pointer(root)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| (i32::from(r.root_x), i32::from(r.root_y)))
            };
            while !stop.load(Ordering::Acquire) {
                let is_armed = armed.load(Ordering::Acquire);
                let cur_gen = disarm_gen.load(Ordering::Acquire);
                if cur_gen != seen_disarm_gen {
                    seen_disarm_gen = cur_gen;
                    filter.reset();
                }
                match conn.poll_for_event() {
                    Ok(Some(ev)) => {
                        let now = clock.now_us();
                        let is_synthetic = now <= synthetic_until_us.load(Ordering::Acquire);
                        let source = match ev {
                            Event::XinputRawKeyPress(kp) => {
                                let is_esc =
                                    esc_keycode.is_some_and(|kc| kp.detail == u32::from(kc));
                                if is_esc {
                                    let synth_esc =
                                        now <= synthetic_esc_until_us.load(Ordering::Acquire);
                                    if !synth_esc && filter.on_escape_press(now) {
                                        Some(TakeoverSource::Hotkey)
                                    } else if !is_armed {
                                        filter.reset();
                                        None
                                    } else {
                                        (!synth_esc).then_some(TakeoverSource::Keyboard)
                                    }
                                } else if !is_armed {
                                    filter.reset();
                                    None
                                } else {
                                    (!is_synthetic).then_some(TakeoverSource::Keyboard)
                                }
                            }
                            Event::XinputRawMotion(_) => {
                                if !is_armed {
                                    filter.reset();
                                    None
                                } else if let Some((rx, ry)) = query_ptr() {
                                    if is_synthetic {
                                        filter.reseed_abs_origin(rx, ry);
                                        None
                                    } else {
                                        filter
                                            .on_abs_position(rx, ry)
                                            .then_some(TakeoverSource::Mouse)
                                    }
                                } else {
                                    None
                                }
                            }
                            Event::XinputRawButtonPress(_) => {
                                if !is_armed {
                                    filter.reset();
                                    None
                                } else {
                                    (!is_synthetic).then_some(TakeoverSource::Mouse)
                                }
                            }
                            _ => None,
                        };
                        if let Some(source) = source {
                            let _ = tx.send(TakeoverEvent {
                                mono_us: now,
                                source,
                            });
                        }
                    }
                    Ok(None) => {
                        if !is_armed {
                            filter.reset();
                        } else if clock.now_us() <= synthetic_until_us.load(Ordering::Acquire)
                            && let Some((rx, ry)) = query_ptr()
                        {
                            filter.reseed_abs_origin(rx, ry);
                        }
                        thread::sleep(Duration::from_millis(8));
                    }
                    Err(_) => break,
                }
            }
        })
        .ok()
}

fn x11_button(btn: MouseButton) -> u8 {
    match btn {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
    }
}

fn xtest_motion(conn: &RustConnection, root: xproto::Window, x: i16, y: i16) -> Result<(), String> {
    conn.xtest_fake_input(xproto::MOTION_NOTIFY_EVENT, 0, 0, root, x, y, 0)
        .map_err(|e| format!("xtest motion: {e}"))?;
    Ok(())
}

fn xtest_button(
    conn: &RustConnection,
    root: xproto::Window,
    button: u8,
    press: bool,
) -> Result<(), String> {
    let ev_type = if press {
        xproto::BUTTON_PRESS_EVENT
    } else {
        xproto::BUTTON_RELEASE_EVENT
    };
    conn.xtest_fake_input(ev_type, button, 0, root, 0, 0, 0)
        .map_err(|e| format!("xtest button: {e}"))?;
    Ok(())
}

fn xtest_key(
    conn: &RustConnection,
    root: xproto::Window,
    keycode: u8,
    press: bool,
) -> Result<(), String> {
    let ev_type = if press {
        xproto::KEY_PRESS_EVENT
    } else {
        xproto::KEY_RELEASE_EVENT
    };
    conn.xtest_fake_input(ev_type, keycode, 0, root, 0, 0, 0)
        .map_err(|e| format!("xtest key: {e}"))?;
    Ok(())
}

/// Resolves the whole chord before anything is pressed: a chord without one of its keys is a
/// different shortcut.
fn resolve_chord_keycodes(conn: &RustConnection, chord: &[String]) -> Result<Vec<u8>, String> {
    if chord.is_empty() {
        return Err("empty X11 key chord".to_string());
    }
    chord
        .iter()
        .map(|name| {
            key_name_to_keysym(name)
                .and_then(|sym| lookup_keycode(conn, sym))
                .ok_or_else(|| format!("unmapped X11 key '{name}' in chord {chord:?}"))
        })
        .collect()
}

fn xtest_type_text(conn: &RustConnection, root: xproto::Window, text: &str) -> Result<(), String> {
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    let count = max_kc.saturating_sub(min_kc).saturating_add(1);
    let mapping = conn
        .get_keyboard_mapping(min_kc, count)
        .map_err(|e| format!("get_keyboard_mapping: {e}"))?
        .reply()
        .map_err(|e| format!("get_keyboard_mapping reply: {e}"))?;
    let syms_per = mapping.keysyms_per_keycode as usize;
    if syms_per == 0 {
        return Ok(());
    }
    let shift_kc = lookup_keycode(conn, 0xFFE1);

    // Resolve the whole text before typing: a character without a key must be reported, not
    // dropped from the middle of a word.
    let mut keys: Vec<(u8, bool)> = Vec::new();
    let mut missing: Vec<char> = Vec::new();
    for ch in text.chars() {
        let sym = char_to_keysym(ch);
        let mut found: Option<(u8, bool)> = None;
        for (idx, chunk) in mapping.keysyms.chunks_exact(syms_per).enumerate() {
            let kc = min_kc.saturating_add(idx as u8);
            if chunk[0] == sym {
                found = Some((kc, false));
                break;
            }
            if syms_per > 1 && chunk[1] == sym {
                found = Some((kc, true));
                break;
            }
        }
        match found {
            Some(key) => keys.push(key),
            None if !missing.contains(&ch) => missing.push(ch),
            None => {}
        }
    }
    if !missing.is_empty() {
        let shown: String = missing.iter().take(20).collect();
        return Err(format!(
            "nothing typed: the X11 keyboard layout has no key for {} character(s): {shown:?}",
            missing.len()
        ));
    }

    for (kc, need_shift) in keys {
        if need_shift && let Some(skc) = shift_kc {
            xtest_key(conn, root, skc, true)?;
        }
        xtest_key(conn, root, kc, true)?;
        xtest_key(conn, root, kc, false)?;
        if need_shift && let Some(skc) = shift_kc {
            xtest_key(conn, root, skc, false)?;
        }
    }
    Ok(())
}

fn lookup_keycode(conn: &RustConnection, keysym: u32) -> Option<u8> {
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    let count = max_kc.saturating_sub(min_kc).saturating_add(1);
    let mapping = conn
        .get_keyboard_mapping(min_kc, count)
        .ok()?
        .reply()
        .ok()?;
    let syms_per = mapping.keysyms_per_keycode as usize;
    if syms_per == 0 {
        return None;
    }
    for (idx, chunk) in mapping.keysyms.chunks_exact(syms_per).enumerate() {
        if chunk.first().copied() == Some(keysym) {
            return Some(min_kc.saturating_add(idx as u8));
        }
    }
    None
}

fn char_to_keysym(ch: char) -> u32 {
    match ch {
        '\n' | '\r' => 0xFF0D,
        '\t' => 0xFF09,
        // ASCII and Latin-1 characters have their own keysyms, equal to the character code.
        ' '..='~' | '\u{A0}'..='\u{FF}' => ch as u32,
        c => 0x0100_0000 | (c as u32),
    }
}

fn key_name_to_keysym(name: &str) -> Option<u32> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "enter" | "return" => Some(0xFF0D),
        "tab" => Some(0xFF09),
        "esc" | "escape" => Some(0xFF1B),
        "backspace" => Some(0xFF08),
        "delete" | "del" => Some(0xFFFF),
        "space" => Some(0x0020),
        "left" => Some(0xFF51),
        "up" => Some(0xFF52),
        "right" => Some(0xFF53),
        "down" => Some(0xFF54),
        "home" => Some(0xFF50),
        "end" => Some(0xFF57),
        "pageup" | "page_up" => Some(0xFF55),
        "pagedown" | "page_down" => Some(0xFF56),
        "shift" | "lshift" => Some(0xFFE1),
        "ctrl" | "control" | "lctrl" => Some(0xFFE3),
        "alt" | "lalt" => Some(0xFFE9),
        "super" | "meta" | "win" => Some(0xFFEB),
        "f1" => Some(0xFFBE),
        "f2" => Some(0xFFBF),
        "f3" => Some(0xFFC0),
        "f4" => Some(0xFFC1),
        "f5" => Some(0xFFC2),
        "f6" => Some(0xFFC3),
        "f7" => Some(0xFFC4),
        "f8" => Some(0xFFC5),
        "f9" => Some(0xFFC6),
        "f10" => Some(0xFFC7),
        "f11" => Some(0xFFC8),
        "f12" => Some(0xFFC9),
        s if s.chars().count() == 1 => s.chars().next().map(char_to_keysym),
        _ => None,
    }
}

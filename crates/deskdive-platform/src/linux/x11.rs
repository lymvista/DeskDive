//! Linux X11 backend (`x11rb 0.14.0`):
//! - Capture: `shm::get_image` (with `xproto::get_image` fallback) wrapped in monotonic pre/post
//!   bracket timestamps (`PositionSource::Estimated`), RandR monitor enumeration, `_NET_ACTIVE_WINDOW`.
//! - Input: `xtest` tagged synthetic injection + lock-independent `emergency_release` over a dedicated
//!   X11 connection (zero shared lock with capture, AX, or UI).
//! - Takeover: `xinput` `XIAllMasterDevices` `RawKeyPress`/`RawButtonPress`/`RawMotion` listener thread
//!   filtering out our own synthetic XTest actions (`B1 <= 100 ms & held_after = 0`).

use crate::keys::{Plan, char_to_keysym, keysym, plan, x11_button};
use crate::takeover::{APPLIED, Holds, Press, Takeover, TakeoverGate, dispatch};
use crate::vision::{RawFrame, RawPixelFormat};
use deskdive_core::{
    ActiveWindowInfo, CaptureRequest, CaptureTimestamp, DesktopInput, EscapeEvent,
    HOT_MAX_RAW_BYTES, InputCommand, InputOutcome, PixelRect, PositionSource, ReleaseOutcome,
    SemanticAction, SessionClock, TakeoverReceiver, ViewportTransform,
};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::Ordering;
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
    hud_atom: Option<xproto::Atom>,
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
        let hud_atom = intern_atom(&conn, crate::overlay::X11_HUD_ATOM_NAME);
        Ok(Self {
            conn,
            screen_num,
            has_shm,
            shm: None,
            hud_atom,
        })
    }
}

struct HudHideGuard<'a> {
    conn: &'a RustConnection,
    hidden: Vec<xproto::Window>,
}

impl<'a> HudHideGuard<'a> {
    fn acquire(conn: &'a RustConnection, root: xproto::Window, atom: Option<xproto::Atom>) -> Self {
        let Some(hud_atom) = atom else {
            return Self {
                conn,
                hidden: Vec::new(),
            };
        };
        let mut hidden = Vec::new();
        if let Ok(cookie) = conn.query_tree(root)
            && let Ok(tree) = cookie.reply()
        {
            for win in tree.children {
                let marked = window_property(conn, win, hud_atom)
                    .and_then(|p| p.value32().and_then(|mut it| it.next()))
                    == Some(1);
                if marked
                    && conn
                        .get_window_attributes(win)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .is_some_and(|a| a.map_state == xproto::MapState::VIEWABLE)
                    && conn.unmap_window(win).is_ok()
                {
                    hidden.push(win);
                }
            }
        }
        if !hidden.is_empty() {
            let _ = conn.get_input_focus().ok().and_then(|c| c.reply().ok());
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        Self { conn, hidden }
    }
}

impl Drop for HudHideGuard<'_> {
    fn drop(&mut self) {
        if self.hidden.is_empty() {
            return;
        }
        for &win in &self.hidden {
            let _ = self.conn.map_window(win);
        }
        let _ = self.conn.flush();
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

    pub(crate) fn active_window_with_pid(&self) -> Option<(ActiveWindowInfo, Option<u32>)> {
        let guard = self.state.lock().ok()?;
        let root = guard.conn.setup().roots.get(guard.screen_num)?.root;
        let win = active_window(
            &guard.conn,
            root,
            intern_atom(&guard.conn, b"_NET_ACTIVE_WINDOW")?,
        )?;
        let info = query_active_window_for(&guard.conn, root, win)?;
        let pid = window_pid(&guard.conn, win);
        Some((info, pid))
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

        let transform = resolve_monitor_transform(
            &guard.conn,
            root,
            root_w,
            root_h,
            req.monitor_id.as_deref(),
        )?;
        let cap_x = i16::try_from(transform.virtual_x).unwrap_or(0);
        let cap_y = i16::try_from(transform.virtual_y).unwrap_or(0);
        let cap_w = u16::try_from(transform.width.min(u32::from(u16::MAX))).unwrap_or(1920);
        let cap_h = u16::try_from(transform.height.min(u32::from(u16::MAX))).unwrap_or(1080);

        let stride_bytes = usize::from(cap_w) * 4;
        let needed_bytes = stride_bytes
            .checked_mul(usize::from(cap_h))
            .filter(|&n| n <= HOT_MAX_RAW_BYTES)
            .ok_or("X11 capture exceeds the raw frame byte limit")?;
        let active_window = query_active_window(&guard.conn, root);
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
        // Unmap any live DeskDive HUD windows across processes for the capture instant only.
        let _hud_hide = HudHideGuard::acquire(&guard.conn, root, guard.hud_atom);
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
            stride_bytes,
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
) -> Result<ViewportTransform, String> {
    let mut primary: Option<ViewportTransform> = None;

    if let Ok(cookie) = conn.randr_get_monitors(root, true)
        && let Ok(reply) = cookie.reply()
    {
        for mon in &reply.monitors {
            if mon.width == 0 || mon.height == 0 {
                continue;
            }
            let Ok(cookie) = conn.get_atom_name(mon.name) else {
                continue;
            };
            let Ok(name_reply) = cookie.reply() else {
                continue;
            };
            let vt = ViewportTransform {
                monitor_id: String::from_utf8_lossy(&name_reply.name).into_owned(),
                virtual_x: i32::from(mon.x),
                virtual_y: i32::from(mon.y),
                width: u32::from(mon.width),
                height: u32::from(mon.height),
                scale_factor: 1.0,
            };
            if let Some(req_id) = requested_monitor
                && vt.monitor_id.eq_ignore_ascii_case(req_id)
            {
                return Ok(vt);
            }
            if mon.primary || primary.is_none() {
                primary = Some(vt);
            }
        }
        if requested_monitor.is_none()
            && let Some(vt) = primary.clone()
        {
            return Ok(vt);
        }
    }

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
                let vt = ViewportTransform {
                    monitor_id: String::from_utf8_lossy(&out_info.name).into_owned(),
                    virtual_x: i32::from(crtc.x),
                    virtual_y: i32::from(crtc.y),
                    width: u32::from(crtc.width),
                    height: u32::from(crtc.height),
                    scale_factor: 1.0,
                };
                if let Some(req_id) = requested_monitor
                    && vt.monitor_id.eq_ignore_ascii_case(req_id)
                {
                    return Ok(vt);
                }
                if primary_out == Some(output) || primary.is_none() {
                    primary = Some(vt);
                }
            }
        }
    }

    if let Some(req_id) = requested_monitor {
        return Err(format!("monitor `{req_id}` not found"));
    }
    Ok(primary.unwrap_or_else(|| ViewportTransform {
        monitor_id: "x11-root".into(),
        virtual_x: 0,
        virtual_y: 0,
        width: root_w.max(1),
        height: root_h.max(1),
        scale_factor: 1.0,
    }))
}

fn intern_atom(conn: &RustConnection, name: &[u8]) -> Option<xproto::Atom> {
    conn.intern_atom(false, name)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.atom)
        .filter(|&a| a != 0)
}

fn window_property(conn: &RustConnection, win: u32, atom: u32) -> Option<xproto::GetPropertyReply> {
    conn.get_property(false, win, atom, xproto::AtomEnum::ANY, 0, 4096)
        .ok()?
        .reply()
        .ok()
}

fn window_title(conn: &RustConnection, win: u32) -> Option<String> {
    [
        intern_atom(conn, b"_NET_WM_NAME"),
        Some(xproto::AtomEnum::WM_NAME.into()),
    ]
    .into_iter()
    .flatten()
    .find_map(|atom| {
        let prop = window_property(conn, win, atom)?;
        let title = String::from_utf8_lossy(&prop.value).trim().to_owned();
        (!title.is_empty()).then_some(title)
    })
}

fn active_window(conn: &RustConnection, root: u32, atom: u32) -> Option<u32> {
    window_property(conn, root, atom)?
        .value32()?
        .next()
        .filter(|&w| w != 0)
}

fn window_pid(conn: &RustConnection, win: u32) -> Option<u32> {
    let atom = intern_atom(conn, b"_NET_WM_PID")?;
    window_property(conn, win, atom)?
        .value32()?
        .next()
        .filter(|&p| p != 0)
}

fn query_active_window(conn: &RustConnection, root: u32) -> Option<ActiveWindowInfo> {
    let win = active_window(conn, root, intern_atom(conn, b"_NET_ACTIVE_WINDOW")?)?;
    query_active_window_for(conn, root, win)
}

fn query_active_window_for(conn: &RustConnection, root: u32, win: u32) -> Option<ActiveWindowInfo> {
    let app_id = window_property(conn, win, xproto::AtomEnum::WM_CLASS.into()).and_then(|r| {
        r.value
            .rsplit(|&b| b == 0)
            .filter_map(|s| std::str::from_utf8(s).ok())
            .find(|s| !s.is_empty())
            .map(str::to_owned)
    });
    let bounds = conn
        .get_geometry(win)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|geom| {
            let tr = conn
                .translate_coordinates(win, root, 0, 0)
                .ok()?
                .reply()
                .ok()?;
            Some(PixelRect {
                x: tr.dst_x.into(),
                y: tr.dst_y.into(),
                width: geom.width.into(),
                height: geom.height.into(),
            })
        });
    Some(ActiveWindowInfo {
        app_id,
        title: window_title(conn, win),
        surface_id: Some(format!("x11:{win:#x}")),
        bounds,
    })
}

fn focus_window(target: &str) -> Result<InputOutcome, String> {
    use xproto::{ClientMessageEvent, EventMask, InputFocus};
    let (conn, screen) = RustConnection::connect(None).map_err(|e| e.to_string())?;
    let root = conn.setup().roots[screen].root;
    let atom = |name| intern_atom(&conn, name).ok_or("X11 window manager atom unavailable");
    let clients = window_property(&conn, root, atom(b"_NET_CLIENT_LIST")?)
        .ok_or("X11 client list unavailable")?;
    let target = target.to_lowercase();
    let win = clients
        .value32()
        .ok_or("invalid X11 client list")?
        .find(|&win| window_title(&conn, win).is_some_and(|s| s.to_lowercase().contains(&target)))
        .ok_or("no matching X11 window")?;
    let active = atom(b"_NET_ACTIVE_WINDOW")?;
    let event = ClientMessageEvent::new(32, win, active, [2, x11rb::CURRENT_TIME, 0, 0, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .map_err(|e| e.to_string())?
    .check()
    .map_err(|e| e.to_string())?;
    // A WM may still be mapping the target. Its active-window property is authoritative.
    let _ = conn
        .set_input_focus(InputFocus::PARENT, win, x11rb::CURRENT_TIME)
        .map_err(|e| e.to_string())?
        .check();
    conn.flush().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        if active_window(&conn, root, active) == Some(win) {
            return Ok(APPLIED);
        }
        if Instant::now() >= deadline {
            return Ok(InputOutcome::Uncertain {
                reason: "X11 activation unconfirmed".into(),
            });
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Lock-independent X11 input injector + `xinput` physical takeover monitor.
/// `inject` and `emergency_release` own separate X11 connections and NEVER share locks
/// with capture, AX, or UI.
pub struct X11Input {
    inject_conn: Mutex<RustConnection>,
    release_conn: Mutex<RustConnection>,
    held: Holds<Press<u8, u8>>,
    monitor: Arc<Takeover>,
    monitor_thread: Option<JoinHandle<()>>,
}

impl X11Input {
    pub fn new(clock: SessionClock) -> Result<Self, String> {
        let connect = || {
            RustConnection::connect(None)
                .map(|(c, _)| Mutex::new(c))
                .map_err(|e| format!("X11 input connect: {e}"))
        };
        let monitor = Takeover::new(clock);
        Ok(Self {
            inject_conn: connect()?,
            release_conn: connect()?,
            held: Holds::default(),
            monitor_thread: spawn_xinput_monitor(monitor.clone()),
            monitor,
        })
    }

    fn submit(&self, cmd: InputCommand) -> Result<InputOutcome, String> {
        let conn = self
            .inject_conn
            .lock()
            .map_err(|_| "X11 input connection lock poisoned")?;
        let screen = conn
            .setup()
            .roots
            .first()
            .ok_or("missing X11 root screen")?;
        let root = screen.root;
        let vt = cmd.transform.unwrap_or_else(|| ViewportTransform {
            monitor_id: "x11-root".into(),
            virtual_x: 0,
            virtual_y: 0,
            width: screen.width_in_pixels.into(),
            height: screen.height_in_pixels.into(),
            scale_factor: 1.0,
        });
        let project = |pt| {
            let (x, y) = vt.checked_project_physical_point(pt)?;
            if !(0..i32::from(screen.width_in_pixels)).contains(&x)
                || !(0..i32::from(screen.height_in_pixels)).contains(&y)
            {
                return None;
            }
            Some((i16::try_from(x).ok()?, i16::try_from(y).ok()?))
        };
        let action = plan(&cmd.action, project, |name| {
            lookup_keycode(&conn, keysym(name)?)
        })?;
        let motion = |(x, y)| xtest_motion(&conn, root, x, y);
        let button = |btn, down| {
            if down {
                let pointer = conn
                    .query_pointer(root)
                    .map_err(|e| e.to_string())?
                    .reply()
                    .map_err(|e| e.to_string())?;
                if u16::from(pointer.mask) & (1u16 << (7 + btn)) != 0 {
                    return Err("X11 button already held".into());
                }
            }
            self.edge(&conn, root, Press::Button(btn), down)
        };
        self.monitor.synthetic.arm(self.monitor.clock.now_us());
        match action {
            Plan::Move(p) => motion(p)?,
            Plan::Click(p, b, n) => {
                motion(p)?;
                for _ in 0..n {
                    button(x11_button(b), true)?;
                    button(x11_button(b), false)?;
                }
            }
            Plan::Drag(from, to) => {
                motion(from)?;
                button(1, true)?;
                let moved = motion(to);
                button(1, false)?;
                moved?;
            }
            Plan::Scroll(p, delta) => {
                motion(p)?;
                let btn = if delta < 0 { 4 } else { 5 };
                for _ in 0..delta.unsigned_abs().min(20) {
                    button(btn, true)?;
                    button(btn, false)?;
                }
            }
            Plan::Keys(codes, hold) => self.chord(&conn, root, &codes, hold)?,
            Plan::Text(text) => {
                return xtest_type_text(&conn, text, |codes| self.chord(&conn, root, codes, false));
            }
            Plan::Hold(b, p) => {
                motion(p)?;
                button(x11_button(b), true)?;
            }
        }
        Ok(APPLIED)
    }

    fn edge(
        &self,
        conn: &RustConnection,
        root: u32,
        input: Press<u8, u8>,
        down: bool,
    ) -> Result<(), String> {
        self.held
            .edge(input, down, |press| xtest_edge(conn, root, input, press))
    }

    fn chord(
        &self,
        conn: &RustConnection,
        root: u32,
        codes: &[u8],
        hold: bool,
    ) -> Result<(), String> {
        // An existing physical modifier can participate without becoming our property.
        let mut keys = pressed_keys(conn)?;
        let mut owned = Vec::new();
        for &code in codes {
            let byte = &mut keys[usize::from(code / 8)];
            let bit = 1 << (code % 8);
            if *byte & bit == 0 {
                self.edge(conn, root, Press::Key(code), true)?;
                *byte |= bit;
                owned.push(code);
            }
        }
        if !hold {
            for code in owned.into_iter().rev() {
                self.edge(conn, root, Press::Key(code), false)?;
            }
        }
        Ok(())
    }
}

impl DesktopInput for X11Input {
    fn execute_semantic(&self, action: &SemanticAction) -> InputOutcome {
        crate::semantic(self, &self.monitor, action, focus_window, |text| {
            crate::copy_verified(
                text,
                ("xclip", &["-selection", "clipboard"]),
                ("xclip", &["-o", "-selection", "clipboard"]),
            )?;
            Ok(None)
        })
    }

    fn inject(&self, cmd: InputCommand) -> InputOutcome {
        dispatch(self, cmd, |cmd| self.submit(cmd))
    }

    fn emergency_release(&self) -> ReleaseOutcome {
        self.monitor.interrupts.fetch_add(1, Ordering::AcqRel);
        let started = Instant::now();
        let conn = self
            .release_conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.monitor.synthetic.arm(self.monitor.clock.now_us());
        self.held.release(started, |input| {
            let root = conn.setup().roots.first().ok_or("missing X11 root")?.root;
            xtest_edge(&conn, root, input, false)
        })
    }

    fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.monitor.tx.subscribe()
    }
    fn set_takeover_armed(&self, armed: bool) {
        self.monitor.arm(armed);
    }
}

impl Drop for X11Input {
    fn drop(&mut self) {
        self.monitor.stop.store(true, Ordering::Release);
        if let Some(h) = self.monitor_thread.take() {
            let _ = h.join();
        }
    }
}

fn spawn_xinput_monitor(monitor: Arc<Takeover>) -> Option<JoinHandle<()>> {
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen_num)?.root;
    conn.xinput_xi_query_version(2, 1).ok()?.reply().ok()?;
    let xtest = conn
        .xinput_xi_query_device(xinput::Device::ALL)
        .ok()?
        .reply()
        .ok()?
        .infos
        .into_iter()
        .filter(|dev| dev.name.windows(5).any(|s| s == b"XTEST"))
        .map(|dev| dev.deviceid)
        .collect::<Vec<_>>();
    let masks = [xinput::EventMask {
        deviceid: xinput::Device::ALL_MASTER.into(),
        mask: vec![
            xinput::XIEventMask::RAW_KEY_PRESS
                | xinput::XIEventMask::RAW_KEY_RELEASE
                | xinput::XIEventMask::RAW_BUTTON_PRESS
                | xinput::XIEventMask::RAW_MOTION,
        ],
    }];
    let escape = lookup_keycode(&conn, 0xFF1B).map(u32::from);
    conn.xinput_xi_select_events(root, &masks)
        .ok()?
        .check()
        .ok()?;
    thread::Builder::new()
        .name("deskdive-x11-takeover".into())
        .spawn(move || {
            let mut gate = TakeoverGate::new(monitor.clone(), 0);
            // Prefer the XI2 source. Only legacy servers with no source need a time window.
            let synthetic = |source| {
                xtest.contains(&source)
                    || (source == 0 && monitor.synthetic.active(monitor.clock.now_us()))
            };
            while !monitor.stop.load(Ordering::Acquire) {
                match conn.poll_for_event() {
                    Ok(Some(Event::XinputRawKeyPress(k))) if !synthetic(k.sourceid) => {
                        let repeat =
                            u32::from(k.flags) & u32::from(xinput::KeyEventFlags::KEY_REPEAT) != 0;
                        gate.key(
                            Some(k.detail) == escape,
                            if repeat {
                                EscapeEvent::Repeat
                            } else {
                                EscapeEvent::Down
                            },
                        );
                    }
                    Ok(Some(Event::XinputRawKeyRelease(k))) if !synthetic(k.sourceid) => {
                        gate.key(Some(k.detail) == escape, EscapeEvent::Up)
                    }
                    Ok(Some(Event::XinputRawButtonPress(b))) if !synthetic(b.sourceid) => {
                        gate.button()
                    }
                    Ok(Some(Event::XinputRawMotion(m))) => {
                        if let Some(p) = conn.query_pointer(root).ok().and_then(|c| c.reply().ok())
                        {
                            gate.absolute(p.root_x.into(), p.root_y.into(), synthetic(m.sourceid));
                        }
                    }
                    Ok(Some(_)) => (),
                    Ok(None) => thread::sleep(Duration::from_millis(8)),
                    Err(_) => break,
                }
            }
        })
        .ok()
}

fn xtest_motion(conn: &RustConnection, root: u32, x: i16, y: i16) -> Result<(), String> {
    conn.xtest_fake_input(xproto::MOTION_NOTIFY_EVENT, 0, 0, root, x, y, 0)
        .map_err(|e| format!("xtest motion: {e}"))?
        .check()
        .map_err(|e| format!("xtest motion: {e}"))
}

fn xtest_edge(
    conn: &RustConnection,
    root: u32,
    input: Press<u8, u8>,
    down: bool,
) -> Result<(), String> {
    let (kind, code) = match (input, down) {
        (Press::Key(k), true) => (xproto::KEY_PRESS_EVENT, k),
        (Press::Key(k), false) => (xproto::KEY_RELEASE_EVENT, k),
        (Press::Button(b), true) => (xproto::BUTTON_PRESS_EVENT, b),
        (Press::Button(b), false) => (xproto::BUTTON_RELEASE_EVENT, b),
    };
    conn.xtest_fake_input(kind, code, 0, root, 0, 0, 0)
        .map_err(|e| format!("xtest input: {e}"))?
        .check()
        .map_err(|e| format!("xtest input: {e}"))
}

fn keyboard_mapping(conn: &RustConnection) -> Result<xproto::GetKeyboardMappingReply, String> {
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    let count = max_kc.saturating_sub(min_kc).saturating_add(1);
    let mapping = conn
        .get_keyboard_mapping(min_kc, count)
        .map_err(|e| format!("get_keyboard_mapping: {e}"))?
        .reply()
        .map_err(|e| format!("get_keyboard_mapping reply: {e}"))?;
    if mapping.keysyms_per_keycode == 0 {
        return Err("empty X11 key map".into());
    }
    Ok(mapping)
}

fn pressed_keys(conn: &RustConnection) -> Result<[u8; 32], String> {
    conn.query_keymap()
        .map_err(|e| e.to_string())?
        .reply()
        .map(|reply| reply.keys)
        .map_err(|e| e.to_string())
}

fn xtest_type_text(
    conn: &RustConnection,
    text: &str,
    mut send: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<InputOutcome, String> {
    let mapping = keyboard_mapping(conn)?;
    let rows = mapping
        .keysyms
        .chunks_exact(mapping.keysyms_per_keycode.into());
    let layout = (conn.setup().min_keycode..=conn.setup().max_keycode).zip(rows);
    let mut keys: Vec<(u8, bool, bool)> = Vec::new();
    for ch in text.chars() {
        let sym = char_to_keysym(ch);
        let key = layout
            .clone()
            .find_map(|(kc, row)| {
                row.iter()
                    .take(2)
                    .position(|&s| s == sym)
                    .map(|level| (kc, level == 1, false))
            })
            .or_else(|| {
                layout.clone().find_map(|(kc, row)| {
                    (4..6)
                        .find(|&col| row.get(col) == Some(&sym))
                        .map(|col| (kc, col == 5, true))
                })
            });
        keys.push(key.ok_or("character unavailable in X11 key map")?);
    }
    let shift_kc = layout
        .clone()
        .find_map(|(kc, row)| matches!(row[0], 0xFFE1 | 0xFFE2).then_some(kc));
    let altgr_kc = layout
        .clone()
        .find_map(|(kc, row)| (row[0] == 0xFE03).then_some(kc));
    if shift_kc.is_none() && keys.iter().any(|&(_, shift, _)| shift) {
        return Err("X11 Shift unavailable".into());
    }
    if altgr_kc.is_none() && keys.iter().any(|&(_, _, altgr)| altgr) {
        return Err("X11 AltGr unavailable".into());
    }
    let keymap = pressed_keys(conn)?;
    if keys
        .iter()
        .any(|&(kc, _, _)| keymap[usize::from(kc / 8)] & (1 << (kc % 8)) != 0)
    {
        return Err("text key already physically held".into());
    }

    let expected = u32::try_from(keys.len()).map_err(|_| "X11 text too long")?;
    for (sent, (kc, need_shift, need_altgr)) in (0..expected).zip(keys) {
        let mut chord = [0u8; 3];
        let mut n = 0usize;
        if need_altgr && let Some(altgr) = altgr_kc {
            chord[n] = altgr;
            n += 1;
        }
        if need_shift && let Some(shift) = shift_kc {
            chord[n] = shift;
            n += 1;
        }
        chord[n] = kc;
        n += 1;
        if let Err(reason) = send(&chord[..n]) {
            // Even the first chord may have failed after a successful DOWN.
            return Ok(if sent == 0 {
                InputOutcome::Uncertain { reason }
            } else {
                InputOutcome::Partial {
                    submitted: sent,
                    expected,
                    reason,
                }
            });
        }
    }
    Ok(APPLIED)
}

fn lookup_keycode(conn: &RustConnection, keysym: u32) -> Option<u8> {
    let mapping = keyboard_mapping(conn).ok()?;
    let rows = mapping
        .keysyms
        .chunks_exact(mapping.keysyms_per_keycode.into());
    (conn.setup().min_keycode..=conn.setup().max_keycode)
        .zip(rows)
        .find_map(|(kc, row)| (row[0] == keysym).then_some(kc))
}

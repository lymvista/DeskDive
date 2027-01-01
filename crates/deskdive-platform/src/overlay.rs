//! Shared `tiny-skia` guidance overlay rasterizer and compile-time RGBA tray icon.
//! Eliminates runtime PNG decoding (`image`, `zune-png` forbidden).

use deskdive_core::OverlayShape;
use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

pub const TRAY_ICON_WIDTH: u32 = 32;
pub const TRAY_ICON_HEIGHT: u32 = 32;

/// Generates the 32x32 DeskDive RGBA tray icon at runtime from `tiny-skia` vector primitives
/// (zero runtime PNG decoding, ~4 KB RGBA buffer).
pub fn compile_time_tray_icon_rgba() -> Vec<u8> {
    let mut pixmap = match Pixmap::new(TRAY_ICON_WIDTH, TRAY_ICON_HEIGHT) {
        Some(p) => p,
        None => return vec![0; (TRAY_ICON_WIDTH * TRAY_ICON_HEIGHT * 4) as usize],
    };

    // Outer rounded badge
    let mut bg = Paint::default();
    bg.set_color(Color::from_rgba8(15, 23, 42, 255));
    bg.anti_alias = true;
    let mut pb = PathBuilder::new();
    pb.push_circle(16.0, 16.0, 14.5);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &bg, FillRule::Winding, Transform::identity(), None);
    }

    // Inner cyan ring
    let mut ring = Paint::default();
    ring.set_color(Color::from_rgba8(56, 189, 248, 255));
    ring.anti_alias = true;
    let mut stroke = Stroke {
        width: 2.5,
        ..Stroke::default()
    };
    stroke.line_cap = LineCap::Round;
    let mut pb = PathBuilder::new();
    pb.push_circle(16.0, 16.0, 10.5);
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &ring, &stroke, Transform::identity(), None);
    }

    // Center focus dot
    let mut dot = Paint::default();
    dot.set_color(Color::from_rgba8(125, 211, 252, 255));
    dot.anti_alias = true;
    let mut pb = PathBuilder::new();
    pb.push_circle(16.0, 16.0, 4.0);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &dot, FillRule::Winding, Transform::identity(), None);
    }

    pixmap.take()
}

/// Rasterizes `OverlayShape` items onto a transparent RGBA `Pixmap` sized `(width, height)`,
/// subtracting `(origin_x, origin_y)` from virtual-desktop `Box` bounds.
pub fn rasterize_overlay_shapes(
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    shapes: &[OverlayShape],
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;
    let w = width as f32;
    let h = height as f32;

    let mut stroke_paint = Paint::default();
    stroke_paint.set_color(Color::from_rgba8(56, 189, 248, 235));
    stroke_paint.anti_alias = true;

    let mut fill_paint = Paint::default();
    fill_paint.set_color(Color::from_rgba8(14, 165, 233, 56));
    fill_paint.anti_alias = true;

    let mut badge_paint = Paint::default();
    badge_paint.set_color(Color::from_rgba8(15, 23, 42, 220));
    badge_paint.anti_alias = true;

    let mut stroke = Stroke {
        width: 3.0,
        ..Stroke::default()
    };
    stroke.line_cap = LineCap::Round;

    for shape in shapes {
        match shape {
            OverlayShape::Circle { center, radius_px } => {
                let cx = (center.x as f32) * w;
                let cy = (center.y as f32) * h;
                let r = (*radius_px as f32).max(4.0);
                let mut pb = PathBuilder::new();
                pb.push_circle(cx, cy, r);
                if let Some(path) = pb.finish() {
                    pixmap.fill_path(
                        &path,
                        &fill_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::Box { bounds } => {
                if let Some(rect) = Rect::from_xywh(
                    bounds.x.saturating_sub(origin_x) as f32,
                    bounds.y.saturating_sub(origin_y) as f32,
                    bounds.width.max(1) as f32,
                    bounds.height.max(1) as f32,
                ) {
                    let path = PathBuilder::from_rect(rect);
                    pixmap.fill_path(
                        &path,
                        &fill_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::NormalizedRect {
                top_left,
                bottom_right,
            } => {
                let x0 = (top_left.x as f32) * w;
                let y0 = (top_left.y as f32) * h;
                let rw = ((bottom_right.x - top_left.x) as f32 * w).abs().max(2.0);
                let rh = ((bottom_right.y - top_left.y) as f32 * h).abs().max(2.0);
                if let Some(rect) = Rect::from_xywh(x0, y0, rw, rh) {
                    let path = PathBuilder::from_rect(rect);
                    pixmap.fill_path(
                        &path,
                        &fill_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::Arrow { from, to } => {
                let x0 = (from.x as f32) * w;
                let y0 = (from.y as f32) * h;
                let x1 = (to.x as f32) * w;
                let y1 = (to.y as f32) * h;
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = (dx * dx + dy * dy).sqrt().max(1.0);
                let ux = dx / len;
                let uy = dy / len;
                let head = 12.0f32;
                let px = -uy;
                let py = ux;

                let mut pb = PathBuilder::new();
                pb.move_to(x0, y0);
                pb.line_to(x1, y1);
                pb.move_to(
                    x1 - ux * head + px * (head * 0.5),
                    y1 - uy * head + py * (head * 0.5),
                );
                pb.line_to(x1, y1);
                pb.line_to(
                    x1 - ux * head - px * (head * 0.5),
                    y1 - uy * head - py * (head * 0.5),
                );
                if let Some(path) = pb.finish() {
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::Label { at, text } => {
                let lx = (at.x as f32) * w;
                let ly = (at.y as f32) * h;
                let badge_w = ((text.chars().count() as f32) * 8.0 + 16.0).clamp(40.0, 320.0);
                if let Some(rect) = Rect::from_xywh(lx, ly, badge_w, 24.0) {
                    let path = PathBuilder::from_rect(rect);
                    pixmap.fill_path(
                        &path,
                        &badge_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
        }
    }

    Some(pixmap)
}

/// Platform-native window handle passed by the HUD shell to [`OverlayPresenter`].
#[derive(Clone, Copy, Debug)]
pub enum NativeOverlayTarget {
    Win32 { hwnd: isize },
    X11 { window: u32 },
    AppKit { ns_view: *mut core::ffi::c_void },
}

/// Converts premultiplied RGBA8 pixels to premultiplied BGRA8, clamping `R,G,B <= A`.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn premul_rgba_to_bgra(rgba: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = px[3];
        out.extend_from_slice(&[px[2].min(a), px[1].min(a), px[0].min(a), a]);
    }
}

#[cfg(target_os = "linux")]
struct X11OverlayState {
    conn: x11rb::rust_connection::RustConnection,
    gc: u32,
    gc_win: u32,
    last_rect: Option<(i32, i32, u32, u32)>,
}

/// Presents premultiplied RGBA8 overlay buffers onto native transparent windows.
#[derive(Default)]
pub struct OverlayPresenter {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    bgra: Vec<u8>,
    #[cfg(target_os = "linux")]
    x11: Option<X11OverlayState>,
}

#[cfg(target_os = "linux")]
impl Drop for OverlayPresenter {
    fn drop(&mut self) {
        if let Some(st) = self.x11.take()
            && st.gc != 0
        {
            let _ = x11rb::protocol::xproto::ConnectionExt::free_gc(&st.conn, st.gc);
            let _ = x11rb::connection::Connection::flush(&st.conn);
        }
    }
}

impl OverlayPresenter {
    pub fn new() -> Self {
        Self::default()
    }

    /// # Safety
    /// Any native window or view handle inside `target` must be valid and remain live
    /// for the duration of this call (and on macOS, called on the AppKit main thread).
    pub unsafe fn present(
        &mut self,
        target: NativeOverlayTarget,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        let (w, h) = (width.max(1), height.max(1));
        let expected = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "overlay dimensions overflow".to_string())?;
        if rgba.len() != expected {
            return Err(format!("overlay buffer len {} != {expected}", rgba.len()));
        }
        #[cfg(target_os = "windows")]
        match target {
            NativeOverlayTarget::Win32 { hwnd } => {
                premul_rgba_to_bgra(rgba, &mut self.bgra);
                crate::windows::win32_ffi::present_layered_bgra(hwnd, x, y, w, h, &self.bgra)
            }
            _ => Err("unsupported overlay target on Windows".into()),
        }
        #[cfg(target_os = "linux")]
        match target {
            NativeOverlayTarget::X11 { window } => self.present_x11(window, x, y, w, h, rgba),
            _ => Err("unsupported overlay target on Linux".into()),
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (x, y);
            match target {
                NativeOverlayTarget::AppKit { ns_view } => present_appkit(ns_view, w, h, rgba),
                _ => Err("unsupported overlay target on macOS".into()),
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            let _ = (target, x, y, w, h, rgba);
            Err("overlay presentation unsupported on this OS".into())
        }
    }

    /// # Safety
    /// Any native window or view handle inside `target` must be valid and remain live
    /// for the duration of this call (and on macOS, called on the AppKit main thread).
    pub unsafe fn clear(&mut self, target: NativeOverlayTarget) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        match target {
            NativeOverlayTarget::Win32 { hwnd } => {
                crate::windows::win32_ffi::hide_layered_window(hwnd)
            }
            _ => Err("unsupported overlay target on Windows".into()),
        }
        #[cfg(target_os = "linux")]
        match target {
            NativeOverlayTarget::X11 { window } => {
                if let Some(st) = self.x11.as_mut() {
                    use x11rb::protocol::xproto::ConnectionExt;
                    st.last_rect = None;
                    st.conn
                        .unmap_window(window)
                        .map_err(|e| e.to_string())?
                        .check()
                        .map_err(|e| format!("x11 unmap: {e}"))?;
                }
                Ok(())
            }
            _ => Err("unsupported overlay target on Linux".into()),
        }
        #[cfg(target_os = "macos")]
        match target {
            NativeOverlayTarget::AppKit { ns_view } => clear_appkit(ns_view),
            _ => Err("unsupported overlay target on macOS".into()),
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            let _ = target;
            Ok(())
        }
    }

    #[cfg(target_os = "linux")]
    fn present_x11(
        &mut self,
        window: u32,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        use x11rb::connection::{Connection, RequestConnection};
        use x11rb::protocol::xproto::{
            ConfigureWindowAux, ConnectionExt, CreateGCAux, ImageFormat, StackMode,
        };
        if window == 0 {
            return Err("X11 overlay window is 0".into());
        }
        if self.x11.is_none() {
            let (conn, _) = x11rb::connect(None).map_err(|e| format!("x11 overlay: {e}"))?;
            self.x11 = Some(X11OverlayState {
                conn,
                gc: 0,
                gc_win: 0,
                last_rect: None,
            });
        }
        let X11OverlayState {
            conn,
            gc,
            gc_win,
            last_rect,
        } = self.x11.as_mut().expect("x11 state");
        let geom = conn
            .get_geometry(window)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| format!("x11 geom: {e}"))?;
        let has_32 = conn
            .setup()
            .pixmap_formats
            .iter()
            .any(|f| f.depth == 32 && f.bits_per_pixel == 32);
        if geom.depth != 32 || !has_32 {
            return Err(format!(
                "X11 overlay requires 32-bit ARGB (got {})",
                geom.depth
            ));
        }
        if *gc == 0 || *gc_win != window {
            if *gc != 0 {
                let _ = conn.free_gc(*gc);
            }
            let id = conn.generate_id().map_err(|e| e.to_string())?;
            conn.create_gc(id, window, &CreateGCAux::new().graphics_exposures(0))
                .map_err(|e| e.to_string())?
                .check()
                .map_err(|e| format!("x11 create_gc: {e}"))?;
            (*gc, *gc_win, *last_rect) = (id, window, None);
        }
        let row_bytes = (w as usize) * 4;
        let max_bytes = conn
            .maximum_request_bytes()
            .saturating_sub(256)
            .min(1024 * 1024);
        if row_bytes > max_bytes {
            return Err(format!(
                "X11 overlay row ({row_bytes} B) exceeds {max_bytes} B limit"
            ));
        }
        let strip_rows = max_bytes / row_bytes;
        let width_u16 = u16::try_from(w).map_err(|_| "X11 overlay width > u16::MAX".to_string())?;
        let _ = u16::try_from(h).map_err(|_| "X11 overlay height > u16::MAX".to_string())?;
        let _ =
            i16::try_from(h.saturating_sub(1)).map_err(|_| "X11 strip y > i16::MAX".to_string())?;
        premul_rgba_to_bgra(rgba, &mut self.bgra);
        let rect = (x, y, w, h);
        if *last_rect != Some(rect) {
            let aux = ConfigureWindowAux::new()
                .x(x)
                .y(y)
                .width(w)
                .height(h)
                .stack_mode(StackMode::ABOVE);
            conn.configure_window(window, &aux)
                .map_err(|e| {
                    *last_rect = None;
                    e.to_string()
                })?
                .check()
                .map_err(|e| {
                    *last_rect = None;
                    format!("x11 configure: {e}")
                })?;
            conn.map_window(window)
                .map_err(|e| {
                    *last_rect = None;
                    e.to_string()
                })?
                .check()
                .map_err(|e| {
                    *last_rect = None;
                    format!("x11 map: {e}")
                })?;
        }
        let upload = (|| -> Result<(), String> {
            let mut cookies = Vec::new();
            let mut y_off = 0usize;
            while y_off < h as usize {
                let rows = strip_rows.min(h as usize - y_off);
                let slice = &self.bgra[y_off * row_bytes..(y_off + rows) * row_bytes];
                cookies.push(
                    conn.put_image(
                        ImageFormat::Z_PIXMAP,
                        window,
                        *gc,
                        width_u16,
                        rows as u16,
                        0,
                        y_off as i16,
                        0,
                        32,
                        slice,
                    )
                    .map_err(|e| e.to_string())?,
                );
                y_off += rows;
            }
            conn.flush().map_err(|e| e.to_string())?;
            for cookie in cookies {
                cookie.check().map_err(|e| format!("x11 put_image: {e}"))?;
            }
            Ok(())
        })();
        if let Err(err) = upload {
            *last_rect = None;
            let _ = conn.unmap_window(window);
            let _ = conn.flush();
            return Err(err);
        }
        *last_rect = Some(rect);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
#[cfg(target_arch = "aarch64")]
type ObjcBool = bool;
#[cfg(target_os = "macos")]
#[cfg(not(target_arch = "aarch64"))]
type ObjcBool = i8;

#[cfg(target_os = "macos")]
fn present_appkit(
    ns_view: *mut core::ffi::c_void,
    w: u32,
    h: u32,
    rgba: &[u8],
) -> Result<(), String> {
    if ns_view.is_null() {
        return Err("AppKit ns_view is null".into());
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataCreate(
            alloc: *const core::ffi::c_void,
            bytes: *const u8,
            len: isize,
        ) -> *mut core::ffi::c_void;
        fn CFRelease(cf: *mut core::ffi::c_void);
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDataProviderCreateWithCFData(data: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
        fn CGDataProviderRelease(provider: *mut core::ffi::c_void);
        fn CGColorSpaceCreateDeviceRGB() -> *mut core::ffi::c_void;
        fn CGColorSpaceRelease(space: *mut core::ffi::c_void);
        fn CGImageCreate(
            w: usize,
            h: usize,
            bpc: usize,
            bpp: usize,
            bpr: usize,
            space: *mut core::ffi::c_void,
            info: u32,
            provider: *mut core::ffi::c_void,
            decode: *const f64,
            interp: bool,
            intent: i32,
        ) -> *mut core::ffi::c_void;
        fn CGImageRelease(img: *mut core::ffi::c_void);
    }
    let data = unsafe { CFDataCreate(core::ptr::null(), rgba.as_ptr(), rgba.len() as isize) };
    if data.is_null() {
        return Err("CFDataCreate failed".into());
    }
    let provider = unsafe { CGDataProviderCreateWithCFData(data) };
    let space = unsafe { CGColorSpaceCreateDeviceRGB() };
    let img = if !provider.is_null() && !space.is_null() {
        unsafe {
            CGImageCreate(
                w as usize,
                h as usize,
                8,
                32,
                (w as usize) * 4,
                space,
                1,
                provider,
                core::ptr::null(),
                false,
                0,
            )
        }
    } else {
        core::ptr::null_mut()
    };
    unsafe {
        if !provider.is_null() {
            CGDataProviderRelease(provider);
        }
        if !space.is_null() {
            CGColorSpaceRelease(space);
        }
        CFRelease(data);
    }
    if img.is_null() {
        return Err("CGImageCreate failed".into());
    }
    let res = unsafe { appkit_set_layer_contents(ns_view, img, true) };
    unsafe { CGImageRelease(img) };
    res
}

#[cfg(target_os = "macos")]
fn clear_appkit(ns_view: *mut core::ffi::c_void) -> Result<(), String> {
    if ns_view.is_null() {
        return Ok(());
    }
    unsafe { appkit_set_layer_contents(ns_view, core::ptr::null_mut(), false) }
}

#[cfg(target_os = "macos")]
unsafe fn appkit_set_layer_contents(
    ns_view: *mut core::ffi::c_void,
    cg_img: *mut core::ffi::c_void,
    show: bool,
) -> Result<(), String> {
    use core::ffi::c_void;
    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const core::ffi::c_char) -> *mut c_void;
        fn objc_msgSend();
    }
    #[cfg(target_arch = "aarch64")]
    let (t, f): (ObjcBool, ObjcBool) = (true, false);
    #[cfg(not(target_arch = "aarch64"))]
    let (t, f): (ObjcBool, ObjcBool) = (1, 0);
    let send_bool = unsafe {
        core::mem::transmute::<*const (), unsafe extern "C" fn(*mut c_void, *mut c_void, ObjcBool)>(
            objc_msgSend as *const (),
        )
    };
    let send_get = unsafe {
        core::mem::transmute::<
            *const (),
            unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void,
        >(objc_msgSend as *const ())
    };
    let send_void = unsafe {
        core::mem::transmute::<*const (), unsafe extern "C" fn(*mut c_void, *mut c_void)>(
            objc_msgSend as *const (),
        )
    };
    let send_ptr = unsafe {
        core::mem::transmute::<*const (), unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)>(
            objc_msgSend as *const (),
        )
    };
    unsafe {
        send_bool(ns_view, sel_registerName(c"setWantsLayer:".as_ptr()), t);
        let layer = send_get(ns_view, sel_registerName(c"layer".as_ptr()));
        if layer.is_null() {
            return Err("AppKit view layer is null".into());
        }
        send_bool(layer, sel_registerName(c"setOpaque:".as_ptr()), f);
        send_ptr(layer, sel_registerName(c"setContents:".as_ptr()), cg_img);
        let win = send_get(ns_view, sel_registerName(c"window".as_ptr()));
        if win.is_null() {
            if show {
                return Err("AppKit view is not attached to a window".into());
            }
            return Ok(());
        }
        if show {
            send_void(win, sel_registerName(c"orderFrontRegardless".as_ptr()));
        } else {
            send_ptr(
                win,
                sel_registerName(c"orderOut:".as_ptr()),
                core::ptr::null_mut(),
            );
        }
    }
    Ok(())
}

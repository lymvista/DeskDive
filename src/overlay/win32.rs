//! All layered windows and the message pump live on the HUD thread.

use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    time::Duration,
};
use tiny_skia::Pixmap;
use windows::Win32::{
    Foundation::HWND as WindowHandle,
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::Accessibility::{CAccPropServices, IAccPropServices, NotifyWinEvent, PROPID_ACC_NAME},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE,
            SetLastError, WAIT_FAILED, WPARAM,
        },
        Graphics::{
            Dwm::DwmFlush,
            Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, ClientToScreen, ScreenToClient},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{
                GetCapture, GetFocus, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE,
                TRACKMOUSEEVENT, TrackMouseEvent,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use super::hud_snapshot::Exclusion;
use super::native::{Surfaces, UiInput};
use super::*;
use crate::desktop::win32::{
    Apartment, CaptureGuard, ConfirmationHit, OverlayRelease, PILL_PROPERTY, PIXEL_PROOF,
    REVIEW_SCROLL_HIT, ReviewScrollHit, VISIBILITY_HOOK, WGC_DISPLAYS, capture_excluded,
    enumerate_topology, exclude_from_capture,
    gdi::{Dib, PhysicalPixels},
    is_own_input, pixels, reserve_clean_capture, set_confirmation_hit, take_overlay_press,
    take_overlay_release, take_overlay_wheel, wgc,
};
use crate::desktop::win32_plan::live_region::{Announcement, labels};

const CLASS: PCWSTR = w!("DeskDive.Layer");

fn backend(error: io::Error) -> OverlayError {
    OverlayError::Backend(error.to_string())
}

fn flush() -> ResultOf<()> {
    let result = unsafe { DwmFlush() };
    if result < 0 {
        return Err(OverlayError::Backend(format!("DwmFlush: {result:#x}")));
    }
    Ok(())
}

#[derive(Default)]
struct Pending {
    announce: bool,
    labels: String,
    inputs: Vec<UiInput>,
    pill: HWND,
    panel: HWND,
    region: Option<InputShape>,
    panel_region: Option<InputShape>,
    face: Option<FaceKind>,
    tracking: HWND,
    high_surrogate: Option<u16>,
}

impl Pending {
    fn character(&mut self, unit: u16) {
        if (0xd800..=0xdbff).contains(&unit) {
            self.high_surrogate = Some(unit);
            return;
        }
        let character = char::decode_utf16(self.high_surrogate.take().into_iter().chain([unit]))
            .find_map(Result::ok);
        match character {
            Some('\r') => self.inputs.push(UiInput::Enter),
            Some('\u{8}') => self.inputs.push(UiInput::Backspace),
            Some('\u{1b}') => self.inputs.push(UiInput::Escape),
            Some(ch) if !ch.is_control() => self.inputs.push(UiInput::Text(ch.into())),
            _ => {}
        }
    }
}

// The window procedure also receives synchronous messages (e.g. IME output)
// outside DispatchMessageW. Buffer them without retaining a pointer to Windows.
thread_local! {
    static PENDING: RefCell<Pending> = RefCell::default();
}

// The HUD thread passes the scene alongside its next raster update. Never
// expose the editor, review, command, or voice surfaces to the live region.
pub(super) fn stage_annotations(scene: &Scene, workspace: Rect, suppressed: bool) {
    PENDING.with_borrow_mut(|pending| {
        if pending.announce {
            pending.labels = labels(scene, workspace, suppressed);
        }
    });
}

struct LiveRegion {
    props: IAccPropServices,
    state: Announcement,
    // Release the COM interface before leaving its owning apartment.
    _apartment: Apartment,
}

impl LiveRegion {
    fn new() -> Option<Self> {
        if std::env::var("DESKDIVE_ANNOUNCE_ANNOTATIONS").as_deref() != Ok("1") {
            return None;
        }
        let apartment = Apartment::enter().ok()?;
        let props =
            unsafe { CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER) }.ok()?;
        Some(Self {
            props,
            state: Announcement::default(),
            _apartment: apartment,
        })
    }

    fn update(&mut self, hwnd: HWND, name: Option<String>, visible: bool) {
        let hwnd = WindowHandle(hwnd);
        self.state.update(name, visible, |text, notify| unsafe {
            let Some(text) = text else {
                return self
                    .props
                    .ClearHwndProps(hwnd, OBJID_CLIENT as u32, CHILDID_SELF, &[PROPID_ACC_NAME])
                    .is_ok();
            };
            let wide: Vec<_> = text.encode_utf16().chain([0]).collect();
            if self
                .props
                .SetHwndPropStr(
                    hwnd,
                    OBJID_CLIENT as u32,
                    CHILDID_SELF,
                    PROPID_ACC_NAME,
                    windows::core::PCWSTR(wide.as_ptr()),
                )
                .is_err()
            {
                return false;
            }
            if notify {
                NotifyWinEvent(
                    EVENT_OBJECT_LIVEREGIONCHANGED,
                    hwnd,
                    OBJID_CLIENT,
                    CHILDID_SELF as i32,
                );
            }
            true
        });
    }
}

// WinUser.h defines this message alongside TrackMouseEvent. windows-sys
// exports the name only under the separate Controls feature.
const WM_MOUSELEAVE: u32 = 0x02a3;
const WAKE: u32 = WM_APP + 1;

fn emit(input: UiInput) {
    PENDING.with_borrow_mut(|s| s.inputs.push(input));
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (pill, panel) = PENDING.with_borrow(|s| (s.pill == hwnd, s.panel == hwnd));
    let accepts = |x, y| {
        PENDING.with_borrow(|s| {
            let mask = if panel { s.panel_region } else { s.region };
            (pill || panel) && mask.is_some_and(|shape| shape.contains(x, y))
        })
    };
    let x = i32::from(lp as i16);
    let y = i32::from((lp >> 16) as i16);
    let global = || {
        let mut point = POINT { x, y };
        (unsafe { ClientToScreen(hwnd, &mut point) } != 0).then_some(point)
    };
    match msg {
        WAKE => return 0,
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_NCHITTEST => {
            let mut point = POINT { x, y };
            let hit = unsafe { ScreenToClient(hwnd, &mut point) } != 0 && accepts(point.x, point.y);
            return if hit {
                HTCLIENT as LRESULT
            } else {
                HTTRANSPARENT as LRESULT
            };
        }
        WM_LBUTTONDOWN if accepts(x, y) && !is_own_input() => {
            if let Some(at) = take_overlay_press(hwnd, x, y) {
                if panel {
                    unsafe { SetCapture(hwnd) };
                    emit(UiInput::PanelClick(x, y));
                } else if let Some(p) = global() {
                    unsafe { SetCapture(hwnd) };
                    emit(UiInput::Click(
                        x,
                        y,
                        crate::desktop::InputSource::Physical,
                        at,
                    ));
                    emit(UiInput::Press(p.x, p.y));
                }
            }
        }
        WM_MOUSEWHEEL if (pill || panel) && !is_own_input() => {
            let delta = (wp >> 16) as i16;
            let rows = -i32::from(delta).signum();
            if panel {
                emit(UiInput::PanelScroll(rows));
            } else if PENDING.with_borrow(|s| s.face == Some(FaceKind::Trusted))
                && take_overlay_wheel(hwnd, x, y, delta)
            {
                emit(UiInput::CardScroll(rows));
            }
        }
        WM_MOUSEMOVE if (pill || panel) && !is_own_input() => {
            if PENDING.with_borrow(|s| s.tracking != hwnd) {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&mut track) } != 0 {
                    PENDING.with_borrow_mut(|s| s.tracking = hwnd);
                }
            }
            if panel {
                if unsafe { GetCapture() } == hwnd {
                    emit(UiInput::PanelDrag(x, y, false));
                } else {
                    emit(UiInput::PanelHover(accepts(x, y).then_some((x, y))));
                }
            } else if let Some(p) = global() {
                emit(UiInput::Motion(p.x, p.y));
            }
        }
        WM_MOUSELEAVE if pill || panel => {
            PENDING.with_borrow_mut(|s| {
                if s.tracking == hwnd {
                    s.tracking = null_mut();
                }
            });
            if !is_own_input() {
                emit(if panel {
                    UiInput::PanelHover(None)
                } else {
                    UiInput::Leave
                });
            }
        }
        WM_LBUTTONUP if (pill || panel) && !is_own_input() => {
            if pill
                && let Some(OverlayRelease {
                    presentation_id,
                    pressed_at,
                    released_at,
                }) = take_overlay_release(hwnd, x, y)
            {
                emit(UiInput::ConfirmRelease {
                    presentation_id,
                    pressed_at,
                    released_at,
                });
            }
            if panel {
                emit(UiInput::PanelDrag(x, y, true));
            } else if let Some(p) = global() {
                emit(UiInput::Release(p.x, p.y));
            }
            // ReleaseCapture synchronously sends WM_CAPTURECHANGED. Finish
            // the click or snap before that message cancels any pending drag.
            if unsafe { GetCapture() } == hwnd {
                unsafe { ReleaseCapture() };
            }
        }
        WM_CAPTURECHANGED if pill => {
            emit(UiInput::CancelDrag);
        }
        WM_RBUTTONUP if pill && !is_own_input() => emit(UiInput::TogglePanel),
        WM_CHAR if pill && !is_own_input() && unsafe { GetFocus() } == hwnd => {
            PENDING.with_borrow_mut(|state| state.character(wp as u16));
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            PENDING.with_borrow_mut(|state| state.inputs.push(UiInput::Redraw));
        }
        WM_CLOSE if pill || panel => emit(UiInput::Escape),
        WM_CLOSE => return 0,
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    0
}

struct Layer {
    hwnd: HWND,
    dib: Option<Dib>,
    bounds: Option<Rect>,
}

impl Layer {
    fn new(style: WINDOW_STYLE) -> Result<Self, OverlayError> {
        Self::create(style, false)
    }

    fn create(style: WINDOW_STYLE, protect_first: bool) -> Result<Self, OverlayError> {
        let base = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT;
        let hwnd = unsafe {
            CreateWindowExW(
                if protect_first {
                    base
                } else {
                    base | WS_EX_LAYERED
                },
                CLASS,
                null(),
                WS_POPUP | style,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(OverlayError::Unavailable(
                io::Error::last_os_error().to_string(),
            ));
        }
        let layer = Self {
            hwnd,
            dib: None,
            bounds: None,
        };
        // Windows 10 can report ERROR_NOT_ENOUGH_MEMORY (8) for
        // WDA on a pre-layered popup. Set it on the still-hidden plain
        // popup first. The actual layered surface still needs pixel proof.
        if protect_first {
            unsafe {
                if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
                    return Err(backend(io::Error::last_os_error()));
                }
                SetLastError(0);
                if SetWindowLongW(hwnd, GWL_EXSTYLE, (base | WS_EX_LAYERED) as i32) == 0
                    && GetLastError() != 0
                {
                    return Err(backend(io::Error::last_os_error()));
                }
                if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYERED == 0
                    || !capture_excluded(hwnd)
                {
                    return Err(OverlayError::Unavailable(
                        "Layer affinity not retained".into(),
                    ));
                }
            }
        }
        Ok(layer)
    }

    fn passthrough(&self, pass: bool) -> ResultOf<()> {
        unsafe {
            let style = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            if style == 0 {
                return Err(backend(io::Error::last_os_error()));
            }
            let next = if pass {
                style | WS_EX_TRANSPARENT
            } else {
                style & !WS_EX_TRANSPARENT
            };
            SetLastError(0);
            if SetWindowLongW(self.hwnd, GWL_EXSTYLE, next as i32) == 0 && GetLastError() != 0 {
                return Err(backend(io::Error::last_os_error()));
            }
        }
        Ok(())
    }

    // HTTRANSPARENT alone cannot pass a hit to another process. Preserve
    // premultiplied coverage inside the face and zero all four channels in
    // every clear corner. Shadows live on the pass-through Canvas.
    fn chrome(
        &mut self,
        image: &Pixmap,
        bounds: Rect,
        damage: Option<Rect>,
        input: Option<InputShape>,
    ) -> ResultOf<()> {
        let mut cropped;
        let pixels = if let Some(shape) = input
            && shape.radius_px > 0
        {
            cropped = image.clone();
            let width = cropped.width() as usize;
            let r = shape.radius_px as usize;
            let h = cropped.height() as usize;
            for (y, row) in cropped.pixels_mut().chunks_mut(width).enumerate() {
                if y >= r && y + r < h {
                    continue;
                }
                for x in 0..r.min(width) {
                    if shape.contains(x as i32, y as i32) {
                        break;
                    }
                    row[x] = tiny_skia::PremultipliedColorU8::TRANSPARENT;
                    row[width - 1 - x] = tiny_skia::PremultipliedColorU8::TRANSPARENT;
                }
            }
            &cropped
        } else {
            image
        };
        self.draw(pixels, bounds, damage.as_ref().map(std::slice::from_ref))
    }

    fn draw(
        &mut self,
        image: &Pixmap,
        bounds: Rect,
        damage: Option<&[Rect]>,
    ) -> Result<(), OverlayError> {
        let size = (bounds.width, bounds.height);
        if (image.width(), image.height()) != size {
            return Err(backend(io::Error::other(
                "Surface dimensions do not match bounds",
            )));
        }
        if self.dib.as_ref().is_none_or(|dib| dib.size != size) {
            self.dib = Some(Dib::new(bounds.width, bounds.height).map_err(backend)?);
            self.bounds = None;
        }
        let full = [Rect {
            x: 0,
            y: 0,
            ..bounds
        }];
        let damage = if self.bounds == Some(bounds) {
            damage.unwrap_or(&full)
        } else {
            &full
        };
        let Some((dc, r)) = self
            .dib
            .as_mut()
            .unwrap()
            .upload_rects(image.data(), damage)
            .map_err(backend)?
        else {
            return Ok(());
        };
        let dirty = RECT {
            left: r.x,
            top: r.y,
            right: r.x + r.width as i32,
            bottom: r.y + r.height as i32,
        };
        let location = POINT {
            x: bounds.x,
            y: bounds.y,
        };
        let size = SIZE {
            cx: bounds.width as i32,
            cy: bounds.height as i32,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let origin = POINT::default();
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            pptDst: &location,
            psize: &size,
            hdcSrc: dc,
            pptSrc: &origin,
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &dirty,
            ..Default::default()
        };
        if unsafe { UpdateLayeredWindowIndirect(self.hwnd, &info) } == 0 {
            self.bounds = None;
            return Err(backend(io::Error::last_os_error()));
        }
        self.bounds = Some(bounds);
        Ok(())
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            RemovePropW(self.hwnd, PILL_PROPERTY);
            RemovePropW(self.hwnd, PIXEL_PROOF);
            RemovePropW(self.hwnd, WGC_DISPLAYS);
            DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExclusionStatus {
    Inactive,
    Current,
    AffinityLost,
    TopologyChanged,
}

fn exclusion_status(
    exclusion: Exclusion,
    affinity_intact: bool,
    proven_revision: Option<u64>,
    live_revision: Option<u64>,
) -> ExclusionStatus {
    if exclusion != Exclusion::All {
        return ExclusionStatus::Inactive;
    }
    if !affinity_intact {
        return ExclusionStatus::AffinityLost;
    }
    match (proven_revision, live_revision) {
        (Some(proven), Some(live)) if proven == live && live as usize != 0 => {
            ExclusionStatus::Current
        }
        _ => ExclusionStatus::TopologyChanged,
    }
}

fn can_reprove_exclusion(
    face: FaceKind,
    editing: bool,
    has_canvas_upload: bool,
    has_damage: bool,
    canvas_uploaded: bool,
) -> bool {
    face != FaceKind::Trusted && !editing && (has_canvas_upload || !has_damage || !canvas_uploaded)
}

fn clear_proof_props(layers: &[HWND; 3]) {
    for &hwnd in layers {
        unsafe {
            RemovePropW(hwnd, PIXEL_PROOF);
            RemovePropW(hwnd, WGC_DISPLAYS);
        }
    }
}

// A non-black backing distinguishes actual exclusion from black masking.
// Test the three real layered HWNDs before they contain any trusted pixels.
// A GDI read alone is not proof for a WGC monitor.
fn verify_exclusion(mut layers: [&mut Layer; 3]) -> ResultOf<Option<u64>> {
    let guard = reserve_clean_capture().map_err(backend)?;
    let (monitors, revision) =
        enumerate_topology().map_err(|e| OverlayError::Unavailable(e.to_string()))?;
    let hwnds = [layers[0].hwnd, layers[1].hwnd, layers[2].hwnd];
    // Re-verification can run after a topology change while layers are visible.
    // Hide all three and clear their cached DIBs/bounds upfront so an early
    // error cannot leave hidden layers with stale bounds.
    for layer in &mut layers {
        unsafe { ShowWindow(layer.hwnd, SW_HIDE) };
        layer.dib = None;
        layer.bounds = None;
    }
    if revision as usize == 0 {
        clear_proof_props(&hwnds);
        flush()?;
        return Ok(None);
    }
    let mut verified = 0usize;
    let mut backing = match Layer::new(WS_DISABLED) {
        Ok(layer) => layer,
        Err(error) => {
            clear_proof_props(&hwnds);
            return Err(error);
        }
    };
    let mut marker = Pixmap::new(3, 1).unwrap();
    marker
        .data_mut()
        .copy_from_slice(&[37, 157, 211, 255, 214, 127, 61, 255, 93, 204, 43, 255]);
    let mut pixel = Pixmap::new(1, 1).unwrap();
    let result = (|| {
        for (index, monitor) in monitors.iter().enumerate() {
            let area = Rect {
                width: 3,
                height: 1,
                ..monitor.bounds
            };
            backing.draw(&marker, area, None)?;
            unsafe { ShowWindow(backing.hwnd, SW_SHOWNOACTIVATE) };
            flush()?;
            if Dib::capture(area).map_err(backend)?.as_raw().as_slice() != marker.data() {
                return Ok(false);
            }
            for (offset, layer) in layers.iter_mut().enumerate() {
                let [r, g, b, _] = marker.data().as_chunks::<4>().0[offset];
                pixel.data_mut().copy_from_slice(&[!r, !g, !b, 255]);
                layer.draw(
                    &pixel,
                    Rect {
                        x: area.x + offset as i32,
                        width: 1,
                        ..area
                    },
                    None,
                )?;
                if unsafe {
                    SetWindowPos(
                        layer.hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    )
                } == 0
                {
                    return Err(backend(io::Error::last_os_error()));
                }
            }
            flush()?;
            if Dib::capture(area).map_err(backend)?.as_raw().as_slice() != marker.data() {
                return Ok(false);
            }
            let unavailable = |e: wgc::Error| OverlayError::Unavailable(e.to_string());
            if let Some(capture) = wgc::prepare(monitor.bounds).map_err(unavailable)? {
                let control = capture.observe(&guard, (3, 1), None).map_err(unavailable)?;
                if control.as_raw().as_slice() != marker.data() {
                    return Ok(false);
                }
                verified |= 1usize.checked_shl(index as u32).unwrap_or(0);
            }
            if !layers
                .iter()
                .all(|l| unsafe { IsWindowVisible(l.hwnd) != 0 && capture_excluded(l.hwnd) })
            {
                return Ok(false);
            }
            for layer in &layers {
                unsafe { ShowWindow(layer.hwnd, SW_HIDE) };
            }
        }
        Ok(enumerate_topology()
            .map_err(|e| OverlayError::Unavailable(e.to_string()))?
            .1
            == revision)
    })();
    // On every exit, withdraw even a partially painted calibration. Never
    // remap a probe pixel when the first real draw omits the canvas.
    for layer in &mut layers {
        unsafe { ShowWindow(layer.hwnd, SW_HIDE) };
        layer.dib = None;
        layer.bounds = None;
    }
    drop(backing);
    if !matches!(result, Ok(true)) {
        clear_proof_props(&hwnds);
    }
    flush()?;
    if !result? {
        return Ok(None);
    }
    for &hwnd in &hwnds {
        unsafe {
            let proof_ok = SetPropW(hwnd, PIXEL_PROOF, revision as usize as _) != 0;
            let wgc_ok = if verified != 0 {
                SetPropW(hwnd, WGC_DISPLAYS, verified as _) != 0
            } else {
                RemovePropW(hwnd, WGC_DISPLAYS);
                true
            };
            if !proof_ok || !wgc_ok {
                let error = backend(io::Error::last_os_error());
                clear_proof_props(&hwnds);
                return Err(error);
            }
        }
    }
    Ok(Some(revision))
}

// Retry only a complete affinity failure. A mixed readback or failed pixel
// probe must stay on the original hide path. Publish all three HWNDs together.
fn retry_unprotected<T>(
    original: T,
    initial: Exclusion,
    retry: impl FnOnce() -> ResultOf<T>,
) -> (T, Exclusion) {
    if initial == Exclusion::None
        && let Ok(verified) = retry()
    {
        return (verified, Exclusion::All);
    }
    (original, initial)
}

fn protected_layers() -> ResultOf<(Layer, Layer, Layer, Option<u64>)> {
    let mut canvas = Layer::create(WS_DISABLED, true)?;
    let mut pill = Layer::create(0, true)?;
    let mut panel = Layer::create(0, true)?;
    let Some(revision) = verify_exclusion([&mut canvas, &mut pill, &mut panel])? else {
        return Err(OverlayError::Unavailable("HUD pixels not excluded".into()));
    };
    Ok((canvas, pill, panel, Some(revision)))
}

pub(super) struct Windows {
    live_region: Option<LiveRegion>,
    canvas: Layer,
    workspace: Option<Rect>,
    passive: Option<Layer>,
    pill: Layer,
    panel: Layer,
    capture_guard: Option<CaptureGuard>,
    panel_visible: bool,
    wake: Arc<Mutex<isize>>,
    exclusion: Exclusion,
    proof_revision: Option<u64>,
    visible: bool,
    target: Option<HWND>,
    pixels: PhysicalPixels,
}

impl Windows {
    pub(super) fn new() -> Result<Self, OverlayError> {
        let pixels = PhysicalPixels::enter().map_err(backend)?;
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: GetModuleHandleW(null()),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: CLASS,
                ..Default::default()
            };
            // One process-local class is shared by all HUD instances.
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(OverlayError::Unavailable(
                    io::Error::last_os_error().to_string(),
                ));
            }
        }
        let mut canvas = Layer::new(WS_DISABLED)?;
        let mut pill = Layer::new(0)?;
        let mut panel = Layer::new(0)?;
        let mut proof_revision = None;
        let exclusion = Exclusion::verify(
            [canvas.hwnd, pill.hwnd, panel.hwnd].map(exclude_from_capture),
            || {
                proof_revision = verify_exclusion([&mut canvas, &mut pill, &mut panel])
                    .ok()
                    .flatten();
                proof_revision.is_some()
            },
        );
        let ((canvas, pill, panel, proof_revision), exclusion) = retry_unprotected(
            (canvas, pill, panel, proof_revision),
            exclusion,
            protected_layers,
        );
        for hwnd in [pill.hwnd, panel.hwnd] {
            if unsafe { SetPropW(hwnd, PILL_PROPERTY, hwnd) } == 0 {
                return Err(backend(io::Error::last_os_error()));
            }
        }
        let live_region = LiveRegion::new();
        PENDING.with_borrow_mut(|s| {
            s.announce = live_region.is_some();
            s.pill = pill.hwnd;
            s.panel = panel.hwnd;
        });
        Ok(Self {
            live_region,
            wake: Arc::new(Mutex::new(canvas.hwnd as isize)),
            canvas,
            workspace: None,
            passive: None,
            capture_guard: None,
            pill,
            panel,
            panel_visible: false,
            exclusion,
            proof_revision,
            visible: false,
            target: None,
            pixels,
        })
    }

    fn layer_hwnds(&self) -> [HWND; 3] {
        [self.canvas.hwnd, self.pill.hwnd, self.panel.hwnd]
    }

    fn layers_excluded(&self) -> bool {
        self.layer_hwnds().into_iter().all(capture_excluded)
    }

    fn stamped_proof(&self) -> Option<u64> {
        let revision = self.proof_revision?;
        let expected = revision as usize;
        (expected != 0
            && self
                .layer_hwnds()
                .into_iter()
                .all(|hwnd| unsafe { GetPropW(hwnd, PIXEL_PROOF) as usize == expected }))
        .then_some(revision)
    }

    fn exclusion_status(&self) -> ExclusionStatus {
        if self.exclusion != Exclusion::All {
            return ExclusionStatus::Inactive;
        }
        let live_revision = enumerate_topology().ok().map(|(_, rev)| rev);
        exclusion_status(
            self.exclusion,
            self.layers_excluded(),
            self.stamped_proof(),
            live_revision,
        )
    }

    fn revoke_exclusion(&mut self) -> ResultOf<()> {
        // A failed readback or probe revokes the original pixel proof. Remain on
        // full-HUD hiding until a new set of windows passes the probe.
        self.exclusion = Exclusion::Mixed;
        self.proof_revision = None;
        clear_proof_props(&self.layer_hwnds());
        if let Some(bounds) = self.workspace {
            hud_snapshot::update(bounds, self.exclusion, None, None, false, None);
        }
        if self.visible && self.capture_guard.is_none() {
            self.capture_guard = Some(reserve_clean_capture().map_err(backend)?);
        }
        Ok(())
    }

    fn reset_protected_layers(&mut self) {
        if unsafe { GetCapture() } == self.panel.hwnd {
            unsafe { ReleaseCapture() };
        }
        for layer in [&mut self.canvas, &mut self.pill, &mut self.panel] {
            unsafe { ShowWindow(layer.hwnd, SW_HIDE) };
            layer.dib = None;
            layer.bounds = None;
        }
        self.panel_visible = false;
    }

    fn reprove_exclusion_with(
        &mut self,
        probe: impl FnOnce([&mut Layer; 3]) -> ResultOf<Option<u64>>,
    ) -> ResultOf<bool> {
        if let Some(passive) = &self.passive
            && self.visible
        {
            unsafe { ShowWindow(passive.hwnd, SW_HIDE) };
            flush()?;
        }
        let result = probe([&mut self.canvas, &mut self.pill, &mut self.panel]);
        // Reset all three protected layers regardless of whether the probe
        // failed before hiding anything or after hiding without clearing bounds.
        self.reset_protected_layers();
        match result {
            Ok(Some(revision)) => {
                self.proof_revision = Some(revision);
                if self.passive.is_none() {
                    self.capture_guard = None;
                }
                Ok(true)
            }
            Ok(None) | Err(_) => {
                self.revoke_exclusion()?;
                Ok(false)
            }
        }
    }

    fn draw_layers(&mut self, u: DrawUpdate<'_>, annotations: Option<&Pixmap>) -> ResultOf<()> {
        let mut status = self.refresh_exclusion()?;
        let mut reprobed = false;
        if status == ExclusionStatus::TopologyChanged
            && can_reprove_exclusion(
                u.face,
                self.target.is_some(),
                u.canvas.is_some(),
                u.damage.is_some(),
                self.canvas.bounds.is_some(),
            )
        {
            reprobed = true;
            status = if self.reprove_exclusion_with(verify_exclusion)? {
                ExclusionStatus::Current
            } else {
                ExclusionStatus::Inactive
            };
        }
        let Some(pixels) = annotations else {
            self.withdraw_annotations()?;
            self.draw_update(u)?;
            if reprobed && self.visible {
                flush()?;
            }
            return Ok(());
        };
        if status != ExclusionStatus::Current
            || u.face == FaceKind::Trusted
            || hud_snapshot::clean_recording()
        {
            self.withdraw_annotations()?;
            if reprobed && self.visible {
                let _ = flush();
            }
            return Err(OverlayError::Unavailable(
                "Passive annotations unavailable".into(),
            ));
        }
        self.review_scroll_hit(None);
        let upload = self.passive.is_none() || (u.canvas.is_some() && u.damage.is_none());
        let workspace = u.workspace;
        if self.passive.is_none() {
            self.passive = Some(Layer::new(WS_DISABLED)?);
        }
        if upload {
            self.passive
                .as_mut()
                .unwrap()
                .draw(pixels, workspace, None)?;
        }
        self.draw_update(u)?;
        if self.visible && (reprobed || self.capture_guard.is_none()) {
            if self.capture_guard.is_none() {
                self.capture_guard = Some(reserve_clean_capture().map_err(backend)?);
            }
            unsafe { ShowWindow(self.passive.as_ref().unwrap().hwnd, SW_SHOWNOACTIVATE) };
            flush()?;
        }
        Ok(())
    }

    fn withdraw_annotations(&mut self) -> ResultOf<()> {
        if self.passive.take().is_some() && self.visible {
            flush()?;
            if self.exclusion_status() == ExclusionStatus::Current {
                self.capture_guard = None;
            }
        }
        Ok(())
    }

    fn refresh_exclusion(&mut self) -> ResultOf<ExclusionStatus> {
        let status = self.exclusion_status();
        if status == ExclusionStatus::AffinityLost {
            self.revoke_exclusion()?;
            return Ok(ExclusionStatus::Inactive);
        }
        if status == ExclusionStatus::Current && self.passive.is_none() {
            self.capture_guard = None;
        }
        Ok(status)
    }

    fn upload_canvas(
        &mut self,
        image: Option<&Pixmap>,
        workspace: Rect,
        damage: Option<&[Rect]>,
    ) -> ResultOf<()> {
        self.workspace = Some(workspace);
        if let Some(image) = image {
            let show = self.visible && self.canvas.bounds.is_none();
            self.canvas.draw(image, workspace, damage)?;
            if show {
                unsafe { ShowWindow(self.canvas.hwnd, SW_SHOWNOACTIVATE) };
            }
        } else if pixels::clear_canvas(damage, self.canvas.bounds, workspace) {
            unsafe { ShowWindow(self.canvas.hwnd, SW_HIDE) };
            self.canvas.dib = None;
            self.canvas.bounds = None;
        }
        Ok(())
    }

    fn show_layers(&self, command: SHOW_WINDOW_CMD) {
        unsafe {
            // An upload error invalidates bounds while the old HWND can
            // still be on screen. Always withdraw it on a capture hide.
            if command == SW_HIDE || self.canvas.bounds.is_some() {
                ShowWindow(self.canvas.hwnd, command);
            }
            if let Some(layer) = &self.passive {
                ShowWindow(layer.hwnd, command);
            }
            ShowWindow(self.pill.hwnd, command);
            if command == SW_HIDE || self.panel_visible {
                ShowWindow(self.panel.hwnd, command);
            }
        }
    }

    fn focus_editor(&self) -> Result<(), OverlayError> {
        unsafe {
            if GetForegroundWindow() != self.pill.hwnd && SetForegroundWindow(self.pill.hwnd) == 0 {
                return Err(OverlayError::Backend("SetForegroundWindow".into()));
            }
            SetFocus(self.pill.hwnd);
            if GetFocus() != self.pill.hwnd {
                return Err(backend(io::Error::last_os_error()));
            }
        }
        Ok(())
    }

    fn set_scroll_hit(&self, hit: Option<(u64, Rect)>) {
        let window = self.pill.hwnd as usize;
        if let Ok(mut displayed) = REVIEW_SCROLL_HIT.lock() {
            // Native::acknowledge_layout re-registers the still-current card
            // after the final restore, including when no repaint was needed.
            if let Some((presentation_id, viewport)) = hit.filter(|_| {
                self.visible
                    && self.passive.is_none()
                    && PENDING.with_borrow(|s| s.face == Some(FaceKind::Trusted))
            }) {
                *displayed = Some(ReviewScrollHit {
                    window,
                    presentation_id,
                    viewport,
                });
            } else if displayed.is_some_and(|hit| hit.window == window) {
                *displayed = None;
            }
        }
    }
}

impl Surfaces for Windows {
    fn confirm_pill_visible(&mut self) -> ResultOf<()> {
        flush()?;
        if unsafe { IsWindowVisible(self.pill.hwnd) } == 0 {
            return Err(OverlayError::sharing_unavailable());
        }
        Ok(())
    }

    fn clean_recording(&self) -> bool {
        hud_snapshot::clean_recording()
    }

    fn confirms_on_release(&self) -> bool {
        true
    }

    fn confirmation_hit(&mut self, hit: Option<(&ReviewPrompt, Rect, Instant)>) {
        set_confirmation_hit(hit.map(|(prompt, button, presented_at)| ConfirmationHit {
            window: self.pill.hwnd as usize,
            presentation_id: prompt.presentation_id,
            button,
            presented_at,
            deadline: prompt.deadline,
        }));
    }

    fn review_scroll_hit(&mut self, hit: Option<(u64, Rect)>) {
        self.set_scroll_hit(hit);
    }

    fn supports_partial_canvas_updates(&self) -> bool {
        true
    }
    fn poll_interval(&self) -> Option<Duration> {
        None
    }
    fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let wake = self.wake.clone();
        Some(Arc::new(move || {
            // Serialize with teardown so an old waker cannot post to a reused handle.
            let hwnd = wake.lock().unwrap();
            if *hwnd != 0 {
                unsafe { PostMessageW(*hwnd as HWND, WAKE, 0, 0) };
            }
        }))
    }
    fn wait(&mut self, timeout: Option<Duration>) -> ResultOf<()> {
        // A synchronous window message may already have buffered input.
        if PENDING.with_borrow(|s| !s.inputs.is_empty()) {
            return Ok(());
        }
        let ms = timeout.map_or(u32::MAX, |t| {
            t.as_nanos()
                .div_ceil(1_000_000)
                .min(u128::from(u32::MAX - 1)) as u32
        });
        if unsafe { MsgWaitForMultipleObjectsEx(0, null(), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            return Err(backend(io::Error::last_os_error()));
        }
        Ok(())
    }
    fn displays(&self) -> ResultOf<Vec<crate::desktop::MonitorInfo>> {
        crate::desktop::win32::enumerate_monitors()
            .map_err(|e| OverlayError::Backend(e.to_string()))
    }

    fn draw_with_annotations(
        &mut self,
        u: DrawUpdate<'_>,
        annotations: Option<&Pixmap>,
    ) -> ResultOf<()> {
        let trusted = u.face == FaceKind::Trusted;
        let result = self.draw_layers(u, annotations);
        if let Some(region) = &mut self.live_region {
            let mut name = PENDING.with_borrow_mut(|s| std::mem::take(&mut s.labels));
            if result.is_err() || trusted || self.canvas.bounds.is_none() {
                name.clear();
            }
            region.update(self.canvas.hwnd, Some(name), self.visible);
        }
        result
    }

    fn draw_update(&mut self, u: DrawUpdate<'_>) -> ResultOf<()> {
        let (pill, panel, face) = PENDING.with_borrow(|s| (s.region, s.panel_region, s.face));
        let pill_changed =
            pill != u.pill_input || face != Some(u.face) || self.pill.bounds != Some(u.pill_bounds);
        let panel_changed = panel != u.panel_input || self.panel.bounds != u.panel.map(|(_, b)| b);
        if pill_changed && pill.is_some() {
            PENDING.with_borrow_mut(|s| s.region = None);
            self.pill.passthrough(true)?;
        }
        if panel_changed && panel.is_some() {
            PENDING.with_borrow_mut(|s| s.panel_region = None);
            self.panel.passthrough(true)?;
        }
        let had_canvas = self.canvas.bounds.is_some();
        let show_pill = self.visible && self.pill.bounds.is_none();
        self.upload_canvas(u.canvas, u.workspace, u.damage)?;
        if u.pill_dirty || pill_changed {
            self.pill
                .chrome(u.pill, u.pill_bounds, u.pill_damage, u.pill_input)?;
            if show_pill {
                unsafe { ShowWindow(self.pill.hwnd, SW_SHOWNOACTIVATE) };
            }
        }
        match u.panel {
            Some((image, bounds)) if u.panel_dirty || !self.panel_visible || panel_changed => {
                self.panel.chrome(image, bounds, None, u.panel_input)?;
                if self.visible && !self.panel_visible {
                    unsafe { ShowWindow(self.panel.hwnd, SW_SHOWNOACTIVATE) };
                }
                self.panel_visible = true;
            }
            None if self.panel_visible => {
                unsafe {
                    if GetCapture() == self.panel.hwnd {
                        ReleaseCapture();
                    }
                    ShowWindow(self.panel.hwnd, SW_HIDE);
                }
                self.panel_visible = false;
            }
            _ => {}
        }
        if pill_changed && u.pill_input.is_some() {
            self.pill.passthrough(false)?;
        }
        if panel_changed && u.panel_input.is_some() {
            self.panel.passthrough(false)?;
        }
        PENDING.with_borrow_mut(|s| {
            s.region = u.pill_input;
            s.panel_region = u.panel_input;
            s.face = Some(u.face);
        });
        // No update normally retains the previous recording canvas. An
        // explicit withdrawal must also erase it on a static source frame.
        let tiles = u.recording_tiles.or_else(|| {
            if !had_canvas || self.canvas.bounds.is_some() || u.recording_canvas.is_some() {
                return None;
            }
            let last = hud_snapshot::current()?;
            let columns = (u.workspace.width as usize).div_ceil(RECORDING_TILE_EDGE);
            let rows = (u.workspace.height as usize).div_ceil(RECORDING_TILE_EDGE);
            Some(TileSnapshot {
                workspace: u.workspace,
                layout_generation: last
                    .tiles
                    .as_ref()
                    .filter(|grid| grid.workspace == u.workspace)
                    .map_or(0, |grid| grid.layout_generation),
                tiles: vec![None; columns * rows].into(),
            })
        });
        super::hud_snapshot::update_with_tiles(
            u.workspace,
            if self.passive.is_some() {
                Exclusion::TrustedOnly
            } else {
                self.exclusion
            },
            Some((u.pill_bounds, u.pill)),
            u.panel.map(|(img, b)| (b, img)),
            u.panel.is_none(),
            u.recording_canvas.map(|img| (u.workspace, img)),
            tiles,
        );
        Ok(())
    }

    fn capture_excluded(&self) -> Result<bool, OverlayError> {
        Ok(self.exclusion_status() == ExclusionStatus::Current)
    }

    fn capture_strategy(&self) -> ResultOf<CaptureStrategy> {
        Ok(
            if self.capture_guard.is_none() && self.capture_excluded()? {
                CaptureStrategy::Native
            } else {
                CaptureStrategy::Hide
            },
        )
    }

    fn workspace(&self) -> Result<Rect, OverlayError> {
        self.pixels.workspace().map_err(backend)
    }

    fn supports_transient_canvas(&self) -> bool {
        true
    }
    fn pointer_position(&self) -> Result<Option<(i32, i32)>, OverlayError> {
        let point = self.pixels.cursor().map_err(backend)?;
        Ok(Some((point.x, point.y)))
    }

    fn draw(
        &mut self,
        canvas: Option<&Pixmap>,
        pill: &Pixmap,
        workspace: Rect,
        pill_bounds: Rect,
    ) -> Result<(), OverlayError> {
        self.upload_canvas(canvas, workspace, None)?;
        self.pill.draw(pill, pill_bounds, None)
    }

    fn set_visible(&mut self, visible: bool) -> Result<(), OverlayError> {
        if !visible {
            if let Some(region) = &mut self.live_region {
                region.update(self.canvas.hwnd, None, false);
            }
            self.confirmation_hit(None);
            self.review_scroll_hit(None);
        }
        if self.visible == visible {
            return Ok(());
        }
        // Temporary capture hides must not clear the recording policy or the
        // retained DrawUpdate. The last restore often requires no repaint.
        if !visible {
            self.show_layers(SW_HIDE);
            if let Err(error) = flush() {
                self.show_layers(SW_SHOWNOACTIVATE);
                return Err(error);
            }
            self.visible = false;
            self.capture_guard = None;
            return Ok(());
        }
        let status = self.refresh_exclusion()?;
        let excluded = status == ExclusionStatus::Current;
        let declined = self.passive.is_some() && (!excluded || hud_snapshot::clean_recording());
        if declined {
            self.passive = None;
            if let Some(region) = &mut self.live_region {
                region.update(self.canvas.hwnd, Some(String::new()), false);
            }
        }
        if self.passive.is_some() || !excluded {
            self.capture_guard = Some(reserve_clean_capture().map_err(backend)?);
        }
        self.show_layers(SW_SHOWNOACTIVATE);
        self.visible = true;
        flush()?;
        if let Some(region) = &mut self.live_region {
            region.update(self.canvas.hwnd, None, self.canvas.bounds.is_some());
        }
        if self.target.is_some() {
            self.focus_editor()?;
        }
        if declined {
            return Err(OverlayError::Unavailable(
                "Passive annotations unavailable".into(),
            ));
        }
        Ok(())
    }

    fn set_editing(&mut self, editing: bool) -> Result<(), OverlayError> {
        if editing && self.target.is_none() {
            // The controller has now acknowledged BeginEdit by presenting
            // Editing. Earlier passive clicks never activate this window.
            self.target = Some(unsafe { GetForegroundWindow() });
            if self.visible
                && let Err(error) = self.focus_editor()
            {
                let _ = self.set_editing(false);
                return Err(error);
            }
        } else if !editing && let Some(target) = self.target.take() {
            PENDING.with_borrow_mut(|state| state.high_surrogate = None);
            unsafe {
                // If the user switched apps, honor that choice.
                if GetForegroundWindow() == self.pill.hwnd
                    && IsWindow(target) != 0
                    && SetForegroundWindow(target) == 0
                {
                    return Err(OverlayError::Backend("SetForegroundWindow".into()));
                }
            }
        }
        Ok(())
    }

    fn poll(&mut self) -> Result<Vec<UiInput>, OverlayError> {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    return Err(OverlayError::Unavailable("WM_QUIT".into()));
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let mut inputs = PENDING.with_borrow_mut(|state| std::mem::take(&mut state.inputs));
        if self.visible && self.target.is_some() && unsafe { GetFocus() } != self.pill.hwnd {
            self.set_editing(false)?;
            inputs.push(UiInput::FocusLost);
        }
        Ok(inputs)
    }
}

impl Drop for Windows {
    fn drop(&mut self) {
        if let Some(region) = &mut self.live_region {
            region.update(self.canvas.hwnd, Some(String::new()), false);
        }
        self.review_scroll_hit(None);
        let _ = self.set_visible(false);
        *VISIBILITY_HOOK.lock().unwrap() = None;
        super::hud_snapshot::clear();
        *self.wake.lock().unwrap() = 0;
        let _ = self.set_editing(false);
        PENDING.with_borrow_mut(|s| *s = Pending::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive desktop with DESKDIVE_ANNOUNCE_ANNOTATIONS=1"]
    fn live_name_tracks_the_displayed_canvas_without_activation() {
        use windows::Win32::{
            System::Variant::VARIANT, UI::Accessibility::AccessibleObjectFromEvent,
        };

        let foreground = unsafe { GetForegroundWindow() };
        let mut windows = Windows::new().unwrap();
        assert!(windows.live_region.is_some());
        let hwnd = windows.canvas.hwnd;
        let styles = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        let read_name = || unsafe {
            assert_eq!(GetForegroundWindow(), foreground);
            assert_eq!(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & styles, styles);
            let mut accessible = None;
            let mut child = VARIANT::default();
            AccessibleObjectFromEvent(
                WindowHandle(hwnd),
                OBJID_CLIENT as u32,
                CHILDID_SELF,
                &mut accessible,
                &mut child,
            )
            .unwrap();
            accessible
                .unwrap()
                .get_accName(&child)
                .map(|name| name.to_string())
                .unwrap_or_default()
        };
        let bounds = Rect {
            x: 0,
            y: 0,
            width: 48,
            height: 24,
        };
        let pixels = Pixmap::new(bounds.width, bounds.height).unwrap();
        let scene = Scene {
            revision: 1,
            bounds,
            pill: PillState::Ready,
            shapes: vec![OverlayShape::Label {
                at: NormPoint { x: 0.5, y: 0.5 },
                text: "Save".into(),
            }],
        };
        let paint = |windows: &mut Windows, handoff| {
            stage_annotations(&scene, bounds, handoff);
            windows
                .draw_with_annotations(
                    DrawUpdate {
                        canvas: Some(&pixels),
                        recording_canvas: None,
                        recording_tiles: None,
                        pill: &pixels,
                        panel: None,
                        panel_dirty: false,
                        workspace: bounds,
                        pill_bounds: bounds,
                        damage: None,
                        pill_dirty: true,
                        pill_damage: None,
                        dock_id: "",
                        face: FaceKind::Pill,
                        pill_input: None,
                        panel_input: None,
                    },
                    None,
                )
                .unwrap();
        };
        paint(&mut windows, false);
        windows.set_visible(true).unwrap();
        assert_eq!(read_name(), "Save");
        windows.set_visible(false).unwrap();
        assert_eq!(read_name(), "");
        windows.set_visible(true).unwrap();
        assert_eq!(read_name(), "Save");
        paint(&mut windows, true);
        assert_eq!(read_name(), "");
        drop(windows);
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }

    #[test]
    fn canvas_none_never_uploads_a_blank_desktop() {
        let mut windows = Windows::new().unwrap();
        let workspace = Rect {
            x: -3840,
            y: 0,
            width: 3840,
            height: 2160,
        };
        windows.upload_canvas(None, workspace, None).unwrap();
        assert!(windows.canvas.dib.is_none());
        let tiny = Rect {
            width: 3,
            height: 1,
            ..workspace
        };
        windows
            .upload_canvas(Some(&Pixmap::new(3, 1).unwrap()), tiny, None)
            .unwrap();
        windows.upload_canvas(None, tiny, Some(&[])).unwrap();
        assert_eq!(windows.canvas.bounds, Some(tiny));
        windows.upload_canvas(None, tiny, None).unwrap();
        assert!(windows.canvas.dib.is_none());
        assert_eq!(windows.canvas.bounds, None);
    }

    #[test]
    fn only_replace_a_fully_unprotected_hud_after_successful_verification() {
        let original = [1, 2, 3];
        let replacement = [4, 5, 6];
        assert_eq!(
            retry_unprotected(original, Exclusion::None, || Ok(replacement)),
            (replacement, Exclusion::All)
        );
        assert_eq!(
            retry_unprotected(original, Exclusion::None, || Err(
                OverlayError::Unavailable("control pixels missing".into())
            )),
            (original, Exclusion::None)
        );
        for state in [Exclusion::All, Exclusion::Mixed, Exclusion::TrustedOnly] {
            assert_eq!(
                retry_unprotected(original, state, || panic!("unexpected second probe")),
                (original, state)
            );
        }
    }

    // Run on the same interactive desktop before and after the change.
    // On affected hosts the pre-layered window returns error 8 on WDA set.
    #[test]
    #[ignore = "requires an interactive Windows desktop supporting affinity before layering"]
    fn protected_hud_uses_native_capture_until_a_layer_loses_affinity() {
        let mut windows = Windows::new().unwrap();
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Native);
        assert!(
            verify_exclusion([&mut windows.canvas, &mut windows.pill, &mut windows.panel,])
                .unwrap()
                .is_some()
        );

        // Simulate one unprotected surface. No trusted content is painted.
        windows.panel = Layer::new(0).unwrap();
        windows.refresh_exclusion().unwrap();
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Hide);
    }

    #[test]
    fn exclusion_status_distinguishes_current_stale_topology_and_lost_affinity() {
        for inactive in [Exclusion::None, Exclusion::Mixed, Exclusion::TrustedOnly] {
            assert_eq!(
                exclusion_status(inactive, true, Some(42), Some(42)),
                ExclusionStatus::Inactive
            );
        }
        assert_eq!(
            exclusion_status(Exclusion::All, false, Some(42), Some(42)),
            ExclusionStatus::AffinityLost
        );
        assert_eq!(
            exclusion_status(Exclusion::All, true, Some(42), Some(42)),
            ExclusionStatus::Current
        );
        for (proven, live) in [
            (Some(42), Some(99)),
            (None, Some(42)),
            (Some(42), None),
            (Some(0), Some(0)),
        ] {
            assert_eq!(
                exclusion_status(Exclusion::All, true, proven, live),
                ExclusionStatus::TopologyChanged
            );
        }
    }

    #[test]
    fn reprobe_eligibility_skips_trusted_editing_and_partial_canvas_updates() {
        // Skip trusted faces, active editor focus, and pill-only updates while a
        // canvas DIB is still live (since verify_exclusion clears canvas DIBs).
        for (face, editing, canvas_upload, damage, uploaded, expected) in [
            (FaceKind::Trusted, false, true, false, false, false),
            (FaceKind::Pill, true, true, false, false, false),
            (FaceKind::Pill, false, false, true, true, false),
            (FaceKind::Pill, false, true, true, true, true),
            (FaceKind::Pill, false, false, false, true, true),
            (FaceKind::Companion, false, false, true, false, true),
        ] {
            assert_eq!(
                can_reprove_exclusion(face, editing, canvas_upload, damage, uploaded),
                expected
            );
        }
    }

    #[test]
    fn reprove_updates_or_revokes_exclusion_state_and_proof_props() {
        let mut windows = Windows::new().unwrap();
        let (_, live_rev) = enumerate_topology().unwrap();
        let stale = if live_rev == 1 { 2 } else { 1 };
        let hwnds = windows.layer_hwnds();

        // Simulate an exclusion proof from an earlier topology revision.
        windows.exclusion = Exclusion::All;
        windows.proof_revision = Some(stale);
        windows.panel_visible = true;
        for hwnd in hwnds {
            unsafe {
                assert_ne!(SetPropW(hwnd, PIXEL_PROOF, stale as usize as _), 0);
                assert_ne!(SetPropW(hwnd, WGC_DISPLAYS, 1usize as _), 0);
            }
        }
        assert_eq!(windows.stamped_proof(), Some(stale));
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Hide);

        // Successful re-verification refreshes proof_revision and clears panel_visible.
        assert!(
            windows
                .reprove_exclusion_with(|layers| {
                    for layer in layers {
                        unsafe {
                            assert_ne!(
                                SetPropW(layer.hwnd, PIXEL_PROOF, live_rev as usize as _),
                                0
                            );
                        }
                    }
                    Ok(Some(live_rev))
                })
                .unwrap()
        );
        assert_eq!(windows.exclusion, Exclusion::All);
        assert_eq!(windows.proof_revision, Some(live_rev));
        assert_eq!(windows.stamped_proof(), Some(live_rev));
        assert!(!windows.panel_visible);
        assert!(windows.capture_guard.is_none());

        // Failed re-verification revokes exclusion to Mixed and removes all proof props.
        assert!(!windows.reprove_exclusion_with(|_| Ok(None)).unwrap());
        assert_eq!(windows.exclusion, Exclusion::Mixed);
        assert_eq!(windows.proof_revision, None);
        assert_eq!(windows.stamped_proof(), None);
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Hide);
        for hwnd in hwnds {
            unsafe {
                assert!(GetPropW(hwnd, PIXEL_PROOF).is_null());
                assert!(GetPropW(hwnd, WGC_DISPLAYS).is_null());
            }
        }
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop supporting capture exclusion"]
    fn stale_pixel_proof_hides_capture_and_recovers_on_redraw() {
        let mut windows = Windows::new().unwrap();
        let (_, live_rev) = enumerate_topology().unwrap();
        let stale = if live_rev == 1 { 2 } else { 1 };
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Native);
        assert_eq!(windows.proof_revision, Some(live_rev));

        let bounds = Rect {
            x: 0,
            y: 0,
            width: 32,
            height: 16,
        };
        let pixels = Pixmap::new(bounds.width, bounds.height).unwrap();
        let make_update = |face| DrawUpdate {
            canvas: None,
            recording_canvas: None,
            recording_tiles: None,
            pill: &pixels,
            panel: Some((&pixels, bounds)),
            panel_dirty: true,
            workspace: bounds,
            pill_bounds: bounds,
            damage: None,
            pill_dirty: true,
            pill_damage: None,
            dock_id: "",
            face,
            pill_input: None,
            panel_input: None,
        };
        windows
            .draw_layers(make_update(FaceKind::Pill), None)
            .unwrap();
        windows.set_visible(true).unwrap();
        assert_ne!(unsafe { IsWindowVisible(windows.pill.hwnd) }, 0);
        assert_ne!(unsafe { IsWindowVisible(windows.panel.hwnd) }, 0);

        // Simulate a display/DPI/work-area topology change leaving PIXEL_PROOF stale.
        windows.proof_revision = Some(stale);
        for hwnd in windows.layer_hwnds() {
            unsafe {
                assert_ne!(SetPropW(hwnd, PIXEL_PROOF, stale as usize as _), 0);
            }
        }
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Hide);
        assert_eq!(
            windows.refresh_exclusion().unwrap(),
            ExclusionStatus::TopologyChanged
        );
        assert_eq!(windows.exclusion, Exclusion::All);

        // Trusted face must defer re-verification and stay on CaptureStrategy::Hide.
        windows
            .draw_layers(make_update(FaceKind::Trusted), None)
            .unwrap();
        assert_eq!(windows.proof_revision, Some(stale));
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Hide);

        // Normal redraw re-verifies PIXEL_PROOF for the live topology and re-shows layers.
        windows
            .draw_layers(make_update(FaceKind::Pill), None)
            .unwrap();
        assert_eq!(windows.exclusion, Exclusion::All);
        assert_eq!(windows.proof_revision, Some(live_rev));
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Native);
        for hwnd in windows.layer_hwnds() {
            assert_eq!(
                unsafe { GetPropW(hwnd, PIXEL_PROOF) } as usize,
                live_rev as usize
            );
        }
        assert_ne!(unsafe { IsWindowVisible(windows.pill.hwnd) }, 0);
        assert_ne!(unsafe { IsWindowVisible(windows.panel.hwnd) }, 0);

        // Restoring while stale acquires capture_guard; if the original topology
        // returns before a redraw, stay on Hide until Hide releases the mutex,
        // then return cleanly to Native on Restore without holding the guard.
        windows.set_visible(false).unwrap();
        windows.proof_revision = Some(stale);
        for hwnd in windows.layer_hwnds() {
            unsafe {
                assert_ne!(SetPropW(hwnd, PIXEL_PROOF, stale as usize as _), 0);
            }
        }
        windows.set_visible(true).unwrap();
        assert!(windows.capture_guard.is_some());
        windows.proof_revision = Some(live_rev);
        for hwnd in windows.layer_hwnds() {
            unsafe {
                assert_ne!(SetPropW(hwnd, PIXEL_PROOF, live_rev as usize as _), 0);
            }
        }
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Hide);
        windows.set_visible(false).unwrap();
        assert!(windows.capture_guard.is_none());
        assert!(
            std::thread::spawn(|| reserve_clean_capture().is_ok())
                .join()
                .unwrap()
        );
        windows.set_visible(true).unwrap();
        assert!(windows.capture_guard.is_none());
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Native);
        assert!(
            std::thread::spawn(|| reserve_clean_capture().is_ok())
                .join()
                .unwrap()
        );
    }

    #[test]
    fn capture_strategy_stays_hide_while_hud_holds_capture_guard() {
        let mut windows = Windows::new().unwrap();
        let (_, live_rev) = enumerate_topology().unwrap();
        let stale = if live_rev == 1 { 2 } else { 1 };
        let hwnds = windows.layer_hwnds();

        // Simulate a stale-topology restore that acquires capture_guard.
        windows.exclusion = Exclusion::All;
        windows.proof_revision = Some(stale);
        for hwnd in hwnds {
            unsafe {
                assert_ne!(SetPropW(hwnd, PIXEL_PROOF, stale as usize as _), 0);
            }
        }
        windows.set_visible(true).unwrap();
        assert!(windows.capture_guard.is_some());

        // Simulate original topology returning before a redraw.
        windows.proof_revision = Some(live_rev);
        for hwnd in hwnds {
            unsafe {
                assert_ne!(SetPropW(hwnd, PIXEL_PROOF, live_rev as usize as _), 0);
            }
        }
        assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Hide);

        // Hide releases capture_guard so a capture thread can acquire the mutex immediately.
        windows.set_visible(false).unwrap();
        assert!(windows.capture_guard.is_none());
        assert!(
            std::thread::spawn(|| reserve_clean_capture().is_ok())
                .join()
                .unwrap()
        );

        windows.set_visible(true).unwrap();
        if windows.layers_excluded() {
            assert!(windows.capture_guard.is_none());
            assert_eq!(windows.capture_strategy().unwrap(), CaptureStrategy::Native);
            assert!(
                std::thread::spawn(|| reserve_clean_capture().is_ok())
                    .join()
                    .unwrap()
            );
        }

        // Redraw path: refresh_exclusion releases any lingering guard once Current.
        windows.capture_guard = Some(reserve_clean_capture().unwrap());
        windows.refresh_exclusion().unwrap();
        if windows.layers_excluded() {
            assert!(windows.capture_guard.is_none());
        }
    }

    #[test]
    fn reprove_failure_resets_layers_and_hide_always_withdraws_panel() {
        let mut windows = Windows::new().unwrap();
        let bounds = Rect {
            x: 0,
            y: 0,
            width: 32,
            height: 16,
        };
        let pixels = Pixmap::new(bounds.width, bounds.height).unwrap();
        let make_update = |with_panel: bool| DrawUpdate {
            canvas: Some(&pixels),
            recording_canvas: None,
            recording_tiles: None,
            pill: &pixels,
            panel: with_panel.then_some((&pixels, bounds)),
            panel_dirty: with_panel,
            workspace: bounds,
            pill_bounds: bounds,
            damage: None,
            pill_dirty: true,
            pill_damage: None,
            dock_id: "",
            face: FaceKind::Pill,
            pill_input: None,
            panel_input: None,
        };

        // Case 1: probe fails before hiding anything (e.g. mutex timeout).
        windows.draw_update(make_update(true)).unwrap();
        windows.set_visible(true).unwrap();
        assert!(windows.panel_visible);
        for hwnd in windows.layer_hwnds() {
            assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
        }
        assert!(
            !windows
                .reprove_exclusion_with(|_| Err(OverlayError::Backend("timeout".into())))
                .unwrap()
        );
        assert_eq!(windows.exclusion, Exclusion::Mixed);
        assert_eq!(windows.proof_revision, None);
        assert!(!windows.panel_visible);
        for layer in [&windows.canvas, &windows.pill, &windows.panel] {
            assert_eq!(unsafe { IsWindowVisible(layer.hwnd) }, 0);
            assert!(layer.dib.is_none());
            assert!(layer.bounds.is_none());
        }
        windows.draw_update(make_update(false)).unwrap();
        assert_ne!(unsafe { IsWindowVisible(windows.canvas.hwnd) }, 0);
        assert_ne!(unsafe { IsWindowVisible(windows.pill.hwnd) }, 0);
        assert_eq!(unsafe { IsWindowVisible(windows.panel.hwnd) }, 0);

        // Case 2: probe fails after hiding layers but before clearing bounds.
        windows.draw_update(make_update(true)).unwrap();
        for hwnd in windows.layer_hwnds() {
            assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
        }
        windows.exclusion = Exclusion::All;
        assert!(
            !windows
                .reprove_exclusion_with(|layers| {
                    for layer in layers {
                        unsafe { ShowWindow(layer.hwnd, SW_HIDE) };
                    }
                    Err(OverlayError::Unavailable("backing".into()))
                })
                .unwrap()
        );
        assert!(!windows.panel_visible);
        for layer in [&windows.canvas, &windows.pill, &windows.panel] {
            assert!(layer.bounds.is_none());
        }
        windows.draw_update(make_update(true)).unwrap();
        for hwnd in windows.layer_hwnds() {
            assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
        }

        // Case 3: SW_HIDE withdraws panel even when panel_visible is stale/false.
        windows.panel_visible = false;
        assert_ne!(unsafe { IsWindowVisible(windows.panel.hwnd) }, 0);
        windows.show_layers(SW_HIDE);
        assert_eq!(unsafe { IsWindowVisible(windows.panel.hwnd) }, 0);
    }

    #[tokio::test]
    async fn scroll_registration_returns_only_with_the_acknowledged_review() {
        let hud = NativeOverlay::with_options(HudOptions {
            share_annotations: true,
            ..Default::default()
        })
        .or_else(|_| NativeOverlay::new())
        .unwrap();
        // The native HUD uses the actual monitor, not the scene's 640x480 bounds.
        // Make the detail overflow even on a tall display at 100% scaling.
        let height = crate::desktop::win32::enumerate_monitors()
            .unwrap()
            .iter()
            .map(|monitor| monitor.bounds.height)
            .max()
            .expect("the native HUD needs a display");
        let prompt = ReviewPrompt {
            review_id: 1,
            presentation_id: 81,
            details: Arc::new(ReviewDetails {
                action: ReviewAction::Move,
                target: None,
                application: None,
                display: None,
                effect: Some("long detail ".repeat(height as usize / 2)),
            }),
            deadline: Instant::now() + Duration::from_secs(30),
        };
        let mut scene = Scene {
            revision: 1,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 640,
                height: 480,
            },
            pill: PillState::Reviewing(prompt.clone()),
            shapes: Vec::new(),
        };
        hud.present_hud(
            scene.clone(),
            HudContext {
                presentation: HudPresentation::Trusted(TrustedPresentation::DesktopReview {
                    prompt,
                    preview: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let displayed = || *REVIEW_SCROLL_HIT.lock().unwrap();
        let hit = displayed().unwrap();
        assert_eq!(hit.presentation_id, 81);
        hud.hide_for_capture().await.unwrap();
        hud.hide_for_capture().await.unwrap();
        hud.restore_after_capture().await.unwrap();
        assert!(displayed().is_none());
        hud.restore_after_capture().await.unwrap();
        assert!(displayed() == Some(hit));
        scene.pill = PillState::Ready;
        scene.shapes.push(OverlayShape::Box {
            bounds: scene.bounds,
        });
        hud.present(scene).await.unwrap();
        assert!(displayed().is_none());
    }

    #[test]
    fn mouse_up_finishes_drag_before_capture_change() {
        let windows = Windows::new().unwrap();
        let hwnd = windows.pill.hwnd;
        unsafe {
            SetCapture(hwnd);
            assert_eq!(GetCapture(), hwnd);
            procedure(hwnd, WM_LBUTTONUP, 0, 0);
            assert!(GetCapture().is_null());
        }
        PENDING.with_borrow(|state| {
            assert!(matches!(
                state.inputs.as_slice(),
                [.., UiInput::Release(..), UiInput::CancelDrag]
            ));
        });
    }

    #[test]
    fn editor_decodes_surrogate_pairs_and_control_characters() {
        let mut state = Pending::default();
        for unit in "字🌊\u{8}\r\u{1b}".encode_utf16() {
            state.character(unit);
        }
        assert!(matches!(state.inputs.as_slice(), [
            UiInput::Text(a), UiInput::Text(b), UiInput::Backspace, UiInput::Enter, UiInput::Escape
        ] if a == "字" && b == "🌊"));
    }
}

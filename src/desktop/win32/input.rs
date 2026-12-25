#[cfg(not(windows))]
use deskdive::desktop::PhysicalF8;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
};
use tokio::time::Instant;
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_F8};

#[cfg(windows)]
use super::*;
#[cfg(windows)]
pub(crate) use native::*;

const MARKER: usize = 0x4444_5645;
const EVENT_CAPACITY: usize = 512;
pub(crate) const TEXT_BREAK_BATCH: &str = "\0text-break";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BreakKey {
    Shift,
    Return,
}

// Each batch is consecutive downs followed by the corresponding ups in
// reverse order. No ordinary Unicode odd-pair recovery applies to these.
fn break_events(soft: bool) -> &'static [(BreakKey, bool)] {
    use BreakKey::*;
    if soft {
        &[
            (Shift, true),
            (Return, true),
            (Return, false),
            (Shift, false),
        ]
    } else {
        &[(Return, true), (Return, false)]
    }
}

fn break_rollback(soft: bool, sent: usize) -> &'static [BreakKey] {
    use BreakKey::*;
    match (soft, sent) {
        (true, 1 | 3) => &[Shift],
        (true, 2) => &[Return, Shift],
        (false, 1) => &[Return],
        _ => &[],
    }
}

// One SendInput batch per scalar, including both halves of a surrogate pair.
fn unicode_pairs<T>(ch: char, inputs: &mut [T; 4], key: impl Fn(u16, bool) -> T) -> &[T] {
    let mut written = 0;
    for &unit in ch.encode_utf16(&mut [0; 2]).iter() {
        inputs[written] = key(unit, false);
        inputs[written + 1] = key(unit, true);
        written += 2;
    }
    &inputs[..written]
}

fn source(flags: u32, injected: u32, marker: usize) -> InputSource {
    if marker == MARKER {
        InputSource::Synthetic
    } else if flags & injected != 0 {
        InputSource::ExternalInjected
    } else {
        InputSource::Physical
    }
}

fn mouse_sample(
    cursor: &Cell<(i32, i32)>,
    (x, y): (i32, i32),
    flags: u32,
    marker: usize,
) -> (InputSource, InputKind) {
    // Every hook sample advances the same baseline, including injected jumps.
    let (previous_x, previous_y) = cursor.replace((x, y));
    let origin = source(flags, LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED, marker);
    let motion = InputKind::Motion {
        dx: f64::from(x) - f64::from(previous_x),
        dy: f64::from(y) - f64::from(previous_y),
    };
    (origin, motion)
}

#[derive(Default)]
struct KeyEdges {
    escape: [Cell<bool>; 3],
    physical_f8: RefCell<PhysicalF8>,
    injected_f8: [Cell<bool>; 2],
}

impl KeyEdges {
    fn decode(&self, vk: u32, flags: u32, marker: usize, at: Instant) -> Option<InputEvent> {
        let source = source(flags, LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED, marker);
        let pressed = flags & LLKHF_UP == 0;
        // WH_KEYBOARD_LL has no repeat bit. The physical latch rejects
        // duplicate downs, independently of injected releases.
        let kind = if vk == u32::from(VK_F8) && source == InputSource::Physical {
            self.physical_f8.borrow_mut().edge(source, pressed, false)?
        } else {
            let index = match source {
                InputSource::Synthetic => 0,
                InputSource::ExternalInjected => 1,
                InputSource::Physical => 2,
            };
            let (key, held) = if vk == u32::from(VK_ESCAPE) {
                ("Escape", Some(&self.escape[index]))
            } else if vk == u32::from(VK_F8) {
                ("F8", Some(&self.injected_f8[index]))
            } else {
                ("Key", None)
            };
            if held.is_some_and(|down| down.replace(pressed) == pressed) {
                return None;
            }
            InputKind::Key {
                key: key.into(),
                pressed,
            }
        };
        Some(InputEvent {
            source,
            at,
            server_time_ms: None,
            kind,
        })
    }
}

/// Only the affirmative button participates in the release gesture. The HUD
/// publishes its physical client rectangle after drawing and clears it on hide.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfirmationHit {
    pub window: usize,
    pub presentation_id: u64,
    pub button: Rect,
    pub presented_at: Instant,
    pub deadline: Instant,
}

#[derive(Clone, Copy)]
struct ButtonEdge {
    source: InputSource,
    pressed: bool,
    window: usize,
    client: (i32, i32),
    time: u32,
    at: Instant,
}

pub(crate) struct OverlayRelease {
    pub presentation_id: u64,
    pub pressed_at: Instant,
    pub released_at: Instant,
}

#[derive(Default)]
struct Confirmation {
    hit: Option<ConfirmationHit>,
    pressed_at: Option<Instant>,
    release: Option<(ButtonEdge, OverlayRelease)>,
}

impl Confirmation {
    fn display(&mut self, hit: Option<ConfirmationHit>) {
        if self.hit != hit {
            *self = Self {
                hit,
                ..Self::default()
            };
        }
    }

    // Return true for a down that must never reach the ordinary click queue.
    fn record(&mut self, event: ButtonEdge) -> bool {
        let press = self.pressed_at.take();
        let Some(hit) = self.hit.filter(|hit| {
            event.window != 0
                && hit.window == event.window
                && hit.button.contains(event.client.0, event.client.1)
        }) else {
            return false;
        };
        let eligible_at = hit.presented_at + std::time::Duration::from_millis(250);
        if event.source == InputSource::Physical && (eligible_at..hit.deadline).contains(&event.at)
        {
            if event.pressed {
                self.pressed_at = Some(event.at);
            } else if let Some(pressed_at) = press.filter(|at| *at <= event.at) {
                self.release = Some((
                    event,
                    OverlayRelease {
                        presentation_id: hit.presentation_id,
                        pressed_at,
                        released_at: event.at,
                    },
                ));
            }
        }
        event.pressed
    }

    fn take(
        &mut self,
        window: usize,
        time: u32,
        client: (i32, i32),
        now: Instant,
    ) -> Option<OverlayRelease> {
        let (edge, _) = self.release.as_ref()?;
        if (edge.window, edge.time, edge.client) != (window, time, client) {
            return None;
        }
        let (_, release) = self.release.take()?;
        (now < self.hit?.deadline).then_some(release)
    }
}

/// The visible, scrollable detail viewport in the review HWND's physical client pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReviewScrollHit {
    pub window: usize,
    pub presentation_id: u64,
    pub viewport: Rect,
}

// The owner and HUD independently consume the same physical wheel sample.
#[derive(PartialEq, Eq)]
struct ReviewWheel {
    hit: ReviewScrollHit,
    time: u32,
    screen: (i32, i32),
    delta: i16,
}

impl ReviewWheel {
    fn take(self, queue: &mut VecDeque<Self>, window: usize, client: (i32, i32)) -> bool {
        if self.hit.window != window || !self.hit.viewport.contains(client.0, client.1) {
            return false;
        }
        let Some(index) = queue.iter().position(|wheel| *wheel == self) else {
            return false;
        };
        queue.remove(index);
        true
    }
}

#[derive(Default)]
pub(super) struct ScrollOwners(VecDeque<(InputEvent, ReviewScrollHit)>);

impl ScrollOwners {
    fn record(
        &mut self,
        event: &InputEvent,
        hit: ReviewScrollHit,
        window: usize,
        (x, y): (i32, i32),
    ) -> bool {
        if event.source != InputSource::Physical
            || !matches!(event.kind, InputKind::Scroll { delta } if delta != 0)
            || window == 0
            || hit.window != window
            || !hit.viewport.contains(x, y)
        {
            return false;
        }
        // The owner may leave samples unread outside Reviewing or after stream loss.
        if self.0.len() == EVENT_CAPACITY {
            self.0.pop_front();
        }
        self.0.push_back((event.clone(), hit));
        true
    }

    pub(super) fn take(
        &mut self,
        event: &InputEvent,
        displayed: Option<ReviewScrollHit>,
    ) -> Option<u64> {
        let index = self.0.iter().position(|(sample, _)| sample == event)?;
        let (_, hit) = self.0.remove(index)?;
        (Some(hit) == displayed).then_some(hit.presentation_id)
    }
}

#[cfg(windows)]
mod native {
    use super::*;

    use std::cell::OnceCell;
    use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
    use std::sync::mpsc;

    use tokio::sync::broadcast;
    use windows_sys::Win32::{
        Foundation::{LRESULT, POINT, WAIT_FAILED, WPARAM},
        Graphics::Gdi::ScreenToClient,
        System::LibraryLoader::GetModuleHandleW,
        UI::Input::KeyboardAndMouse::*,
    };

    use win32_plan::{
        absolute, is_extended_key,
        overlay_presses::{self, OverlayPress},
        physical_button, symbol_keys,
    };

    // A later mouse-down must not overwrite an earlier Stop or Cancel
    // while the HUD thread is still waiting to dispatch its messages.
    static OVERLAY_PRESSES: Mutex<VecDeque<OverlayPress>> = Mutex::new(VecDeque::new());

    static CONFIRMATION: std::sync::LazyLock<Mutex<Confirmation>> =
        std::sync::LazyLock::new(Mutex::default);

    pub(crate) fn set_confirmation_hit(hit: Option<ConfirmationHit>) {
        CONFIRMATION.lock().unwrap().display(hit);
    }

    /// Called only for WM_LBUTTONUP. A posted message alone proves nothing.
    pub(crate) fn take_overlay_release(hwnd: HWND, x: i32, y: i32) -> Option<OverlayRelease> {
        if unsafe { InSendMessageEx(null()) } != ISMEX_NOSEND {
            return None;
        }
        let time = unsafe { GetMessageTime() as u32 };
        CONFIRMATION
            .lock()
            .unwrap()
            .take(hwnd as usize, time, (x, y), Instant::now())
    }

    static REVIEW_WHEELS: Mutex<VecDeque<ReviewWheel>> = Mutex::new(VecDeque::new());

    pub(crate) fn take_overlay_wheel(hwnd: HWND, x: i32, y: i32, delta: i16) -> bool {
        let Some(hit) = *REVIEW_SCROLL_HIT.lock().unwrap() else {
            return false;
        };
        // WM_MOUSEWHEEL supplies screen coordinates, unlike WM_LBUTTONDOWN.
        let mut client = POINT { x, y };
        unsafe {
            if InSendMessageEx(null()) != ISMEX_NOSEND || ScreenToClient(hwnd, &mut client) == 0 {
                return false;
            }
        }
        ReviewWheel {
            hit,
            time: unsafe { GetMessageTime() as u32 },
            screen: (x, y),
            delta,
        }
        .take(
            &mut REVIEW_WHEELS.lock().unwrap(),
            hwnd as usize,
            (client.x, client.y),
        )
    }

    pub(crate) fn take_overlay_press(hwnd: HWND, x: i32, y: i32) -> Option<Instant> {
        // A queued down (or a failed hook coordinate conversion) must not
        // bypass the up-only route on the currently presented button.
        if CONFIRMATION
            .lock()
            .unwrap()
            .hit
            .is_some_and(|hit| hit.window == hwnd as usize && hit.button.contains(x, y))
        {
            return None;
        }
        let mut point = POINT { x, y };
        unsafe {
            if InSendMessageEx(null()) != ISMEX_NOSEND
                || windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut point) == 0
            {
                return None;
            }
            overlay_presses::take(
                &mut OVERLAY_PRESSES.lock().unwrap(),
                hwnd as usize,
                GetMessageTime() as u32,
                point.x,
                point.y,
            )
        }
    }

    // Clicks of a multi-click carry timestamps measured from the first press. Windows
    // recognises a double-click by the time between presses, and other programs' mouse
    // hooks can delay each SendInput by hundreds of milliseconds; without these stamps
    // a double-click can arrive as two single clicks.
    static CLICK_INDEX: AtomicU8 = AtomicU8::new(0);
    static CLICK_BASE: AtomicU32 = AtomicU32::new(0);
    const CLICK_STEP_MS: u32 = 60;
    const RELEASE_AFTER_MS: u32 = 10;

    pub(crate) fn click_count(index: u8) {
        if index == 1 {
            let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
            CLICK_BASE.store(now, Ordering::SeqCst);
        }
        CLICK_INDEX.store(index, Ordering::SeqCst);
    }

    fn click_time(pressed: bool) -> u32 {
        match CLICK_INDEX.load(Ordering::SeqCst) {
            0 => 0,
            index => CLICK_BASE
                .load(Ordering::SeqCst)
                .wrapping_add(u32::from(index - 1) * CLICK_STEP_MS)
                .wrapping_add(if pressed { 0 } else { RELEASE_AFTER_MS }),
        }
    }

    pub(crate) fn is_own_input() -> bool {
        unsafe { GetMessageExtraInfo() as usize == MARKER }
    }

    fn send(inputs: &[INPUT]) -> Result<(), DesktopError> {
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        } as usize;
        if sent != inputs.len() {
            let error = io::Error::last_os_error();
            // The only batches are Unicode down/up pairs. Release a partial pair
            // here, since the outer driver cannot track individual UTF-16 units.
            if sent % 2 == 1 {
                unsafe { SendInput(1, &inputs[sent], size_of::<INPUT>() as i32) };
            }
            let operation = format!("SendInput ({sent}/{})", inputs.len());
            return Err(DesktopError::Backend(if error.raw_os_error() == Some(0) {
                operation
            } else {
                format!("{operation}: {error}")
            }));
        }
        Ok(())
    }

    fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> Result<(), DesktopError> {
        mouse_at(dx, dy, data, flags, 0)
    }

    fn mouse_at(
        dx: i32,
        dy: i32,
        data: u32,
        flags: MOUSE_EVENT_FLAGS,
        time: u32,
    ) -> Result<(), DesktopError> {
        send(&[INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time,
                    dwExtraInfo: MARKER,
                },
            },
        }])
    }

    pub(crate) fn move_to(x: i32, y: i32) -> Result<(), DesktopError> {
        // Keep the thread in the same physical coordinate space for the metrics
        // lookup and SendInput, including when a Tokio worker changes between moves.
        let pixels = PhysicalPixels::enter().map_err(backend)?;
        let bounds = pixels.workspace().map_err(backend)?;
        mouse(
            absolute(x, bounds.x, bounds.width)?,
            absolute(y, bounds.y, bounds.height)?,
            0,
            MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE,
        )
    }

    pub(crate) fn buttons_swapped() -> bool {
        unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
    }

    pub(crate) fn button(button: MouseButton, pressed: bool) -> Result<(), DesktopError> {
        let flags = match (physical_button(button, buttons_swapped()), pressed) {
            (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
            (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
            (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
            (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        };
        mouse_at(0, 0, 0, flags, click_time(pressed))
    }

    pub(crate) fn wheel(delta: i32) -> Result<(), DesktopError> {
        mouse(0, 0, (delta * WHEEL_DELTA as i32) as u32, MOUSEEVENTF_WHEEL)
    }

    fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: MARKER,
                },
            },
        }
    }

    fn named_key(key: &str) -> Option<u16> {
        Some(match key.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => VK_CONTROL,
            "alt" => VK_MENU,
            "shift" => VK_SHIFT,
            "super" | "meta" | "win" | "windows" => VK_LWIN,
            "esc" | "escape" => VK_ESCAPE,
            "return" | "enter" => VK_RETURN,
            "tab" => VK_TAB,
            "backspace" => VK_BACK,
            "space" => VK_SPACE,
            "home" => VK_HOME,
            "end" => VK_END,
            "insert" => VK_INSERT,
            "delete" | "del" => VK_DELETE,
            "left" | "arrowleft" => VK_LEFT,
            "right" | "arrowright" => VK_RIGHT,
            "up" | "arrowup" => VK_UP,
            "down" | "arrowdown" => VK_DOWN,
            "pageup" => VK_PRIOR,
            "pagedown" => VK_NEXT,
            "capslock" => VK_CAPITAL,
            // Key names such as Ctrl+C are case insensitive.
            name if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() => {
                u16::from(name.as_bytes()[0].to_ascii_uppercase())
            }
            name => {
                let number = name.strip_prefix('f')?.parse::<u16>().ok()?;
                if !(1..=24).contains(&number) {
                    return None;
                }
                VK_F1 + number - 1
            }
        })
    }

    #[derive(Default, Clone, Copy)]
    struct Stroke {
        vk: u16,
        scan: u32,
    }

    impl Stroke {
        fn send(self, pressed: bool) -> Result<(), DesktopError> {
            let mut flags = if pressed { 0 } else { KEYEVENTF_KEYUP };
            if is_extended_key(self.vk, self.scan) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            send(&[keyboard(self.vk, self.scan as u16 & 0xff, flags)])
        }
    }

    // One driver "key" may include layout-dependent modifiers. Keep the exact
    // strokes until release, even if focus or keyboard layout changes mid-chord.
    #[derive(Default)]
    pub(crate) struct Keys(PressedKeys<Stroke>);

    impl Keys {
        pub(crate) fn held(&self, key: &str) -> bool {
            self.0.held(key)
        }

        pub(crate) fn text_soft_break(
            &mut self,
            edge: &Action<'_, Win32Desktop>,
            checked: Instant,
        ) -> Result<(), DesktopError> {
            self.text_break(true, edge, checked)
        }

        pub(crate) fn text_return(
            &mut self,
            edge: &Action<'_, Win32Desktop>,
            checked: Instant,
        ) -> Result<(), DesktopError> {
            self.text_break(false, edge, checked)
        }

        fn text_break(
            &mut self,
            soft: bool,
            edge: &Action<'_, Win32Desktop>,
            checked: Instant,
        ) -> Result<(), DesktopError> {
            let refused = DesktopError::Preflight(RefusalCode::InputUnavailable);
            let vk = |key| match key {
                BreakKey::Shift => VK_SHIFT,
                BreakKey::Return => VK_RETURN,
            };
            if self.0.strokes().next().is_some()
                || [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_SHIFT, VK_RETURN]
                    .into_iter()
                    .any(|key| unsafe { GetAsyncKeyState(key.into()) < 0 })
            {
                return Err(refused);
            }
            let events = break_events(soft);
            let mut inputs = [INPUT::default(); 4];
            for (input, &(key, down)) in inputs.iter_mut().zip(events) {
                *input = keyboard(vk(key), 0, if down { 0 } else { KEYEVENTF_KEYUP });
            }
            // Hold the driver key lock from reservation through compensation.
            // Failed compensating ups remain in the same synthetic key ledger.
            let downs = events
                .iter()
                .take_while(|(_, down)| *down)
                .map(|(key, _)| Stroke {
                    vk: vk(*key),
                    scan: 0,
                });
            self.0.reserve(TEXT_BREAK_BATCH, downs);
            let ready = edge.check().and_then(|()| {
                (checked.elapsed() <= std::time::Duration::from_millis(8))
                    .then_some(())
                    .ok_or(DesktopError::Preflight(RefusalCode::PreflightUnavailable))
            });
            let sent = if ready.is_ok() {
                unsafe {
                    SendInput(
                        events.len() as u32,
                        inputs.as_ptr(),
                        size_of::<INPUT>() as i32,
                    ) as usize
                }
            } else {
                0
            };
            if sent > 0 {
                edge.dispatched();
            }
            let rollback = break_rollback(soft, sent);
            self.0.release(TEXT_BREAK_BATCH, |stroke| {
                if rollback.iter().any(|key| vk(*key) == stroke.vk) {
                    stroke.send(false)
                } else {
                    Ok(())
                }
            })?;
            ready?;
            (sent == events.len()).then_some(()).ok_or(refused)
        }

        fn resolve(&self, key: &str, layout: HKL) -> Option<Vec<u16>> {
            if let Some(vk) = named_key(key) {
                return Some(vec![vk]);
            }
            let mut units = key.encode_utf16();
            let ch = units.next()?;
            if units.next().is_some() || ch < 0x20 {
                return None;
            }
            let code = unsafe {
                if layout.is_null() {
                    VkKeyScanW(ch)
                } else {
                    VkKeyScanExW(ch, layout)
                }
            };
            symbol_keys(code, |vk| {
                self.0.strokes().any(|stroke| stroke.vk == vk)
                    || unsafe { GetAsyncKeyState(vk.into()) < 0 }
            })
        }

        pub(crate) fn set(&mut self, key: &str, pressed: bool) -> Result<(), DesktopError> {
            if !pressed {
                // A priority release may already have consumed every stroke
                // while the original down was returning to DesktopCore.
                return self.0.release(key, |stroke| stroke.send(false));
            }
            if key == TEXT_BREAK_BATCH {
                return Err(DesktopError::InvalidInput(key.to_owned()));
            }
            let layout = unsafe {
                let thread = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
                GetKeyboardLayout(thread)
            };
            let keys = self
                .resolve(key, layout)
                .ok_or_else(|| DesktopError::InvalidInput(key.to_owned()))?;
            let strokes = keys.into_iter().map(|vk| Stroke {
                vk,
                scan: unsafe { MapVirtualKeyExW(vk.into(), MAPVK_VK_TO_VSC_EX, layout) },
            });
            self.0.press(key, strokes, Stroke::send)
        }
    }

    pub(crate) fn type_char(ch: char) -> Result<(), DesktopError> {
        send(unicode_pairs(ch, &mut [INPUT::default(); 4], unicode_key))
    }

    fn unicode_key(unit: u16, up: bool) -> INPUT {
        keyboard(
            0,
            unit,
            KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
        )
    }

    struct Watch {
        tx: broadcast::Sender<Result<InputEvent, String>>,
        cursor: Cell<(i32, i32)>,
        keys: KeyEdges,
        scroll_owners: Arc<Mutex<ScrollOwners>>,
    }

    // Both low-level hooks execute on the thread which installed them. Keep
    // callbacks short and never wait for the controller to consume an event.
    thread_local! {
        static WATCH: OnceCell<Watch> = const { OnceCell::new() };
    }

    impl Watch {
        fn record_scroll(&self, sample: &InputEvent, event: &MSLLHOOKSTRUCT) {
            let mut point = event.pt;
            let Some(hit) = REVIEW_SCROLL_HIT.try_lock().ok().and_then(|hit| *hit) else {
                return;
            };
            // Use the hook's screen point while the sample is current. A failed
            // DPI switch, conversion or hit check leaves ordinary takeover intact.
            let Ok(_pixels) = PhysicalPixels::enter() else {
                return;
            };
            let window = unsafe { WindowFromPoint(point) };
            if !window.is_null()
                && unsafe { ScreenToClient(window, &mut point) } != 0
                && let Ok(mut owners) = self.scroll_owners.try_lock()
                && owners.record(sample, hit, window as usize, (point.x, point.y))
                && let Ok(mut wheels) = REVIEW_WHEELS.try_lock()
            {
                if wheels.len() == EVENT_CAPACITY {
                    wheels.pop_front();
                }
                wheels.push_back(ReviewWheel {
                    hit,
                    time: event.time,
                    screen: (event.pt.x, event.pt.y),
                    delta: (event.mouseData >> 16) as i16,
                });
            }
        }

        fn on_mouse(&self, message: u32, event: &MSLLHOOKSTRUCT) {
            let at = Instant::now();
            let (origin, motion) = mouse_sample(
                &self.cursor,
                (event.pt.x, event.pt.y),
                event.flags,
                event.dwExtraInfo,
            );
            let kind = match message {
                WM_MOUSEMOVE => motion,
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                    let raw = i32::from((event.mouseData >> 16) as i16);
                    let steps = raw / WHEEL_DELTA as i32;
                    InputKind::Scroll {
                        delta: if steps == 0 { raw.signum() } else { steps },
                    }
                }
                _ => {
                    let button = match message {
                        WM_LBUTTONDOWN | WM_LBUTTONUP => MouseButton::Left,
                        WM_RBUTTONDOWN | WM_RBUTTONUP => MouseButton::Right,
                        WM_MBUTTONDOWN | WM_MBUTTONUP => MouseButton::Middle,
                        _ => return,
                    };
                    // Windows may dispatch the hook in a virtualized DPI context,
                    // even though the watcher entered per-monitor mode at startup.
                    let window = PhysicalPixels::enter()
                        .map(|_pixels| unsafe { WindowFromPoint(event.pt) })
                        .unwrap_or(null_mut());
                    let on_overlay = unsafe { !GetPropW(window, PILL_PROPERTY).is_null() };
                    let affirmative = if matches!(message, WM_LBUTTONDOWN | WM_LBUTTONUP) {
                        let mut client = event.pt;
                        let valid = on_overlay
                            && PhysicalPixels::enter().is_ok_and(|_pixels| unsafe {
                                ScreenToClient(window, &mut client) != 0
                            });
                        CONFIRMATION.lock().unwrap().record(ButtonEdge {
                            source: origin,
                            pressed: message == WM_LBUTTONDOWN,
                            window: if valid { window as usize } else { 0 },
                            client: (client.x, client.y),
                            time: event.time,
                            at,
                        })
                    } else {
                        false
                    };
                    if message == WM_LBUTTONDOWN
                        && on_overlay
                        && !affirmative
                        && origin == InputSource::Physical
                    {
                        overlay_presses::record(
                            &mut OVERLAY_PRESSES.lock().unwrap(),
                            OverlayPress {
                                window: window as usize,
                                time: event.time,
                                x: event.pt.x,
                                y: event.pt.y,
                                at,
                            },
                        );
                    }
                    InputKind::Button {
                        button,
                        pressed: matches!(
                            message,
                            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
                        ),
                        on_overlay,
                    }
                }
            };
            let sample = InputEvent {
                source: origin,
                at,
                server_time_ms: None,
                kind,
            };
            // CardScroll handles only vertical wheel messages.
            if message == WM_MOUSEWHEEL && origin == InputSource::Physical {
                self.record_scroll(&sample, event);
            }
            let _ = self.tx.send(Ok(sample));
        }

        fn on_key(&self, event: &KBDLLHOOKSTRUCT) {
            if let Some(sample) =
                self.keys
                    .decode(event.vkCode, event.flags, event.dwExtraInfo, Instant::now())
            {
                let _ = self.tx.send(Ok(sample));
            }
        }
    }

    unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            WATCH.with(|watch| {
                if let Some(watch) = watch.get() {
                    watch.on_mouse(wp as u32, unsafe { &*(lp as *const MSLLHOOKSTRUCT) });
                }
            });
        }
        unsafe { CallNextHookEx(null_mut(), code, wp, lp) }
    }

    unsafe extern "system" fn key_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            WATCH.with(|watch| {
                if let Some(watch) = watch.get() {
                    watch.on_key(unsafe { &*(lp as *const KBDLLHOOKSTRUCT) });
                }
            });
        }
        unsafe { CallNextHookEx(null_mut(), code, wp, lp) }
    }

    pub(crate) struct Hooks([HHOOK; 2]);

    impl Hooks {
        pub(crate) fn install() -> io::Result<Self> {
            let mut hooks = Self([null_mut(); 2]);
            let module = unsafe { GetModuleHandleW(null()) };
            let callbacks: [(WINDOWS_HOOK_ID, HOOKPROC); 2] = [
                (WH_MOUSE_LL, Some(mouse_hook)),
                (WH_KEYBOARD_LL, Some(key_hook)),
            ];
            for (handle, (id, callback)) in hooks.0.iter_mut().zip(callbacks) {
                *handle = unsafe { SetWindowsHookExW(id, callback, module, 0) };
                if handle.is_null() {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(hooks)
        }
    }

    impl Drop for Hooks {
        fn drop(&mut self) {
            for handle in self.0 {
                if !handle.is_null() {
                    unsafe { UnhookWindowsHookEx(handle) };
                }
            }
        }
    }

    fn watch(
        tx: &broadcast::Sender<Result<InputEvent, String>>,
        ready: mpsc::SyncSender<()>,
        scroll_owners: Arc<Mutex<ScrollOwners>>,
    ) -> io::Result<()> {
        let pixels = PhysicalPixels::enter()?;
        let cursor = pixels.cursor()?;
        WATCH.with(|state| {
            let _ = state.set(Watch {
                tx: tx.clone(),
                cursor: Cell::new((cursor.x, cursor.y)),
                keys: KeyEdges::default(),
                scroll_owners,
            });
        });
        let _hooks = Hooks::install()?;
        let _ = ready.send(());
        let mut msg = MSG::default();
        while tx.receiver_count() != 0 {
            // Low-level events wake the thread immediately. The timeout only
            // bounds teardown after the stream has been dropped.
            unsafe {
                if MsgWaitForMultipleObjectsEx(0, null(), 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
                    == WAIT_FAILED
                {
                    return Err(io::Error::last_os_error());
                }
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        return Ok(());
                    }
                    DispatchMessageW(&msg);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn events(
        scroll_owners: Arc<Mutex<ScrollOwners>>,
    ) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        let (tx, rx) = broadcast::channel(EVENT_CAPACITY);
        let (ready, installed) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("deskdive-input".into())
            .spawn(move || {
                if let Err(error) = watch(&tx, ready, scroll_owners) {
                    let _ = tx.send(Err(error.to_string()));
                }
            });
        if let Err(error) = thread {
            return Box::pin(futures::stream::once(async move { Err(backend(error)) }));
        }
        // events() must return only after the hooks can observe the first action.
        let _ = installed.recv();
        Box::pin(futures::stream::unfold(rx, |mut rx| async move {
            let event = match rx.recv().await {
                Ok(event) => event.map_err(DesktopError::Backend),
                Err(broadcast::error::RecvError::Closed) => return None,
                Err(error) => Err(DesktopError::Backend(error.to_string())),
            };
            Some((event, rx))
        }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_late_compensating_release_never_resolves_or_replays_a_key() {
            let mut keys = Keys::default();
            keys.set("already released", false).unwrap();
            assert!(!keys.held("already released"));
            keys.set(TEXT_BREAK_BATCH, false).unwrap();
            assert!(matches!(
                keys.set(TEXT_BREAK_BATCH, true),
                Err(DesktopError::InvalidInput(_))
            ));
        }

        #[test]
        fn unicode_pairs_release_each_tagged_utf16_unit() {
            for ch in ['A', '字', '🌊'] {
                let mut buffer = [INPUT::default(); 4];
                let inputs = unicode_pairs(ch, &mut buffer, unicode_key);
                assert_eq!(inputs.len(), ch.len_utf16() * 2);
                for (pair, unit) in inputs
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(ch.encode_utf16(&mut [0; 2]))
                {
                    for (input, flags) in pair
                        .iter()
                        .zip([KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP])
                    {
                        assert_eq!(input.r#type, INPUT_KEYBOARD);
                        let event = unsafe { input.Anonymous.ki };
                        assert_eq!(
                            (event.wVk, event.wScan, event.dwFlags, event.dwExtraInfo),
                            (0, *unit, flags, MARKER)
                        );
                    }
                }
            }
        }

        #[test]
        fn arrow_and_navigation_keys_are_extended_without_e0_prefix() {
            // Scan codes as returned by MapVirtualKeyW(MAPVK_VK_TO_VSC_EX) on
            // Windows 11: no 0xE0 prefix, shared with the numeric keypad.
            for (vk, scan_code) in [
                (VK_LEFT, 0x004b),
                (VK_UP, 0x0048),
                (VK_RIGHT, 0x004d),
                (VK_DOWN, 0x0050),
                (VK_HOME, 0x0047),
                (VK_END, 0x004f),
                (VK_PRIOR, 0x0049),
                (VK_NEXT, 0x0051),
                (VK_INSERT, 0x0052),
                (VK_DELETE, 0x0053),
            ] {
                assert!(is_extended_key(vk, scan_code), "vk {vk:#x}");
            }
            // Keys that do carry the prefix stay extended via the scan code.
            assert!(is_extended_key(VK_LWIN, 0xe05b));
            // Ordinary keys are not extended.
            assert!(!is_extended_key(u16::from(b'A'), 0x001e));
            assert!(!is_extended_key(VK_RETURN, 0x001c));
            assert!(!is_extended_key(VK_ESCAPE, 0x0001));
            assert!(!is_extended_key(VK_F1, 0x003b));
            assert!(!is_extended_key(VK_SPACE, 0x0039));
        }

        #[tokio::test]
        #[ignore = "requires an interactive Windows desktop and briefly swaps the mouse buttons"]
        async fn clicks_and_pointer_state_follow_the_primary_button_setting() {
            use futures::StreamExt;

            struct Restore {
                swapped: bool,
                hwnd: HWND,
            }
            impl Drop for Restore {
                fn drop(&mut self) {
                    for held in [MouseButton::Left, MouseButton::Right] {
                        let _ = button(held, false);
                    }
                    unsafe {
                        SwapMouseButton(self.swapped.into());
                        DestroyWindow(self.hwnd);
                    }
                }
            }
            // The hook runs before Windows updates the asynchronous button state.
            async fn settles(desktop: &Win32Desktop, expected: (bool, bool)) -> bool {
                for _ in 0..100 {
                    let (.., left, right) = desktop.pointer().unwrap().unwrap();
                    if (left, right) == expected {
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }

            let desktop = Win32Desktop::new().unwrap();
            let (x, y, ..) = desktop.pointer().unwrap().unwrap();
            // Catch the clicks in a private window instead of the user's desktop.
            let hwnd = {
                let _pixels = PhysicalPixels::enter().unwrap();
                unsafe {
                    CreateWindowExW(
                        WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                        w!("BUTTON"),
                        null(),
                        WS_POPUP | WS_VISIBLE,
                        x - 40,
                        y - 40,
                        80,
                        80,
                        null_mut(),
                        null_mut(),
                        null_mut(),
                        null(),
                    )
                }
            };
            let _restore = Restore {
                swapped: buttons_swapped(),
                hwnd,
            };
            assert!(!hwnd.is_null());
            let mut events = desktop.input_events();
            for swapped in [false, true] {
                unsafe { SwapMouseButton(swapped.into()) };
                for expected in [MouseButton::Left, MouseButton::Right] {
                    for pressed in [true, false] {
                        desktop.button(expected, pressed).unwrap();
                        let seen = loop {
                            let event = tokio::time::timeout(
                                std::time::Duration::from_secs(2),
                                events.next(),
                            )
                            .await
                            .unwrap()
                            .unwrap()
                            .unwrap();
                            if let InputKind::Button {
                                button, pressed, ..
                            } = event.kind
                                && event.source == InputSource::Synthetic
                            {
                                break (button, pressed);
                            }
                        };
                        assert_eq!(seen, (expected, pressed), "swapped={swapped}");
                        let state = (
                            pressed && expected == MouseButton::Left,
                            pressed && expected == MouseButton::Right,
                        );
                        assert!(
                            settles(&desktop, state).await,
                            "{expected:?} pressed={pressed} swapped={swapped}"
                        );
                    }
                }
            }
        }

        #[test]
        fn held_escape_is_one_tap_until_physical_release() {
            let (tx, mut rx) = broadcast::channel(8);
            let watch = Watch {
                tx,
                cursor: Cell::default(),
                keys: KeyEdges::default(),
                scroll_owners: Arc::default(),
            };
            let mut event = KBDLLHOOKSTRUCT {
                vkCode: u32::from(VK_ESCAPE),
                ..Default::default()
            };
            for flags in [0, 0, LLKHF_UP | LLKHF_INJECTED, 0, LLKHF_UP, 0] {
                event.flags = flags;
                watch.on_key(&event);
            }
            let taps = std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|event| {
                    matches!(event, Ok(InputEvent {
                    source: InputSource::Physical, kind: InputKind::Key { key, pressed: true }, ..
                }) if key == "Escape")
                })
                .count();
            assert_eq!(taps, 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_text_break_rollback_retries_only_the_stuck_key_up() {
        #[cfg(not(windows))]
        use crate::plan_contract::Keys as PressedKeys;
        use BreakKey::*;

        let mut keys = PressedKeys::default();
        for (soft, sent, stuck) in [(true, 2, Shift), (false, 1, Return)] {
            let downs = break_events(soft)
                .iter()
                .take_while(|(_, down)| *down)
                .map(|(key, _)| *key as u8);
            keys.reserve(TEXT_BREAK_BATCH, downs);
            let rollback = break_rollback(soft, sent);
            let result = keys.release(TEXT_BREAK_BATCH, |stroke| {
                if rollback.contains(&stuck) && stroke == stuck as u8 {
                    Err("key up failed")
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err());
            assert!(keys.held(TEXT_BREAK_BATCH));
            let mut retried = Vec::new();
            keys.release(TEXT_BREAK_BATCH, |stroke| {
                retried.push(stroke);
                Ok::<_, ()>(())
            })
            .unwrap();
            assert_eq!(retried, [stuck as u8]);
            assert!(!keys.held(TEXT_BREAK_BATCH));
        }
    }

    #[test]
    fn a_short_break_batch_only_releases_the_landed_downs_in_reverse_order() {
        use BreakKey::*;
        assert_eq!(
            break_events(true),
            &[
                (Shift, true),
                (Return, true),
                (Return, false),
                (Shift, false)
            ]
        );
        assert_eq!(break_events(false), &[(Return, true), (Return, false)]);
        for (sent, expected) in [
            (0, &[][..]),
            (1, &[Shift]),
            (2, &[Return, Shift]),
            (3, &[Shift]),
            (4, &[]),
        ] {
            assert_eq!(break_rollback(true, sent), expected);
        }
        assert_eq!(break_rollback(false, 0), &[]);
        assert_eq!(break_rollback(false, 1), &[Return]);
        assert_eq!(break_rollback(false, 2), &[]);
    }

    #[test]
    fn only_an_eligible_physical_pair_on_one_live_button_can_confirm() {
        use InputSource::{ExternalInjected, Physical, Synthetic};
        use std::time::Duration;
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let hit = ConfirmationHit {
            window: 70,
            presentation_id: 33,
            button: Rect {
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            },
            presented_at: now,
            deadline: at(900),
        };
        let mut gesture = Confirmation::default();
        gesture.display(Some(hit));
        let edge = |source, pressed, ms| ButtonEdge {
            source,
            pressed,
            window: 70,
            client: (15, 25),
            time: ms as u32,
            at: at(ms),
        };
        let down = edge(Physical, true, 250);
        let up = edge(Physical, false, 420);
        assert!(
            !gesture.record(ButtonEdge {
                client: (5, 5),
                ..down
            }),
            "Stop/Cancel stay on down"
        );
        assert!(gesture.record(down));
        assert!(gesture.take(70, 250, (15, 25), at(251)).is_none());
        gesture.record(up);
        assert!(gesture.take(71, 420, (15, 25), at(421)).is_none());
        assert!(gesture.take(70, 419, (15, 25), at(421)).is_none());
        assert!(gesture.take(70, 420, (16, 25), at(421)).is_none());
        let verified = gesture.take(70, 420, (15, 25), at(421)).unwrap();
        assert_eq!(verified.presentation_id, 33);
        assert_eq!(verified.pressed_at, at(250));
        assert_eq!(verified.released_at, at(420));
        assert!(gesture.take(70, 420, (15, 25), at(421)).is_none());
        gesture.record(down);
        gesture.record(up);
        assert!(gesture.take(70, 420, (15, 25), at(900)).is_none());
        for (press, release) in [
            (edge(Physical, true, 249), up),
            (edge(Synthetic, true, 300), up),
            (down, edge(ExternalInjected, false, 420)),
            (down, ButtonEdge { window: 71, ..up }),
            (
                down,
                ButtonEdge {
                    client: (5, 5),
                    ..up
                },
            ),
            (down, edge(Physical, false, 900)),
        ] {
            gesture.record(press);
            gesture.record(release);
            gesture.record(up);
            assert!(gesture.take(70, 420, (15, 25), at(500)).is_none());
        }
        for replacement in [
            None,
            Some(ConfirmationHit {
                presentation_id: 34,
                ..hit
            }),
        ] {
            gesture.display(Some(hit));
            gesture.record(down);
            gesture.display(replacement);
            gesture.record(up);
            assert!(gesture.take(70, 420, (15, 25), at(430)).is_none());
            gesture.display(Some(hit));
            gesture.record(down);
            gesture.record(up);
            gesture.display(replacement);
            assert!(gesture.take(70, 420, (15, 25), at(430)).is_none());
        }
    }

    #[test]
    fn unicode_batches_keep_surrogates_and_their_releases_together() {
        let batches: Vec<_> = "A🌊字"
            .chars()
            .map(|ch| unicode_pairs(ch, &mut [(0, false); 4], |unit, up| (unit, up)).to_vec())
            .collect();
        assert_eq!(
            batches,
            [
                vec![(65, false), (65, true)],
                vec![
                    (0xd83c, false),
                    (0xd83c, true),
                    (0xdf0a, false),
                    (0xdf0a, true)
                ],
                vec![(0x5b57, false), (0x5b57, true)],
            ]
        );
    }

    #[test]
    fn own_marker_precedes_foreign_mouse_and_keyboard_injection_flags() {
        use InputSource::*;
        let cursor = Cell::new((0, 0));
        let mouse = |flags, marker| mouse_sample(&cursor, (0, 0), flags, marker).0;
        let keys = KeyEdges::default();
        let keyboard = |flags, marker| {
            keys.decode(0x41, flags, marker, Instant::now())
                .unwrap()
                .source
        };
        for (flags, marker, expected) in [
            (0, MARKER, Synthetic),
            (0x02, 42, ExternalInjected),
            (0, 0, Physical),
        ] {
            assert_eq!(mouse(flags, marker), expected);
            assert_eq!(keyboard(flags, marker), expected);
        }
        assert_eq!(mouse(0x01, MARKER), Synthetic);
        assert_eq!(mouse(0x01, 0), ExternalInjected);
        assert_eq!(keyboard(0x10, MARKER), Synthetic);
        assert_eq!(keyboard(0x10, 0), ExternalInjected);
        // Extended key and key-up flags are not injection markers.
        assert_eq!(keyboard(0x81, 42), Physical);
    }

    #[test]
    fn hardware_motion_excludes_own_and_foreign_cursor_jumps() {
        use InputSource::*;
        let cursor = Cell::new((10, 20));
        for (flags, marker, point, origin, dx, dy) in [
            (1, MARKER, (-500, 400), Synthetic, -510., 380.),
            (0, 0, (-499, 399), Physical, 1., -1.),
            (1, 0, (800, 30), ExternalInjected, 1299., -369.),
            (2, 42, (1000, 60), ExternalInjected, 200., 30.),
            (0, 0, (1002, 60), Physical, 2., 0.),
        ] {
            assert_eq!(
                mouse_sample(&cursor, point, flags, marker),
                (origin, InputKind::Motion { dx, dy })
            );
        }
    }

    #[test]
    fn held_escape_rearms_only_on_release_from_the_same_source() {
        use InputSource::*;
        let keys = KeyEdges::default();
        let escape = |flags, marker| keys.decode(0x1b, flags, marker, Instant::now());
        let origins = [
            (0, 0, Physical),
            (0x10, 0, ExternalInjected),
            (0x10, MARKER, Synthetic),
        ];
        for (flags, marker, source) in origins {
            let down = escape(flags, marker).unwrap();
            assert_eq!(down.source, source);
            assert!(matches!(down.kind, InputKind::Key { key, pressed: true } if key == "Escape"));
            assert!(escape(flags, marker).is_none());
        }
        for (flags, marker, source) in origins {
            let up = escape(flags | 0x80, marker).unwrap();
            assert_eq!(up.source, source);
            assert!(matches!(up.kind, InputKind::Key { key, pressed: false } if key == "Escape"));
            for (other_flags, other_marker, other) in origins {
                if source != other {
                    assert!(escape(other_flags, other_marker).is_none());
                }
            }
            assert!(escape(flags, marker).is_some());
        }
    }

    #[test]
    fn f8_edges_survive_interleaving_without_exposing_typed_keys() {
        let keys = KeyEdges::default();
        let f8 = |flags, marker| keys.decode(0x77, flags, marker, Instant::now());
        let down = f8(0, 0).unwrap();
        assert_eq!(down.f8_edge(false), None);
        assert_eq!(down.f8_edge(true), Some(F8Edge::Down));
        for marker in [0, MARKER] {
            assert_eq!(f8(0x10, marker).unwrap().f8_edge(true), None);
            assert!(f8(0x10, marker).is_none());
            assert_eq!(f8(0x90, marker).unwrap().f8_edge(true), None);
            assert!(f8(0, 0).is_none());
        }
        for vk in [0x41, 0x31, 0xe7] {
            for (flags, pressed) in [(0, true), (0x80, false)] {
                assert_eq!(
                    keys.decode(vk, flags, 0, Instant::now()).unwrap().kind,
                    InputKind::Key {
                        key: "Key".into(),
                        pressed
                    }
                );
            }
        }
        assert!(keys.decode(0x1b, 0, 0, Instant::now()).is_some());
        assert!(f8(0, 0).is_none());
        assert_eq!(f8(0x80, 0).unwrap().f8_edge(true), Some(F8Edge::Up));
        assert_eq!(f8(0, 0).unwrap().f8_edge(true), Some(F8Edge::Down));
    }

    fn scrollable_card() -> ReviewScrollHit {
        ReviewScrollHit {
            window: 12,
            presentation_id: 91,
            // A 280 x 94 detail area at 150%, already in physical client pixels.
            viewport: Rect {
                x: 27,
                y: 75,
                width: 420,
                height: 141,
            },
        }
    }

    #[test]
    fn review_wheel_is_owned_once_by_the_displayed_desktop_card() {
        let hit = scrollable_card();
        let event = InputEvent {
            source: InputSource::Physical,
            at: Instant::now(),
            server_time_ms: None,
            kind: InputKind::Scroll { delta: -1 },
        };
        let mut owners = ScrollOwners::default();
        let point = (28, 76);
        assert!(owners.record(&event, hit, hit.window, point));
        let wheel = || ReviewWheel {
            hit,
            time: 42,
            screen: (100, 300),
            delta: -120,
        };
        let mut queue = VecDeque::from([wheel()]);
        assert!(wheel().take(&mut queue, hit.window, point));
        assert_eq!(owners.take(&event, Some(hit)), Some(hit.presentation_id));
        assert_eq!(owners.take(&event, Some(hit)), None);
    }

    #[test]
    fn review_scroll_belongs_only_to_the_physical_sample_and_displayed_card() {
        use tokio::time::Duration;
        let card = scrollable_card();
        let at = Instant::now();
        let sample = |n| InputEvent {
            source: InputSource::Physical,
            at: at + Duration::from_micros(n),
            server_time_ms: None,
            kind: InputKind::Scroll { delta: -1 },
        };
        let mut owners = ScrollOwners::default();
        owners.record(&sample(1), card, 12, (27, 75));
        owners.record(&sample(2), card, 12, (446, 215));
        // Same delta in the same millisecond, but only the two hits have a receipt.
        assert_eq!(owners.take(&sample(3), Some(card)), None);
        assert_eq!(owners.take(&sample(2), Some(card)), Some(91));
        assert_eq!(owners.take(&sample(1), Some(card)), Some(91));
        assert_eq!(owners.take(&sample(1), Some(card)), None);

        let next = ReviewScrollHit {
            presentation_id: 92,
            ..card
        };
        owners.record(&sample(4), card, 12, (28, 76));
        assert_eq!(owners.take(&sample(4), Some(next)), None);
        owners.record(&sample(5), next, 12, (28, 76));
        assert_eq!(owners.take(&sample(5), None), None);
    }

    #[test]
    fn injected_wheels_other_windows_and_chrome_have_no_review_owner() {
        use InputSource::*;
        let card = scrollable_card();
        let mut owners = ScrollOwners::default();
        for (source, delta, window, point) in [
            (Synthetic, 1, 12, (28, 76)),
            (ExternalInjected, -1, 12, (28, 76)),
            (Physical, 0, 12, (28, 76)),
            (Physical, 1, 0, (28, 76)),
            (Physical, 1, 13, (28, 76)),
            (Physical, 1, 12, (26, 75)),
            (Physical, 1, 12, (27, 74)),
            (Physical, 1, 12, (447, 75)),
            (Physical, 1, 12, (27, 216)),
        ] {
            let sample = InputEvent {
                source,
                at: Instant::now(),
                server_time_ms: None,
                kind: InputKind::Scroll { delta },
            };
            owners.record(&sample, card, window, point);
            assert_eq!(owners.take(&sample, Some(card)), None);
        }
    }
}

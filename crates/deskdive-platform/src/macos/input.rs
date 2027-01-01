//! macOS CoreGraphics (`cidre::cg`) input injection + `CGEventTap` physical takeover
//! monitor + isolated `emergency_release` (`B1 <= 100 ms & held_after = 0`).

use cidre::{cf, cg};
use deskdive_core::{
    Action, HoldInputs, InputCommand, InputOutcome, MouseButton, ReleaseOutcome, SessionClock,
    TakeoverEvent, TakeoverReceiver, TakeoverSender, TakeoverSource, Target, ViewportTransform,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

const DESKDIVE_MAC_SOURCE_TAG: i64 = 0x4445_534B_4D41_4331;
pub const KVK_SHIFT: cg::KeyCode = 0x38;
pub const CG_FLAG_SHIFT: u64 = cg::EventFlags::SHIFT.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MacOsTextEvent {
    FlagsChanged(cg::KeyCode, u64),
    Key(cg::KeyCode, bool, u64),
    Unicode(bool, Vec<u16>),
}

/// Plan ordered macOS CoreGraphics events for `Action::Text`: real US-ANSI virtual keycodes
/// (plus `FlagsChanged` Shift press/release) for ASCII/whitespace, UTF-16 fallback otherwise.
pub fn plan_macos_text_events(text: &str) -> Vec<MacOsTextEvent> {
    let mut events = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            let _ = chars.next();
        }
        if let Some((kc, shifted)) = ascii_char_to_macos_key(ch) {
            if shifted {
                events.extend([
                    MacOsTextEvent::FlagsChanged(KVK_SHIFT, CG_FLAG_SHIFT),
                    MacOsTextEvent::Key(kc, true, CG_FLAG_SHIFT),
                    MacOsTextEvent::Key(kc, false, CG_FLAG_SHIFT),
                    MacOsTextEvent::FlagsChanged(KVK_SHIFT, 0),
                ]);
            } else {
                events.extend([
                    MacOsTextEvent::Key(kc, true, 0),
                    MacOsTextEvent::Key(kc, false, 0),
                ]);
            }
        } else {
            let mut buf = [0u16; 2];
            let utf16 = ch.encode_utf16(&mut buf).to_vec();
            events.extend([
                MacOsTextEvent::Unicode(true, utf16.clone()),
                MacOsTextEvent::Unicode(false, utf16),
            ]);
        }
    }
    events
}

fn ascii_char_to_macos_key(ch: char) -> Option<(cg::KeyCode, bool)> {
    const SHIFTED: &[u8] = b"!@#$%^&*()_+{}|:\"<>?~";
    const UNSHIFTED: &[u8] = b"1234567890-=[]\\;',./`";
    let (base, shifted) = if ch == '\r' {
        ('\n', false)
    } else if ch.is_ascii_uppercase() {
        (ch.to_ascii_lowercase(), true)
    } else if let Some(idx) = SHIFTED.iter().position(|&b| u32::from(b) == u32::from(ch)) {
        (char::from(UNSHIFTED[idx]), true)
    } else {
        (ch, false)
    };
    // US-ANSI virtual keycodes from <Carbon/HIToolbox/Events.h> (0x00..=0x32; 0x0A is ISO).
    const KVK_TABLE: &[u8; 51] = b"asdfhgzxcv\0bqweryt123465=97-80]ou[ip\nlj'k;\\,/nm.\t `";
    let base_byte = u8::try_from(base).ok().filter(|&b| b != 0)?;
    KVK_TABLE
        .iter()
        .position(|&b| b == base_byte)
        .map(|kc| (kc as cg::KeyCode, shifted))
}

unsafe extern "C" {
    fn CGEventKeyboardSetUnicodeString(
        event: *mut cg::Event,
        string_length: usize,
        unicode_string: *const u16,
    );
}

pub struct MacOsInput {
    held_keycodes: Mutex<HashSet<cg::KeyCode>>,
    held_buttons: Mutex<HashSet<MouseButton>>,
    synthetic_until_us: Arc<AtomicU64>,
    takeover_tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    monitor_thread: Option<JoinHandle<()>>,
    clock: SessionClock,
}

impl MacOsInput {
    pub fn new(clock: SessionClock) -> Self {
        let (takeover_tx, _) = TakeoverReceiver::channel(64);
        let synthetic_until_us = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let monitor_thread = spawn_cg_takeover_monitor(
            clock.clone(),
            Arc::clone(&synthetic_until_us),
            takeover_tx.clone(),
            Arc::clone(&stop),
        );
        Self {
            held_keycodes: Mutex::new(HashSet::new()),
            held_buttons: Mutex::new(HashSet::new()),
            synthetic_until_us,
            takeover_tx,
            stop,
            monitor_thread,
            clock,
        }
    }

    pub fn inject(&self, cmd: InputCommand) -> InputOutcome {
        if !cg::event::access::post_preflight() {
            return InputOutcome::Rejected {
                reason: "macOS Accessibility/CGEventPost permission denied".to_string(),
            };
        }

        let main_bounds = cg::DirectDisplayId::main().bounds();
        let vt = cmd.transform.unwrap_or_else(|| ViewportTransform {
            monitor_id: "macos-main".to_string(),
            virtual_x: main_bounds.origin.x as i32,
            virtual_y: main_bounds.origin.y as i32,
            width: main_bounds.size.width.max(1.0) as u32,
            height: main_bounds.size.height.max(1.0) as u32,
            scale_factor: 1.0,
        });

        let to_cg_point = |target: &Target| -> Result<cg::Point, InputOutcome> {
            match target {
                Target::Point(pt) => {
                    let px = f64::from(vt.virtual_x) + pt.x * f64::from(vt.width);
                    let py = f64::from(vt.virtual_y) + pt.y * f64::from(vt.height);
                    Ok(cg::Point { x: px, y: py })
                }
                Target::Query(_) | Target::Node(_) => Err(InputOutcome::Rejected {
                    reason: "macOS backend requires resolved normalized Target::Point".to_string(),
                }),
            }
        };

        self.synthetic_until_us.store(
            self.clock.now_us().saturating_add(45_000),
            Ordering::Release,
        );

        match &cmd.action {
            Action::Move { target } => {
                let pt = match to_cg_point(target) {
                    Ok(p) => p,
                    Err(e) => return e,
                };
                post_mouse(cg::EventType::MOUSE_MOVED, pt, cg::MouseButton::Left);
            }
            Action::Click {
                target,
                button,
                count,
            } => {
                let pt = match to_cg_point(target) {
                    Ok(p) => p,
                    Err(e) => return e,
                };
                let (down, up, cg_btn) = cg_mouse(*button);
                post_mouse(cg::EventType::MOUSE_MOVED, pt, cg_btn);
                for _ in 0..(*count).max(1) {
                    post_mouse(down, pt, cg_btn);
                    post_mouse(up, pt, cg_btn);
                }
            }
            Action::Drag { from, to } => {
                let p0 = match to_cg_point(from) {
                    Ok(p) => p,
                    Err(e) => return e,
                };
                let p1 = match to_cg_point(to) {
                    Ok(p) => p,
                    Err(e) => return e,
                };
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.insert(MouseButton::Left);
                }
                post_mouse(cg::EventType::LEFT_MOUSE_DOWN, p0, cg::MouseButton::Left);
                post_mouse(cg::EventType::LEFT_MOUSE_DRAGGED, p1, cg::MouseButton::Left);
                post_mouse(cg::EventType::LEFT_MOUSE_UP, p1, cg::MouseButton::Left);
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.remove(&MouseButton::Left);
                }
            }
            Action::Scroll { target, delta } => {
                if let Ok(pt) = to_cg_point(target) {
                    post_mouse(cg::EventType::MOUSE_MOVED, pt, cg::MouseButton::Left);
                }
                if let Some(mut ev) = cg::Event::wheel_1(None, cg::ScrollEventUnit::Line, -*delta) {
                    ev.set_field_i64(
                        cg::EventField::EVENT_SOURCE_USER_DATA,
                        DESKDIVE_MAC_SOURCE_TAG,
                    );
                    ev.post(cg::EventTapLocation::Hid);
                }
            }
            Action::Key { chord } => {
                let mut codes = Vec::with_capacity(chord.len());
                for token in chord {
                    match key_name_to_macos_keycode(token) {
                        Some(kc) => codes.push(kc),
                        None => {
                            return InputOutcome::Rejected {
                                reason: format!("unmapped macOS key token '{token}'"),
                            };
                        }
                    }
                }
                if let Ok(mut held) = self.held_keycodes.lock() {
                    for &kc in &codes {
                        held.insert(kc);
                    }
                }
                for &kc in &codes {
                    post_key(kc, true);
                }
                for &kc in codes.iter().rev() {
                    post_key(kc, false);
                }
                if let Ok(mut held) = self.held_keycodes.lock() {
                    for &kc in &codes {
                        held.remove(&kc);
                    }
                }
            }
            Action::Text { value } => {
                let events = plan_macos_text_events(value);
                if let Err(reason) = self.post_text_events(&events) {
                    return InputOutcome::Uncertain { reason };
                }
            }
            Action::Hold { inputs, .. } => match inputs {
                HoldInputs::Keys { keys, modifier } => {
                    let mut codes = Vec::new();
                    if let Some(m) = modifier
                        && let Some(kc) = key_name_to_macos_keycode(m)
                    {
                        codes.push(kc);
                    }
                    for k in keys {
                        if let Some(kc) = key_name_to_macos_keycode(k) {
                            codes.push(kc);
                        }
                    }
                    if codes.is_empty() {
                        return InputOutcome::Rejected {
                            reason: "unmapped macOS hold keys".to_string(),
                        };
                    }
                    if let Ok(mut held) = self.held_keycodes.lock() {
                        for &kc in &codes {
                            held.insert(kc);
                        }
                    }
                    for kc in codes {
                        post_key(kc, true);
                    }
                }
                HoldInputs::Button { button, anchor } => {
                    let pt = cg::Point {
                        x: f64::from(vt.virtual_x) + anchor.x * f64::from(vt.width),
                        y: f64::from(vt.virtual_y) + anchor.y * f64::from(vt.height),
                    };
                    let (down, _, cg_btn) = cg_mouse(*button);
                    if let Ok(mut held) = self.held_buttons.lock() {
                        held.insert(*button);
                    }
                    post_mouse(down, pt, cg_btn);
                }
            },
            Action::Release | Action::ReleaseAll => {
                let rel = self.emergency_release();
                return if rel.held_after == 0 {
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                } else {
                    InputOutcome::Uncertain {
                        reason: rel.error.unwrap_or_else(|| "release failed".to_string()),
                    }
                };
            }
            Action::Wait { duration } => {
                thread::sleep(*duration);
            }
            Action::Inspect { .. } | Action::Annotate { .. } => {}
        }

        InputOutcome::Applied {
            partial_count: None,
        }
    }

    pub fn emergency_release(&self) -> ReleaseOutcome {
        let started = Instant::now();
        self.synthetic_until_us.store(
            self.clock.now_us().saturating_add(30_000),
            Ordering::Release,
        );

        let pt = cg::Point { x: 0.0, y: 0.0 };
        if let Ok(mut held) = self.held_buttons.lock() {
            for btn in held.drain() {
                let (_, up, cg_btn) = cg_mouse(btn);
                post_mouse(up, pt, cg_btn);
            }
        }
        if let Ok(mut held) = self.held_keycodes.lock() {
            for kc in held.drain() {
                post_key(kc, false);
            }
        }
        // Defensive release of macOS modifier keycodes (Cmd/Shift/Opt/Ctrl).
        for kc in [54u16, 55, 56, 58, 59, 60, 61, 62] {
            post_key(kc, false);
        }

        let held_after = self.held_buttons.lock().map_or(0, |g| g.len() as u32)
            + self.held_keycodes.lock().map_or(0, |g| g.len() as u32);
        ReleaseOutcome {
            held_after,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        }
    }

    pub fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.takeover_tx.subscribe()
    }

    fn post_text_events(&self, events: &[MacOsTextEvent]) -> Result<(), String> {
        let (mut shift_held, mut shift_tracked) = (false, false);
        let res = events.iter().try_for_each(|step| match step {
            MacOsTextEvent::FlagsChanged(kc, fl) => {
                let pressed = (*fl & CG_FLAG_SHIFT) != 0;
                if *kc == KVK_SHIFT
                    && pressed
                    && self.held_keycodes.lock().is_ok_and(|mut h| {
                        h.insert(KVK_SHIFT);
                        true
                    })
                {
                    shift_tracked = true;
                }
                post_text_cg(*kc, pressed, *fl, Some(cg::EventType::FLAGS_CHANGED), None)?;
                if *kc == KVK_SHIFT {
                    shift_held = pressed;
                    if !pressed && shift_tracked {
                        let _ = self.held_keycodes.lock().map(|mut h| h.remove(&KVK_SHIFT));
                        shift_tracked = false;
                    }
                }
                Ok(())
            }
            MacOsTextEvent::Key(kc, down, fl) => post_text_cg(*kc, *down, *fl, None, None),
            MacOsTextEvent::Unicode(down, u) => post_text_cg(0, *down, 0, None, Some(u)),
        });
        if shift_held {
            let _ = post_text_cg(
                KVK_SHIFT,
                false,
                0,
                Some(cg::EventType::FLAGS_CHANGED),
                None,
            );
        }
        if shift_tracked {
            let _ = self.held_keycodes.lock().map(|mut h| h.remove(&KVK_SHIFT));
        }
        res
    }
}

impl Drop for MacOsInput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.monitor_thread.take() {
            let _ = h.join();
        }
    }
}

struct TapCtx {
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    tx: TakeoverSender,
}

extern "C" fn on_cg_tap_event(
    _proxy: *mut cg::EventTapProxy,
    event_type: cg::EventType,
    event: &mut cg::Event,
    user_info: *mut TapCtx,
) -> Option<&cg::Event> {
    if user_info.is_null() {
        return Some(event);
    }
    let ctx = unsafe { &*user_info };
    if event.field_i64(cg::EventField::EVENT_SOURCE_USER_DATA) == DESKDIVE_MAC_SOURCE_TAG {
        return Some(event);
    }
    let now = ctx.clock.now_us();
    if now <= ctx.synthetic_until_us.load(Ordering::Acquire) {
        return Some(event);
    }
    let source = if event_type == cg::EventType::KEY_DOWN {
        Some(TakeoverSource::Keyboard)
    } else if event_type == cg::EventType::LEFT_MOUSE_DOWN
        || event_type == cg::EventType::RIGHT_MOUSE_DOWN
        || event_type == cg::EventType::MOUSE_MOVED
    {
        Some(TakeoverSource::Mouse)
    } else {
        None
    };
    if let Some(source) = source {
        let _ = ctx.tx.send(TakeoverEvent {
            mono_us: now,
            source,
        });
    }
    Some(event)
}

fn spawn_cg_takeover_monitor(
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    tx: TakeoverSender,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    if !cg::event::access::listen_preflight() {
        return None;
    }
    thread::Builder::new()
        .name("deskdive-macos-takeover".to_string())
        .spawn(move || {
            let ctx = Box::new(TapCtx {
                clock,
                synthetic_until_us,
                tx,
            });
            let ctx_ptr = Box::into_raw(ctx);
            let mask = cg::EventType::KEY_DOWN.mask()
                | cg::EventType::LEFT_MOUSE_DOWN.mask()
                | cg::EventType::RIGHT_MOUSE_DOWN.mask()
                | cg::EventType::MOUSE_MOVED.mask();
            if let Some(tap) = cg::event::EventTap::new(
                cg::EventTapLocation::Hid,
                cg::EventTapPlacement::TailAppend,
                cg::EventTapOpts::LISTEN_ONLY,
                mask,
                on_cg_tap_event,
                ctx_ptr,
            ) && let Some(src) = tap.run_loop_src(0)
            {
                let rl = cf::RunLoop::current();
                rl.add_src(&src, cf::RunLoopMode::common());
                while !stop.load(Ordering::Acquire) {
                    let _ = cf::RunLoop::run_in_mode(cf::RunLoopMode::default(), 0.04, false);
                }
            }
            unsafe {
                drop(Box::from_raw(ctx_ptr));
            }
        })
        .ok()
}

fn post_mouse(ev_type: cg::EventType, pt: cg::Point, btn: cg::MouseButton) {
    if let Some(mut ev) = cg::Event::mouse(None, ev_type, pt, btn) {
        ev.set_field_i64(
            cg::EventField::EVENT_SOURCE_USER_DATA,
            DESKDIVE_MAC_SOURCE_TAG,
        );
        ev.post(cg::EventTapLocation::Hid);
    }
}

fn post_key(kc: cg::KeyCode, down: bool) {
    if let Some(mut ev) = cg::Event::keyboard(None, kc, down) {
        ev.set_field_i64(
            cg::EventField::EVENT_SOURCE_USER_DATA,
            DESKDIVE_MAC_SOURCE_TAG,
        );
        ev.post(cg::EventTapLocation::Hid);
    }
}

fn post_text_cg(
    kc: cg::KeyCode,
    down: bool,
    flags: u64,
    ev_type: Option<cg::EventType>,
    utf16: Option<&[u16]>,
) -> Result<(), String> {
    let mut ev = cg::Event::keyboard(None, kc, down)
        .ok_or_else(|| format!("failed to create macOS keyboard event for keycode {kc:#04x}"))?;
    if let Some(ty) = ev_type {
        ev.set_type(ty);
    }
    ev.set_flags(cg::EventFlags(flags));
    if let Some(u) = utf16 {
        unsafe { CGEventKeyboardSetUnicodeString(&mut *ev, u.len(), u.as_ptr()) };
    }
    ev.set_field_i64(
        cg::EventField::EVENT_SOURCE_USER_DATA,
        DESKDIVE_MAC_SOURCE_TAG,
    );
    ev.post(cg::EventTapLocation::Hid);
    Ok(())
}

fn cg_mouse(btn: MouseButton) -> (cg::EventType, cg::EventType, cg::MouseButton) {
    match btn {
        MouseButton::Left => (
            cg::EventType::LEFT_MOUSE_DOWN,
            cg::EventType::LEFT_MOUSE_UP,
            cg::MouseButton::Left,
        ),
        MouseButton::Right => (
            cg::EventType::RIGHT_MOUSE_DOWN,
            cg::EventType::RIGHT_MOUSE_UP,
            cg::MouseButton::Right,
        ),
        MouseButton::Middle => (
            cg::EventType::OHTER_MOUSE_DOWN,
            cg::EventType::OHTER_MOUSE_UP,
            cg::MouseButton::Center,
        ),
    }
}

fn key_name_to_macos_keycode(key: &str) -> Option<cg::KeyCode> {
    match key.trim().to_ascii_lowercase().as_str() {
        "a" => Some(0x00),
        "s" => Some(0x01),
        "d" => Some(0x02),
        "f" => Some(0x03),
        "h" => Some(0x04),
        "g" => Some(0x05),
        "z" => Some(0x06),
        "x" => Some(0x07),
        "c" => Some(0x08),
        "v" => Some(0x09),
        "b" => Some(0x0B),
        "q" => Some(0x0C),
        "w" => Some(0x0D),
        "e" => Some(0x0E),
        "r" => Some(0x0F),
        "y" => Some(0x10),
        "t" => Some(0x11),
        "1" => Some(0x12),
        "2" => Some(0x13),
        "3" => Some(0x14),
        "4" => Some(0x15),
        "6" => Some(0x16),
        "5" => Some(0x17),
        "9" => Some(0x19),
        "7" => Some(0x1A),
        "8" => Some(0x1C),
        "0" => Some(0x1D),
        "o" => Some(0x1F),
        "u" => Some(0x20),
        "i" => Some(0x22),
        "p" => Some(0x23),
        "return" | "enter" => Some(0x24),
        "l" => Some(0x25),
        "j" => Some(0x26),
        "k" => Some(0x28),
        "n" => Some(0x2D),
        "m" => Some(0x2E),
        "tab" => Some(0x30),
        "space" => Some(0x31),
        "backspace" | "delete" => Some(0x33),
        "escape" | "esc" => Some(0x35),
        "cmd" | "command" | "super" | "meta" => Some(0x37),
        "shift" => Some(0x38),
        "alt" | "option" => Some(0x3A),
        "ctrl" | "control" => Some(0x3B),
        "left" => Some(0x7B),
        "right" => Some(0x7C),
        "down" => Some(0x7D),
        "up" => Some(0x7E),
        _ => None,
    }
}

//! macOS CoreGraphics (`cidre::cg`) input injection + `CGEventTap` physical takeover
//! monitor + isolated `emergency_release` (`B1 <= 100 ms & held_after = 0`).

use cidre::{arc, cf, cg};
use deskdive_core::{
    Action, HoldInputs, InputCommand, InputOutcome, MouseButton, ReleaseOutcome, SessionClock,
    TakeoverDeadbandFilter, TakeoverEvent, TakeoverReceiver, TakeoverSender, TakeoverSource,
    Target, ViewportTransform,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

const DESKDIVE_MAC_SOURCE_TAG: i64 = 0x4445_534B_4D41_4331;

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
    armed: Arc<AtomicBool>,
    filter: Arc<Mutex<TakeoverDeadbandFilter>>,
    takeover_tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    monitor_thread: Option<JoinHandle<()>>,
}

impl MacOsInput {
    pub fn new(clock: SessionClock) -> Self {
        let (takeover_tx, _) = TakeoverReceiver::channel(64);
        let armed = Arc::new(AtomicBool::new(true));
        let filter = Arc::new(Mutex::new(TakeoverDeadbandFilter::new(12)));
        let stop = Arc::new(AtomicBool::new(false));
        let monitor_thread = spawn_cg_takeover_monitor(
            clock,
            Arc::clone(&armed),
            Arc::clone(&filter),
            takeover_tx.clone(),
            Arc::clone(&stop),
        );
        Self {
            held_keycodes: Mutex::new(HashSet::new()),
            held_buttons: Mutex::new(HashSet::new()),
            armed,
            filter,
            takeover_tx,
            stop,
            monitor_thread,
        }
    }

    pub fn set_takeover_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::Release);
        if !armed && let Ok(mut filter) = self.filter.lock() {
            filter.reset();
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
                    let (px, py) = vt.project_logical_point(*pt);
                    Ok(cg::Point { x: px, y: py })
                }
                Target::Query(_) | Target::Node(_) => Err(InputOutcome::Rejected {
                    reason: "macOS backend requires resolved normalized Target::Point".to_string(),
                }),
            }
        };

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
                if let Some(ev) = cg::Event::wheel_1(None, cg::ScrollEventUnit::Line, -*delta) {
                    tag_and_post(ev);
                }
            }
            Action::Key { chord } => {
                let (codes, flags) = match resolve_macos_chord(chord.iter().map(String::as_str)) {
                    Ok(v) => v,
                    Err(reason) => return InputOutcome::Rejected { reason },
                };
                self.post_chord(&codes, flags, true);
            }
            Action::Text { value } => {
                let mut chars = value.chars().peekable();
                while let Some(ch) = chars.next() {
                    if ch == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    let mut utf16 = [0u16; 2];
                    let slice = ch.encode_utf16(&mut utf16);
                    if let Some((kc, needs_shift)) = char_to_macos_key(ch) {
                        let flags = needs_shift.then_some(cg::EventFlags::SHIFT);
                        if needs_shift {
                            post_key_event(0x38, true, None, None);
                        }
                        post_key_event(kc, true, flags, Some(slice));
                        post_key_event(kc, false, flags, Some(slice));
                        if needs_shift {
                            post_key_event(0x38, false, None, None);
                        }
                    } else {
                        post_key_event(0, true, None, Some(slice));
                        post_key_event(0, false, None, Some(slice));
                    }
                }
            }
            Action::Hold { inputs, .. } => match inputs {
                HoldInputs::Keys { keys, modifier } => {
                    let tokens = modifier
                        .iter()
                        .map(String::as_str)
                        .chain(keys.iter().map(String::as_str));
                    let (codes, flags) = match resolve_macos_chord(tokens) {
                        Ok(v) => v,
                        Err(reason) => return InputOutcome::Rejected { reason },
                    };
                    self.post_chord(&codes, flags, false);
                }
                HoldInputs::Button { button, anchor } => {
                    let (px, py) = vt.project_logical_point(*anchor);
                    let pt = cg::Point { x: px, y: py };
                    let (down, _, cg_btn) = cg_mouse(*button);
                    if let Ok(mut held) = self.held_buttons.lock() {
                        held.insert(*button);
                    }
                    post_mouse(down, pt, cg_btn);
                }
            },
            Action::Release | Action::ReleaseAll => {
                let rel = if matches!(cmd.action, Action::Release) {
                    self.release_owned_holds()
                } else {
                    self.emergency_release()
                };
                return rel.into_input_outcome();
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

    fn post_chord(&self, codes: &[cg::KeyCode], flags: cg::EventFlags, release: bool) {
        if let Ok(mut held) = self.held_keycodes.lock() {
            held.extend(codes.iter().copied());
        }
        for &kc in codes {
            let f = (!is_modifier_keycode(kc)).then_some(flags);
            post_key_event(kc, true, f, None);
        }
        if release {
            for &kc in codes.iter().rev() {
                let f = (!is_modifier_keycode(kc)).then_some(flags);
                post_key_event(kc, false, f, None);
            }
            if let Ok(mut held) = self.held_keycodes.lock() {
                for &kc in codes {
                    held.remove(&kc);
                }
            }
        }
    }

    fn release_inputs(&self, sweep_modifiers: bool) -> ReleaseOutcome {
        let started = Instant::now();
        let pt = cg::Point { x: 0.0, y: 0.0 };
        if let Ok(mut held) = self.held_buttons.lock() {
            for btn in held.drain() {
                let (_, up, cg_btn) = cg_mouse(btn);
                post_mouse(up, pt, cg_btn);
            }
        }
        if let Ok(mut held) = self.held_keycodes.lock() {
            for kc in held.drain() {
                post_key_event(kc, false, None, None);
            }
        }
        if sweep_modifiers {
            // Defensive release of macOS modifier keycodes (Cmd/Shift/Opt/Ctrl).
            for kc in [54u16, 55, 56, 58, 59, 60, 61, 62] {
                post_key_event(kc, false, None, None);
            }
        }

        let held_after = self.held_buttons.lock().map_or(0, |g| g.len() as u32)
            + self.held_keycodes.lock().map_or(0, |g| g.len() as u32);
        ReleaseOutcome {
            held_after,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        }
    }

    pub fn release_owned_holds(&self) -> ReleaseOutcome {
        self.release_inputs(false)
    }

    pub fn emergency_release(&self) -> ReleaseOutcome {
        self.release_inputs(true)
    }

    pub fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.takeover_tx.subscribe()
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
    armed: Arc<AtomicBool>,
    filter: Arc<Mutex<TakeoverDeadbandFilter>>,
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
        if event_type == cg::EventType::MOUSE_MOVED
            && let Ok(mut filter) = ctx.filter.lock()
        {
            let loc = event.location();
            filter.reseed_abs_origin(loc.x.round() as i32, loc.y.round() as i32);
        }
        return Some(event);
    }
    let now = ctx.clock.now_us();
    let is_armed = ctx.armed.load(Ordering::Acquire);
    let source = if event_type == cg::EventType::KEY_DOWN {
        let keycode = event.field_i64(cg::EventField::KEYBOARD_EVENT_KEYCODE);
        if keycode == 0x35
            && ctx
                .filter
                .lock()
                .is_ok_and(|mut filter| filter.on_escape_press(now))
        {
            Some(TakeoverSource::Hotkey)
        } else if is_armed {
            Some(TakeoverSource::Keyboard)
        } else {
            if let Ok(mut filter) = ctx.filter.lock() {
                filter.reset();
            }
            None
        }
    } else if !is_armed {
        if let Ok(mut filter) = ctx.filter.lock() {
            filter.reset();
        }
        None
    } else if event_type == cg::EventType::LEFT_MOUSE_DOWN
        || event_type == cg::EventType::RIGHT_MOUSE_DOWN
    {
        Some(TakeoverSource::Mouse)
    } else if event_type == cg::EventType::MOUSE_MOVED {
        let loc = event.location();
        ctx.filter
            .lock()
            .is_ok_and(|mut filter| {
                filter.on_abs_position(loc.x.round() as i32, loc.y.round() as i32)
            })
            .then_some(TakeoverSource::Mouse)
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
    armed: Arc<AtomicBool>,
    filter: Arc<Mutex<TakeoverDeadbandFilter>>,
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
                armed,
                filter,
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

fn tag_and_post(mut ev: arc::R<cg::Event>) {
    ev.set_field_i64(
        cg::EventField::EVENT_SOURCE_USER_DATA,
        DESKDIVE_MAC_SOURCE_TAG,
    );
    ev.post(cg::EventTapLocation::Hid);
}

fn post_mouse(ev_type: cg::EventType, pt: cg::Point, btn: cg::MouseButton) {
    if let Some(ev) = cg::Event::mouse(None, ev_type, pt, btn) {
        tag_and_post(ev);
    }
}

fn post_key_event(
    kc: cg::KeyCode,
    down: bool,
    flags: Option<cg::EventFlags>,
    utf16: Option<&[u16]>,
) {
    if let Some(mut ev) = cg::Event::keyboard(None, kc, down) {
        if let Some(f) = flags {
            ev.set_flags(f);
        }
        if let Some(s) = utf16 {
            unsafe {
                CGEventKeyboardSetUnicodeString(&mut *ev, s.len(), s.as_ptr());
            }
        }
        tag_and_post(ev);
    }
}

fn resolve_macos_chord<'a>(
    tokens: impl IntoIterator<Item = &'a str>,
) -> Result<(Vec<cg::KeyCode>, cg::EventFlags), String> {
    let mut codes = Vec::new();
    let mut needs_shift = false;
    for token in tokens {
        let (kc, shift) = key_name_to_macos_key(token)
            .ok_or_else(|| format!("unmapped macOS key token '{token}'"))?;
        needs_shift |= shift;
        codes.push(kc);
    }
    if codes.is_empty() {
        return Err("unmapped macOS key chord".to_string());
    }
    if needs_shift && !codes.iter().any(|&kc| kc == 0x38 || kc == 0x3C) {
        codes.insert(0, 0x38);
    }
    let flags = modifier_flags_for_codes(&codes);
    Ok((codes, flags))
}

fn is_modifier_keycode(kc: cg::KeyCode) -> bool {
    matches!(kc, 0x36 | 0x37 | 0x38 | 0x3A | 0x3B | 0x3C | 0x3D | 0x3E)
}

fn modifier_flags_for_codes(codes: &[cg::KeyCode]) -> cg::EventFlags {
    let mut flags = cg::EventFlags(0);
    for &kc in codes {
        match kc {
            0x36 | 0x37 => flags |= cg::EventFlags::CMD,
            0x38 | 0x3C => flags |= cg::EventFlags::SHIFT,
            0x3A | 0x3D => flags |= cg::EventFlags::ALT,
            0x3B | 0x3E => flags |= cg::EventFlags::CTRL,
            _ => {}
        }
    }
    flags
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

fn char_to_macos_key(ch: char) -> Option<(cg::KeyCode, bool)> {
    const SHIFTED_PAIRS: &[u8] = b"!1@2#3$4%5^6&7*8(9)0_-+={[}]|\\:;\"'<,>.?/~`";
    const ANSI_KEYCODES: &[u8; 51] = b"asdfhgzxcv\0bqweryt123465=97-80]ou[ip\nlj'k;\\,/nm.\t `";
    if !ch.is_ascii() {
        return None;
    }
    let b = ch as u8;
    let (base, shifted) = if b.is_ascii_uppercase() {
        (b.to_ascii_lowercase(), true)
    } else if b == b'\r' {
        (b'\n', false)
    } else if let Some(pair) = SHIFTED_PAIRS.as_chunks::<2>().0.iter().find(|p| p[0] == b) {
        (pair[1], true)
    } else {
        (b, false)
    };
    (base != 0)
        .then(|| ANSI_KEYCODES.iter().position(|&c| c == base))
        .flatten()
        .map(|idx| (idx as cg::KeyCode, shifted))
}

fn key_name_to_macos_key(key: &str) -> Option<(cg::KeyCode, bool)> {
    let trimmed = key.trim();
    if let Some(ch) = single_char(key).or_else(|| single_char(trimmed))
        && let Some(mapped) = char_to_macos_key(ch)
    {
        return Some(mapped);
    }
    let kc = match trimmed.to_ascii_lowercase().as_str() {
        "return" | "enter" => 0x24,
        "tab" => 0x30,
        "space" => 0x31,
        "backspace" => 0x33,
        "delete" | "forwarddelete" | "forward_delete" | "del" => 0x75,
        "escape" | "esc" => 0x35,
        "cmd" | "command" | "super" | "meta" | "win" => 0x37,
        "rshift" | "rightshift" | "right_shift" => 0x3C,
        "shift" | "lshift" | "leftshift" | "left_shift" => 0x38,
        "capslock" | "caps_lock" => 0x39,
        "alt" | "option" | "lalt" | "opt" => 0x3A,
        "ctrl" | "control" | "lctrl" => 0x3B,
        "f1" => 0x7A,
        "f2" => 0x78,
        "f3" => 0x63,
        "f4" => 0x76,
        "f5" => 0x60,
        "f6" => 0x61,
        "f7" => 0x62,
        "f8" => 0x64,
        "f9" => 0x65,
        "f10" => 0x6D,
        "f11" => 0x67,
        "f12" => 0x6F,
        "home" => 0x73,
        "pageup" | "page_up" | "pgup" => 0x74,
        "end" => 0x77,
        "pagedown" | "page_down" | "pgdn" => 0x79,
        "left" | "arrowleft" => 0x7B,
        "right" | "arrowright" => 0x7C,
        "down" | "arrowdown" => 0x7D,
        "up" | "arrowup" => 0x7E,
        _ => return None,
    };
    Some((kc, false))
}

fn single_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let ch = chars.next()?;
    chars.next().is_none().then_some(ch)
}

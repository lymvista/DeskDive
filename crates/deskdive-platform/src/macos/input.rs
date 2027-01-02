//! macOS CoreGraphics (`cidre::cg`) input injection + `CGEventTap` physical takeover
//! monitor + isolated `emergency_release` (`B1 <= 100 ms & held_after = 0`).

use crate::keys::{Plan, cg_mouse, char_to_macos_key, macos_key, plan};
use crate::takeover::{APPLIED, Holds, Press, Takeover, TakeoverGate, dispatch};
use cidre::{arc, cf, cg};
use deskdive_core::{
    DesktopInput, EscapeEvent, InputCommand, InputOutcome, MouseButton, ReleaseOutcome,
    SemanticAction, SessionClock, TakeoverReceiver, ViewportTransform,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};
use std::time::Instant;

const DESKDIVE_MAC_SOURCE_TAG: i64 = deskdive_core::SYNTHETIC_INPUT_MARKER as i64;

unsafe extern "C" {
    fn CGEventKeyboardSetUnicodeString(
        event: *mut cg::Event,
        string_length: usize,
        unicode_string: *const u16,
    );
}

pub struct MacOsInput {
    held: Holds<Press<cg::KeyCode>>,
    monitor: Arc<Takeover>,
    monitor_thread: Option<JoinHandle<()>>,
}

impl MacOsInput {
    pub fn new(clock: SessionClock) -> Self {
        let monitor = Takeover::new(clock);
        Self {
            held: Holds::default(),
            monitor_thread: spawn_cg_takeover_monitor(monitor.clone()),
            monitor,
        }
    }

    fn button(&self, b: MouseButton, point: cg::Point, down: bool) -> Result<(), String> {
        let (press, up, button) = cg_mouse(b);
        self.held.edge(Press::Button(b), down, |is_down| {
            post_mouse(if is_down { press } else { up }, point, button)
        })
    }

    fn key(
        &self,
        kc: cg::KeyCode,
        down: bool,
        flags: Option<cg::EventFlags>,
        text: Option<&[u16]>,
    ) -> Result<(), String> {
        self.held.edge(Press::Key(kc), down, |press| {
            post_key_event(kc, press, flags, text)
        })
    }

    fn submit(&self, cmd: InputCommand) -> Result<InputOutcome, String> {
        if !cg::event::access::post_preflight() {
            return Err("macOS Accessibility/CGEventPost permission denied".into());
        }
        let main_bounds = cg::DirectDisplayId::main().bounds();
        let vt = cmd.transform.unwrap_or_else(|| ViewportTransform {
            monitor_id: "macos-main".into(),
            virtual_x: main_bounds.origin.x as i32,
            virtual_y: main_bounds.origin.y as i32,
            width: main_bounds.size.width as u32,
            height: main_bounds.size.height as u32,
            scale_factor: 1.0,
        });
        let project = |pt| {
            let (x, y) = vt.checked_project_logical_point(pt)?;
            Some(cg::Point { x, y })
        };
        let motion = |pt| post_mouse(cg::EventType::MOUSE_MOVED, pt, cg::MouseButton::Left);
        match plan(&cmd.action, project, macos_key)? {
            Plan::Move(pt) => motion(pt)?,
            Plan::Click(pt, b, count) => {
                motion(pt)?;
                for _ in 0..count {
                    self.button(b, pt, true)?;
                    self.button(b, pt, false)?;
                }
            }
            Plan::Drag(start, end) => {
                self.button(MouseButton::Left, start, true)?;
                let moved = post_mouse(
                    cg::EventType::LEFT_MOUSE_DRAGGED,
                    end,
                    cg::MouseButton::Left,
                );
                self.button(MouseButton::Left, end, false)?;
                moved?;
            }
            Plan::Scroll(pt, delta) => {
                let amount = delta.checked_neg().ok_or("wheel delta overflow")?;
                motion(pt)?;
                let ev = cg::Event::wheel_1(None, cg::ScrollEventUnit::Line, amount)
                    .ok_or("failed to create wheel event")?;
                tag_and_post(ev);
            }
            Plan::Keys(mapped, hold) => {
                let mut codes: Vec<_> = mapped.iter().map(|&(kc, _)| kc).collect();
                if mapped.iter().any(|k| k.1) && !codes.iter().any(|&kc| matches!(kc, 0x38 | 0x3c))
                {
                    codes.insert(0, 0x38);
                }
                let flags = modifier_flags_for_codes(&codes);
                for &kc in &codes {
                    self.key(kc, true, (!is_modifier_keycode(kc)).then_some(flags), None)?;
                }
                if !hold {
                    for kc in codes.into_iter().rev() {
                        self.key(kc, false, (!is_modifier_keycode(kc)).then_some(flags), None)?;
                    }
                }
            }
            Plan::Hold(b, pt) => self.button(b, pt, true)?,
            Plan::Text(value) => {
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
                            self.key(0x38, true, None, None)?;
                        }
                        self.key(kc, true, flags, Some(slice))?;
                        self.key(kc, false, flags, Some(slice))?;
                        if needs_shift {
                            self.key(0x38, false, None, None)?;
                        }
                    } else {
                        self.key(0, true, None, Some(slice))?;
                        self.key(0, false, None, Some(slice))?;
                    }
                }
            }
        }
        Ok(APPLIED)
    }
}

pub(crate) fn open_url(url: &str) -> Result<(), String> {
    crate::run_helper("/usr/bin/open", &[url], None, false).map(drop)
}

pub(crate) fn launch(app: &str) -> Result<(), String> {
    let trimmed = app.trim_end_matches('/');
    if std::path::Path::new(trimmed).is_absolute()
        && !trimmed.to_ascii_lowercase().ends_with(".app")
    {
        return crate::launch_executable(app);
    }
    crate::run_helper("/usr/bin/open", &["-a", trimmed], None, false).map(drop)
}

fn focus_window(target: &str) -> Result<InputOutcome, String> {
    const SCRIPT: &str = r#"on run argv
    set wanted to last item of argv
    tell application "System Events"
        ignoring case
            set proc to first application process whose name contains wanted
        end ignoring
        set chosen to name of proc
        set frontmost of proc to true
        repeat 10 times
            if (name of first application process whose frontmost is true) is chosen then return "active"
            delay 0.02
        end repeat
        return "unconfirmed"
    end tell
end run"#;
    let status = crate::run_helper(
        "/usr/bin/osascript",
        &["-e", SCRIPT, "--", target],
        None,
        true,
    )?;
    if status == b"active\n" {
        Ok(APPLIED)
    } else {
        Ok(InputOutcome::Uncertain {
            reason: "frontmost application unconfirmed".into(),
        })
    }
}

impl DesktopInput for MacOsInput {
    fn execute_semantic(&self, action: &SemanticAction) -> InputOutcome {
        crate::semantic(self, &self.monitor, action, focus_window, |text| {
            crate::copy_verified(text, ("/usr/bin/pbcopy", &[]), ("/usr/bin/pbpaste", &[]))?;
            Ok(None)
        })
    }

    fn inject(&self, cmd: InputCommand) -> InputOutcome {
        dispatch(self, cmd, |cmd| self.submit(cmd))
    }
    fn emergency_release(&self) -> ReleaseOutcome {
        self.monitor.interrupts.fetch_add(1, Ordering::AcqRel);
        self.held.release(Instant::now(), |input| {
            if !cg::event::access::post_preflight() {
                return Err("CGEventPost permission denied".into());
            }
            match input {
                Press::Key(kc) => post_key_event(kc, false, None, None),
                Press::Button(b) => {
                    let (_, up, button) = cg_mouse(b);
                    let pt = cg::Event::with_src(None)
                        .ok_or("cannot read pointer location")?
                        .location();
                    post_mouse(up, pt, button)
                }
            }
        })
    }
    fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.monitor.tx.subscribe()
    }
    fn set_takeover_armed(&self, armed: bool) {
        self.monitor.arm(armed);
    }
}

impl Drop for MacOsInput {
    fn drop(&mut self) {
        self.monitor.stop.store(true, Ordering::Release);
        if let Some(h) = self.monitor_thread.take() {
            let _ = h.join();
        }
    }
}

extern "C" fn on_cg_tap_event(
    _proxy: *mut cg::EventTapProxy,
    kind: cg::EventType,
    event: &mut cg::Event,
    user_info: *mut TakeoverGate,
) -> Option<&cg::Event> {
    use cg::EventType as E;
    // The tap only runs on its owning thread, with the gate alive until removal.
    let gate = unsafe { user_info.as_mut() }?;
    let tagged = event.field_i64(cg::EventField::EVENT_SOURCE_USER_DATA) == DESKDIVE_MAC_SOURCE_TAG;
    if kind == E::MOUSE_MOVED {
        let loc = event.location();
        gate.absolute(loc.x.round() as i32, loc.y.round() as i32, tagged);
    } else if !tagged {
        match kind {
            E::KEY_DOWN | E::KEY_UP => {
                let edge = if kind == E::KEY_UP {
                    EscapeEvent::Up
                } else if event.is_kb_autorepeat() {
                    EscapeEvent::Repeat
                } else {
                    EscapeEvent::Down
                };
                gate.key(event.kb_key_code() == 0x35, edge);
            }
            E::LEFT_MOUSE_DOWN | E::RIGHT_MOUSE_DOWN | E::OHTER_MOUSE_DOWN => gate.button(),
            _ => (),
        }
    }
    Some(event)
}

fn spawn_cg_takeover_monitor(monitor: Arc<Takeover>) -> Option<JoinHandle<()>> {
    if !cg::event::access::listen_preflight() {
        return None;
    }
    thread::Builder::new()
        .name("deskdive-macos-takeover".into())
        .spawn(move || {
            let mut gate = TakeoverGate::new(monitor.clone(), 0);
            let mask = cg::EventType::KEY_DOWN.mask()
                | cg::EventType::KEY_UP.mask()
                | cg::EventType::OHTER_MOUSE_DOWN.mask()
                | cg::EventType::LEFT_MOUSE_DOWN.mask()
                | cg::EventType::RIGHT_MOUSE_DOWN.mask()
                | cg::EventType::MOUSE_MOVED.mask();
            if let Some(tap) = cg::event::EventTap::new(
                cg::EventTapLocation::Hid,
                cg::EventTapPlacement::TailAppend,
                cg::EventTapOpts::LISTEN_ONLY,
                mask,
                on_cg_tap_event,
                &mut gate,
            ) && let Some(src) = tap.run_loop_src(0)
            {
                let rl = cf::RunLoop::current();
                rl.add_src(&src, cf::RunLoopMode::common());
                while !monitor.stop.load(Ordering::Acquire) {
                    let _ = cf::RunLoop::run_in_mode(cf::RunLoopMode::default(), 0.04, false);
                }
                rl.remove_src(&src, cf::RunLoopMode::common());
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

fn post_mouse(kind: cg::EventType, pt: cg::Point, button: cg::MouseButton) -> Result<(), String> {
    let ev = cg::Event::mouse(None, kind, pt, button).ok_or("failed to create mouse event")?;
    tag_and_post(ev);
    Ok(())
}

fn post_key_event(
    kc: cg::KeyCode,
    down: bool,
    flags: Option<cg::EventFlags>,
    utf16: Option<&[u16]>,
) -> Result<(), String> {
    let mut ev = cg::Event::keyboard(None, kc, down).ok_or("failed to create key event")?;
    if let Some(f) = flags {
        ev.set_flags(f);
    }
    if let Some(s) = utf16 {
        unsafe {
            CGEventKeyboardSetUnicodeString(&mut *ev, s.len(), s.as_ptr());
        }
    }
    tag_and_post(ev);
    Ok(())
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

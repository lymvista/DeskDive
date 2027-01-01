//! Windows input injection (`SendInput`) + physical takeover monitor + isolated
//! `emergency_release` (`B1 <= 100 ms & held_after = 0`).

use crate::windows::win32_ffi::{self, INPUT, INPUT_0, KEYBDINPUT, MOUSEINPUT, POINT};
use deskdive_core::{
    Action, HoldInputs, InputCommand, InputOutcome, MouseButton, ReleaseOutcome, SessionClock,
    TakeoverEvent, TakeoverReceiver, TakeoverSender, TakeoverSource, Target, ViewportTransform,
};
use std::collections::HashSet;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub struct Win32Input {
    held_buttons: Mutex<HashSet<MouseButton>>,
    held_vks: Mutex<HashSet<u16>>,
    synthetic_until_us: Arc<AtomicU64>,
    takeover_tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    monitor_thread: Option<JoinHandle<()>>,
    clock: SessionClock,
}

impl Win32Input {
    pub fn new(clock: SessionClock) -> Self {
        let (takeover_tx, _) = TakeoverReceiver::channel(64);
        let synthetic_until_us = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let tx = takeover_tx.clone();
        let mon_stop = Arc::clone(&stop);
        let mon_synth = Arc::clone(&synthetic_until_us);
        let mon_clock = clock.clone();

        let monitor_thread = thread::Builder::new()
            .name("deskdive-win32-takeover".to_string())
            .spawn(move || {
                run_takeover_monitor(mon_clock, mon_synth, tx, mon_stop);
            })
            .ok();

        Self {
            held_buttons: Mutex::new(HashSet::new()),
            held_vks: Mutex::new(HashSet::new()),
            synthetic_until_us,
            takeover_tx,
            stop,
            monitor_thread,
            clock,
        }
    }

    pub fn inject(&self, cmd: InputCommand) -> InputOutcome {
        let vt = cmd
            .transform
            .unwrap_or_else(current_virtual_screen_transform);
        self.synthetic_until_us.store(
            self.clock.now_us().saturating_add(45_000),
            Ordering::Release,
        );

        let resolve_xy = |target: &Target| -> Result<(i32, i32), InputOutcome> {
            match target {
                Target::Point(pt) => {
                    let px = (vt.virtual_x as f64) + pt.x * (vt.width as f64);
                    let py = (vt.virtual_y as f64) + pt.y * (vt.height as f64);
                    Ok((px.round() as i32, py.round() as i32))
                }
                Target::Query(_) | Target::Node(_) => Err(InputOutcome::Rejected {
                    reason: "Win32 input requires resolved normalized Target::Point".to_string(),
                }),
            }
        };

        match &cmd.action {
            Action::Move { target } => match resolve_xy(target) {
                Ok((x, y)) => send_mouse_abs_move(x, y),
                Err(e) => e,
            },
            Action::Click {
                target,
                button,
                count,
            } => {
                let (x, y) = match resolve_xy(target) {
                    Ok(pt) => pt,
                    Err(e) => return e,
                };
                if let Err(reason) = send_mouse_abs_move_res(x, y) {
                    return InputOutcome::Rejected { reason };
                }
                let (down, up) = mouse_flags(*button);
                for _ in 0..(*count).max(1) {
                    send_mouse_flags(down);
                    send_mouse_flags(up);
                }
                InputOutcome::Applied {
                    partial_count: None,
                }
            }
            Action::Drag { from, to } => {
                let (fx, fy) = match resolve_xy(from) {
                    Ok(pt) => pt,
                    Err(e) => return e,
                };
                let (tx, ty) = match resolve_xy(to) {
                    Ok(pt) => pt,
                    Err(e) => return e,
                };
                let (down, up) = mouse_flags(MouseButton::Left);
                if let Err(reason) = send_mouse_abs_move_res(fx, fy) {
                    return InputOutcome::Rejected { reason };
                }
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.insert(MouseButton::Left);
                }
                send_mouse_flags(down);
                let _ = send_mouse_abs_move_res(tx, ty);
                send_mouse_flags(up);
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.remove(&MouseButton::Left);
                }
                InputOutcome::Applied {
                    partial_count: None,
                }
            }
            Action::Scroll { target, delta } => {
                if let Ok((x, y)) = resolve_xy(target) {
                    let _ = send_mouse_abs_move_res(x, y);
                }
                if *delta != 0 {
                    send_mouse_wheel(win32_ffi::MOUSEEVENTF_WHEEL, (-*delta) * 120);
                }
                InputOutcome::Applied {
                    partial_count: None,
                }
            }
            Action::Text { value } => {
                for ch in value.encode_utf16() {
                    send_unicode_utf16(ch, false);
                    send_unicode_utf16(ch, true);
                }
                InputOutcome::Applied {
                    partial_count: None,
                }
            }
            Action::Key { chord } => {
                let mut vks = Vec::with_capacity(chord.len());
                for k in chord {
                    match key_name_to_vk(k) {
                        Some(vk) => vks.push(vk),
                        None => {
                            return InputOutcome::Rejected {
                                reason: format!("unknown Windows hotkey token '{k}'"),
                            };
                        }
                    }
                }
                if let Ok(mut held) = self.held_vks.lock() {
                    for &vk in &vks {
                        held.insert(vk);
                    }
                }
                for &vk in &vks {
                    send_vk(vk, false);
                }
                for &vk in vks.iter().rev() {
                    send_vk(vk, true);
                }
                if let Ok(mut held) = self.held_vks.lock() {
                    for &vk in &vks {
                        held.remove(&vk);
                    }
                }
                InputOutcome::Applied {
                    partial_count: None,
                }
            }
            Action::Hold { inputs, .. } => match inputs {
                HoldInputs::Keys { keys, modifier } => {
                    let mut vks = Vec::new();
                    if let Some(m) = modifier
                        && let Some(vk) = key_name_to_vk(m)
                    {
                        vks.push(vk);
                    }
                    for k in keys {
                        if let Some(vk) = key_name_to_vk(k) {
                            vks.push(vk);
                        }
                    }
                    if vks.is_empty() {
                        return InputOutcome::Rejected {
                            reason: "unmapped Windows hold key tokens".to_string(),
                        };
                    }
                    if let Ok(mut held) = self.held_vks.lock() {
                        for &vk in &vks {
                            held.insert(vk);
                        }
                    }
                    for vk in vks {
                        send_vk(vk, false);
                    }
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                }
                HoldInputs::Button { button, anchor } => {
                    let px = (vt.virtual_x as f64) + anchor.x * (vt.width as f64);
                    let py = (vt.virtual_y as f64) + anchor.y * (vt.height as f64);
                    let _ = send_mouse_abs_move_res(px.round() as i32, py.round() as i32);
                    if let Ok(mut held) = self.held_buttons.lock() {
                        held.insert(*button);
                    }
                    let (down, _) = mouse_flags(*button);
                    send_mouse_flags_outcome(down)
                }
            },
            Action::Release | Action::ReleaseAll => {
                let rel = self.emergency_release();
                if rel.held_after == 0 {
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                } else {
                    InputOutcome::Uncertain {
                        reason: rel.error.unwrap_or_else(|| "release failed".to_string()),
                    }
                }
            }
            Action::Wait { duration } => {
                thread::sleep(*duration);
                InputOutcome::Applied {
                    partial_count: None,
                }
            }
            Action::Inspect { .. } | Action::Annotate { .. } => InputOutcome::Applied {
                partial_count: None,
            },
        }
    }

    pub fn emergency_release(&self) -> ReleaseOutcome {
        let started = Instant::now();
        self.synthetic_until_us.store(
            self.clock.now_us().saturating_add(45_000),
            Ordering::Release,
        );

        if let Ok(mut held) = self.held_buttons.lock() {
            for btn in held.drain() {
                let (_, up) = mouse_flags(btn);
                send_mouse_flags(up);
            }
        }
        if let Ok(mut held) = self.held_vks.lock() {
            for vk in held.drain() {
                send_vk(vk, true);
            }
        }

        // Forcibly release any modifier or mouse button still marked down in OS state.
        for vk in [
            win32_ffi::VK_LBUTTON,
            win32_ffi::VK_RBUTTON,
            win32_ffi::VK_MBUTTON,
            win32_ffi::VK_SHIFT,
            win32_ffi::VK_CONTROL,
            win32_ffi::VK_MENU,
            win32_ffi::VK_LWIN,
            win32_ffi::VK_RWIN,
        ] {
            if unsafe { win32_ffi::GetAsyncKeyState(vk as i32) } < 0 {
                match vk {
                    win32_ffi::VK_LBUTTON => send_mouse_flags(win32_ffi::MOUSEEVENTF_LEFTUP),
                    win32_ffi::VK_RBUTTON => send_mouse_flags(win32_ffi::MOUSEEVENTF_RIGHTUP),
                    win32_ffi::VK_MBUTTON => send_mouse_flags(win32_ffi::MOUSEEVENTF_MIDDLEUP),
                    _ => send_vk(vk, true),
                }
            }
        }

        let held_after = self.held_buttons.lock().map_or(0, |g| g.len() as u32)
            + self.held_vks.lock().map_or(0, |g| g.len() as u32);
        ReleaseOutcome {
            held_after,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        }
    }

    pub fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.takeover_tx.subscribe()
    }
}

impl Drop for Win32Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.monitor_thread.take() {
            let _ = h.join();
        }
    }
}

fn run_takeover_monitor(
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    tx: TakeoverSender,
    stop: Arc<AtomicBool>,
) {
    let mut last_pt = POINT::default();
    unsafe {
        win32_ffi::GetCursorPos(&mut last_pt);
    }

    while !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(25));
        let now_us = clock.now_us();
        let mut pt = POINT::default();
        unsafe {
            win32_ffi::GetCursorPos(&mut pt);
        }
        let synth_active = now_us <= synthetic_until_us.load(Ordering::Acquire);
        let moved = (pt.x - last_pt.x).abs() > 8 || (pt.y - last_pt.y).abs() > 8;
        last_pt = pt;

        let mut physical_key_down = false;
        if !synth_active {
            for vk in [
                win32_ffi::VK_LBUTTON as i32,
                win32_ffi::VK_RBUTTON as i32,
                win32_ffi::VK_ESCAPE as i32,
                win32_ffi::VK_CONTROL as i32,
                win32_ffi::VK_SHIFT as i32,
                win32_ffi::VK_MENU as i32,
            ] {
                if unsafe { win32_ffi::GetAsyncKeyState(vk) } < 0 {
                    physical_key_down = true;
                    break;
                }
            }
        }

        if !synth_active && (moved || physical_key_down) {
            let _ = tx.send(TakeoverEvent {
                mono_us: now_us,
                source: if physical_key_down {
                    TakeoverSource::Keyboard
                } else {
                    TakeoverSource::Mouse
                },
            });
        }
    }
}

fn current_virtual_screen_transform() -> ViewportTransform {
    unsafe {
        let vx = win32_ffi::GetSystemMetrics(win32_ffi::SM_XVIRTUALSCREEN);
        let vy = win32_ffi::GetSystemMetrics(win32_ffi::SM_YVIRTUALSCREEN);
        let vw = win32_ffi::GetSystemMetrics(win32_ffi::SM_CXVIRTUALSCREEN).max(1) as u32;
        let vh = win32_ffi::GetSystemMetrics(win32_ffi::SM_CYVIRTUALSCREEN).max(1) as u32;
        ViewportTransform {
            monitor_id: "win32-virtual-screen".to_string(),
            virtual_x: vx,
            virtual_y: vy,
            width: vw,
            height: vh,
            scale_factor: 1.0,
        }
    }
}

fn to_normalized_65535(x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let vx = win32_ffi::GetSystemMetrics(win32_ffi::SM_XVIRTUALSCREEN);
        let vy = win32_ffi::GetSystemMetrics(win32_ffi::SM_YVIRTUALSCREEN);
        let vw = win32_ffi::GetSystemMetrics(win32_ffi::SM_CXVIRTUALSCREEN)
            .max(win32_ffi::GetSystemMetrics(win32_ffi::SM_CXSCREEN))
            .max(1);
        let vh = win32_ffi::GetSystemMetrics(win32_ffi::SM_CYVIRTUALSCREEN)
            .max(win32_ffi::GetSystemMetrics(win32_ffi::SM_CYSCREEN))
            .max(1);
        let nx = (((x - vx) as f64) * 65535.0 / (vw as f64)).clamp(0.0, 65535.0) as i32;
        let ny = (((y - vy) as f64) * 65535.0 / (vh as f64)).clamp(0.0, 65535.0) as i32;
        (nx, ny)
    }
}

fn send_mouse_abs_move_res(x: i32, y: i32) -> Result<(), String> {
    let (nx, ny) = to_normalized_65535(x, y);
    let inp = INPUT {
        r#type: win32_ffi::INPUT_MOUSE,
        u: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: win32_ffi::MOUSEEVENTF_MOVE
                    | win32_ffi::MOUSEEVENTF_ABSOLUTE
                    | win32_ffi::MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    };
    let sent = unsafe { win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32) };
    if sent == 1 {
        Ok(())
    } else {
        Err("Win32 SendInput mouse move returned 0".to_string())
    }
}

fn send_mouse_abs_move(x: i32, y: i32) -> InputOutcome {
    match send_mouse_abs_move_res(x, y) {
        Ok(()) => InputOutcome::Applied {
            partial_count: None,
        },
        Err(reason) => InputOutcome::Rejected { reason },
    }
}

fn send_mouse_flags(flags: u32) {
    let inp = INPUT {
        r#type: win32_ffi::INPUT_MOUSE,
        u: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    };
    unsafe {
        win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32);
    }
}

fn send_mouse_flags_outcome(flags: u32) -> InputOutcome {
    let inp = INPUT {
        r#type: win32_ffi::INPUT_MOUSE,
        u: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    };
    let sent = unsafe { win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32) };
    if sent == 1 {
        InputOutcome::Applied {
            partial_count: None,
        }
    } else {
        InputOutcome::Rejected {
            reason: "Win32 SendInput mouse button returned 0".to_string(),
        }
    }
}

fn send_mouse_wheel(flags: u32, amount: i32) {
    let inp = INPUT {
        r#type: win32_ffi::INPUT_MOUSE,
        u: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: amount as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    };
    unsafe {
        win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32);
    }
}

fn send_vk(vk: u16, key_up: bool) {
    let inp = INPUT {
        r#type: win32_ffi::INPUT_KEYBOARD,
        u: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    win32_ffi::KEYEVENTF_KEYUP
                } else {
                    0
                },
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    };
    unsafe {
        win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32);
    }
}

fn send_unicode_utf16(code_unit: u16, key_up: bool) {
    let flags = win32_ffi::KEYEVENTF_UNICODE
        | if key_up {
            win32_ffi::KEYEVENTF_KEYUP
        } else {
            0
        };
    let inp = INPUT {
        r#type: win32_ffi::INPUT_KEYBOARD,
        u: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: code_unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    };
    unsafe {
        win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32);
    }
}

fn mouse_flags(button: MouseButton) -> (u32, u32) {
    match button {
        MouseButton::Left => (
            win32_ffi::MOUSEEVENTF_LEFTDOWN,
            win32_ffi::MOUSEEVENTF_LEFTUP,
        ),
        MouseButton::Right => (
            win32_ffi::MOUSEEVENTF_RIGHTDOWN,
            win32_ffi::MOUSEEVENTF_RIGHTUP,
        ),
        MouseButton::Middle => (
            win32_ffi::MOUSEEVENTF_MIDDLEDOWN,
            win32_ffi::MOUSEEVENTF_MIDDLEUP,
        ),
    }
}

fn key_name_to_vk(key: &str) -> Option<u16> {
    let lower = key.trim().to_ascii_lowercase();
    match lower.as_str() {
        "return" | "enter" => Some(win32_ffi::VK_RETURN),
        "escape" | "esc" => Some(win32_ffi::VK_ESCAPE),
        "tab" => Some(win32_ffi::VK_TAB),
        "backspace" => Some(win32_ffi::VK_BACK),
        "space" => Some(win32_ffi::VK_SPACE),
        "delete" | "del" => Some(win32_ffi::VK_DELETE),
        "home" => Some(win32_ffi::VK_HOME),
        "end" => Some(win32_ffi::VK_END),
        "pageup" | "prior" => Some(win32_ffi::VK_PRIOR),
        "pagedown" | "next" => Some(win32_ffi::VK_NEXT),
        "left" => Some(win32_ffi::VK_LEFT),
        "right" => Some(win32_ffi::VK_RIGHT),
        "up" => Some(win32_ffi::VK_UP),
        "down" => Some(win32_ffi::VK_DOWN),
        "ctrl" | "control" => Some(win32_ffi::VK_CONTROL),
        "shift" => Some(win32_ffi::VK_SHIFT),
        "alt" | "menu" => Some(win32_ffi::VK_MENU),
        "win" | "super" | "meta" | "cmd" => Some(win32_ffi::VK_LWIN),
        _ if lower.len() == 1 => {
            let b = lower.as_bytes()[0];
            if b.is_ascii_lowercase() {
                Some(b.to_ascii_uppercase() as u16)
            } else if b.is_ascii_digit() {
                Some(b as u16)
            } else {
                None
            }
        }
        _ => None,
    }
}

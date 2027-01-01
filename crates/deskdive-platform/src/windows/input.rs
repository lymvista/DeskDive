//! Windows input injection (`SendInput`) + physical takeover monitor + isolated
//! `emergency_release` (`B1 <= 100 ms & held_after = 0`).

use crate::windows::win32_ffi::{self, INPUT, INPUT_0, KEYBDINPUT, MOUSEINPUT, POINT};
use deskdive_core::{
    Action, HoldInputs, InputCommand, InputOutcome, MouseButton, ReleaseOutcome, SessionClock,
    TakeoverDeadbandFilter, TakeoverEvent, TakeoverReceiver, TakeoverSender, TakeoverSource,
    Target, ViewportTransform,
};
use std::collections::HashSet;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct HookState {
    clock: SessionClock,
    armed: Arc<AtomicBool>,
    tx: TakeoverSender,
    filter: TakeoverDeadbandFilter,
}

static HOOK_STATE: Mutex<Option<HookState>> = Mutex::new(None);

pub struct Win32Input {
    held_buttons: Mutex<HashSet<MouseButton>>,
    held_vks: Mutex<HashSet<u16>>,
    synthetic_until_us: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    disarm_gen: Arc<AtomicU64>,
    takeover_tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    hook_thread_id: Arc<AtomicU32>,
    monitor_thread: Option<JoinHandle<()>>,
    clock: SessionClock,
}

impl Win32Input {
    pub fn new(clock: SessionClock) -> Self {
        win32_ffi::enable_dpi_awareness();
        let (takeover_tx, _) = TakeoverReceiver::channel(64);
        let synthetic_until_us = Arc::new(AtomicU64::new(0));
        let armed = Arc::new(AtomicBool::new(true));
        let disarm_gen = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let hook_thread_id = Arc::new(AtomicU32::new(0));
        let tx = takeover_tx.clone();
        let mon_stop = Arc::clone(&stop);
        let mon_synth = Arc::clone(&synthetic_until_us);
        let mon_armed = Arc::clone(&armed);
        let mon_disarm = Arc::clone(&disarm_gen);
        let mon_tid = Arc::clone(&hook_thread_id);
        let mon_clock = clock.clone();

        let monitor_thread = thread::Builder::new()
            .name("deskdive-win32-takeover".to_string())
            .spawn(move || {
                run_takeover_monitor(
                    mon_clock, mon_synth, mon_armed, mon_disarm, tx, mon_stop, mon_tid,
                );
            })
            .ok();

        Self {
            held_buttons: Mutex::new(HashSet::new()),
            held_vks: Mutex::new(HashSet::new()),
            synthetic_until_us,
            armed,
            disarm_gen,
            takeover_tx,
            stop,
            hook_thread_id,
            monitor_thread,
            clock,
        }
    }

    pub fn set_takeover_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::Release);
        if !armed {
            self.disarm_gen.fetch_add(1, Ordering::AcqRel);
            if let Ok(mut guard) = HOOK_STATE.lock()
                && let Some(state) = guard.as_mut()
            {
                state.filter.reset();
            }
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
                Target::Point(pt) => Ok(vt.project_physical_point(*pt)),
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
                    let (px, py) = vt.project_physical_point(*anchor);
                    let _ = send_mouse_abs_move_res(px, py);
                    if let Ok(mut held) = self.held_buttons.lock() {
                        held.insert(*button);
                    }
                    let (down, _) = mouse_flags(*button);
                    send_mouse_flags_outcome(down)
                }
            },
            Action::Release | Action::ReleaseAll => {
                let rel = if matches!(cmd.action, Action::Release) {
                    self.release_owned_holds()
                } else {
                    self.emergency_release()
                };
                rel.into_input_outcome()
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

    fn release_inputs(&self, sweep_os_state: bool) -> ReleaseOutcome {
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

        if sweep_os_state {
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
        }

        let held_after = self.held_buttons.lock().map_or(0, |g| g.len() as u32)
            + self.held_vks.lock().map_or(0, |g| g.len() as u32);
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

impl Drop for Win32Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let tid = self.hook_thread_id.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                win32_ffi::PostThreadMessageW(tid, win32_ffi::WM_QUIT, 0, 0);
            }
        }
        if let Some(h) = self.monitor_thread.take() {
            let _ = h.join();
        }
    }
}

#[inline]
fn is_self_injected_mouse(ms: &win32_ffi::MSLLHOOKSTRUCT) -> bool {
    win32_ffi::is_self_injected_extra_info(
        (ms.flags & win32_ffi::LLMHF_INJECTED) != 0,
        ms.dwExtraInfo,
    )
}

#[inline]
fn is_self_injected_keyboard(kb: &win32_ffi::KBDLLHOOKSTRUCT) -> bool {
    win32_ffi::is_self_injected_extra_info(
        (kb.flags & win32_ffi::LLKHF_INJECTED) != 0,
        kb.dwExtraInfo,
    )
}

unsafe extern "system" fn ll_mouse_proc(n_code: i32, w_param: usize, l_param: isize) -> isize {
    if n_code >= 0
        && l_param != 0
        && let Ok(mut guard) = HOOK_STATE.lock()
        && let Some(state) = guard.as_mut()
    {
        let ms = unsafe { *(l_param as *const win32_ffi::MSLLHOOKSTRUCT) };
        let msg = w_param as u32;
        if is_self_injected_mouse(&ms) {
            if msg == win32_ffi::WM_MOUSEMOVE {
                state.filter.reseed_abs_origin(ms.pt.x, ms.pt.y);
            }
        } else if !state.armed.load(Ordering::Acquire) {
            state.filter.reset();
        } else {
            let emit = match msg {
                win32_ffi::WM_MOUSEMOVE => state.filter.on_abs_position(ms.pt.x, ms.pt.y),
                win32_ffi::WM_LBUTTONDOWN
                | win32_ffi::WM_RBUTTONDOWN
                | win32_ffi::WM_MBUTTONDOWN => true,
                _ => false,
            };
            if emit {
                let _ = state.tx.send(TakeoverEvent {
                    mono_us: state.clock.now_us(),
                    source: TakeoverSource::Mouse,
                });
            }
        }
    }
    unsafe { win32_ffi::CallNextHookEx(0, n_code, w_param, l_param) }
}

unsafe extern "system" fn ll_keyboard_proc(n_code: i32, w_param: usize, l_param: isize) -> isize {
    if n_code >= 0 && l_param != 0 {
        let kb = unsafe { *(l_param as *const win32_ffi::KBDLLHOOKSTRUCT) };
        let msg = w_param as u32;
        if !is_self_injected_keyboard(&kb)
            && (msg == win32_ffi::WM_KEYDOWN || msg == win32_ffi::WM_SYSKEYDOWN)
            && let Ok(mut guard) = HOOK_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            let now = state.clock.now_us();
            let source = if kb.vkCode == u32::from(win32_ffi::VK_ESCAPE)
                && state.filter.on_escape_press(now)
            {
                Some(TakeoverSource::Hotkey)
            } else if state.armed.load(Ordering::Acquire) {
                Some(TakeoverSource::Keyboard)
            } else {
                state.filter.reset();
                None
            };
            if let Some(source) = source {
                let _ = state.tx.send(TakeoverEvent {
                    mono_us: now,
                    source,
                });
            }
        }
    }
    unsafe { win32_ffi::CallNextHookEx(0, n_code, w_param, l_param) }
}

fn cleanup_hooks(mouse_hook: isize, kbd_hook: isize, hook_thread_id: &AtomicU32) {
    unsafe {
        if kbd_hook != 0 {
            win32_ffi::UnhookWindowsHookEx(kbd_hook);
        }
        if mouse_hook != 0 {
            win32_ffi::UnhookWindowsHookEx(mouse_hook);
        }
    }
    if let Ok(mut guard) = HOOK_STATE.lock() {
        *guard = None;
    }
    hook_thread_id.store(0, Ordering::Release);
}

fn any_vk_down(vks: &[u16]) -> bool {
    vks.iter()
        .any(|&vk| unsafe { win32_ffi::GetAsyncKeyState(i32::from(vk)) } < 0)
}

fn run_takeover_monitor(
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    disarm_gen: Arc<AtomicU64>,
    tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    hook_thread_id: Arc<AtomicU32>,
) {
    let mut msg = win32_ffi::MSG::default();
    unsafe {
        // Ensure the thread message queue exists before exposing the thread ID to Drop.
        win32_ffi::PeekMessageW(&mut msg, 0, 0, 0, win32_ffi::PM_NOREMOVE);
    }
    let tid = unsafe { win32_ffi::GetCurrentThreadId() };
    hook_thread_id.store(tid, Ordering::SeqCst);
    if stop.load(Ordering::SeqCst) {
        hook_thread_id.store(0, Ordering::Release);
        return;
    }

    if let Ok(mut guard) = HOOK_STATE.lock() {
        *guard = Some(HookState {
            clock: clock.clone(),
            armed: Arc::clone(&armed),
            tx: tx.clone(),
            filter: TakeoverDeadbandFilter::new(12),
        });
    }

    let hmod = unsafe { win32_ffi::GetModuleHandleW(std::ptr::null()) };
    let mouse_hook =
        unsafe { win32_ffi::SetWindowsHookExW(win32_ffi::WH_MOUSE_LL, ll_mouse_proc, hmod, 0) };
    let kbd_hook = if mouse_hook != 0 {
        unsafe {
            win32_ffi::SetWindowsHookExW(win32_ffi::WH_KEYBOARD_LL, ll_keyboard_proc, hmod, 0)
        }
    } else {
        0
    };

    if mouse_hook == 0 || kbd_hook == 0 {
        cleanup_hooks(mouse_hook, 0, &hook_thread_id);
        run_takeover_polling_fallback(clock, synthetic_until_us, armed, disarm_gen, tx, stop);
        return;
    }

    while !stop.load(Ordering::Acquire) {
        let ret = unsafe { win32_ffi::GetMessageW(&mut msg, 0, 0, 0) };
        if ret <= 0 {
            break;
        }
    }

    cleanup_hooks(mouse_hook, kbd_hook, &hook_thread_id);
}

fn run_takeover_polling_fallback(
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    armed: Arc<AtomicBool>,
    disarm_gen: Arc<AtomicU64>,
    tx: TakeoverSender,
    stop: Arc<AtomicBool>,
) {
    let mut filter = TakeoverDeadbandFilter::new(12);
    let mut seen_disarm_gen = disarm_gen.load(Ordering::Acquire);
    let mut pt = POINT::default();
    if unsafe { win32_ffi::GetCursorPos(&mut pt) } != 0 {
        let _ = filter.on_abs_position(pt.x, pt.y);
    }
    let mut esc_was_down = false;

    while !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(25));
        if stop.load(Ordering::Acquire) {
            break;
        }
        let now_us = clock.now_us();
        let is_armed = armed.load(Ordering::Acquire);
        let cur_gen = disarm_gen.load(Ordering::Acquire);
        if cur_gen != seen_disarm_gen {
            seen_disarm_gen = cur_gen;
            filter.reset();
        }
        let synth_active = now_us <= synthetic_until_us.load(Ordering::Acquire);
        let mut cur = POINT::default();
        let got_pt = unsafe { win32_ffi::GetCursorPos(&mut cur) } != 0;

        let esc_down = any_vk_down(&[win32_ffi::VK_ESCAPE]);
        let esc_edge = esc_down && !esc_was_down;
        esc_was_down = esc_down;
        let double_esc = !synth_active && esc_edge && filter.on_escape_press(now_us);

        if double_esc {
            let _ = tx.send(TakeoverEvent {
                mono_us: now_us,
                source: TakeoverSource::Hotkey,
            });
            continue;
        }
        if !is_armed {
            filter.reset();
            continue;
        }
        if synth_active {
            if got_pt {
                filter.reseed_abs_origin(cur.x, cur.y);
            }
            continue;
        }

        let moved = got_pt && filter.on_abs_position(cur.x, cur.y);
        let mod_key_down = any_vk_down(&[
            win32_ffi::VK_CONTROL,
            win32_ffi::VK_SHIFT,
            win32_ffi::VK_MENU,
        ]);
        let mouse_btn_down = any_vk_down(&[
            win32_ffi::VK_LBUTTON,
            win32_ffi::VK_RBUTTON,
            win32_ffi::VK_MBUTTON,
        ]);

        let source = if esc_down || mod_key_down {
            Some(TakeoverSource::Keyboard)
        } else if moved || mouse_btn_down {
            Some(TakeoverSource::Mouse)
        } else {
            None
        };

        if let Some(source) = source {
            let _ = tx.send(TakeoverEvent {
                mono_us: now_us,
                source,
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

fn send_input(inp: INPUT) -> bool {
    unsafe { win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32) == 1 }
}

fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
    INPUT {
        r#type: win32_ffi::INPUT_MOUSE,
        u: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    }
}

fn keybd_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: win32_ffi::INPUT_KEYBOARD,
        u: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: win32_ffi::DESKDIVE_WIN_EXTRA_INFO,
            },
        },
    }
}

fn send_mouse_abs_move_res(x: i32, y: i32) -> Result<(), String> {
    let (nx, ny) = to_normalized_65535(x, y);
    let flags = win32_ffi::MOUSEEVENTF_MOVE
        | win32_ffi::MOUSEEVENTF_ABSOLUTE
        | win32_ffi::MOUSEEVENTF_VIRTUALDESK;
    if send_input(mouse_input(nx, ny, 0, flags)) {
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
    let _ = send_input(mouse_input(0, 0, 0, flags));
}

fn send_mouse_flags_outcome(flags: u32) -> InputOutcome {
    if send_input(mouse_input(0, 0, 0, flags)) {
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
    let _ = send_input(mouse_input(0, 0, amount as u32, flags));
}

fn send_vk(vk: u16, key_up: bool) {
    let flags = if key_up {
        win32_ffi::KEYEVENTF_KEYUP
    } else {
        0
    };
    let _ = send_input(keybd_input(vk, 0, flags));
}

fn send_unicode_utf16(code_unit: u16, key_up: bool) {
    let flags = win32_ffi::KEYEVENTF_UNICODE
        | if key_up {
            win32_ffi::KEYEVENTF_KEYUP
        } else {
            0
        };
    let _ = send_input(keybd_input(0, code_unit, flags));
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

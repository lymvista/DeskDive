//! Windows input injection (`SendInput`) + physical takeover monitor + isolated
//! `emergency_release` (`B1 <= 100 ms & held_after = 0`).

use crate::keys::{Plan, mouse_flags, plan, vk};
use crate::takeover::{APPLIED, Holds, Press, Takeover, TakeoverGate, dispatch};
use crate::windows::win32_ffi::{self, INPUT, INPUT_0, KEYBDINPUT, MOUSEINPUT, POINT};
use deskdive_core::{
    DesktopInput, EscapeEvent, InputCommand, InputOutcome, MouseButton, ReleaseOutcome,
    SemanticAction, SessionClock, TakeoverReceiver, ViewportTransform, normalize16,
};
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

// Low-level hooks are dispatched on the thread which installed them.
thread_local! { static HOOK: RefCell<Option<TakeoverGate>> = const { RefCell::new(None) }; }

pub struct Win32Input {
    held: Holds<Press<u16>>,
    monitor: Arc<Takeover>,
    hook_thread_id: Arc<AtomicU32>,
    monitor_thread: Option<JoinHandle<()>>,
}

impl Win32Input {
    pub fn new(clock: SessionClock) -> Self {
        win32_ffi::enable_dpi_awareness();
        let monitor = Takeover::new(clock);
        let hook_thread_id = Arc::new(AtomicU32::new(0));
        let state = monitor.clone();
        let tid = hook_thread_id.clone();
        let monitor_thread = thread::Builder::new()
            .name("deskdive-win32-takeover".into())
            .spawn(move || run_takeover_monitor(state, tid))
            .ok();
        Self {
            held: Holds::default(),
            monitor,
            hook_thread_id,
            monitor_thread,
        }
    }

    fn edge(&self, input: Press<u16>, down: bool) -> Result<(), String> {
        self.held.edge(input, down, |press| send_edge(input, press))
    }

    fn submit(&self, cmd: InputCommand) -> Result<InputOutcome, String> {
        let screen = current_virtual_screen_transform();
        let vt = cmd.transform.as_ref().unwrap_or(&screen);
        let project = |pt| {
            let (x, y) = vt.checked_project_physical_point(pt)?;
            Some((
                normalize16(
                    x.checked_sub(screen.virtual_x)?.try_into().ok()?,
                    screen.width,
                )?,
                normalize16(
                    y.checked_sub(screen.virtual_y)?.try_into().ok()?,
                    screen.height,
                )?,
            ))
        };
        let action = plan(&cmd.action, project, vk)?;
        self.monitor.synthetic.arm(self.monitor.clock.now_us());
        match action {
            Plan::Move(pt) => mouse_move(pt)?,
            Plan::Click(pt, b, count) => {
                mouse_move(pt)?;
                for _ in 0..count {
                    self.edge(Press::Button(b), true)?;
                    self.edge(Press::Button(b), false)?;
                }
            }
            Plan::Drag(start, end) => {
                let button = Press::Button(MouseButton::Left);
                mouse_move(start)?;
                self.edge(button, true)?;
                let moved = mouse_move(end);
                self.edge(button, false)?;
                moved?;
            }
            Plan::Scroll(pt, delta) => {
                let amount = delta.checked_mul(-120).ok_or("wheel delta overflow")?;
                mouse_move(pt)?;
                if amount != 0 {
                    send_input(mouse_input(
                        0,
                        0,
                        amount as u32,
                        win32_ffi::MOUSEEVENTF_WHEEL,
                    ))?;
                }
            }
            Plan::Text(text) => {
                for unit in text.encode_utf16() {
                    for flags in [0, win32_ffi::KEYEVENTF_KEYUP] {
                        send_input(keybd_input(0, unit, win32_ffi::KEYEVENTF_UNICODE | flags))?;
                    }
                }
            }
            Plan::Keys(keys, hold) => {
                for &key in &keys {
                    self.edge(Press::Key(key), true)?;
                }
                if !hold {
                    for key in keys.into_iter().rev() {
                        self.edge(Press::Key(key), false)?;
                    }
                }
            }
            Plan::Hold(b, pt) => {
                mouse_move(pt)?;
                self.edge(Press::Button(b), true)?;
            }
        }
        Ok(APPLIED)
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub(crate) fn open_url(url: &str) -> Result<(), String> {
    use std::ptr::null;
    let code = unsafe {
        win32_ffi::ShellExecuteW(
            0,
            wide("open").as_ptr(),
            wide(url).as_ptr(),
            null(),
            null(),
            1,
        )
    };
    if code <= 32 {
        return Err(format!("ShellExecuteW failed ({code})"));
    }
    Ok(())
}

fn focus_window(target: &str) -> Result<InputOutcome, String> {
    use win32_ffi::*;
    struct Search(String, isize);
    unsafe extern "system" fn visit(hwnd: isize, data: isize) -> i32 {
        // EnumWindows calls synchronously and retains no reference to Search.
        let search = unsafe { &mut *(data as *mut Search) };
        if unsafe { IsWindowVisible(hwnd) } != 0
            && window_title(hwnd).to_lowercase().contains(&search.0)
        {
            search.1 = hwnd;
            return 0;
        }
        1
    }
    let mut search = Search(target.to_lowercase(), 0);
    unsafe {
        EnumWindows(visit, (&raw mut search) as isize);
        let hwnd = search.1;
        if hwnd == 0 {
            return Err("no matching visible window".into());
        }
        SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            Ok(APPLIED)
        } else {
            Ok(InputOutcome::Uncertain {
                reason: "foreground activation unconfirmed".into(),
            })
        }
    }
}

fn clipboard(text: &str) -> Result<Option<u64>, String> {
    use std::ptr::{copy_nonoverlapping, null};
    use win32_ffi::*;
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;
    const HWND_MESSAGE: isize = -3;
    let data = wide(text);
    let bytes = std::mem::size_of_val(data.as_slice());
    unsafe {
        // EmptyClipboard requires a real owner. Use a private message-only window.
        let hwnd = CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            0,
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd == 0 || OpenClipboard(hwnd) == 0 {
            if hwnd != 0 {
                DestroyWindow(hwnd);
            }
            return Err("clipboard unavailable".into());
        }
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        let dst = GlobalLock(mem).cast::<u16>();
        let verified = if dst.is_null() {
            GlobalFree(mem);
            false
        } else {
            copy_nonoverlapping(data.as_ptr(), dst, data.len());
            GlobalUnlock(mem);
            if EmptyClipboard() == 0 || SetClipboardData(CF_UNICODETEXT, mem) == 0 {
                GlobalFree(mem);
                false
            } else {
                // The system now owns mem. Bound the read by the returned allocation.
                let read = GetClipboardData(CF_UNICODETEXT);
                let src = GlobalLock(read).cast::<u16>();
                if src.is_null() {
                    false
                } else {
                    let equal = GlobalSize(read) >= bytes
                        && std::slice::from_raw_parts(src, data.len()) == data;
                    GlobalUnlock(read);
                    equal
                }
            }
        };
        let closed = CloseClipboard() != 0;
        DestroyWindow(hwnd);
        if !verified || !closed {
            return Err("clipboard write or read-back failed".into());
        }
    }
    Ok(None)
}

impl DesktopInput for Win32Input {
    fn execute_semantic(&self, action: &SemanticAction) -> InputOutcome {
        crate::semantic(self, &self.monitor, action, focus_window, clipboard)
    }

    fn inject(&self, cmd: InputCommand) -> InputOutcome {
        dispatch(self, cmd, |cmd| self.submit(cmd))
    }
    fn emergency_release(&self) -> ReleaseOutcome {
        self.monitor.interrupts.fetch_add(1, Ordering::AcqRel);
        self.monitor.synthetic.arm(self.monitor.clock.now_us());
        self.held
            .release(Instant::now(), |input| send_edge(input, false))
    }
    fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.monitor.tx.subscribe()
    }
    fn set_takeover_armed(&self, armed: bool) {
        self.monitor.arm(armed);
    }
}

impl Drop for Win32Input {
    fn drop(&mut self) {
        self.monitor.stop.store(true, Ordering::SeqCst);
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

unsafe extern "system" fn ll_mouse_proc(n_code: i32, w_param: usize, l_param: isize) -> isize {
    if n_code >= 0 && l_param != 0 {
        let ms = unsafe { *(l_param as *const win32_ffi::MSLLHOOKSTRUCT) };
        let synthetic = ms.dwExtraInfo == win32_ffi::DESKDIVE_WIN_EXTRA_INFO;
        HOOK.with_borrow_mut(|state| {
            if let Some(gate) = state {
                match w_param as u32 {
                    win32_ffi::WM_MOUSEMOVE => gate.absolute(ms.pt.x, ms.pt.y, synthetic),
                    win32_ffi::WM_LBUTTONDOWN
                    | win32_ffi::WM_MBUTTONDOWN
                    | win32_ffi::WM_RBUTTONDOWN
                        if !synthetic =>
                    {
                        gate.button()
                    }
                    _ => (),
                }
            }
        });
    }
    unsafe { win32_ffi::CallNextHookEx(0, n_code, w_param, l_param) }
}

unsafe extern "system" fn ll_keyboard_proc(n_code: i32, w_param: usize, l_param: isize) -> isize {
    if n_code >= 0 && l_param != 0 {
        let kb = unsafe { *(l_param as *const win32_ffi::KBDLLHOOKSTRUCT) };
        if kb.dwExtraInfo != win32_ffi::DESKDIVE_WIN_EXTRA_INFO {
            let down = matches!(
                w_param as u32,
                win32_ffi::WM_KEYDOWN | win32_ffi::WM_SYSKEYDOWN
            );
            HOOK.with_borrow_mut(|state| {
                if let Some(gate) = state {
                    gate.key(
                        kb.vkCode == u32::from(win32_ffi::VK_ESCAPE),
                        if down {
                            EscapeEvent::Down
                        } else {
                            EscapeEvent::Up
                        },
                    );
                }
            });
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
    HOOK.set(None);
    hook_thread_id.store(0, Ordering::Release);
}

fn any_vk_down(vks: &[u16]) -> bool {
    vks.iter()
        .any(|&vk| unsafe { win32_ffi::GetAsyncKeyState(i32::from(vk)) } < 0)
}

fn run_takeover_monitor(monitor: Arc<Takeover>, hook_thread_id: Arc<AtomicU32>) {
    let mut msg = win32_ffi::MSG::default();
    unsafe {
        // Ensure the thread message queue exists before exposing the thread ID to Drop.
        win32_ffi::PeekMessageW(&mut msg, 0, 0, 0, win32_ffi::PM_NOREMOVE);
    }
    let tid = unsafe { win32_ffi::GetCurrentThreadId() };
    hook_thread_id.store(tid, Ordering::SeqCst);
    if monitor.stop.load(Ordering::SeqCst) {
        hook_thread_id.store(0, Ordering::Release);
        return;
    }

    HOOK.set(Some(TakeoverGate::new(monitor.clone(), 0)));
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
        run_takeover_polling_fallback(monitor);
        return;
    }

    while !monitor.stop.load(Ordering::Acquire) {
        let ret = unsafe { win32_ffi::GetMessageW(&mut msg, 0, 0, 0) };
        if ret <= 0 {
            break;
        }
    }

    cleanup_hooks(mouse_hook, kbd_hook, &hook_thread_id);
}

fn run_takeover_polling_fallback(monitor: Arc<Takeover>) {
    let mut gate = TakeoverGate::new(monitor.clone(), 0);
    let mut esc = false;
    while !monitor.stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(25));
        let synthetic = monitor.synthetic.active(monitor.clock.now_us());
        let mut pt = POINT::default();
        if unsafe { win32_ffi::GetCursorPos(&mut pt) } != 0 {
            gate.absolute(pt.x, pt.y, synthetic);
        }
        let down = any_vk_down(&[win32_ffi::VK_ESCAPE]);
        if esc != down && (!synthetic || !down) {
            gate.key(
                true,
                if down {
                    EscapeEvent::Down
                } else {
                    EscapeEvent::Up
                },
            );
        }
        esc = down;
        if synthetic {
            continue;
        }
        if any_vk_down(&[
            win32_ffi::VK_CONTROL,
            win32_ffi::VK_SHIFT,
            win32_ffi::VK_MENU,
        ]) {
            gate.key(false, EscapeEvent::Down);
        }
        if any_vk_down(&[
            win32_ffi::VK_LBUTTON,
            win32_ffi::VK_RBUTTON,
            win32_ffi::VK_MBUTTON,
        ]) {
            gate.button();
        }
    }
}

fn current_virtual_screen_transform() -> ViewportTransform {
    unsafe {
        let vx = win32_ffi::GetSystemMetrics(win32_ffi::SM_XVIRTUALSCREEN);
        let vy = win32_ffi::GetSystemMetrics(win32_ffi::SM_YVIRTUALSCREEN);
        let vw = win32_ffi::GetSystemMetrics(win32_ffi::SM_CXVIRTUALSCREEN).max(0) as u32;
        let vh = win32_ffi::GetSystemMetrics(win32_ffi::SM_CYVIRTUALSCREEN).max(0) as u32;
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

fn send_input(inp: INPUT) -> Result<(), String> {
    if unsafe { win32_ffi::SendInput(1, &inp, size_of::<INPUT>() as i32) } == 1 {
        Ok(())
    } else {
        Err("Win32 SendInput returned 0".into())
    }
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

fn mouse_move((x, y): (u16, u16)) -> Result<(), String> {
    let flags = win32_ffi::MOUSEEVENTF_MOVE
        | win32_ffi::MOUSEEVENTF_ABSOLUTE
        | win32_ffi::MOUSEEVENTF_VIRTUALDESK;
    send_input(mouse_input(x.into(), y.into(), 0, flags))
}

fn send_edge(input: Press<u16>, down: bool) -> Result<(), String> {
    match input {
        Press::Button(b) => {
            let (press, release) = mouse_flags(b);
            send_input(mouse_input(0, 0, 0, if down { press } else { release }))
        }
        Press::Key(vk) => {
            const KEYEVENTF_EXTENDEDKEY: u32 = 1;
            let mut flags = if down { 0 } else { win32_ffi::KEYEVENTF_KEYUP };
            if matches!(vk, 0x21..=0x28 | 0x2e | 0x5b | 0xa3 | 0xa5) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            send_input(keybd_input(vk, 0, flags))
        }
    }
}

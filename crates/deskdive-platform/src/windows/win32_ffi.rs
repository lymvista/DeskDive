//! Lean Win32 FFI bindings for `user32`, `gdi32`, and `kernel32` without adding
//! extra `windows` / `windows-sys` crates to `Cargo.toml`.

#![allow(non_snake_case, non_camel_case_types, dead_code)]

use deskdive_core::ViewportTransform;
use std::ffi::c_void;
use std::mem::size_of;

pub const SM_CXSCREEN: i32 = 0;
pub const SM_CYSCREEN: i32 = 1;
pub const SM_XVIRTUALSCREEN: i32 = 76;
pub const SM_YVIRTUALSCREEN: i32 = 77;
pub const SM_CXVIRTUALSCREEN: i32 = 78;
pub const SM_CYVIRTUALSCREEN: i32 = 79;

pub const INPUT_MOUSE: u32 = 0;
pub const INPUT_KEYBOARD: u32 = 1;

pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
pub const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
pub const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
pub const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
pub const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
pub const MOUSEEVENTF_WHEEL: u32 = 0x0800;
pub const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;

pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_UNICODE: u32 = 0x0004;

pub const SRCCOPY: u32 = 0x00CC_0020;
pub const BI_RGB: u32 = 0;
pub const DIB_RGB_COLORS: u32 = 0;

pub const VK_LBUTTON: u16 = 0x01;
pub const VK_RBUTTON: u16 = 0x02;
pub const VK_MBUTTON: u16 = 0x04;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_ESCAPE: u16 = 0x1B;

pub const DESKDIVE_WIN_EXTRA_INFO: usize = deskdive_core::SYNTHETIC_INPUT_MARKER as usize;

pub const MONITOR_DEFAULTTONEAREST: u32 = 2;

pub const WH_KEYBOARD_LL: i32 = 13;
pub const WH_MOUSE_LL: i32 = 14;

pub const WM_QUIT: u32 = 0x0012;
pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_MBUTTONDOWN: u32 = 0x0207;

pub const PM_NOREMOVE: u32 = 0x0000;
pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size {
    cx: i32,
    cy: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MONITORINFOEXW {
    pub cbSize: u32,
    pub rcMonitor: RECT,
    pub rcWork: RECT,
    pub dwFlags: u32,
    pub szDevice: [u16; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KBDLLHOOKSTRUCT {
    pub vkCode: u32,
    pub scanCode: u32,
    pub flags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MSLLHOOKSTRUCT {
    pub pt: POINT,
    pub mouseData: u32,
    pub flags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MSG {
    pub hwnd: isize,
    pub message: u32,
    pub wParam: usize,
    pub lParam: isize,
    pub time: u32,
    pub pt: POINT,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MOUSEINPUT {
    pub dx: i32,
    pub dy: i32,
    pub mouseData: u32,
    pub dwFlags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KEYBDINPUT {
    pub wVk: u16,
    pub wScan: u16,
    pub dwFlags: u32,
    pub time: u32,
    pub dwExtraInfo: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union INPUT_0 {
    pub mi: MOUSEINPUT,
    pub ki: KEYBDINPUT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct INPUT {
    pub r#type: u32,
    pub u: INPUT_0,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BITMAPINFOHEADER {
    pub biSize: u32,
    pub biWidth: i32,
    pub biHeight: i32,
    pub biPlanes: u16,
    pub biBitCount: u16,
    pub biCompression: u32,
    pub biSizeImage: u32,
    pub biXPelsPerMeter: i32,
    pub biYPelsPerMeter: i32,
    pub biClrUsed: u32,
    pub biClrImportant: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RGBQUAD {
    pub rgbBlue: u8,
    pub rgbGreen: u8,
    pub rgbRed: u8,
    pub rgbReserved: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BITMAPINFO {
    pub bmiHeader: BITMAPINFOHEADER,
    pub bmiColors: [RGBQUAD; 1],
}

#[link(name = "shell32")]
unsafe extern "system" {
    pub fn ShellExecuteW(
        hwnd: isize,
        operation: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn SendInput(cInputs: u32, pInputs: *const INPUT, cbSize: i32) -> u32;
    pub fn GetAsyncKeyState(vKey: i32) -> i16;
    pub fn GetCursorPos(lpPoint: *mut POINT) -> i32;
    pub fn EnumWindows(
        callback: unsafe extern "system" fn(isize, isize) -> i32,
        data: isize,
    ) -> i32;
    pub fn IsWindowVisible(hwnd: isize) -> i32;
    pub fn SetForegroundWindow(hwnd: isize) -> i32;
    pub fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *const c_void,
    ) -> isize;
    pub fn DestroyWindow(hwnd: isize) -> i32;
    pub fn OpenClipboard(hwnd: isize) -> i32;
    pub fn CloseClipboard() -> i32;
    pub fn EmptyClipboard() -> i32;
    pub fn SetClipboardData(format: u32, handle: isize) -> isize;
    pub fn GetClipboardData(format: u32) -> isize;
    pub fn GetForegroundWindow() -> isize;
    pub fn GetWindowRect(hWnd: isize, lpRect: *mut RECT) -> i32;
    pub fn GetWindowTextW(hWnd: isize, lpString: *mut u16, nMaxCount: i32) -> i32;
    pub fn GetWindowThreadProcessId(hWnd: isize, lpdwProcessId: *mut u32) -> u32;
    pub fn GetSystemMetrics(nIndex: i32) -> i32;
    pub fn GetDC(hWnd: isize) -> isize;
    pub fn ReleaseDC(hWnd: isize, hDC: isize) -> i32;
    pub fn MonitorFromWindow(hwnd: isize, dwFlags: u32) -> isize;
    pub fn GetMonitorInfoW(hMonitor: isize, lpmi: *mut MONITORINFOEXW) -> i32;
    pub fn SetWindowsHookExW(
        idHook: i32,
        lpfn: unsafe extern "system" fn(i32, usize, isize) -> isize,
        hmod: isize,
        dwThreadId: u32,
    ) -> isize;
    pub fn CallNextHookEx(hhk: isize, nCode: i32, wParam: usize, lParam: isize) -> isize;
    pub fn UnhookWindowsHookEx(hhk: isize) -> i32;
    pub fn GetMessageW(lpMsg: *mut MSG, hWnd: isize, wMsgFilterMin: u32, wMsgFilterMax: u32)
    -> i32;
    pub fn PeekMessageW(
        lpMsg: *mut MSG,
        hWnd: isize,
        wMsgFilterMin: u32,
        wMsgFilterMax: u32,
        wRemoveMsg: u32,
    ) -> i32;
    pub fn PostThreadMessageW(idThread: u32, Msg: u32, wParam: usize, lParam: isize) -> i32;
    pub fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    pub fn SetProcessDPIAware() -> i32;
    fn GetWindowLongPtrW(hWnd: isize, nIndex: i32) -> isize;
    fn SetWindowLongPtrW(hWnd: isize, nIndex: i32, dwNewLong: isize) -> isize;
    fn SetWindowPos(
        hWnd: isize,
        hWndInsertAfter: isize,
        X: i32,
        Y: i32,
        cx: i32,
        cy: i32,
        uFlags: u32,
    ) -> i32;
    fn UpdateLayeredWindow(
        hWnd: isize,
        hdcDst: isize,
        pptDst: *const POINT,
        psize: *const Size,
        hdcSrc: isize,
        pptSrc: *const POINT,
        crKey: u32,
        pblend: *const BlendFunction,
        dwFlags: u32,
    ) -> i32;
}

pub fn enable_dpi_awareness() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4 (Windows 10 1703+).
        if SetProcessDpiAwarenessContext(-4isize) == 0 {
            let _ = SetProcessDPIAware();
        }
    });
}

#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn CreateCompatibleDC(hdc: isize) -> isize;
    pub fn DeleteDC(hdc: isize) -> i32;
    pub fn CreateCompatibleBitmap(hdc: isize, cx: i32, cy: i32) -> isize;
    pub fn SelectObject(hdc: isize, h: isize) -> isize;
    pub fn DeleteObject(ho: isize) -> i32;
    pub fn BitBlt(
        hdc: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        hdcSrc: isize,
        x1: i32,
        y1: i32,
        rop: u32,
    ) -> i32;
    pub fn GetDIBits(
        hdc: isize,
        hbm: isize,
        start: u32,
        cLines: u32,
        lpvBits: *mut c_void,
        lpbmi: *mut BITMAPINFO,
        usage: u32,
    ) -> i32;
    fn CreateDIBSection(
        hdc: isize,
        pbmi: *const BITMAPINFO,
        usage: u32,
        ppvBits: *mut *mut c_void,
        hSection: isize,
        offset: u32,
    ) -> isize;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
    pub fn GlobalLock(mem: isize) -> *mut c_void;
    pub fn GlobalUnlock(mem: isize) -> i32;
    pub fn GlobalFree(mem: isize) -> isize;
    pub fn GlobalSize(mem: isize) -> usize;
    pub fn QueryPerformanceCounter(lpPerformanceCount: *mut i64) -> i32;
    pub fn QueryPerformanceFrequency(lpFrequency: *mut i64) -> i32;
    pub fn GetCurrentThreadId() -> u32;
    pub fn GetModuleHandleW(lpModuleName: *const u16) -> isize;
    pub fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> isize;
    pub fn QueryFullProcessImageNameW(
        hProcess: isize,
        dwFlags: u32,
        lpExeName: *mut u16,
        lpdwSize: *mut u32,
    ) -> i32;
    pub fn CloseHandle(hObject: isize) -> i32;
    fn SetLastError(dwErrCode: u32);
    fn GetLastError() -> u32;
}

pub fn process_basename_from_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle == 0 {
        return None;
    }
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let base = full
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(full.as_str())
        .trim();
    (!base.is_empty()).then(|| base.to_string())
}

pub fn window_title(hwnd: isize) -> String {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..len as usize])
}

pub fn foreground_window_identity() -> Option<(isize, u32, deskdive_core::ActiveWindowInfo)> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd == 0 {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    let app_id = process_basename_from_pid(pid);
    let title = window_title(hwnd);
    if app_id.is_none() && title.is_empty() {
        return None;
    }
    let mut rect = RECT::default();
    let bounds = if unsafe { GetWindowRect(hwnd, &mut rect) } != 0
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        Some(deskdive_core::PixelRect {
            x: rect.left,
            y: rect.top,
            width: (rect.right - rect.left) as u32,
            height: (rect.bottom - rect.top) as u32,
        })
    } else {
        None
    };
    Some((
        hwnd,
        pid,
        deskdive_core::ActiveWindowInfo {
            app_id,
            title: (!title.is_empty()).then_some(title),
            surface_id: Some(format!("hwnd:{hwnd:#x}")),
            bounds,
        },
    ))
}

pub fn foreground_active_window() -> Option<deskdive_core::ActiveWindowInfo> {
    foreground_window_identity().map(|(_, _, info)| info)
}

pub fn qpc_now_us() -> Option<u64> {
    let mut freq = 0i64;
    let mut count = 0i64;
    unsafe {
        if QueryPerformanceFrequency(&mut freq) == 0 || freq <= 0 {
            return None;
        }
        if QueryPerformanceCounter(&mut count) == 0 || count < 0 {
            return None;
        }
    }
    let us = ((count as u128).saturating_mul(1_000_000)) / (freq as u128);
    Some(us as u64)
}

pub fn device_name_matches(dev: &str, wanted: &str) -> bool {
    if dev.eq_ignore_ascii_case(wanted) {
        return true;
    }
    fn strip(s: &str) -> &str {
        s.strip_prefix(r"\\.\").unwrap_or(s)
    }
    strip(dev).eq_ignore_ascii_case(strip(wanted))
}

pub fn monitor_info_from_handle(hmon: isize) -> Option<ViewportTransform> {
    if hmon == 0 {
        return None;
    }
    let mut info = MONITORINFOEXW {
        cbSize: size_of::<MONITORINFOEXW>() as u32,
        ..MONITORINFOEXW::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) } == 0 {
        return None;
    }
    let w = info.rcMonitor.right.saturating_sub(info.rcMonitor.left);
    let h = info.rcMonitor.bottom.saturating_sub(info.rcMonitor.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    let end = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    Some(ViewportTransform {
        monitor_id: String::from_utf16_lossy(&info.szDevice[..end]),
        virtual_x: info.rcMonitor.left,
        virtual_y: info.rcMonitor.top,
        width: w as u32,
        height: h as u32,
        scale_factor: 1.0,
    })
}

pub fn foreground_monitor_handle_and_transform() -> Option<(isize, ViewportTransform)> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd == 0 {
        return None;
    }
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    monitor_info_from_handle(hmon).map(|vt| (hmon, vt))
}

pub(crate) fn present_layered_bgra(
    hwnd: isize,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    bgra: &[u8],
) -> Result<(), String> {
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| hwnd != 0 && w > 0 && h > 0 && bgra.len() == n)
        .ok_or_else(|| "invalid layered overlay target or buffer".to_string())?;
    // GWL_EXSTYLE = -20; clear WS_EX_APPWINDOW (0x40000); set TOPMOST|TRANSPARENT|TOOLWINDOW|LAYERED|NOACTIVATE.
    unsafe { SetLastError(0) };
    let ex_raw = unsafe { GetWindowLongPtrW(hwnd, -20) };
    if ex_raw == 0 && unsafe { GetLastError() } != 0 {
        return Err(format!(
            "GetWindowLongPtrW failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let ex = ex_raw as usize;
    let want = (ex & !0x0004_0000) | 0x0808_00A8;
    if want != ex {
        unsafe { SetLastError(0) };
        if unsafe { SetWindowLongPtrW(hwnd, -20, want as isize) } == 0
            && unsafe { GetLastError() } != 0
        {
            return Err(format!(
                "SetWindowLongPtrW failed: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    let mem_dc = unsafe { CreateCompatibleDC(0) };
    if mem_dc == 0 {
        return Err("CreateCompatibleDC failed".into());
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..BITMAPINFOHEADER::default()
        },
        bmiColors: [RGBQUAD::default()],
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let dib = unsafe { CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0) };
    if dib == 0 || bits.is_null() {
        unsafe {
            if dib != 0 {
                DeleteObject(dib);
            }
            DeleteDC(mem_dc);
        }
        return Err("CreateDIBSection failed".into());
    }
    let old = unsafe { SelectObject(mem_dc, dib) };
    if old == 0 {
        unsafe {
            DeleteObject(dib);
            DeleteDC(mem_dc);
        }
        return Err("SelectObject failed".into());
    }
    unsafe { std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), expected) };
    let (dst, src, sz) = (
        POINT { x, y },
        POINT::default(),
        Size {
            cx: w as i32,
            cy: h as i32,
        },
    );
    let blend = BlendFunction {
        blend_op: 0,
        blend_flags: 0,
        source_constant_alpha: 255,
        alpha_format: 1,
    };
    let ok = unsafe { UpdateLayeredWindow(hwnd, 0, &dst, &sz, mem_dc, &src, 0, &blend, 2) };
    let err = (ok == 0).then(|| {
        format!(
            "UpdateLayeredWindow failed: {}",
            std::io::Error::last_os_error()
        )
    });
    unsafe {
        SelectObject(mem_dc, old);
        DeleteObject(dib);
        DeleteDC(mem_dc);
    }
    if let Some(msg) = err {
        return Err(msg);
    }
    // HWND_TOPMOST = -1; SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW.
    if unsafe { SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x0053) } == 0 {
        return Err(format!(
            "SetWindowPos failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub(crate) fn hide_layered_window(hwnd: isize) -> Result<(), String> {
    if hwnd != 0 {
        // SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_HIDEWINDOW.
        if unsafe { SetWindowPos(hwnd, 0, 0, 0, 0, 0, 0x0097) } == 0 {
            return Err(format!(
                "SetWindowPos(HIDE) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

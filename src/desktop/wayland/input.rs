//! Wayland input injection via `ydotool` (+ `hyprctl` for exact pointer positioning on Hyprland).

use std::{path::PathBuf, process::Command, time::Duration};

use serde::Deserialize;

use super::{DesktopError, MouseButton, hyprland, output_within};

fn ydotool_socket() -> Option<PathBuf> {
    if let Ok(sock) = std::env::var("YDOTOOL_SOCKET")
        && !sock.trim().is_empty()
    {
        let p = PathBuf::from(sock);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(runtime).join(".ydotool_socket");
        if p.exists() {
            return Some(p);
        }
    }
    let fallback = PathBuf::from("/tmp/.ydotool_socket");
    fallback.exists().then_some(fallback)
}

pub(super) fn available() -> bool {
    ydotool_socket().is_some()
}

fn run_ydotool(args: &[&str]) -> Result<(), DesktopError> {
    let mut cmd = Command::new("ydotool");
    cmd.args(args);
    let out = output_within(&mut cmd, Duration::from_secs(2))
        .map_err(|e| DesktopError::Backend(format!("ydotool failed: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DesktopError::Backend(format!(
            "ydotool {:?} exited with {}: {}",
            args,
            out.status,
            stderr.trim()
        )));
    }
    Ok(())
}

#[derive(Deserialize)]
struct CursorPos {
    x: i32,
    y: i32,
}

pub(super) fn pointer() -> Option<(i32, i32, bool, bool)> {
    if !hyprland::detected() {
        return None;
    }
    let out = output_within(
        Command::new("hyprctl").args(["-j", "cursorpos"]),
        Duration::from_millis(500),
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let pos: CursorPos = serde_json::from_slice(&out.stdout).ok()?;
    Some((pos.x, pos.y, false, false))
}

pub(super) fn move_to(x: i32, y: i32) -> Result<(), DesktopError> {
    if hyprland::detected() {
        let coords = format!("{x} {y}");
        let out = output_within(
            Command::new("hyprctl").args(["dispatch", "movecursor", &coords]),
            Duration::from_secs(1),
        )
        .map_err(|e| DesktopError::Backend(format!("hyprctl movecursor failed: {e}")))?;
        if out.status.success() {
            return Ok(());
        }
    }
    let xs = x.to_string();
    let ys = y.to_string();
    run_ydotool(&["mousemove", "-a", "-x", &xs, "-y", &ys])
}

pub(super) fn button(button: MouseButton, pressed: bool) -> Result<(), DesktopError> {
    let btn: u8 = match button {
        MouseButton::Left => 0x00,
        MouseButton::Right => 0x01,
        MouseButton::Middle => 0x02,
    };
    let state: u8 = if pressed { 0x40 } else { 0x80 };
    let code = format!("0x{:02x}", btn | state);
    run_ydotool(&["click", &code])
}

pub(super) fn wheel(delta: i32) -> Result<(), DesktopError> {
    if delta == 0 {
        return Ok(());
    }
    let ys = delta.to_string();
    run_ydotool(&["mousemove", "-w", "--", "0", &ys])
}

pub(super) fn key(key: &str, pressed: bool) -> Result<(), DesktopError> {
    let code = evdev_keycode(key)
        .ok_or_else(|| DesktopError::InvalidInput(format!("unsupported Wayland key: {key}")))?;
    let arg = format!("{code}:{}", if pressed { 1 } else { 0 });
    run_ydotool(&["key", &arg])
}

pub(super) async fn type_text(text: &str) -> Result<(), DesktopError> {
    if text.is_empty() {
        return Ok(());
    }
    let out = tokio::process::Command::new("ydotool")
        .args(["type", "--key-delay", "0", "--", text])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| DesktopError::Backend(format!("ydotool type failed: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DesktopError::Backend(format!(
            "ydotool type exited with {}: {}",
            out.status,
            stderr.trim()
        )));
    }
    Ok(())
}

/// Linux `input-event-codes.h` keycodes for common key names.
fn evdev_keycode(key: &str) -> Option<u16> {
    let lower = key.to_ascii_lowercase();
    Some(match lower.as_str() {
        "esc" | "escape" => 1,
        "1" | "!" => 2,
        "2" | "@" => 3,
        "3" | "#" => 4,
        "4" | "$" => 5,
        "5" | "%" => 6,
        "6" | "^" => 7,
        "7" | "&" => 8,
        "8" | "*" => 9,
        "9" | "(" => 10,
        "0" | ")" => 11,
        "-" | "_" => 12,
        "=" | "+" => 13,
        "backspace" => 14,
        "tab" => 15,
        "q" => 16,
        "w" => 17,
        "e" => 18,
        "r" => 19,
        "t" => 20,
        "y" => 21,
        "u" => 22,
        "i" => 23,
        "o" => 24,
        "p" => 25,
        "[" | "{" => 26,
        "]" | "}" => 27,
        "enter" | "return" => 28,
        "ctrl" | "control" | "leftctrl" => 29,
        "a" => 30,
        "s" => 31,
        "d" => 32,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        ";" | ":" => 39,
        "'" | "\"" => 40,
        "`" | "~" => 41,
        "shift" | "leftshift" => 42,
        "\\" | "|" => 43,
        "z" => 44,
        "x" => 45,
        "c" => 46,
        "v" => 47,
        "b" => 48,
        "n" => 49,
        "m" => 50,
        "," | "<" => 51,
        "." | ">" => 52,
        "/" | "?" => 53,
        "rightshift" => 54,
        "alt" | "leftalt" => 56,
        "space" | " " => 57,
        "capslock" => 58,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        "rightctrl" => 97,
        "rightalt" => 100,
        "home" => 102,
        "up" | "arrowup" => 103,
        "pageup" => 104,
        "left" | "arrowleft" => 105,
        "right" | "arrowright" => 106,
        "end" => 107,
        "down" | "arrowdown" => 108,
        "pagedown" => 109,
        "insert" => 110,
        "delete" | "del" => 111,
        "super" | "win" | "meta" | "cmd" | "leftmeta" => 125,
        "rightmeta" => 126,
        _ => return None,
    })
}

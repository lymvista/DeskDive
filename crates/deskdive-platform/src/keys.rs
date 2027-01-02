//! One set of aliases and native codes. Character entry remains layout-specific.
use deskdive_core::{Action, HoldInputs, MouseButton, NormalizedPoint, Target};

// Keep aliases and the three code spaces on the same row.
macro_rules! named_keys {
    ($($key:ident: $name:pat => $codes:expr;)*) => {
        enum NamedKey { $($key,)* }
        impl NamedKey {
            fn parse(s: &str) -> Option<Self> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $($name => Some(Self::$key),)*
                    _ => None,
                }
            }
            fn codes(self) -> (u32, u16, u16) {
                match self { $(Self::$key => $codes,)* }
            }
        }
    };
}

named_keys! {
    //                                              XKB     VK    ANSI
    Enter: "enter" | "return"                   => (0xff0d, 0x0d, 0x24);
    Tab: "tab"                                  => (0xff09, 0x09, 0x30);
    Space: "space"                              => (0x0020, 0x20, 0x31);
    Esc: "esc" | "escape"                       => (0xff1b, 0x1b, 0x35);
    Backspace: "backspace"                      => (0xff08, 0x08, 0x33);
    Delete: "delete" | "del" | "forwarddelete" | "forward_delete" => (0xffff, 0x2e, 0x75);
    Left: "left" | "arrowleft"                  => (0xff51, 0x25, 0x7b);
    Up: "up" | "arrowup"                        => (0xff52, 0x26, 0x7e);
    Right: "right" | "arrowright"               => (0xff53, 0x27, 0x7c);
    Down: "down" | "arrowdown"                  => (0xff54, 0x28, 0x7d);
    Home: "home"                                => (0xff50, 0x24, 0x73);
    End: "end"                                  => (0xff57, 0x23, 0x77);
    PageUp: "pageup" | "page_up" | "pgup" | "prior" => (0xff55, 0x21, 0x74);
    PageDown: "pagedown" | "page_down" | "pgdn" | "next" => (0xff56, 0x22, 0x79);
    Shift: "shift" | "lshift" | "leftshift" | "left_shift" => (0xffe1, 0x10, 0x38);
    RightShift: "rshift" | "rightshift" | "right_shift" => (0xffe2, 0xa1, 0x3c);
    Ctrl: "ctrl" | "control" | "lctrl"          => (0xffe3, 0x11, 0x3b);
    RightCtrl: "rctrl" | "rightctrl"            => (0xffe4, 0xa3, 0x3e);
    Alt: "alt" | "option" | "opt" | "lalt" | "menu" => (0xffe9, 0x12, 0x3a);
    RightAlt: "ralt" | "rightalt"               => (0xffea, 0xa5, 0x3d);
    Super: "super" | "meta" | "win" | "cmd" | "command" => (0xffeb, 0x5b, 0x37);
    CapsLock: "capslock" | "caps_lock"          => (0xffe5, 0x14, 0x39);
    F1: "f1"                                    => (0xffbe, 0x70, 0x7a);
    F2: "f2"                                    => (0xffbf, 0x71, 0x78);
    F3: "f3"                                    => (0xffc0, 0x72, 0x63);
    F4: "f4"                                    => (0xffc1, 0x73, 0x76);
    F5: "f5"                                    => (0xffc2, 0x74, 0x60);
    F6: "f6"                                    => (0xffc3, 0x75, 0x61);
    F7: "f7"                                    => (0xffc4, 0x76, 0x62);
    F8: "f8"                                    => (0xffc5, 0x77, 0x64);
    F9: "f9"                                    => (0xffc6, 0x78, 0x65);
    F10: "f10"                                  => (0xffc7, 0x79, 0x6d);
    F11: "f11"                                  => (0xffc8, 0x7a, 0x67);
    F12: "f12"                                  => (0xffc9, 0x7b, 0x6f);
}

fn character(key: &str) -> Option<char> {
    key.parse()
        .or_else(|_| key.trim().parse())
        .ok()
        .filter(|c: &char| !c.is_control())
}

#[cfg(target_os = "linux")]
pub(crate) fn keysym(key: &str) -> Option<u32> {
    NamedKey::parse(key)
        .map(|k| k.codes().0)
        .or_else(|| character(key).map(|c| char_to_keysym(c.to_ascii_lowercase())))
}

#[cfg(target_os = "linux")]
pub(crate) fn char_to_keysym(ch: char) -> u32 {
    match ch {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        ' '..='~' | '\u{a0}'..='\u{ff}' | '\u{20ac}' => ch as u32,
        '\u{152}' => 0x13bc,
        '\u{153}' => 0x13bd,
        c => 0x0100_0000 | c as u32,
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn vk(key: &str) -> Option<u16> {
    NamedKey::parse(key).map(|k| k.codes().1).or_else(|| {
        let ch = character(key)?;
        ch.is_ascii_alphanumeric()
            .then(|| ch.to_ascii_uppercase() as u16)
    })
}

#[cfg(target_os = "macos")]
use cidre::cg;

#[cfg(target_os = "macos")]
pub(crate) fn macos_key(key: &str) -> Option<(cg::KeyCode, bool)> {
    NamedKey::parse(key)
        .map(|k| (k.codes().2, false))
        .or_else(|| char_to_macos_key(character(key)?))
}

#[cfg(target_os = "macos")]
pub(crate) fn char_to_macos_key(ch: char) -> Option<(cg::KeyCode, bool)> {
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

fn button_index(button: MouseButton) -> usize {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn x11_button(button: MouseButton) -> u8 {
    [1, 3, 2][button_index(button)]
}

#[cfg(target_os = "linux")]
pub(crate) fn evdev_button(button: MouseButton) -> i32 {
    [0x110, 0x111, 0x112][button_index(button)]
}

#[cfg(target_os = "windows")]
pub(crate) fn mouse_flags(button: MouseButton) -> (u32, u32) {
    use crate::windows::win32_ffi::*;
    [
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    ][button_index(button)]
}

#[cfg(target_os = "macos")]
pub(crate) fn cg_mouse(button: MouseButton) -> (cg::EventType, cg::EventType, cg::MouseButton) {
    use cg::{EventType as E, MouseButton as B};
    [
        (E::LEFT_MOUSE_DOWN, E::LEFT_MOUSE_UP, B::Left),
        (E::RIGHT_MOUSE_DOWN, E::RIGHT_MOUSE_UP, B::Right),
        (E::OHTER_MOUSE_DOWN, E::OHTER_MOUSE_UP, B::Center),
    ][button_index(button)]
}

/// Validate the entire chord and both drag endpoints before the first native event.
pub(crate) enum Plan<'a, P, K> {
    Move(P),
    Click(P, MouseButton, u8),
    Drag(P, P),
    Scroll(P, i32),
    Keys(Vec<K>, bool),
    Text(&'a str),
    Hold(MouseButton, P),
}

pub(crate) fn plan<P, K>(
    action: &Action,
    project: impl Fn(NormalizedPoint) -> Option<P>,
    key: impl Fn(&str) -> Option<K>,
) -> Result<Plan<'_, P, K>, String> {
    let point = |pt| project(pt).ok_or("invalid input coordinates or viewport");
    let target = |t: &Target| match t {
        Target::Point(pt) => point(*pt),
        _ => Err("input requires a resolved point"),
    };
    let chord = |modifier: Option<&String>, keys: &[String], hold| {
        let codes = modifier
            .into_iter()
            .chain(keys)
            .map(|s| key(s).ok_or("unmapped input key"))
            .collect::<Result<Vec<_>, _>>()?;
        if codes.is_empty() {
            return Err("empty chord");
        }
        Ok(Plan::Keys(codes, hold))
    };
    Ok(match action {
        Action::Move { target: t } => Plan::Move(target(t)?),
        Action::Click {
            target: t,
            button,
            count,
        } => Plan::Click(target(t)?, *button, (*count).max(1)),
        Action::Drag { from, to } => Plan::Drag(target(from)?, target(to)?),
        Action::Scroll { target: t, delta } => Plan::Scroll(target(t)?, *delta),
        Action::Key { chord: keys } => chord(None, keys, false)?,
        Action::Text { value } => {
            if deskdive_core::has_disallowed_control_char(value) {
                return Err("unmappable control character in text".into());
            }
            Plan::Text(value)
        }
        Action::Hold {
            inputs: HoldInputs::Keys { keys, modifier },
            ..
        } => chord(modifier.as_ref(), keys, true)?,
        Action::Hold {
            inputs: HoldInputs::Button { button, anchor },
            ..
        } => Plan::Hold(*button, point(*anchor)?),
        _ => return Err("expected a native input action".into()),
    })
}

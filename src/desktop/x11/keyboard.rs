use super::*;
use x11rb::protocol::xkb::ConnectionExt as _;

const SHIFT: u32 = 0xffe1;
pub(crate) const ESCAPE: u32 = 0xff1b;
pub(crate) const RETURN: u32 = 0xff0d;
pub(crate) const BACKSPACE: u32 = 0xff08;

fn symbol(key: &str) -> Option<u32> {
    let lower = key.to_ascii_lowercase();
    Some(match lower.as_str() {
        "ctrl" | "control" => 0xffe3,
        "shift" => SHIFT,
        "alt" => 0xffe9,
        "super" | "win" | "meta" | "cmd" => 0xffeb,
        "esc" | "escape" => ESCAPE,
        "enter" | "return" => RETURN,
        "backspace" => BACKSPACE,
        "delete" | "del" => 0xffff,
        "tab" => 0xff09,
        "space" => 0x20,
        "home" => 0xff50,
        "left" | "arrowleft" => 0xff51,
        "up" | "arrowup" => 0xff52,
        "right" | "arrowright" => 0xff53,
        "down" | "arrowdown" => 0xff54,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "end" => 0xff57,
        "insert" => 0xff63,
        s if s.chars().count() == 1 => char_symbol(s.chars().next()?),
        s if s.starts_with('f') => {
            0xffbd
                + s[1..]
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=24).contains(n))?
        }
        _ => return None,
    })
}

fn char_symbol(ch: char) -> u32 {
    match ch {
        '\r' | '\n' => RETURN,
        '\t' => 0xff09,
        '\u{8}' => BACKSPACE,
        '\u{20}'..='\u{7e}' | '\u{a0}'..='\u{ff}' => ch as u32,
        _ => 0x01000000 | ch as u32,
    }
}

struct Map {
    first: u8,
    reply: xproto::GetKeyboardMappingReply,
}

impl Map {
    fn read(conn: &RustConnection) -> XResult<Self> {
        let first = conn.setup().min_keycode;
        let count = conn.setup().max_keycode - first + 1;
        Ok(Self {
            first,
            reply: conn.get_keyboard_mapping(first, count)?.reply()?,
        })
    }

    fn entries(&self) -> impl DoubleEndedIterator<Item = (u8, &[u32])> {
        self.reply
            .keysyms
            .chunks_exact(usize::from(self.reply.keysyms_per_keycode))
            .enumerate()
            .map(|(i, row)| (self.first + i as u8, row))
    }

    fn lookup(&self, symbol: u32) -> Option<(u8, bool)> {
        self.entries().find_map(|(code, row)| {
            if row[0] == symbol {
                Some((code, false))
            } else if row.get(1) == Some(&symbol) {
                Some((code, true))
            } else {
                None
            }
        })
    }
}

pub(super) fn escape(conn: &RustConnection) -> XResult<u8> {
    Map::read(conn)?
        .lookup(ESCAPE)
        .map(|v| v.0)
        .ok_or_else(|| "XK_Escape".into())
}

fn send(conn: &RustConnection, code: u8, pressed: bool) -> XResult<()> {
    let event = if pressed {
        xproto::KEY_PRESS_EVENT
    } else {
        xproto::KEY_RELEASE_EVENT
    };
    conn.xtest_fake_input(event, code, 0, x11rb::NONE, 0, 0, 0)?
        .check()?;
    Ok(())
}

pub(super) fn key(conn: &RustConnection, key: &str, pressed: bool) -> Result<(), DesktopError> {
    let map = Map::read(conn).map_err(backend)?;
    let (code, _) = symbol(key)
        .and_then(|sym| map.lookup(sym))
        .ok_or_else(|| DesktopError::InvalidInput(format!("keysym {key}")))?;
    send(conn, code, pressed).map_err(backend)
}

fn tap(conn: &RustConnection, code: u8) -> XResult<()> {
    send(conn, code, true)?;
    send(conn, code, false)
}

// X11 sends a keycode, not the keysym. Clients may decode several queued
// KeyPress events together. Keep each distinct temporary symbol on a separate
// vacant keycode until the batch has been consumed.
struct TemporaryKeys<'a> {
    conn: &'a RustConnection,
    available: Vec<u8>,
    active: Vec<(u32, u8)>,
    width: u8,
}

impl TemporaryKeys<'_> {
    async fn bind(&mut self, sym: u32) -> XResult<u8> {
        if let Some((_, code)) = self.active.iter().find(|(s, _)| *s == sym) {
            return Ok(*code);
        }
        if self.active.len() == self.available.len() {
            self.finish_batch().await?;
        }
        let code = *self
            .available
            .get(self.active.len())
            .ok_or("X11 NoSymbol")?;
        let mut row = vec![0; usize::from(self.width)];
        row[0] = sym;
        self.conn
            .change_keyboard_mapping(1, code, self.width, &row)?
            .check()?;
        self.active.push((sym, code));
        Ok(code)
    }

    async fn finish_batch(&mut self) -> XResult<()> {
        if !self.active.is_empty() {
            // XTest acknowledges server delivery before the receiving client
            // handles MappingNotify. Allow two 60 Hz event-loop iterations,
            // once per batch. No blocking sleep on the Tokio worker.
            tokio::time::sleep(std::time::Duration::from_millis(34)).await;
            self.restore()?;
        }
        Ok(())
    }

    fn restore(&mut self) -> XResult<()> {
        if self.active.is_empty() {
            return Ok(());
        }
        let current = Map::read(self.conn)?;
        let blank = vec![0; usize::from(self.width)];
        let mut error = None;
        for (sym, code) in self.active.drain(..) {
            // Do not overwrite a concurrent keyboard layout change.
            if current.entries().any(|(c, row)| c == code && row[0] == sym)
                && let Err(e) = self
                    .conn
                    .change_keyboard_mapping(1, code, self.width, &blank)?
                    .check()
            {
                error = Some(e);
            }
        }
        if let Some(e) = error {
            return Err(e.into());
        }
        Ok(())
    }
}

impl Drop for TemporaryKeys<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub(super) async fn type_text(conn: &RustConnection, root: Window, text: &str) -> XResult<()> {
    let map = Map::read(conn)?;
    let mut temporary = TemporaryKeys {
        conn,
        available: map
            .entries()
            .rev()
            .filter(|(_, row)| row.iter().all(|&v| v == 0))
            .map(|(code, _)| code)
            .collect(),
        active: Vec::new(),
        width: map.reply.keysyms_per_keycode,
    };
    let caps = conn
        .query_pointer(root)?
        .reply()?
        .mask
        .contains(KeyButMask::LOCK);
    for ch in text.chars() {
        let sym = char_symbol(ch);
        let (code, shift) = match map.lookup(sym) {
            Some((code, shift)) => (code, shift ^ (ch.is_alphabetic() && caps)),
            None => (temporary.bind(sym).await?, false),
        };
        if shift {
            let (modifier, _) = map.lookup(SHIFT).ok_or("XK_Shift_L")?;
            send(conn, modifier, true)?;
            let result = tap(conn, code);
            send(conn, modifier, false)?;
            result?;
        } else {
            tap(conn, code)?;
        }
        tokio::task::yield_now().await;
    }
    temporary.finish_batch().await
}

/// Resolve the key right when the editor receives it, including remapped
/// Unicode keysyms. Only used while the Pill owns keyboard focus.
///
/// The core keyboard mapping stores every layout group back to back, two
/// levels per group (base, shifted). Reading only `keysyms[0]` would always
/// yield the first group, so a Pill editing in the Russian group would type
/// Latin letters. Query the active XKB group and index into it instead.
pub(crate) fn editor_symbol(conn: &RustConnection, code: u8, state: KeyButMask) -> XResult<u32> {
    let mapping = conn.get_keyboard_mapping(code, 1)?.reply()?;
    // XkbGetState is an extension request: the server answers it with
    // BadAccess until this connection has used the XKB extension (the core
    // GetKeyboardMapping above needs no such handshake). The request is
    // idempotent and pipelines onto the group query below, so re-asserting it
    // per keystroke costs no extra round-trip.
    let _ = conn.xkb_use_extension(1, 0);
    let group = conn
        .xkb_get_state(3 /* XIAllDevices */)?
        .reply()
        .map(|s| u8::from(s.group))
        .unwrap_or(0);
    let level = u8::from(
        state.contains(KeyButMask::SHIFT)
            ^ (state.contains(KeyButMask::LOCK)
                && char::from_u32(mapping.keysyms[0]).is_some_and(char::is_alphabetic)),
    );
    let index = usize::from(group) * 2 + usize::from(level);
    Ok(mapping.keysyms.get(index).copied().unwrap_or(0))
}

/// Legacy X11 Cyrillic keysyms (0x06a1..=0x06ff) carry no Unicode value of
/// their own, so the editor decodes them through this table.
pub(crate) fn cyrillic_char(sym: u32) -> Option<char> {
    let cp = match sym {
        0x06a1 => 0x0452, 0x06a2 => 0x0453, 0x06a3 => 0x0451, 0x06a4 => 0x0454,
        0x06a5 => 0x0455, 0x06a6 => 0x0456, 0x06a7 => 0x0457, 0x06a8 => 0x0458,
        0x06a9 => 0x0459, 0x06aa => 0x045A, 0x06ab => 0x045B, 0x06ac => 0x045C,
        0x06ad => 0x0491, 0x06ae => 0x045E, 0x06af => 0x045F, 0x06b0 => 0x2116,
        0x06b1 => 0x0402, 0x06b2 => 0x0403, 0x06b3 => 0x0401, 0x06b4 => 0x0404,
        0x06b5 => 0x0405, 0x06b6 => 0x0406, 0x06b7 => 0x0407, 0x06b8 => 0x0408,
        0x06b9 => 0x0409, 0x06ba => 0x040A, 0x06bb => 0x040B, 0x06bc => 0x040C,
        0x06bd => 0x0490, 0x06be => 0x040E, 0x06bf => 0x040F, 0x06c0 => 0x044E,
        0x06c1 => 0x0430, 0x06c2 => 0x0431, 0x06c3 => 0x0446, 0x06c4 => 0x0434,
        0x06c5 => 0x0435, 0x06c6 => 0x0444, 0x06c7 => 0x0433, 0x06c8 => 0x0445,
        0x06c9 => 0x0438, 0x06ca => 0x0439, 0x06cb => 0x043A, 0x06cc => 0x043B,
        0x06cd => 0x043C, 0x06ce => 0x043D, 0x06cf => 0x043E, 0x06d0 => 0x043F,
        0x06d1 => 0x044F, 0x06d2 => 0x0440, 0x06d3 => 0x0441, 0x06d4 => 0x0442,
        0x06d5 => 0x0443, 0x06d6 => 0x0436, 0x06d7 => 0x0432, 0x06d8 => 0x044C,
        0x06d9 => 0x044B, 0x06da => 0x0437, 0x06db => 0x0448, 0x06dc => 0x044D,
        0x06dd => 0x0449, 0x06de => 0x0447, 0x06df => 0x044A, 0x06e0 => 0x042E,
        0x06e1 => 0x0410, 0x06e2 => 0x0411, 0x06e3 => 0x0426, 0x06e4 => 0x0414,
        0x06e5 => 0x0415, 0x06e6 => 0x0424, 0x06e7 => 0x0413, 0x06e8 => 0x0425,
        0x06e9 => 0x0418, 0x06ea => 0x0419, 0x06eb => 0x041A, 0x06ec => 0x041B,
        0x06ed => 0x041C, 0x06ee => 0x041D, 0x06ef => 0x041E, 0x06f0 => 0x041F,
        0x06f1 => 0x042F, 0x06f2 => 0x0420, 0x06f3 => 0x0421, 0x06f4 => 0x0422,
        0x06f5 => 0x0423, 0x06f6 => 0x0416, 0x06f7 => 0x0412, 0x06f8 => 0x042C,
        0x06f9 => 0x042B, 0x06fa => 0x0417, 0x06fb => 0x0428, 0x06fc => 0x042D,
        0x06fd => 0x0429, 0x06fe => 0x0427, 0x06ff => 0x042A,
        _ => return None,
    };
    char::from_u32(cp)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_uses_x11_keysym_encoding() {
        assert_eq!(symbol("CTRL"), Some(0xffe3));
        assert_eq!(symbol("F12"), Some(0xffc9));
        assert_eq!(symbol("F25"), None);
        assert_eq!(char_symbol('é'), 0xe9);
        assert_eq!(char_symbol('界'), 0x0100754c);
    }

    #[test]
    fn legacy_cyrillic_keysyms_decode() {
        assert_eq!(cyrillic_char(0x06c6), Some('ф')); // Cyrillic_ef
        assert_eq!(cyrillic_char(0x06c1), Some('а')); // Cyrillic_a
        assert_eq!(cyrillic_char(0x06e6), Some('Ф')); // Cyrillic_EF
        assert_eq!(cyrillic_char(0x06a3), Some('ё')); // Cyrillic_io
        assert_eq!(cyrillic_char(0x06d9), Some('ы')); // Cyrillic_yeru
        assert_eq!(cyrillic_char(0x0061), None); // Latin 'a' is not legacy Cyrillic
        assert_eq!(cyrillic_char(0x01000444), None); // outside the table
    }
}

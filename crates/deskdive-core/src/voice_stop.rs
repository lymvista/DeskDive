use crate::AudioOrigin;
use std::collections::HashSet;

/// Split on Unicode White_Space only. Punctuation and other controls stay in the words.
pub fn is_voice_stop(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or_default();
    if first.eq_ignore_ascii_case("stop") {
        words.next().is_none_or(|s| s.eq_ignore_ascii_case("now")) && words.next().is_none()
    } else {
        (first.eq_ignore_ascii_case("halt")
            || matches!(first, "\u{505c}\u{6b62}" | "\u{505c}\u{4e0b}"))
            && words.next().is_none()
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct VoiceStopLedger(HashSet<(u64, u64, u64)>);

impl VoiceStopLedger {
    pub fn consume(
        &mut self,
        origin: AudioOrigin,
        trusted: bool,
        (device_gen, start, end): (u64, u64, u64),
        text: &str,
    ) -> bool {
        origin.has_command_authority()
            && trusted
            && start < end
            && is_voice_stop(text)
            && self.0.insert((device_gen, start, end))
    }
}

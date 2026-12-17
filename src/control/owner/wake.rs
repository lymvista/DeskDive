//! Optional wake phrase for continuous voice input.
//!
//! With `DESKDIVE_WAKE_WORD=on`, finished transcripts are ignored until the
//! user says "Hey Skydive". Commands are then accepted until "Tschüss Skydive"
//! puts the gate back to sleep. A wake phrase may carry the command itself
//! ("Hey Skydive, öffne Safari"). Without the variable nothing changes.

const HELLO: &[&str] = &["hey", "hei", "hej", "he", "hi", "hallo", "ok", "okay"];
const BYE: &[&str] = &[
    "tschüss", "tschüs", "tschuess", "tschues", "tschuss", "tschus", "tschau", "ciao", "bye",
];

#[derive(Debug, Default)]
pub(super) struct WakeGate {
    enabled: bool,
    awake: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Heard {
    /// Pass this text on as a command.
    Command(String),
    /// The wake phrase alone: now listening for commands.
    Woke,
    /// The goodbye phrase: back to sleep.
    Slept,
    /// Asleep and no wake phrase: drop the transcript.
    Ignored,
}

impl WakeGate {
    pub(super) fn from_env() -> Self {
        let on = std::env::var("DESKDIVE_WAKE_WORD")
            .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "on" | "true" | "ja"))
            .unwrap_or(false);
        Self::new(on)
    }

    pub(super) fn new(enabled: bool) -> Self {
        Self { enabled, awake: false }
    }

    pub(super) fn sleeping(&self) -> bool {
        self.enabled && !self.awake
    }

    pub(super) fn hear(&mut self, text: &str) -> Heard {
        if !self.enabled {
            return Heard::Command(text.to_string());
        }
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let words: Vec<String> = tokens.iter().map(|t| normalize(t)).collect();
        if find_phrase(&words, BYE).is_some() {
            self.awake = false;
            return Heard::Slept;
        }
        if let Some(end) = find_phrase(&words, HELLO) {
            self.awake = true;
            let rest = tokens[end..].join(" ");
            let rest = rest.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
            return if rest.is_empty() { Heard::Woke } else { Heard::Command(rest.to_string()) };
        }
        if self.awake {
            Heard::Command(text.to_string())
        } else {
            Heard::Ignored
        }
    }
}

fn normalize(token: &str) -> String {
    token
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// "skydive" as Whisper may write it: Skydive, Sky Dive, Skydeif, Skaidaiv ...
fn is_name(word: &str) -> bool {
    let w = word.strip_suffix('r').unwrap_or(word);
    if !(w.starts_with("sky") || w.starts_with("skai") || w.starts_with("skei")) {
        return false;
    }
    if w.len() < 6 || w.len() > 11 {
        return false;
    }
    let tail = &w[3..];
    ["dive", "daiv", "deif", "daif", "deiv", "div", "dif", "deive", "daive"]
        .iter()
        .any(|d| tail.contains(d))
}

/// Index just past the name, if a greeting is directly followed by it.
fn find_phrase(words: &[String], greetings: &[&str]) -> Option<usize> {
    for i in 0..words.len() {
        if !greetings.contains(&words[i].as_str()) {
            continue;
        }
        if let Some(one) = words.get(i + 1) {
            if is_name(one) {
                return Some(i + 2);
            }
            if let Some(two) = words.get(i + 2) {
                if is_name(&format!("{one}{two}")) {
                    return Some(i + 3);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> WakeGate {
        WakeGate::new(true)
    }

    #[test]
    fn disabled_gate_passes_everything() {
        let mut g = WakeGate::new(false);
        assert_eq!(g.hear("öffne Safari"), Heard::Command("öffne Safari".into()));
        assert!(!g.sleeping());
    }

    #[test]
    fn asleep_ignores_plain_speech() {
        let mut g = gate();
        assert!(g.sleeping());
        assert_eq!(g.hear("Schick die Nachricht an alle."), Heard::Ignored);
        assert!(g.sleeping());
    }

    #[test]
    fn wake_phrase_alone_wakes() {
        let mut g = gate();
        assert_eq!(g.hear("Hey Skydive!"), Heard::Woke);
        assert!(!g.sleeping());
        assert_eq!(g.hear("Öffne Safari."), Heard::Command("Öffne Safari.".into()));
    }

    #[test]
    fn wake_phrase_with_command_strips_the_phrase() {
        let mut g = gate();
        assert_eq!(
            g.hear("Hey, Skydive, kreise die Uhr ein."),
            Heard::Command("kreise die Uhr ein.".into())
        );
        assert_eq!(g.hear("Hey Sky Dive öffne Mail"), Heard::Command("öffne Mail".into()));
    }

    #[test]
    fn whisper_spellings_are_recognised() {
        for t in ["Hey Skydeif.", "Hei Skaidaiv", "Hallo Skydiver", "Okay, Skydive."] {
            let mut g = gate();
            assert_eq!(g.hear(t), Heard::Woke, "{t}");
        }
    }

    #[test]
    fn goodbye_puts_it_to_sleep() {
        let mut g = gate();
        g.hear("Hey Skydive");
        assert_eq!(g.hear("Tschüss Skydive."), Heard::Slept);
        assert!(g.sleeping());
        assert_eq!(g.hear("Öffne Safari."), Heard::Ignored);
        g.hear("Hey Skydive");
        assert_eq!(g.hear("Ciao, Sky Dive!"), Heard::Slept);
    }

    #[test]
    fn name_without_greeting_or_other_words_do_not_wake() {
        let mut g = gate();
        assert_eq!(g.hear("Skydive ist ein Programm von OpenAI."), Heard::Ignored);
        assert_eq!(g.hear("Hey, wie geht es dir?"), Heard::Ignored);
        assert_eq!(g.hear("Hey Skype, ruf an"), Heard::Ignored);
        assert!(g.sleeping());
    }
}

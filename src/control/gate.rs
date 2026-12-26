//! Destructive proposals are held before any desktop input or native launch.
use super::*;

impl ControlConfig {
    /// Apply a more restrictive override before handing the configuration to
    /// the owner. No model update or client envelope can change this floor.
    pub fn restrict_execution_mode(&mut self, proposed: ExecutionMode) {
        if proposed.is_stricter_than(self.execution_mode) {
            self.execution_mode = proposed;
        }
    }
}

pub(super) const INEFFECTIVE_REASON: &str =
    "Paused after three actions without screen or focus progress";

#[derive(Default)]
pub(super) struct ProgressGuard {
    ineffective: u8,
    pending: Option<(bool, Observation, Instant)>,
}

pub(super) enum ActionProgress {
    Compared(bool),
    AwaitingCapture {
        is_move: bool,
        before: Box<Observation>,
    },
}

impl ProgressGuard {
    pub fn can_defer(&self) -> bool {
        self.ineffective < 2 && self.pending.is_none()
    }

    pub fn awaiting_capture(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns true when this frame settled a deferred action.
    pub fn captured(&mut self, frame: &Observation) -> bool {
        if self.pending.as_ref().is_some_and(|(_, before, completed)| {
            before.observation_id != frame.observation_id && frame.captured_at >= *completed
        }) && let Some((is_move, before, _)) = self.pending.take()
        {
            // Only the first two samples may wait for the next capture.
            self.record(ActionProgress::Compared(progressed_for(
                is_move, &before, frame,
            )));
            return true;
        }
        false
    }

    pub fn observe(&mut self, before: &Observation, after: &Observation) {
        if self.pending.is_none() && self.ineffective > 0 && progressed(before, after) {
            self.ineffective = 0;
        }
    }

    pub fn record(&mut self, sample: ActionProgress) -> bool {
        let progress = match sample {
            ActionProgress::Compared(value) => value,
            ActionProgress::AwaitingCapture { is_move, before } => {
                // The Owner records a deferred sample only after receiving the
                // dispatch receipt, before the next capture can be requested.
                self.pending = Some((is_move, *before, Instant::now()));
                return false;
            }
        };
        self.ineffective = if progress {
            0
        } else {
            self.ineffective.saturating_add(1)
        };
        self.ineffective >= 3
    }
}

pub(super) fn progressed_for(is_move: bool, before: &Observation, after: &Observation) -> bool {
    if is_move
        && let (Some(prev), Some(next)) = (before.pointer, after.pointer)
        && (prev.point.x - next.point.x).hypot(prev.point.y - next.point.y) > 1e-3
    {
        return true;
    }
    progressed(before, after)
}

pub(super) fn progressed(before: &Observation, after: &Observation) -> bool {
    use crate::frame::{CaretContext, OsDelta, RoiComparison, compare_roi};
    let geometry_changed =
        before.bounds != after.bounds || before.frame.dimensions() != after.frame.dimensions();
    OsDelta::between(
        before.active_window.as_ref(),
        after.active_window.as_ref(),
        geometry_changed,
    ) != OsDelta::default()
        || before.monitors != after.monitors
        || compare_roi(before, after, before.bounds, CaretContext::Progress)
            == RoiComparison::MeaningfulChange
}

const REPEAT_ACTION_LIMIT: usize = 4;
const REPEAT_CLICK_TOLERANCE: f64 = 0.008 + 1e-9;

#[derive(Default)]
pub(super) struct RepeatGuard {
    last: Option<Update>,
    streak: usize,
}

impl RepeatGuard {
    pub(super) fn blocks(&mut self, update: &Update) -> bool {
        if self
            .last
            .as_ref()
            .is_some_and(|last| identical(last, update))
        {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.streak = 1;
        }
        self.last = Some(update.clone());
        self.streak >= REPEAT_ACTION_LIMIT
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

fn identical(a: &Update, b: &Update) -> bool {
    match (a, b) {
        (
            Update::Ready(Action::Click {
                target: Target::Point(a),
                button: a_button,
                count: a_count,
            }),
            Update::Ready(Action::Click {
                target: Target::Point(b),
                button: b_button,
                count: b_count,
            }),
        ) => {
            a_button == b_button
                && a_count == b_count
                && (a.x - b.x).abs() <= REPEAT_CLICK_TOLERANCE
                && (a.y - b.y).abs() <= REPEAT_CLICK_TOLERANCE
        }
        _ => a == b,
    }
}

/// Local control verbs are never forwarded as remote prompts. Authority for
/// the memory store still comes exclusively from the stamped ingress origin.
pub(super) fn local_command(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let Some(verb) = words.next() else {
        return false;
    };
    match verb
        .trim_start_matches('/')
        .trim_end_matches(':')
        .to_ascii_lowercase()
        .as_str()
    {
        "remember" | "reset_session" | "resetsession" | "reset-session" | "reset_safety" => true,
        "reset" => words
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("session") || s.eq_ignore_ascii_case("safety")),
        "write" | "append" => words
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("memory.md")),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextFieldContext {
    Prose,
    CommandOrKey,
}

impl TextFieldContext {
    pub(crate) fn is_del(self, word: &str) -> bool {
        self == Self::CommandOrKey && word.eq_ignore_ascii_case("del")
    }
}

pub(super) fn shell(text: &str, context: TextFieldContext) -> bool {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| {
            context.is_del(word)
                || matches!(
                    word,
                    "rm" | "rmdir"
                        | "erase"
                        | "shred"
                        | "unlink"
                        | "mkfs"
                        | "dd"
                        | "wipefs"
                        | "truncate"
                        | "chmod"
                        | "chown"
                        | "chgrp"
                        | "setfacl"
                        | "remove-item"
                        | "diskpart"
                        | "icacls"
                        | "revoke"
                        | "grant"
                )
        })
}

pub(super) fn risky_launch_id(id: &str) -> bool {
    shell(id, TextFieldContext::Prose) || destructive(id)
}

pub(super) fn destructive(label: &str) -> bool {
    // These labels are often embedded in unsegmented button text.
    if [
        "删除", "刪除", "移除", "清空", "支付", "付款", "转账", "轉帳", "发送", "發送", "确认",
        "確認", "提交", "覆盖", "覆蓋", "购买", "購買", "授权", "授權", "削除", "送信", "支払",
        "購入", "삭제", "전송", "결제",
    ]
    .iter()
    .any(|word| label.contains(word))
    {
        return true;
    }
    label
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() || matches!(c, '\u{3400}'..='\u{9fff}'))
        .any(|word| {
            matches!(
                word,
                "delete"
                    | "eliminar"
                    | "borrar"
                    | "enviar"
                    | "pagar"
                    | "comprar"
                    | "supprimer"
                    | "effacer"
                    | "envoyer"
                    | "payer"
                    | "acheter"
                    | "löschen"
                    | "senden"
                    | "bezahlen"
                    | "kaufen"
                    | "excluir"
                    | "apagar"
                    | "удалить"
                    | "отправить"
                    | "оплатить"
                    | "очистить"
                    | "купить"
                    | "подтвердить"
                    | "разрешить"
                    | "перевести"
                    | "опубликовать"
                    | "перезаписать"
                    | "remove"
                    | "trash"
                    | "erase"
                    | "send"
                    | "submit"
                    | "purchase"
                    | "buy"
                    | "pay"
                    | "checkout"
                    | "publish"
                    | "grant"
                    | "revoke"
                    | "permissions"
                    | "permission"
                    | "approve"
                    | "allow"
                    | "filedelete"
                    | "externalsend"
                    | "terminalexec"
                    | "exec"
                    | "execute"
                    | "shell"
                    | "terminal"
            )
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    ReadOnly,
    DesktopInput,
    ExternalInput,
    StillExport,
}

impl Effect {
    pub const fn requires_execution_authority(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    pub const fn requires_target_preflight(self) -> bool {
        self.is_actuation()
    }

    pub const fn is_actuation(self) -> bool {
        matches!(self, Self::DesktopInput | Self::ExternalInput)
    }
}

pub(super) fn effect(update: &Update) -> Effect {
    match update {
        Update::StillExport => Effect::StillExport,
        _ if matches!(ControlValidation::background_target(update), Some((_, ""))) => {
            Effect::ReadOnly
        }
        Update::SemanticAction { .. } | Update::Block(_) => Effect::DesktopInput,
        Update::Ready(action) => match action {
            Action::Move { .. }
            | Action::Click { .. }
            | Action::Drag { .. }
            | Action::Scroll { .. }
            | Action::Key { .. }
            | Action::Text(_) => Effect::DesktopInput,
            Action::Inspect { .. }
            | Action::Wait(_)
            | Action::Stop
            | Action::Circle { .. }
            | Action::Box { .. }
            | Action::Arrow { .. }
            | Action::Label { .. }
            | Action::Clear => Effect::ReadOnly,
        },
        Update::Begin(_) | Update::Delta(_) | Update::Cancelled(_) | Update::SceneDelta { .. } => {
            Effect::ReadOnly
        }
    }
}

pub(super) fn single_backspace(update: &Update) -> bool {
    matches!(update, Update::Ready(Action::Key { chord }) if matches!(chord.as_slice(), [key] if key.eq_ignore_ascii_case("backspace")))
}

fn printable(key: &str) -> bool {
    key.eq_ignore_ascii_case("space")
        || (key.chars().count() == 1 && !key.starts_with(char::is_control))
}

fn command_modifier(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "cmd" | "command" | "meta" | "super" | "win"
    )
}

pub(super) fn text_payload(update: &Update) -> Option<&str> {
    match update {
        Update::Ready(Action::Text(text)) => Some(text),
        Update::SemanticAction { intent, target, .. }
            if intent.eq_ignore_ascii_case("clipboard_paste") && !target.is_empty() =>
        {
            Some(target)
        }
        _ => None,
    }
}

pub(super) fn protected_entry(update: &Update) -> bool {
    if text_payload(update).is_some() {
        return true;
    }
    match update {
        Update::SemanticAction { intent, .. } => intent.eq_ignore_ascii_case("clipboard_paste"),
        Update::Ready(Action::Key { chord }) => {
            let command = chord
                .iter()
                .position(|key| command_modifier(key))
                .unwrap_or(chord.len());
            (chord.iter().any(|k| k.eq_ignore_ascii_case("shift"))
                && chord.iter().any(|k| k.eq_ignore_ascii_case("insert")))
                || chord[..command].iter().any(|key| printable(key))
                || chord[command..]
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case("v"))
        }
        _ => false,
    }
}

pub(super) fn editable(observation: &Observation) -> bool {
    observation
        .active_window
        .as_ref()
        .and_then(|window| window.editable)
        == Some(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RiskBand {
    RoutineEdit,
    HighImpact,
}

pub(super) fn needs_builtin_review(policy: ReviewPolicy, band: Option<RiskBand>) -> bool {
    matches!(
        (policy, band),
        (ReviewPolicy::Standard, Some(_)) | (ReviewPolicy::Reduced, Some(RiskBand::HighImpact))
    )
}

fn control_band(text: &str) -> Option<RiskBand> {
    if text.contains(['\x08', '\x7f']) {
        Some(RiskBand::HighImpact)
    } else {
        text.contains(['\r', '\n']).then_some(RiskBand::RoutineEdit)
    }
}

pub(super) fn requires_review(update: &Update) -> bool {
    risk_band(update).is_some()
}

/// A generic label such as OK or Continue does not say what it commits.
/// Unknown labels retain the local review requirement in every policy mode.
pub(super) fn background_review(
    update: &Update,
    binding: &crate::desktop::semantic::BackgroundTargetBinding,
    confirm: crate::config::BackgroundConfirmMode,
) -> bool {
    confirm == crate::config::BackgroundConfirmMode::Always
        || binding.destructive_or_ambiguous
        || requires_review(update)
        || !matches!(
            binding.label.to_ascii_lowercase().as_str(),
            "pause"
                | "play"
                | "play/pause"
                | "resume playback"
                | "stop playback"
                | "next track"
                | "previous track"
                | "mute"
                | "unmute"
                | "volume up"
                | "volume down"
                | "dismiss"
                | "help"
                | "refresh"
                | "暂停"
                | "播放"
                | "静音"
                | "取消静音"
                | "上一首"
                | "下一首"
        )
}

pub(super) fn risk_band(update: &Update) -> Option<RiskBand> {
    use RiskBand::{HighImpact, RoutineEdit};
    use TextFieldContext::{CommandOrKey, Prose};

    match update {
        Update::Ready(Action::Key { chord }) => {
            let normalized = chord.join("+").to_ascii_lowercase();
            let keys = normalized
                .split(['+', ' '])
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            if keys.iter().any(|key| {
                matches!(
                    *key,
                    "delete" | "del" | "backspace" | "enter" | "return" | "kp_enter"
                )
            }) {
                return Some(if chord.len() == 1 && keys.len() == 1 {
                    RoutineEdit
                } else {
                    HighImpact
                });
            }
            let command = keys.iter().any(|key| {
                matches!(
                    *key,
                    "ctrl" | "control" | "cmd" | "meta" | "command" | "super" | "win"
                )
            });
            ((command && (keys.contains(&"w") || keys.contains(&"q")))
                || (keys.contains(&"alt") && keys.contains(&"f4")))
            .then_some(HighImpact)
        }
        Update::Ready(Action::Text(text)) if shell(text, CommandOrKey) => Some(HighImpact),
        Update::Ready(Action::Text(text)) => control_band(text),
        Update::Ready(
            Action::Click {
                target: Target::Query(label),
                ..
            }
            | Action::Drag {
                to: Target::Query(label),
                ..
            },
        ) => destructive(label).then_some(HighImpact),
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } => {
            let context = match intent.to_ascii_lowercase().as_str() {
                "open_url" | "launch_app" | "focus_window" => Prose,
                _ => CommandOrKey,
            };
            if destructive(intent)
                || shell(intent, context)
                || shell(target, context)
                || destructive(target)
                || destructive(expected_effect)
                || shell(expected_effect, Prose)
            {
                Some(HighImpact)
            } else if intent.eq_ignore_ascii_case("clipboard_paste") {
                control_band(target)
            } else {
                None
            }
        }
        Update::Block(block) => block
            .steps()
            .iter()
            .filter_map(|step| risk_band(&Update::Ready(step.clone().into())))
            .max(),
        _ => None,
    }
}

fn visible_payload(text: &str) -> String {
    let mut visible = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut previous_space = true;
    while let Some(ch) = chars.next() {
        match ch {
            ' ' if !previous_space && chars.peek().is_some_and(|&next| next != ' ') => {
                visible.push(ch)
            }
            ' ' => visible.push_str(r"\x20"),
            '\t' => visible.push_str(r"\t"),
            '\r' => visible.push_str(r"\r"),
            '\n' => visible.push_str(r"\n"),
            '\\' => visible.push_str(r"\\"),
            '\'' | '"' => visible.push(ch),
            '\0' | '\u{2800}' | '\u{3164}' | '\u{ffa0}' => visible.extend(ch.escape_unicode()),
            _ => visible.extend(ch.escape_debug()),
        }
        previous_space = ch == ' ';
    }
    visible
}

pub(super) fn summary(update: &Update) -> String {
    let detail = match update {
        Update::Block(block) => format!("Run {} steps", block.steps().len()),
        Update::Ready(Action::Key { chord }) => chord.join("+"),
        Update::Ready(Action::Wait(delay)) => format!("Wait {} ms", delay.as_millis()),
        Update::Ready(Action::Text(text)) => format!("Type {}", visible_payload(text)),
        Update::Ready(Action::Click {
            target: Target::Query(label),
            ..
        }) => format!("Click {label}"),
        Update::Ready(Action::Drag {
            to: Target::Query(label),
            ..
        }) => format!("Drag to {label}"),
        Update::SemanticAction { intent, target, .. }
            if intent.eq_ignore_ascii_case("clipboard_paste") && !target.is_empty() =>
        {
            format!("{intent} {}", visible_payload(target))
        }
        Update::SemanticAction {
            expected_effect, ..
        } if destructive(expected_effect) => expected_effect.clone(),
        Update::SemanticAction { intent, target, .. } => format!("{intent} {target}"),
        _ => crate::ui_copy::STATUS_REVIEWING.to_owned(),
    };
    detail.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn details(
    update: &Update,
    application: Option<String>,
    locale: crate::i18n::Locale,
) -> Arc<crate::overlay::ReviewDetails> {
    use crate::overlay::{ReviewAction, ReviewDetails};
    if application.is_some() && protected_entry(update) {
        // Show the operation and its extent without echoing private input.
        let action = match update {
            Update::Ready(Action::Text(text)) => ReviewAction::Text {
                characters: text.chars().count(),
            },
            Update::SemanticAction { target, .. } => ReviewAction::Paste {
                characters: (!target.is_empty()).then(|| target.chars().count()),
            },
            Update::Ready(Action::Key { chord }) if chord.iter().all(|key| printable(key)) => {
                ReviewAction::Text {
                    characters: chord.len(),
                }
            }
            Update::Ready(Action::Key { chord }) => {
                let mut chord = chord.clone();
                for key in chord.iter_mut().take_while(|key| !command_modifier(key)) {
                    if printable(key) {
                        *key = "*".into();
                    }
                }
                ReviewAction::Key { chord }
            }
            _ => unreachable!("only protected entry can have an unknown focus"),
        };
        return Arc::new(ReviewDetails {
            action,
            target: None,
            application,
            display: None,
            effect: None,
        });
    }
    let target_text = |t: &Target| match t {
        Target::Node(id) => Some(format!("#{id}")),
        Target::Query(q) => Some(q.trim().to_owned()).filter(|s| !s.is_empty()),
        Target::Point(p) => Some(format!("{:.0}%, {:.0}%", p.x * 100., p.y * 100.)),
    };
    let d = match update {
        Update::StillExport => ReviewDetails {
            action: ReviewAction::StillExport,
            target: None,
            application: None,
            display: None,
            effect: None,
        },
        Update::Block(block) => ReviewDetails {
            action: ReviewAction::Block {
                steps: block.steps().len(),
            },
            target: None,
            application: None,
            display: None,
            effect: None,
        },
        Update::Ready(Action::Move { target }) => ReviewDetails {
            action: ReviewAction::Move,
            target: target_text(target),
            application: None,
            display: None,
            effect: None,
        },
        Update::Ready(Action::Click {
            target,
            button,
            count,
        }) => ReviewDetails {
            action: ReviewAction::Click {
                button: *button,
                count: *count,
            },
            target: target_text(target),
            application: None,
            display: None,
            effect: None,
        },
        Update::Ready(Action::Drag { from, to }) => ReviewDetails {
            action: ReviewAction::Drag,
            target: target_text(from)
                .zip(target_text(to))
                .map(|(a, b)| format!("{a} -> {b}")),
            application: None,
            display: None,
            effect: None,
        },
        Update::Ready(Action::Scroll { target, delta }) => ReviewDetails {
            action: ReviewAction::Scroll { delta: *delta },
            target: target_text(target),
            application: None,
            display: None,
            effect: None,
        },
        Update::Ready(Action::Key { chord }) => ReviewDetails {
            action: ReviewAction::Key {
                chord: chord.clone(),
            },
            target: None,
            application: None,
            display: None,
            effect: None,
        },
        Update::Ready(Action::Text(text)) => ReviewDetails {
            action: ReviewAction::Text {
                characters: text.chars().count(),
            },
            target: (!text.is_empty()).then(|| visible_payload(text)),
            application: None,
            display: None,
            effect: None,
        },
        Update::Ready(Action::Wait(delay)) => ReviewDetails {
            action: ReviewAction::Wait {
                ms: delay.as_millis() as u64,
            },
            target: None,
            application: None,
            display: None,
            effect: None,
        },
        Update::SemanticAction {
            intent,
            target,
            expected_effect,
        } => {
            let action = match intent.to_ascii_lowercase().as_str() {
                "clipboard_paste" | "paste" => ReviewAction::Paste { characters: None },
                "launch_app" | "launch" => ReviewAction::LaunchApp,
                "open_url" => ReviewAction::OpenUrl,
                "focus_window" | "focus" => ReviewAction::FocusWindow,
                _ => ReviewAction::Click {
                    button: crate::desktop::MouseButton::Left,
                    count: 1,
                },
            };
            ReviewDetails {
                application: if action == ReviewAction::LaunchApp {
                    application
                } else {
                    None
                },
                action,
                target: if intent.eq_ignore_ascii_case("press_button") {
                    // The application field on click cards means unknown text
                    // focus. Show the complete reviewed pair in the title.
                    let phase = crate::i18n::I18nCatalog::new(locale)
                        .text(crate::i18n::MsgKey::PhaseBackground);
                    Some(format!("{phase}  {}", visible_payload(target)))
                } else if intent.eq_ignore_ascii_case("clipboard_paste") {
                    (!target.is_empty()).then(|| visible_payload(target))
                } else {
                    Some(target.trim().to_owned()).filter(|s| !s.is_empty())
                },
                display: None,
                effect: Some(expected_effect.trim().to_owned()).filter(|s| !s.is_empty()),
            }
        }
        _ => ReviewDetails {
            action: ReviewAction::Click {
                button: crate::desktop::MouseButton::Left,
                count: 1,
            },
            target: Some(summary(update)),
            application: None,
            display: None,
            effect: None,
        },
    };
    #[cfg(windows)]
    let d = if text_payload(update).is_some_and(|s| s.contains(['\r', '\n'])) {
        let warning = "In a terminal, Return may submit or execute each line.";
        let effect = Some(d.effect.map_or_else(
            || warning.to_owned(),
            |effect| format!("{warning} {effect}"),
        ));
        ReviewDetails { effect, ..d }
    } else {
        d
    };
    std::sync::Arc::new(d)
}

pub(super) fn on_display(
    action: &ResolvedAction,
    monitors: &[crate::desktop::MonitorInfo],
) -> bool {
    let inside = |(x, y)| {
        action.bounds.contains(x, y)
            && (monitors.is_empty() || monitors.iter().any(|m| m.bounds.contains(x, y)))
    };
    match action.step {
        ResolvedStep::Click { target, .. }
        | ResolvedStep::Scroll { target, .. }
        | ResolvedStep::Move(target) => inside(target.point),
        ResolvedStep::Drag { from, to } => inside(from.point) && inside(to.point),
        _ => true,
    }
}

pub(super) enum VisibleBounds {
    Absent,
    Matched(Rect),
    Inconsistent,
}

fn valid_roi(frame: &Observation, bounds: Rect) -> bool {
    crate::frame::display_scale(frame, bounds).is_some()
        && crate::frame::frame_roi(frame, bounds).is_some()
}

// DWM metadata belongs to one observation. Distinguish missing evidence on
// both frames from a change or invalid report on either frame.
pub(super) fn visible_bounds(
    desktop: &dyn DesktopBackend,
    before: &Observation,
    after: &Observation,
) -> VisibleBounds {
    let geometry = [before, after].map(|frame| {
        desktop
            .window_geometry(frame.observation_id)
            .filter(|g| g.visible_frame_bounds.is_some())
    });
    if geometry == [None, None] {
        return VisibleBounds::Absent;
    }
    let visible = |frame: &Observation, geometry: Option<crate::desktop::WindowGeometry>| {
        let window = frame.active_window.as_ref()?;
        let outer = window.bounds?;
        let identity = desktop.window_identity(frame)?;
        let geometry = geometry?;
        let bounds = geometry.visible_frame_bounds?;
        let right = bounds
            .x
            .checked_add_unsigned(bounds.width.checked_sub(1)?)?;
        let bottom = bounds
            .y
            .checked_add_unsigned(bounds.height.checked_sub(1)?)?;
        if identity.id.trim().is_empty()
            || identity.id != window.id
            || identity.app != window.app
            || geometry.outer_bounds != outer
            || !outer.contains(bounds.x, bounds.y)
            || !outer.contains(right, bottom)
            || !valid_roi(frame, bounds)
        {
            return None;
        }
        Some((identity, bounds))
    };
    match visible(before, geometry[0]) {
        Some(pair) if visible(after, geometry[1]).as_ref() == Some(&pair) => {
            VisibleBounds::Matched(pair.1)
        }
        _ => VisibleBounds::Inconsistent,
    }
}

pub(super) fn review_bounds(
    desktop: &dyn DesktopBackend,
    before: &Observation,
    after: &Observation,
) -> Option<Rect> {
    if let VisibleBounds::Matched(bounds) = visible_bounds(desktop, before, after) {
        return Some(bounds);
    }
    let outer = before.active_window.as_ref()?.bounds?;
    valid_roi(before, outer).then_some(outer)
}

// The human pointer can move independently of the target during confirmation.
pub(super) fn recheck(
    desktop: &dyn DesktopBackend,
    before: &Observation,
    after: &Observation,
    pin: &ResolvedAction,
) -> Result<(), ReviewRejection> {
    use crate::frame::{FrameGate, RoiComparison};
    if before.bounds != after.bounds
        || before.bounds != pin.bounds
        || before.monitors != after.monitors
        || before.frame.dimensions() != after.frame.dimensions()
        || !on_display(pin, &after.monitors)
    {
        return Err(ReviewRejection::DisplayChanged);
    }
    if before.active_window != after.active_window {
        return Err(ReviewRejection::FocusChanged);
    }
    // A passive sample or a collapsed raster cannot establish the reviewed
    // location, even if both buffers are byte-for-byte equal.
    let (width, height) = before.frame.dimensions();
    if pin.observation_id != before.observation_id
        || before.observation_id == 0
        || after.observation_id == 0
        || width < before.bounds.width.min(2)
        || height < before.bounds.height.min(2)
    {
        return Err(ReviewRejection::EvidenceUnavailable);
    }
    // Native launches don't act on the contents of the foreground window.
    // Both confirmation captures still validate geometry, focus and identity.
    if matches!(
        pin.step,
        ResolvedStep::OpenUrl(_) | ResolvedStep::LaunchApp(_)
    ) {
        return Ok(());
    }
    // A stroke over a pin could be a changed glyph. Check each endpoint
    // independently, even when its box coincides with the focused window.
    let frames = FrameGate::default();
    let check_target = |target: ResolvedTarget| {
        let roi = target
            .bounds
            .or_else(|| motion::target_roi(before.bounds, target, None))
            .ok_or(ReviewRejection::EvidenceUnavailable)?;
        match frames.compare_roi(before, after, roi) {
            RoiComparison::Unchanged => Ok(()),
            RoiComparison::Inconclusive => Err(ReviewRejection::EvidenceUnavailable),
            _ => Err(ReviewRejection::TargetChanged),
        }
    };
    let outside_checked_spatial_pins = match &pin.step {
        ResolvedStep::Move(target)
        | ResolvedStep::Click { target, .. }
        | ResolvedStep::Scroll { target, .. } => {
            check_target(*target)?;
            true
        }
        ResolvedStep::Drag { from, to } => {
            check_target(*from)?;
            check_target(*to)?;
            true
        }
        _ => false,
    };
    let plain_enter = matches!(&pin.step, ResolvedStep::Key { chord }
        if matches!(chord.as_slice(), [key]
            if matches!(key.to_ascii_lowercase().as_str(), "enter" | "return" | "kp_enter")));
    let context = crate::frame::CaretContext::Review {
        plain_enter,
        text_action: matches!(pin.step, ResolvedStep::Text(_)),
        outside_checked_spatial_pins,
    };
    let roi = review_bounds(desktop, before, after).unwrap_or(before.bounds);
    match crate::frame::compare_roi(before, after, roi, context) {
        RoiComparison::Unchanged | RoiComparison::CursorFlickerOnly => Ok(()),
        RoiComparison::Inconclusive => Err(ReviewRejection::EvidenceUnavailable),
        RoiComparison::MeaningfulChange => Err(ReviewRejection::TargetChanged),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn del_depends_on_the_field_but_unambiguous_shell_verbs_always_escalate() {
        use RiskBand::{HighImpact, RoutineEdit};
        assert!(!risky_launch_id("org.del.mes"));
        assert!(risky_launch_id("org.mkfs.editor"));
        assert!(risky_launch_id("org.terminal.editor"));
        let semantic = |intent: &str, target: &str, effect: &str| Update::SemanticAction {
            intent: intent.into(),
            target: target.into(),
            expected_effect: effect.into(),
        };
        for intent in ["open_url", "Launch_App", "focus_window", "clipboard_paste"] {
            let target = "https://example.org/del/mes";
            assert_eq!(risk_band(&semantic(intent, "marca", "ver DEL mes")), None);
            assert_eq!(
                risk_band(&semantic(intent, target, "")),
                (intent == "clipboard_paste").then_some(HighImpact)
            );
            for verb in ["rm", "MKFS", "remove-item"] {
                assert_eq!(
                    risk_band(&semantic(intent, "marca", verb)),
                    Some(HighImpact)
                );
                assert_eq!(risk_band(&semantic(intent, verb, "")), Some(HighImpact));
            }
        }
        for (step, band) in [
            (
                ActionBlockStep::TypeText {
                    text: "DEL file".into(),
                },
                HighImpact,
            ),
            (
                ActionBlockStep::PressKey {
                    chord: vec!["Del".into()],
                },
                RoutineEdit,
            ),
            (
                ActionBlockStep::PressKey {
                    chord: vec!["Ctrl".into(), "del".into()],
                },
                HighImpact,
            ),
        ] {
            assert_eq!(risk_band(&Update::Ready(step.clone().into())), Some(band));
            assert_eq!(
                risk_band(&Update::Block(ActionBlock::new(vec![step]).unwrap())),
                Some(band)
            );
        }
    }

    #[test]
    fn typing_and_paste_keep_the_reviewed_text_and_empty_paste_stays_a_chord() {
        let payload = "A\r\nB\nC\rD😀";
        let paste = |text: &str| Update::SemanticAction {
            intent: "clipboard_paste".into(),
            target: text.into(),
            expected_effect: String::new(),
        };
        for update in [
            Update::Ready(Action::Text(payload.into())),
            paste(payload),
            Update::Ready(
                ActionBlockStep::TypeText {
                    text: payload.into(),
                }
                .into(),
            ),
        ] {
            assert!(protected_entry(&update));
            assert_eq!(text_payload(&update), Some(payload));
            assert_eq!(risk_band(&update), Some(RiskBand::RoutineEdit));
        }
        assert!(protected_entry(&paste("")));
        assert_eq!(text_payload(&paste("")), None);
        assert_eq!(
            risk_band(&Update::Ready(Action::Key {
                chord: vec!["Shift".into(), "Enter".into()]
            })),
            Some(RiskBand::HighImpact)
        );
    }

    #[test]
    fn only_a_single_edit_key_is_routine_and_the_highest_band_wins_in_a_block() {
        use RiskBand::{HighImpact, RoutineEdit};

        let key = |keys: &[&str]| ActionBlockStep::PressKey {
            chord: keys.iter().map(|key| key.to_string()).collect(),
        };
        for (keys, expected) in [
            (&[" +kP_EnTer+ "][..], Some(RoutineEdit)),
            (&["+", "Enter"], Some(HighImpact)),
            (&["Ctrl Enter"], Some(HighImpact)),
            (&["Cmd+Q"], Some(HighImpact)),
            (&["Ctrl", "a"], None),
        ] {
            assert_eq!(
                risk_band(&Update::Ready(key(keys).into())),
                expected,
                "{keys:?}"
            );
        }
        let wait = ActionBlockStep::Wait { ms: 1 };
        let edit = key(&["Del"]);
        let close = key(&["Cmd", "W"]);
        for (steps, expected) in [
            (vec![wait.clone()], None),
            (vec![edit.clone(), wait.clone()], Some(RoutineEdit)),
            (vec![edit.clone(), wait, close.clone()], Some(HighImpact)),
            (vec![close, edit], Some(HighImpact)),
        ] {
            let block = Update::Block(ActionBlock::new(steps).unwrap());
            assert_eq!(risk_band(&block), expected);
            assert_eq!(requires_review(&block), expected.is_some());
        }
    }

    #[test]
    fn authority_and_target_requirements_are_distinct() {
        assert!(!CommandOrigin::Companion.can_remember());
        for (effect, authority, input) in [
            (Effect::ReadOnly, false, false),
            (Effect::DesktopInput, true, true),
            (Effect::ExternalInput, true, true),
            (Effect::StillExport, true, false),
        ] {
            assert_eq!(effect.requires_execution_authority(), authority);
            assert_eq!(effect.requires_target_preflight(), input);
            assert_eq!(effect.is_actuation(), input);
        }
    }

    #[test]
    fn review_shows_literal_payloads_but_redacts_protected_entry() {
        let payload =
            " one two  three\t\r\n\\n\0\u{a0}\u{200b}\u{202e}\u{2069}\u{2800}\u{3164}\u{ffa0} ";
        let visible = r"\x20one two\x20\x20three\t\r\n\\n\u{0}\u{a0}\u{200b}\u{202e}\u{2069}\u{2800}\u{3164}\u{ffa0}\x20";
        for update in [
            Update::Ready(Action::Text(payload.into())),
            Update::SemanticAction {
                intent: "clipboard_paste".into(),
                target: payload.into(),
                expected_effect: "Paste".into(),
            },
        ] {
            assert_eq!(
                details(&update, None, Default::default()).target.as_deref(),
                Some(visible)
            );
            assert!(summary(&update).ends_with(visible));
            let redacted = details(&update, Some("Editor".into()), Default::default());
            assert!(redacted.target.is_none() && redacted.effect.is_none());
            assert!(matches!(redacted.action,
                crate::overlay::ReviewAction::Text { characters }
                | crate::overlay::ReviewAction::Paste { characters: Some(characters) }
                if characters == payload.chars().count()));
        }
        let click = Update::Ready(Action::Click {
            target: Target::Query("Submit payment".into()),
            button: MouseButton::Left,
            count: 1,
        });
        assert_eq!(
            details(&click, None, Default::default()).target.as_deref(),
            Some("Submit payment")
        );
    }

    fn obs_with(frame: image::RgbaImage) -> Observation {
        Observation {
            observation_id: 1,
            captured_at: Instant::now(),
            bounds: Rect {
                x: 0,
                y: 0,
                width: frame.width(),
                height: frame.height(),
            },
            frame: Arc::new(frame),
            monitors: vec![],
            active_window: None,
            pointer: None,
        }
    }

    #[test]
    fn only_launch_and_open_url_ignore_changed_window_pixels_after_evidence_checks() {
        let desktop = crate::desktop::FakeDesktop::new();
        let before = obs_with(image::RgbaImage::new(80, 60));
        let mut after = before.clone();
        after.observation_id += 1;
        Arc::make_mut(&mut after.frame).fill(255);
        let target = ResolvedTarget {
            point: (20, 20),
            bounds: None,
        };
        let pin = |step| ResolvedAction {
            observation_id: before.observation_id,
            bounds: before.bounds,
            step,
        };
        for step in [
            ResolvedStep::OpenUrl("https://example.org".into()),
            ResolvedStep::LaunchApp("editor".into()),
        ] {
            let action = pin(step);
            assert_eq!(recheck(&desktop, &before, &after, &action), Ok(()));
            let mut stale = action.clone();
            stale.observation_id += 1;
            assert_eq!(
                recheck(&desktop, &before, &after, &stale),
                Err(ReviewRejection::EvidenceUnavailable)
            );
            let mut changed = after.clone();
            changed.bounds.x += 1;
            assert_eq!(
                recheck(&desktop, &before, &changed, &action),
                Err(ReviewRejection::DisplayChanged)
            );
            changed = after.clone();
            changed.active_window = Some(crate::desktop::WindowInfo {
                id: "other".into(),
                app: None,
                bounds: None,
                title: String::new(),
                editable: None,
            });
            assert_eq!(
                recheck(&desktop, &before, &changed, &action),
                Err(ReviewRejection::FocusChanged)
            );
        }
        for step in [
            ResolvedStep::FocusWindow("editor".into()),
            ResolvedStep::Text("paste".into()),
            ResolvedStep::Key {
                chord: desktop.paste_chord(),
            },
            ResolvedStep::Key {
                chord: vec!["Return".into()],
            },
            ResolvedStep::Move(target),
            ResolvedStep::Click {
                target,
                button: MouseButton::Left,
                count: 1,
            },
            ResolvedStep::Scroll { target, delta: 1 },
            ResolvedStep::Drag {
                from: target,
                to: target,
            },
        ] {
            assert_eq!(
                recheck(&desktop, &before, &after, &pin(step)),
                Err(ReviewRejection::TargetChanged)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_delayed_pre_action_capture_cannot_settle_deferred_progress() {
        let mut guard = ProgressGuard::default();
        let before = obs_with(image::RgbaImage::new(12, 12));
        let mut sample = before.clone();
        sample.observation_id += 1;
        Arc::make_mut(&mut sample.frame).put_pixel(0, 0, image::Rgba([255; 4]));
        guard.record(ActionProgress::Compared(false));
        tokio::time::advance(Duration::from_millis(1)).await;
        guard.record(ActionProgress::AwaitingCapture {
            is_move: false,
            before: Box::new(before.clone()),
        });
        assert!(!guard.captured(&sample));
        guard.observe(&before, &sample);
        assert!(guard.awaiting_capture());
        sample.captured_at = Instant::now();
        sample.frame = before.frame;
        assert!(guard.captured(&sample));
        assert!(guard.record(ActionProgress::Compared(false)));
    }

    #[test]
    fn recheck_ignores_isolated_vertical_caret_blink_but_blocks_other_edits() {
        let base = image::RgbaImage::from_pixel(64, 48, image::Rgba([10, 10, 10, 255]));
        let before = obs_with(base.clone());

        let pin = ResolvedAction {
            observation_id: before.observation_id,
            bounds: before.bounds,
            step: ResolvedStep::Text("x".into()),
        };
        let mut caret = base.clone();
        for y in 10..26 {
            caret.put_pixel(20, y, image::Rgba([240, 240, 240, 255]));
        }
        assert_eq!(
            recheck(
                &crate::desktop::FakeDesktop::new(),
                &before,
                &obs_with(caret),
                &pin
            ),
            Ok(())
        );

        let mut dot = base.clone();
        dot.put_pixel(20, 10, image::Rgba([240, 240, 240, 255]));
        assert!(matches!(
            recheck(
                &crate::desktop::FakeDesktop::new(),
                &before,
                &obs_with(dot),
                &pin
            ),
            Err(ReviewRejection::TargetChanged)
        ));

        let mut wide = base;
        for y in 10..26 {
            for x in 20..23 {
                wide.put_pixel(x, y, image::Rgba([240, 240, 240, 255]));
            }
        }
        assert!(matches!(
            recheck(
                &crate::desktop::FakeDesktop::new(),
                &before,
                &obs_with(wide),
                &pin
            ),
            Err(ReviewRejection::TargetChanged)
        ));
    }

    #[test]
    fn progress_counts_a_dot_edit_but_not_a_caret_blink() {
        // The progress guard trusts compare_roi: a 4x4 dot appearing is real
        // progress, a blinking caret is not, and a disconnected glyph edit
        // (dot over stem, like a typed i) is progress too.
        let base = image::RgbaImage::from_pixel(200, 200, image::Rgba([10, 10, 10, 255]));
        let before = obs_with(base.clone());
        let paint = |blocks: &[(u32, u32, u32, u32)]| {
            let mut frame = base.clone();
            for &(x, y, w, h) in blocks {
                for row in y..y + h {
                    for col in x..x + w {
                        frame.put_pixel(col, row, image::Rgba([240, 240, 240, 255]));
                    }
                }
            }
            obs_with(frame)
        };
        assert!(progressed(&before, &paint(&[(50, 40, 4, 4)])));
        assert!(progressed(
            &before,
            &paint(&[(50, 40, 2, 2), (50, 44, 2, 10)])
        ));
        assert!(!progressed(&before, &paint(&[(50, 40, 2, 16)])));
    }

    #[test]
    fn progress_detects_a_distant_equal_luma_edit_and_preserves_skipped_rows_at_4k() {
        let before = obs_with(image::RgbaImage::from_pixel(
            3840,
            2160,
            image::Rgba([0, 128, 15, 255]),
        ));
        let mut after = before.clone();
        for y in 12..28 {
            Arc::make_mut(&mut after.frame).put_pixel(12, y, image::Rgba([255; 4]));
        }
        assert!(!progressed(&before, &after));
        Arc::make_mut(&mut after.frame).put_pixel(3839, 2159, image::Rgba([255, 0, 0, 255]));
        assert!(progressed(&before, &after));
        Arc::make_mut(&mut after.frame).put_pixel(3839, 2159, image::Rgba([3, 128, 15, 0]));
        assert!(!progressed(&before, &after));
        Arc::make_mut(&mut after.frame).put_pixel(12, 20, image::Rgba([0, 128, 15, 255]));
        assert!(progressed(&before, &after));
    }

    #[test]
    fn review_stroke_limits_depend_on_the_action_and_its_display() {
        let desktop = crate::desktop::FakeDesktop::new();
        let key = |keys: &[&str]| ResolvedStep::Key {
            chord: keys.iter().map(|k| k.to_string()).collect(),
        };
        let enter = key(&["Enter"]);
        let text = ResolvedStep::Text("x".into());
        for (scale, width, height, step, allowed) in [
            (1., 1, 50, &enter, true),
            (1., 1, 50, &text, true),
            (1., 1, 51, &enter, false),
            (1., 1, 51, &text, false),
            (2., 1, 55, &key(&["Return"]), true),
            (3., 1, 55, &key(&["KP_Enter"]), true),
            (3., 1, 64, &text, true),
            (3., 1, 65, &text, false),
            (3., 1, 144, &enter, false),
            (2., 4, 24, &enter, true),
            (2., 4, 49, &enter, false),
            (2., 4, 24, &key(&["Ctrl", "Enter"]), false),
            (2., 4, 24, &key(&["Delete"]), false),
            (2., 4, 24, &text, false),
        ] {
            let mut before = obs_with(image::RgbaImage::new(100, 160));
            before.monitors.push(crate::desktop::MonitorInfo {
                id: "screen".into(),
                bounds: before.bounds,
                scale_factor: scale,
                primary: true,
                work_area: None,
            });
            let mut after = before.clone();
            for y in 0..height {
                for x in 0..width {
                    Arc::make_mut(&mut after.frame).put_pixel(x, y, image::Rgba([255; 4]));
                }
            }
            let pin = ResolvedAction {
                observation_id: before.observation_id,
                bounds: before.bounds,
                step: step.clone(),
            };
            assert_eq!(
                recheck(&desktop, &before, &after, &pin).is_ok(),
                allowed,
                "{width}x{height} at {scale}x"
            );
            assert!(progressed(&before, &after));
        }
    }

    #[test]
    fn review_never_ignores_a_stroke_on_a_pin_or_either_drag_endpoint() {
        let desktop = crate::desktop::FakeDesktop::new();
        let before = obs_with(image::RgbaImage::new(200, 80));
        let target = |x| ResolvedTarget {
            point: (x, 20),
            bounds: Some(Rect {
                x,
                y: 10,
                width: 8,
                height: 32,
            }),
        };
        let (from, to) = (target(12), target(180));
        for (step, x) in [
            (ResolvedStep::Move(from), 12),
            (ResolvedStep::Drag { from, to }, 12),
            (ResolvedStep::Drag { from, to }, 180),
        ] {
            let mut after = before.clone();
            for y in 12..36 {
                Arc::make_mut(&mut after.frame).put_pixel(x, y, image::Rgba([255; 4]));
            }
            let pin = ResolvedAction {
                step,
                observation_id: 1,
                bounds: before.bounds,
            };
            assert_eq!(
                recheck(&desktop, &before, &after, &pin),
                Err(ReviewRejection::TargetChanged)
            );
        }
    }

    fn click(x: f64, y: f64, button: MouseButton, count: u8) -> Update {
        Update::Ready(Action::Click {
            target: Target::Point(NormPoint { x, y }),
            button,
            count,
        })
    }

    #[test]
    fn neighboring_point_clicks_keep_the_streak_even_after_a_block() {
        let mut guard = RepeatGuard::default();
        for step in 0..5 {
            let offset = f64::from(step) * 0.004;
            let update = click(0.25 + offset, 0.5 - offset, MouseButton::Left, 1);
            assert_eq!(guard.blocks(&update), step >= 3);
        }

        let mut boundary = RepeatGuard::default();
        for step in 0..4 {
            let x = if step < 3 { 0.25 } else { 0.258 };
            assert_eq!(
                boundary.blocks(&click(x, 0.5, MouseButton::Left, 1)),
                step == 3
            );
        }
    }

    #[test]
    fn either_axis_button_or_count_can_break_a_point_click_streak() {
        let original = click(0.25, 0.5, MouseButton::Left, 1);
        for different in [
            click(0.259, 0.5, MouseButton::Left, 1),
            click(0.25, 0.509, MouseButton::Left, 1),
            click(0.25, 0.5, MouseButton::Right, 1),
            click(0.25, 0.5, MouseButton::Left, 2),
        ] {
            let mut guard = RepeatGuard::default();
            for _ in 0..3 {
                assert!(!guard.blocks(&original));
            }
            assert!(!guard.blocks(&different));
            assert!(!guard.blocks(&original));
        }
    }
}

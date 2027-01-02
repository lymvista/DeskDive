use crate::boundaries::{NormalizedPoint, PixelRect};
use crate::errors::OwnerReject;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const MAX_BLOCK_STEPS: usize = 3;
pub const MAX_WORKFLOW_STEPS: usize = 12;
pub const MAX_WORKFLOW_IMAGES: usize = 4;
pub const MAX_WORKFLOW_CHECKPOINTS: usize = MAX_WORKFLOW_IMAGES - 1;
pub const MAX_WORKFLOW_JPEG_BYTES: usize = 786_432;
pub const WORKFLOW_ENCODE_TIMEOUT_MS: u64 = 100;
pub const MAX_WORKFLOW_BYTES: usize = 16_384;
pub const MAX_WORKFLOW_WAIT_MS: u64 = 1_000;
pub const MAX_WORKFLOW_TOTAL_WAIT_MS: u64 = 2_000;
pub const MAX_WORKFLOW_TEXT_SCALARS: usize = 256;
pub const MAX_WORKFLOW_CHORD_KEYS: usize = 8;
pub const MAX_WORKFLOW_CLICK_COUNT: u8 = 3;
pub const WORKFLOW_DEADLINE_SECS: u64 = 12;
pub const MAX_RENEWABLE_HOLD_MS: u64 = 10_000;

/// Ability to keep a workflow pinned to its original foreground surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForegroundPin {
    #[default]
    Supported,
    Unsupported,
}

/// Orthogonal execution mode applied after proposal decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Run,
    Plan,
    Guide,
}

/// Mouse button identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Coordinate space declared by a caller before `ToolCodec` normalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateSpace {
    SourceNormalized,
    ViewNormalized { view_id: u64 },
}

/// Canonical desktop action target.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Point(NormalizedPoint),
    Query(String),
    Node(u64),
}

/// Inputs held during [`Action::Hold`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldInputs {
    Keys {
        keys: Vec<String>,
        modifier: Option<String>,
    },
    Button {
        button: MouseButton,
        anchor: NormalizedPoint,
    },
}

/// Visual annotation shapes rendered on the guidance overlay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayShape {
    Circle {
        center: NormalizedPoint,
        radius_px: f64,
    },
    Box {
        bounds: PixelRect,
    },
    NormalizedRect {
        top_left: NormalizedPoint,
        bottom_right: NormalizedPoint,
    },
    Arrow {
        from: NormalizedPoint,
        to: NormalizedPoint,
    },
    Label {
        at: NormalizedPoint,
        text: String,
    },
}

/// Canonical desktop action inside `deskdive-core`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Move {
        target: Target,
    },
    Click {
        target: Target,
        button: MouseButton,
        count: u8,
    },
    Drag {
        from: Target,
        to: Target,
    },
    Scroll {
        target: Target,
        delta: i32,
    },
    Text {
        value: String,
    },
    Key {
        chord: Vec<String>,
    },
    Hold {
        inputs: HoldInputs,
        duration_ms: u64,
    },
    Release,
    ReleaseAll,
    Wait {
        duration: Duration,
    },
    Inspect {
        target: Option<Target>,
    },
    Annotate {
        shapes: Vec<OverlayShape>,
    },
}

/// Timing window for a step inside an [`ActionSequence`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StepTiming {
    pub offset_ms: u64,
    pub expiry_ms: u64,
}

/// Unified bounded action sequence serving both `update.block` and guarded `workflow`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionSequence {
    pub steps: Vec<Action>,
    pub timing: Option<Vec<StepTiming>>,
    pub checkpoints: Vec<u8>,
    pub foreground_pin: bool,
    pub deadline: Duration,
}

/// Native semantic intent handled outside raw pixel injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticIntent {
    OpenUrl,
    LaunchApp,
    FocusWindow,
    ClipboardPaste,
}

/// Native semantic action request.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SemanticAction {
    pub intent: SemanticIntent,
    pub target: String,
    pub expected_effect: String,
}

/// Post-action observation/verification behavior requested by the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostActionMode {
    #[default]
    Automatic,
    ClientManaged,
}

/// Wire envelope metadata forwarded by MCP callers.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActionEnvelope {
    pub session_id: String,
    pub generation_id: u64,
    pub seq: u64,
    pub command_id: String,
    pub observation_id: Option<u64>,
    pub scene_revision: u64,
}

impl Action {
    pub fn is_hold(&self) -> bool {
        matches!(self, Self::Hold { .. })
    }

    pub fn is_drag(&self) -> bool {
        matches!(self, Self::Drag { .. })
    }

    pub fn is_safety_release(&self) -> bool {
        matches!(self, Self::Release | Self::ReleaseAll)
    }

    pub fn validate(&self) -> Result<(), OwnerReject> {
        match self {
            Self::Click { count, .. } => {
                if *count == 0 || *count > MAX_WORKFLOW_CLICK_COUNT {
                    return Err(OwnerReject::NotDispatchable);
                }
            }
            Self::Key { chord } => {
                if chord.is_empty()
                    || chord.len() > MAX_WORKFLOW_CHORD_KEYS
                    || chord
                        .iter()
                        .any(|k| k.trim().is_empty() || k.chars().any(char::is_control))
                {
                    return Err(OwnerReject::NotDispatchable);
                }
            }
            Self::Hold {
                duration_ms,
                inputs,
            } => {
                if *duration_ms == 0 || *duration_ms > MAX_RENEWABLE_HOLD_MS {
                    return Err(OwnerReject::NotDispatchable);
                }
                if let HoldInputs::Keys { keys, modifier } = inputs
                    && (keys.is_empty()
                        || modifier.as_deref().is_some_and(|m| {
                            m.trim().is_empty() || m.chars().any(char::is_control)
                        })
                        || keys
                            .iter()
                            .any(|k| k.trim().is_empty() || k.chars().any(char::is_control)))
                {
                    return Err(OwnerReject::NotDispatchable);
                }
            }
            Self::Move { target }
            | Self::Scroll { target, .. }
            | Self::Inspect {
                target: Some(target),
            } => {
                validate_target(target)?;
            }
            Self::Drag { from, to } => {
                validate_target(from)?;
                validate_target(to)?;
            }
            Self::Text { value } => {
                if has_disallowed_control_char(value) {
                    return Err(OwnerReject::NotDispatchable);
                }
            }
            Self::Release
            | Self::ReleaseAll
            | Self::Wait { .. }
            | Self::Inspect { target: None }
            | Self::Annotate { .. } => {}
        }
        Ok(())
    }
}

pub fn has_disallowed_control_char(value: &str) -> bool {
    value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn validate_target(target: &Target) -> Result<(), OwnerReject> {
    if let Target::Point(pt) = target
        && (!pt.x.is_finite()
            || !pt.y.is_finite()
            || !(0.0..=1.0).contains(&pt.x)
            || !(0.0..=1.0).contains(&pt.y))
    {
        return Err(OwnerReject::NotDispatchable);
    }
    Ok(())
}

impl ActionSequence {
    pub fn validate(&self, foreground_pin: ForegroundPin) -> Result<(), OwnerReject> {
        if self.foreground_pin {
            if foreground_pin == ForegroundPin::Unsupported {
                return Err(OwnerReject::UnsupportedForegroundPin);
            }
            if self.steps.is_empty() || self.steps.len() > MAX_WORKFLOW_STEPS {
                return Err(OwnerReject::NotDispatchable);
            }
            if self.deadline.is_zero()
                || self.deadline > Duration::from_secs(WORKFLOW_DEADLINE_SECS)
            {
                return Err(OwnerReject::NotDispatchable);
            }
            if self.checkpoints.len() > MAX_WORKFLOW_CHECKPOINTS {
                return Err(OwnerReject::NotDispatchable);
            }
            let mut prev_cp = 0u8;
            for &cp in &self.checkpoints {
                if cp == 0 || cp <= prev_cp || usize::from(cp) >= self.steps.len() {
                    return Err(OwnerReject::NotDispatchable);
                }
                prev_cp = cp;
            }
            let mut non_wait_count = 0usize;
            let mut total_text_scalars = 0usize;
            let mut total_wait_ms = 0u64;
            for step in &self.steps {
                step.validate()?;
                match step {
                    Action::Move { .. } => non_wait_count += 1,
                    Action::Click { .. } => non_wait_count += 1,
                    Action::Scroll { delta, .. } => {
                        if *delta == 0 || !(-20..=20).contains(delta) {
                            return Err(OwnerReject::NotDispatchable);
                        }
                        non_wait_count += 1;
                    }
                    Action::Text { value } => {
                        total_text_scalars =
                            total_text_scalars.saturating_add(value.chars().count());
                        if total_text_scalars > MAX_WORKFLOW_TEXT_SCALARS {
                            return Err(OwnerReject::NotDispatchable);
                        }
                        non_wait_count += 1;
                    }
                    Action::Key { .. } => non_wait_count += 1,
                    Action::Wait { duration } => {
                        let ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
                        if ms > MAX_WORKFLOW_WAIT_MS {
                            return Err(OwnerReject::NotDispatchable);
                        }
                        total_wait_ms = total_wait_ms.saturating_add(ms);
                        if total_wait_ms > MAX_WORKFLOW_TOTAL_WAIT_MS {
                            return Err(OwnerReject::NotDispatchable);
                        }
                    }
                    Action::Drag { .. }
                    | Action::Hold { .. }
                    | Action::Release
                    | Action::ReleaseAll
                    | Action::Inspect { .. }
                    | Action::Annotate { .. } => return Err(OwnerReject::NotDispatchable),
                }
            }
            if non_wait_count == 0 {
                return Err(OwnerReject::NotDispatchable);
            }
        } else {
            if self.steps.is_empty() || self.steps.len() > MAX_BLOCK_STEPS {
                return Err(OwnerReject::NotDispatchable);
            }
            for step in &self.steps {
                step.validate()?;
            }
            if let Some(timings) = &self.timing {
                if timings.len() != self.steps.len() {
                    return Err(OwnerReject::NotDispatchable);
                }
                let mut prev_offset = 0u64;
                for t in timings {
                    if t.offset_ms < prev_offset || t.expiry_ms == 0 || t.expiry_ms > 12_000 {
                        return Err(OwnerReject::NotDispatchable);
                    }
                    prev_offset = t.offset_ms;
                }
            }
        }
        Ok(())
    }
}

impl SemanticAction {
    /// Dispatch-time validation shared by native and imported desktops. Preview stays inert.
    pub fn valid_target(&self) -> bool {
        let text = self.target.as_str();
        if text.trim().is_empty()
            || text.chars().any(|c| {
                c.is_control()
                    && !(self.intent == SemanticIntent::ClipboardPaste
                        && matches!(c, '\n' | '\r' | '\t'))
            })
        {
            return false;
        }
        if self.intent != SemanticIntent::OpenUrl {
            return true;
        }
        let Some(rest) = text
            .strip_prefix("https://")
            .or_else(|| text.strip_prefix("http://"))
        else {
            return false;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if text.contains(char::is_whitespace) || authority.contains('\\') {
            return false;
        }
        let host = authority
            .split_once('@')
            .map_or(authority, |(_, host)| host);
        let suffix = if let Some(addr) = host.strip_prefix('[') {
            let Some((ip, suffix)) = addr.split_once(']') else {
                return false;
            };
            if ip.parse::<std::net::Ipv6Addr>().is_err() {
                return false;
            }
            suffix
        } else {
            let (name, suffix) = host.split_at(host.find(':').unwrap_or(host.len()));
            if !name.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }) {
                return false;
            }
            suffix
        };
        suffix.is_empty()
            || suffix.strip_prefix(':').is_some_and(|port| {
                port.bytes().all(|b| b.is_ascii_digit())
                    && port.parse::<u16>().is_ok_and(|n| n != 0)
            })
    }

    pub fn validate(&self) -> Result<(), OwnerReject> {
        if self.target.trim().is_empty() || self.expected_effect.trim().is_empty() {
            return Err(OwnerReject::NotDispatchable);
        }
        Ok(())
    }
}

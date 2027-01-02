use crate::action::Action;
use crate::boundaries::{ActiveWindowInfo, NormalizedPoint, PixelRect};
use crate::clock::{CaptureTimestamp, PositionSource, TimeSpan};
use crate::ports::TurnRole;
use crate::request_id::{EffectDisposition, LogicalEffectId};
use crate::topology::ProposalSource;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Provenance class of an audio span; only [`AudioOrigin::Operator`] grants control authority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioOrigin {
    #[default]
    None,
    Operator,
    World,
    Reply,
    Mixed,
}

impl AudioOrigin {
    pub const fn has_command_authority(self) -> bool {
        matches!(self, Self::Operator)
    }
}

/// Mutually exclusive acoustic echo cancellation backend state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EchoCancellation {
    Native,
    Software,
    Unavailable,
}

/// Honest per-item playback progress paired with clock confidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlaybackCursor {
    pub item_id: u64,
    pub played_ms: u64,
    pub total_ms: Option<u64>,
    pub position_source: PositionSource,
    pub hardware_tail_ms: u64,
}

/// Real audio-to-text alignment span when supplied by the engine.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub text: String,
}

/// Recorded assistant playback interval without fabricated proportional text slicing.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlaybackFact {
    pub item_id: u64,
    pub span: TimeSpan,
    pub played_ms: u64,
    pub confidence: PositionSource,
    pub interrupted: bool,
    pub aligned_text: Option<TextSpan>,
}

/// Discrete dirty tile coordinates on the source grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChangedTile {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// Captured display geometry and HiDPI scale metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewportTransform {
    pub monitor_id: String,
    pub virtual_x: i32,
    pub virtual_y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

pub type Ratio = (i128, i128);

// Use the round-trip decimal of a wire value so e.g. 0.3 * 10 lands on pixel 3.
fn ratio(value: f64) -> Option<Ratio> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let raw = value.to_string();
    let places = raw.split_once('.').map_or(0, |(_, frac)| frac.len());
    Some((
        raw.replace('.', "").parse().ok()?,
        10_i128.checked_pow(places as u32)?,
    ))
}

fn unit((n, d): Ratio) -> bool {
    d > 0 && (0..=d).contains(&n)
}

fn offset(extent: u32, num: i128, den: i128) -> Option<i128> {
    if extent == 0 || !unit((num, den)) {
        return None;
    }
    Some(num.checked_mul(extent.into())? / den)
}

/// The upper boundary belongs to the next span, the last point to this one.
pub fn project_point_axis(origin: i32, extent: u32, num: i128, den: i128) -> Option<i32> {
    let x = offset(extent, num, den)?.min(i128::from(extent) - 1);
    i32::try_from(i128::from(origin) + x).ok()
}

pub fn validate_roi_strict(bounds: PixelRect, roi: PixelRect) -> bool {
    intersect_roi(bounds, roi) == Some(roi)
}

pub fn intersect_roi(a: PixelRect, b: PixelRect) -> Option<PixelRect> {
    let span = |x: i32, w: u32, y: i32, h: u32| {
        let start = i64::from(x.max(y));
        let end = (i64::from(x) + i64::from(w)).min(i64::from(y) + i64::from(h));
        (end > start).then(|| u32::try_from(end - start).ok())?
    };
    Some(PixelRect {
        x: a.x.max(b.x),
        y: a.y.max(b.y),
        width: span(a.x, a.width, b.x, b.width)?,
        height: span(a.y, a.height, b.y, b.height)?,
    })
}

pub fn normalize16(i: u32, n: u32) -> Option<u16> {
    let d = u128::from(n.checked_sub(1)?.max(1));
    (i < n).then(|| ((u128::from(i) * 65535 + d / 2) / d) as u16)
}

impl ViewportTransform {
    pub fn checked_logical_size(&self) -> Option<(u32, u32)> {
        let (num, den) = ratio(self.scale_factor)?;
        let span = |v: u32| {
            let size = i128::from(v).checked_mul(den)?.checked_div(num)?;
            u32::try_from(size).ok().filter(|&s| s > 0)
        };
        Some((span(self.width)?, span(self.height)?))
    }

    fn project(&self, pt: NormalizedPoint, (w, h): (u32, u32)) -> Option<(i32, i32)> {
        let axis = |origin, extent, v| {
            // Even the widest u32 span maps sub-epsilon inputs to its first pixel.
            if extent > 0 && (0.0..f64::EPSILON).contains(&v) {
                return Some(origin);
            }
            let (n, d) = ratio(v)?;
            project_point_axis(origin, extent, n, d)
        };
        Some((
            axis(self.virtual_x, w, pt.x)?,
            axis(self.virtual_y, h, pt.y)?,
        ))
    }

    pub fn checked_project_logical_point(&self, pt: NormalizedPoint) -> Option<(f64, f64)> {
        let (x, y) = self.project(pt, self.checked_logical_size()?)?;
        Some((x.into(), y.into()))
    }

    pub fn checked_project_physical_point(&self, pt: NormalizedPoint) -> Option<(i32, i32)> {
        if !self.scale_factor.is_finite() || self.scale_factor <= 0.0 {
            return None;
        }
        self.project(pt, (self.width, self.height))
    }

    pub fn logical_size(&self) -> (u32, u32) {
        self.checked_logical_size().unwrap_or_else(|| {
            let s = if self.scale_factor.is_finite() && self.scale_factor >= 1.0 {
                self.scale_factor
            } else {
                1.0
            };
            (
                ((f64::from(self.width.max(1)) / s).floor() as u32).max(1),
                ((f64::from(self.height.max(1)) / s).floor() as u32).max(1),
            )
        })
    }
}

/// Content-addressed encoded image artifact shared across consumers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncodedImage {
    pub mime: String,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sha256: String,
}

/// Lightweight handle to a delivered observation for [`crate::ToolCodec`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObservationRef {
    pub surface_id: u64,
    pub observation_id: u64,
    pub transform: ViewportTransform,
    pub roi: Option<PixelRect>,
}

/// Single captured desktop frame and its derived metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub id: u64,
    pub surface_id: u64,
    pub acquired: CaptureTimestamp,
    pub transform: ViewportTransform,
    pub roi: Option<PixelRect>,
    pub base_observation_id: Option<u64>,
    pub changed_tiles: Vec<ChangedTile>,
    pub dhash: u64,
    pub encoded: Option<Arc<EncodedImage>>,
    pub active_window: Option<ActiveWindowInfo>,
    pub scene_revision: u64,
}

impl Observation {
    pub fn as_ref(&self) -> ObservationRef {
        ObservationRef {
            surface_id: self.surface_id,
            observation_id: self.id,
            transform: self.transform.clone(),
            roi: self.roi,
        }
    }
}

/// Block within a stable-prefix [`PromptProjection`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptBlock {
    pub label: String,
    pub text: String,
    pub image: Option<Arc<EncodedImage>>,
}

/// Prefix-stable projection for [`crate::TurnClient`] routes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptProjection {
    pub shared_prefix: Vec<PromptBlock>,
    pub route_suffix: Vec<PromptBlock>,
    pub epoch: u64,
}

/// Owner-maintained working summary of the current task.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blackboard {
    pub objective: String,
    pub subgoal: String,
    pub constraints: Vec<String>,
    pub last_effect: Option<EffectDisposition>,
    pub unresolved_question: Option<String>,
    pub intended_next_move: Option<String>,
}

/// User correction or stable reference preserved across context rollovers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedAnchor {
    pub key: String,
    pub value: String,
    pub commit_seq: u64,
}

/// Compact textual and semantic summary view consumed by text reasoning and Stdio MCP.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryView {
    pub blackboard: Blackboard,
    pub pinned_anchors: Vec<PinnedAnchor>,
    pub recent_playback: Vec<PlaybackFact>,
    pub recent_events: Vec<String>,
    pub latest_observation_id: Option<u64>,
    pub latest_keyframe_sha256: Option<String>,
}

/// Ordered timeline fact payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineEventKind {
    Observation {
        observation_id: u64,
        dhash: u64,
        app_id: Option<String>,
    },
    Audio {
        origin: AudioOrigin,
        transcript: Option<String>,
        sample_count: u64,
    },
    Playback(PlaybackFact),
    Semantics {
        app_id: Option<String>,
        summary: String,
    },
    ActionProposed {
        effect_id: LogicalEffectId,
        source: ProposalSource,
        action: Action,
    },
    ActionSettled {
        effect_id: LogicalEffectId,
        disposition: EffectDisposition,
    },
    PinnedAnchor {
        key: String,
        value: String,
    },
}

/// Single entry inside [`OmniTimeline`] separating commit sequence from occurrence time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimelineEntry {
    pub commit_seq: u64,
    pub occurrence: TimeSpan,
    pub kind: TimelineEventKind,
}

/// Single-writer, clock-aligned ordered fact log for a session.
#[derive(Clone, Debug, Default)]
pub struct OmniTimeline {
    pub next_commit_seq: u64,
    pub entries: Vec<TimelineEntry>,
    pub latest_observation: Option<Observation>,
    pub playback_facts: Vec<PlaybackFact>,
    pub blackboard: Blackboard,
    pub pinned_anchors: Vec<PinnedAnchor>,
}

impl OmniTimeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, occurrence: TimeSpan, kind: TimelineEventKind) -> u64 {
        if self.entries.len() >= 4096 {
            self.entries.drain(..512);
        }
        let seq = self.next_commit_seq;
        self.next_commit_seq = self.next_commit_seq.saturating_add(1);
        self.entries.push(TimelineEntry {
            commit_seq: seq,
            occurrence,
            kind,
        });
        seq
    }

    pub fn latest_observation(&self) -> Option<&Observation> {
        self.latest_observation.as_ref()
    }

    pub fn record_playback(&mut self, fact: PlaybackFact) -> u64 {
        let span = fact.span;
        self.playback_facts.push(fact.clone());
        self.push(span, TimelineEventKind::Playback(fact))
    }

    pub fn add_anchor(&mut self, key: String, value: String, occurrence: TimeSpan) -> u64 {
        let seq = self.push(
            occurrence,
            TimelineEventKind::PinnedAnchor {
                key: key.clone(),
                value: value.clone(),
            },
        );
        self.pinned_anchors.push(PinnedAnchor {
            key,
            value,
            commit_seq: seq,
        });
        seq
    }
}

/// Preserve the first message and start the retained tail at a complete turn.
pub fn fold_split_index(
    roles: &[TurnRole],
    trigger_len: usize,
    retain_tail: usize,
) -> Option<usize> {
    if roles.len() <= trigger_len || retain_tail == 0 {
        return None;
    }
    let mut split = roles.len().saturating_sub(retain_tail);
    while split < roles.len() && roles[split] == TurnRole::Tool {
        split += 1;
    }
    (split > 1 && split < roles.len()).then_some(split)
}

/// Alternate digest roles at both retained boundaries without inventing tool results.
pub fn fold_splice_roles(head: TurnRole, target: TurnRole) -> &'static [TurnRole] {
    use TurnRole::{Assistant, User};
    match (head, target) {
        (Assistant, Assistant) => &[User],
        (Assistant, _) => &[User, Assistant],
        (_, User) => &[Assistant],
        (_, _) => &[Assistant, User],
    }
}

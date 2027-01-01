use crate::action::Action;
use crate::boundaries::{ActiveWindowInfo, PixelRect};
use crate::clock::{CaptureTimestamp, PositionSource, TimeSpan};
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

fn project_axis(u: f64, span: u32) -> u32 {
    let s = span.max(1);
    let clamped = if u.is_finite() {
        u.clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((clamped * f64::from(s)).floor() as u32).min(s - 1)
}

impl ViewportTransform {
    /// Effective logical dimensions (`width / scale`, `height / scale`), clamped `>= 1`.
    pub fn logical_size(&self) -> (u32, u32) {
        let s = if self.scale_factor.is_finite() && self.scale_factor >= 1.0 {
            self.scale_factor
        } else {
            1.0
        };
        let lw = ((f64::from(self.width.max(1)) / s).floor() as u32).max(1);
        let lh = ((f64::from(self.height.max(1)) / s).floor() as u32).max(1);
        (lw, lh)
    }

    /// Projects normalized `[0, 1]^2` into clamped OS logical display coordinates
    /// `[virtual_x, virtual_x + lw - 1] x [virtual_y, virtual_y + lh - 1]` (P5).
    pub fn project_logical_point(&self, pt: crate::boundaries::NormalizedPoint) -> (f64, f64) {
        let (lw, lh) = self.logical_size();
        (
            f64::from(self.virtual_x) + f64::from(project_axis(pt.x, lw)),
            f64::from(self.virtual_y) + f64::from(project_axis(pt.y, lh)),
        )
    }

    /// Projects normalized `[0, 1]^2` into clamped OS physical pixel coordinates
    /// `[virtual_x, virtual_x + width - 1] x [virtual_y, virtual_y + height - 1]` (P5).
    pub fn project_physical_point(&self, pt: crate::boundaries::NormalizedPoint) -> (i32, i32) {
        (
            self.virtual_x
                .saturating_add(project_axis(pt.x, self.width) as i32),
            self.virtual_y
                .saturating_add(project_axis(pt.y, self.height) as i32),
        )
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

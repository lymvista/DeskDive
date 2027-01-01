use crate::timeline::AudioOrigin;
use serde::{Deserialize, Serialize};

pub const HOT_MAX_RAW_FRAMES: usize = 3;
pub const HOT_MAX_RAW_BYTES: usize = 96 * 1024 * 1024;
pub const HOT_MAX_AUDIO_SECS: u64 = 3;

/// Accounting metadata for a raw frame retained in the Hot Tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HotFrameMeta {
    pub observation_id: u64,
    pub row_stride: usize,
    pub height: u32,
    pub mono_us: u64,
}

impl HotFrameMeta {
    pub const fn byte_len(self) -> usize {
        self.row_stride.saturating_mul(self.height as usize)
    }
}

/// Durable activity record stored in the Cold Tier (`events` table).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: Option<i64>,
    pub session_id: String,
    pub mono_us: u64,
    pub wall_ms: i64,
    pub kind: String,
    pub origin: AudioOrigin,
    pub app_id: Option<String>,
    pub text: String,
    pub payload_json: String,
}

/// Content-addressed attachment metadata (`attachments` table).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAttachment {
    pub id: Option<i64>,
    pub event_id: i64,
    pub sha256: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub dhash: [u8; 8],
}

/// Query filter for Cold Tier recall across text, audio origin, time, and attachments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySearchQuery {
    pub text: Option<String>,
    pub origin: Option<AudioOrigin>,
    pub app_id: Option<String>,
    pub since_mono_us: Option<u64>,
    pub until_mono_us: Option<u64>,
    pub has_attachment: Option<bool>,
    pub limit: usize,
}

/// Matched durable record paired with its attachments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryMatch {
    pub record: MemoryRecord,
    pub attachments: Vec<MemoryAttachment>,
}

use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Provenance confidence for audio and playback clocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionSource {
    DeviceClock,
    Estimated,
    Unknown,
}

/// Monotonic occurrence interval aligned onto [`SessionClock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimeSpan {
    pub start_mono_us: u64,
    pub end_mono_us: u64,
}

impl TimeSpan {
    pub const fn new(start_mono_us: u64, end_mono_us: u64) -> Self {
        Self {
            start_mono_us,
            end_mono_us,
        }
    }

    pub const fn instant(mono_us: u64) -> Self {
        Self {
            start_mono_us: mono_us,
            end_mono_us: mono_us,
        }
    }
}

/// Honest acquisition timestamp or monotonic pre/post bracket for captured frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CaptureTimestamp {
    pub mono_us: u64,
    pub bracket_end_us: Option<u64>,
    pub source: PositionSource,
}

/// Single monotonic time base for a session onto which hardware timestamps map.
#[derive(Clone, Debug)]
pub struct SessionClock {
    origin: Instant,
    origin_wall_ms: i64,
}

impl SessionClock {
    pub fn new(origin_wall_ms: i64) -> Self {
        Self {
            origin: Instant::now(),
            origin_wall_ms,
        }
    }

    pub fn now_us(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    pub fn origin_wall_ms(&self) -> i64 {
        self.origin_wall_ms
    }

    pub fn map_device_timestamp(&self, device_us: u64, offset_us: i64) -> u64 {
        device_us.saturating_add_signed(offset_us)
    }
}

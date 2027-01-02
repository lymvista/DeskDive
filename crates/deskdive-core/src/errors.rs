use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Vendor-agnostic error produced by [`crate::DuplexSession`] or [`crate::TurnClient`].
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum ModelError {
    #[error("model connection failed: {0}")]
    Connection(String),
    #[error("model authentication failed: {0}")]
    Auth(String),
    #[error("model protocol error: {0}")]
    Protocol(String),
    #[error("model rate limited")]
    RateLimited { retry_after_ms: Option<u64> },
    #[error("model operation timed out: {0}")]
    Timeout(String),
    #[error("model operation cancelled")]
    Cancelled,
    #[error("unsupported model capability: {0}")]
    Unsupported(String),
}

/// Vendor-agnostic error produced by [`crate::AudioDevice`].
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum AudioError {
    #[error("audio device unavailable: {0}")]
    DeviceUnavailable(String),
    #[error("audio stream failed: {0}")]
    StreamFailed(String),
    #[error("unsupported audio configuration: {0}")]
    UnsupportedConfig(String),
    #[error("audio permission denied: {0}")]
    PermissionDenied(String),
}

/// Deterministic rejection emitted by [`crate::Owner`].
#[derive(Clone, Debug, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum OwnerReject {
    #[error("authority is fenced pending physical release")]
    Fenced,
    #[error("press reservation is busy")]
    ReservationBusy,
    #[error("proposal is not dispatchable in current state")]
    NotDispatchable,
    #[error("stale_session")]
    StaleSession,
    #[error("stale proposal basis")]
    StaleBasis,
    #[error("proposal route is not active")]
    InactiveRoute,
    #[error("request_id conflict: {0}")]
    IdempotencyConflict(String),
    #[error("blocked by user boundaries: {0}")]
    BoundaryBlocked(String),
    #[error("voice control requires Operator audio origin")]
    NotOperatorAudio,
    #[error("session is closed")]
    ClosedSession,
    #[error("session is paused")]
    PausedSession,
    #[error("workflow requires foreground pinning")]
    UnsupportedForegroundPin,
    #[error("{0}")]
    Other(String),
}

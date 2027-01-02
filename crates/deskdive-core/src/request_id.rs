use crate::ports::InputOutcome;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// Caller-supplied idempotency identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequestId(pub u64);

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Scope isolating `RequestId` values per instance, session, client, and turn.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RequestScope {
    pub instance_id: String,
    pub session_id: String,
    pub client_id: String,
    pub turn_id: u64,
}

/// Owner-assigned unique identity for one physical desktop effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LogicalEffectId(pub u64);

/// Terminal or intermediate disposition of a [`LogicalEffectId`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectDisposition {
    Planned,
    Applied,
    AppliedUnverified {
        reason: String,
        #[serde(default)]
        completed_prefix: Vec<usize>,
        #[serde(default)]
        first_failed_step: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        cause: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        safety_failure: Option<String>,
    },
    Refused {
        reason: String,
        first_failed_step: usize,
    },
    Blocked {
        reason: String,
    },
    Rejected {
        reason: String,
    },
    Interrupted,
    Cancelled,
}

impl EffectDisposition {
    pub fn from_input_outcome(outcome: &InputOutcome) -> (Self, Option<String>) {
        let detail = match outcome {
            InputOutcome::Applied { .. } => return (Self::Applied, None),
            InputOutcome::Partial {
                submitted,
                expected,
                reason,
            } => format!("partial({submitted}/{expected}): {reason}"),
            InputOutcome::Uncertain { reason } => reason.clone(),
            InputOutcome::Rejected { reason }
            | InputOutcome::UnsupportedForegroundPin { reason } => {
                return (
                    Self::Rejected {
                        reason: reason.clone(),
                    },
                    Some(reason.clone()),
                );
            }
            InputOutcome::CancelledBeforeSubmit => {
                let reason = "cancelled_before_submit".to_owned();
                return (
                    Self::Refused {
                        reason: reason.clone(),
                        first_failed_step: 0,
                    },
                    Some(reason),
                );
            }
            InputOutcome::WrongTarget { .. } => "wrong_target".to_owned(),
        };
        let wrong_target = matches!(outcome, InputOutcome::WrongTarget { .. });
        let disposition = Self::AppliedUnverified {
            reason: if wrong_target {
                "uncertain".into()
            } else {
                detail.clone()
            },
            completed_prefix: Vec::new(),
            first_failed_step: 0,
            cause: wrong_target.then(|| detail.clone()),
            safety_failure: wrong_target.then(|| detail.clone()),
        };
        (disposition, Some(detail))
    }

    pub(crate) fn after_prefix(outcome: &InputOutcome, done: usize) -> (Self, Option<String>) {
        let (status, detail) = Self::from_input_outcome(outcome);
        if done == 0 || detail.is_none() {
            return (status, detail);
        }
        let frozen = Self::AppliedUnverified {
            reason: "partial_prefix".into(),
            completed_prefix: (0..done).collect(),
            first_failed_step: done,
            cause: detail.clone(),
            safety_failure: match status {
                Self::AppliedUnverified { safety_failure, .. } => safety_failure,
                _ => None,
            },
        };
        (frozen, detail)
    }

    /// Only a newly verified effect earns credit. Replays always earn zero.
    pub const fn utility(&self) -> u8 {
        matches!(self, Self::Applied) as u8
    }

    pub const fn retryable(&self) -> bool {
        false
    }
}

/// Idempotency record state associated with a [`RequestId`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Pending {
        effect_id: LogicalEffectId,
        payload_digest: String,
    },
    Settled {
        effect_id: LogicalEffectId,
        payload_digest: String,
        disposition: EffectDisposition,
        observation_id: Option<u64>,
    },
    PureReply {
        payload_digest: String,
    },
}

/// Result of checking a canonical payload against the idempotency table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestLookup {
    Fresh,
    Replay(RequestState),
    Conflict {
        expected_digest: String,
        actual_digest: String,
    },
}

/// Concrete canonical idempotency table owned by [`crate::Owner`].
#[derive(Clone, Debug, Default)]
pub struct IdempotencyTable {
    entries: HashMap<(RequestScope, RequestId), RequestState>,
}

impl IdempotencyTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lookup(
        &self,
        scope: &RequestScope,
        request_id: RequestId,
        payload_digest: &str,
    ) -> RequestLookup {
        let Some(state) = self.entries.get(&(scope.clone(), request_id)) else {
            return RequestLookup::Fresh;
        };
        let existing_digest = match state {
            RequestState::Pending { payload_digest, .. }
            | RequestState::Settled { payload_digest, .. }
            | RequestState::PureReply { payload_digest } => payload_digest,
        };
        if existing_digest == payload_digest {
            RequestLookup::Replay(state.clone())
        } else {
            RequestLookup::Conflict {
                expected_digest: existing_digest.clone(),
                actual_digest: payload_digest.to_owned(),
            }
        }
    }

    pub fn insert(&mut self, scope: RequestScope, request_id: RequestId, state: RequestState) {
        self.entries.entry((scope, request_id)).or_insert(state);
    }

    pub fn get(&self, scope: &RequestScope, request_id: RequestId) -> Option<&RequestState> {
        self.entries.get(&(scope.clone(), request_id))
    }

    pub fn settled_disposition(
        &self,
        target_effect_id: LogicalEffectId,
    ) -> Option<EffectDisposition> {
        self.entries.values().find_map(|state| match state {
            RequestState::Settled {
                effect_id,
                disposition,
                ..
            } if *effect_id == target_effect_id => Some(disposition.clone()),
            _ => None,
        })
    }

    pub fn update_by_effect(
        &mut self,
        target_effect_id: LogicalEffectId,
        disposition: EffectDisposition,
        observation_id: Option<u64>,
    ) -> Option<(RequestId, RequestState)> {
        for ((_, req_id), state) in &mut self.entries {
            if let RequestState::Pending {
                effect_id,
                payload_digest,
            } = state
                && *effect_id == target_effect_id
            {
                let next = RequestState::Settled {
                    effect_id: *effect_id,
                    payload_digest: payload_digest.clone(),
                    disposition,
                    observation_id,
                };
                *state = next.clone();
                return Some((*req_id, next));
            }
        }
        None
    }
}

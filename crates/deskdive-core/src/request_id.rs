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
    Applied,
    AppliedUnverified { reason: String },
    Blocked { reason: String },
    Rejected { reason: String },
    Interrupted,
    Cancelled,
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
        self.entries.insert((scope, request_id), state);
    }

    pub fn get(&self, scope: &RequestScope, request_id: RequestId) -> Option<&RequestState> {
        self.entries.get(&(scope.clone(), request_id))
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

use serde::{Deserialize, Serialize};

/// Route descriptor for a native full-duplex streaming session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DuplexRoute {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
}

/// Route descriptor for a turn-based reasoning or acting model.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnRoute {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
}

/// Optional speech-turn route used exclusively on HTTP topologies without native duplex audio.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpeechRoute {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
}

/// Explicit session topology with zero hidden substitution.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topology {
    FullDuplex {
        duplex: DuplexRoute,
    },
    BrainOnly {
        brain: TurnRoute,
    },
    Split {
        brain: TurnRoute,
        actor: TurnRoute,
    },
    Hybrid {
        duplex: DuplexRoute,
        brain: TurnRoute,
    },
}

/// Resolved native routing table for a session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NativeRoutes {
    pub topology: Topology,
    pub decider: Option<TurnRoute>,
    pub speech: Option<SpeechRoute>,
}

impl NativeRoutes {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.speech.is_some()
            && matches!(
                self.topology,
                Topology::FullDuplex { .. } | Topology::Hybrid { .. }
            )
        {
            return Err("speech route is forbidden on FullDuplex or Hybrid topologies");
        }
        Ok(())
    }
}

/// Sole route currently holding action proposal authority in `Hybrid` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveRoute {
    Duplex,
    Brain,
}

/// Origin of an incoming action proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalSource {
    Duplex,
    Brain,
    Actor,
    Mcp,
    Cli,
}

/// Epoch and target-invalidation generation bound to an action proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProposalBasis {
    pub epoch: u64,
    pub observation_gen: u64,
}

/// Monotonic utterance identifier for speculative turn drafts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UtteranceId(pub u64);

/// Three-field speculative draft key preventing stale-revision promotion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DraftKey {
    pub epoch: u64,
    pub utterance: UtteranceId,
    pub revision: u64,
}

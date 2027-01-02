use crate::action::{
    Action, ActionSequence, ExecutionMode, ForegroundPin, HoldInputs, OverlayShape, PostActionMode,
    SemanticAction, Target,
};
use crate::boundaries::{ActiveWindowInfo, NormalizedPoint, NormalizedRect, UserBoundaries};
use crate::clock::TimeSpan;
use crate::errors::OwnerReject;
use crate::ports::{CaptureRequest, InputCommand, InputOutcome, ReleaseOutcome, TakeoverSource};
use crate::request_id::{
    EffectDisposition, IdempotencyTable, LogicalEffectId, RequestId, RequestLookup, RequestScope,
    RequestState,
};
use crate::timeline::{AudioOrigin, Observation, OmniTimeline, PlaybackFact, TimelineEventKind};
use crate::topology::{ActiveRoute, DraftKey, ProposalBasis, ProposalSource, Topology};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Session lifecycle state (`P4`: `0 Open`, `1 Paused`, `2 Closed`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    #[default]
    Open,
    Paused,
    Closed,
}

/// Authority gate for native press ownership (`P1`: `0 Live`, `1 Fenced`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputGate {
    #[default]
    Live,
    Fenced,
}

/// Reconciled press-edge state machine (`P1`: `0..=7`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PressEdgeState {
    #[default]
    Clear,
    Sending,
    Held,
    Crossing,
    EarlyUp,
    BothUp,
    Releasing,
    Draining,
}

/// Speculative proposal staging (`P2`: `0 Empty`, `1 Speculative`, `2 Ready`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStage {
    #[default]
    Empty,
    Speculative,
    Ready,
}

/// Logical effect execution stage (`P2`: `0 Fresh`, `1 Sent`, `2 Resolved`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectStage {
    #[default]
    Fresh,
    Sent,
    Resolved,
}

/// Turn completion state (`P2`: `0 Open`, `1 FinalPending`, `2 Answered`, `3 Interrupted`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    #[default]
    Open,
    FinalPending,
    Answered,
    Interrupted,
}

/// Capture freshness barrier (`P3`: `0 Unused`, `1 Pending`, `2 Served`, `3 Failed`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureBarrier {
    #[default]
    Unused,
    Pending,
    Served,
    Failed,
}

/// Auxiliary provider/service health (`P4`: `0 Healthy`, `1 Slow`, `2 Failed`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuxiliaryHealth {
    #[default]
    Healthy,
    Slow,
    Failed,
}

/// Input events processed synchronously by [`Owner::handle`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerEvent {
    SpeculativeDraft {
        source: ProposalSource,
        draft_key: DraftKey,
        action: Action,
    },
    PromoteDraft {
        source: ProposalSource,
        draft_key: DraftKey,
    },
    SubmitAction {
        source: ProposalSource,
        basis: ProposalBasis,
        request_id: Option<RequestId>,
        scope: Option<RequestScope>,
        payload_digest: String,
        action: Action,
        post_action: PostActionMode,
        return_observation: bool,
        active_window: Option<ActiveWindowInfo>,
        target_rect: Option<NormalizedRect>,
    },
    SubmitSequence {
        source: ProposalSource,
        basis: ProposalBasis,
        request_id: Option<RequestId>,
        scope: Option<RequestScope>,
        payload_digest: String,
        sequence: ActionSequence,
        active_window: Option<ActiveWindowInfo>,
    },
    SubmitSemantic {
        source: ProposalSource,
        basis: ProposalBasis,
        request_id: Option<RequestId>,
        scope: Option<RequestScope>,
        payload_digest: String,
        semantic: SemanticAction,
        active_window: Option<ActiveWindowInfo>,
    },
    DownLanded {
        effect_id: LogicalEffectId,
    },
    DownNotSent {
        effect_id: LogicalEffectId,
    },
    DownUncertain {
        effect_id: LogicalEffectId,
    },
    DownReplyLost {
        effect_id: LogicalEffectId,
    },
    UpReturnedFirst {
        effect_id: LogicalEffectId,
    },
    FinalUpSucceeded {
        effect_id: LogicalEffectId,
    },
    OriginalReturned {
        effect_id: LogicalEffectId,
    },
    CompensationSucceeded {
        effect_id: LogicalEffectId,
    },
    DrainOriginal {
        effect_id: LogicalEffectId,
    },
    PhysicalTakeover {
        mono_us: u64,
        source: TakeoverSource,
    },
    EmergencyReleaseComplete(ReleaseOutcome),
    RearmAuthority,
    InputSettled {
        effect_id: LogicalEffectId,
        outcome: InputOutcome,
    },
    ResponseAnswered {
        turn_id: u64,
        pure_reply: bool,
    },
    DelegateToBrain {
        task_id: u64,
    },
    BrainTaskFinished {
        task_id: u64,
    },
    DeciderAdvice {
        revision: u64,
        allow: bool,
    },
    AuxiliaryStatus(AuxiliaryHealth),
    ObservationArrived {
        observation: Observation,
        target_invalidated: bool,
    },
    CaptureFailed {
        reason: String,
    },
    AudioDetected {
        origin: AudioOrigin,
        text: Option<String>,
        mono_us: u64,
    },
    PlaybackUpdated(PlaybackFact),
    UpdateBoundaries(UserBoundaries),
    SetExecutionMode(ExecutionMode),
    VoiceStopRequested {
        origin: AudioOrigin,
        mono_us: u64,
    },
    SessionStop,
    SessionResumeCheck,
    CloseSession,
}

/// Side-effect commands returned by [`Owner::handle`] for the runtime to execute.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerCommand {
    DispatchInput {
        effect_id: LogicalEffectId,
        cmd: InputCommand,
    },
    DispatchSemantic {
        effect_id: LogicalEffectId,
        action: SemanticAction,
    },
    PreviewAction {
        effect_id: LogicalEffectId,
        action: Action,
    },
    RenderOverlay {
        effect_id: LogicalEffectId,
        shapes: Vec<OverlayShape>,
    },
    EmergencyRelease,
    CancelRemoteRequests {
        reason: String,
    },
    HaltPlayback {
        mono_us: u64,
    },
    RequestCapture(CaptureRequest),
    RecordTimeline(TimelineEventKind),
    SettleRequest {
        request_id: RequestId,
        state: RequestState,
    },
    RejectProposal {
        source: ProposalSource,
        request_id: Option<RequestId>,
        reject: OwnerReject,
    },
    SwitchActiveRoute(ActiveRoute),
    ResumeBlocked {
        reason: String,
    },
    SessionClosed,
}

#[derive(Clone, Debug, Default)]
struct InFlightEffect {
    post_action: PostActionMode,
    return_observation: bool,
    is_hold: bool,
    release_target: Option<LogicalEffectId>,
    steps: usize,
    completed: usize,
}

struct FreshRequest {
    id: RequestId,
    scope: RequestScope,
    payload_digest: String,
}

/// Pure in-process state machine governing authority, Logical Effects, and safety floors.
#[derive(Clone, Debug)]
pub struct Owner {
    pub topology: Topology,
    pub active_route: ActiveRoute,
    pub mode: ExecutionMode,
    pub phase: SessionPhase,
    pub gate: InputGate,
    pub press_edge: PressEdgeState,
    pub unresolved_release: bool,
    pub basis: ProposalBasis,
    pub boundaries: UserBoundaries,
    pub idempotency: IdempotencyTable,
    pub timeline: OmniTimeline,
    pub active_brain_task: Option<u64>,
    pub active_draft: Option<DraftKey>,
    pub proposal_stage: ProposalStage,
    pub effect_stage: EffectStage,
    pub turn_outcome: TurnOutcome,
    pub capture_barrier: CaptureBarrier,
    pub auxiliary_health: AuxiliaryHealth,
    pub next_effect_id: u64,
    pub last_audio_origin: AudioOrigin,
    staged_draft_action: Option<Action>,
    active_press_effect: Option<LogicalEffectId>,
    in_flight_effects: BTreeMap<LogicalEffectId, InFlightEffect>,
    pending_route_switch: Option<ActiveRoute>,
    playback_active: bool,
    pending_capture_min_us: Option<u64>,
    last_mono_us: u64,
    last_answered_turn: Option<u64>,
    foreground_pin: ForegroundPin,
    session: Option<(String, String)>,
    latest_observation_private: bool,
}

impl Owner {
    pub fn new(topology: Topology, mode: ExecutionMode, boundaries: UserBoundaries) -> Self {
        let active_route = match topology {
            Topology::BrainOnly { .. } | Topology::Split { .. } => ActiveRoute::Brain,
            Topology::FullDuplex { .. } | Topology::Hybrid { .. } => ActiveRoute::Duplex,
        };
        Self {
            topology,
            active_route,
            mode,
            phase: SessionPhase::Open,
            gate: InputGate::Live,
            press_edge: PressEdgeState::Clear,
            unresolved_release: false,
            basis: ProposalBasis {
                epoch: 0,
                observation_gen: 0,
            },
            boundaries,
            idempotency: IdempotencyTable::new(),
            timeline: OmniTimeline::new(),
            active_brain_task: None,
            active_draft: None,
            proposal_stage: ProposalStage::Empty,
            effect_stage: EffectStage::Fresh,
            turn_outcome: TurnOutcome::Open,
            capture_barrier: CaptureBarrier::Unused,
            auxiliary_health: AuxiliaryHealth::Healthy,
            next_effect_id: 1,
            last_audio_origin: AudioOrigin::None,
            staged_draft_action: None,
            active_press_effect: None,
            in_flight_effects: BTreeMap::new(),
            pending_route_switch: None,
            playback_active: false,
            pending_capture_min_us: None,
            last_mono_us: 0,
            last_answered_turn: None,
            foreground_pin: ForegroundPin::default(),
            session: None,
            latest_observation_private: false,
        }
    }

    pub fn set_foreground_pin(&mut self, capability: ForegroundPin) {
        self.foreground_pin = capability;
    }

    pub fn foreground_pin(&self) -> ForegroundPin {
        self.foreground_pin
    }

    pub fn action_stale_reason(&self, epoch: u64, stopped: bool) -> Option<&'static str> {
        if stopped || self.phase == SessionPhase::Closed {
            Some("session stopped")
        } else if self.basis.epoch != epoch {
            Some("action superseded by takeover or stop")
        } else if self.phase != SessionPhase::Open || self.gate != InputGate::Live {
            Some("session paused or fenced by physical takeover")
        } else {
            None
        }
    }

    /// Bind the authority to one session for its lifetime, including across rearm.
    pub fn bind_session(&mut self, instance_id: &str, session_id: &str) -> Result<(), OwnerReject> {
        if let Some((instance, session)) = &self.session {
            if instance != instance_id || session != session_id {
                return Err(OwnerReject::StaleSession);
            }
        } else {
            self.session = Some((instance_id.into(), session_id.into()));
        }
        Ok(())
    }

    fn default_scope(&self, source: ProposalSource) -> RequestScope {
        let client_id = match source {
            ProposalSource::Duplex => "duplex",
            ProposalSource::Brain => "brain",
            ProposalSource::Actor => "actor",
            ProposalSource::Mcp => "mcp",
            ProposalSource::Cli => "cli",
        };
        let (instance_id, session_id) = self
            .session
            .clone()
            .unwrap_or_else(|| ("local".into(), "default".into()));
        RequestScope {
            instance_id,
            session_id,
            client_id: client_id.into(),
            turn_id: 0,
        }
    }

    /// Updates cached foreground identity and privacy latch after a semantic-only observation.
    pub fn record_foreground_privacy(
        &mut self,
        active_window: Option<&ActiveWindowInfo>,
        masked: bool,
    ) {
        self.latest_observation_private =
            masked || self.boundaries.is_window_private(active_window);
        if let Some(obs) = self.timeline.latest_observation.as_mut() {
            obs.active_window = active_window.cloned();
            if self.latest_observation_private {
                self.boundaries.mask_observation(obs);
            }
        }
    }

    /// Runs Stage-1 ledger-independent preflight (phase, gate, route, epoch, boundaries,
    /// session binding) identically for Fresh, Conflict, Replay, and keyless submissions,
    /// returning cached settlement only for an exact replay that passes Stage-1.
    pub fn preflight_exact_replay(&mut self, event: &OwnerEvent) -> Option<Vec<OwnerCommand>> {
        let (
            source,
            basis,
            request_id,
            scope,
            payload_digest,
            active_window,
            target_rect,
            action,
            sequence,
        ) = match event {
            OwnerEvent::SubmitAction {
                source,
                basis,
                request_id,
                scope,
                payload_digest,
                action,
                active_window,
                target_rect,
                ..
            } => (
                *source,
                *basis,
                *request_id,
                scope.as_ref(),
                payload_digest.as_str(),
                active_window.as_ref(),
                *target_rect,
                Some(action),
                None,
            ),
            OwnerEvent::SubmitSequence {
                source,
                basis,
                request_id,
                scope,
                payload_digest,
                sequence,
                active_window,
            } => (
                *source,
                *basis,
                *request_id,
                scope.as_ref(),
                payload_digest.as_str(),
                active_window.as_ref(),
                None,
                None,
                Some(sequence),
            ),
            OwnerEvent::SubmitSemantic {
                source,
                basis,
                request_id,
                scope,
                payload_digest,
                active_window,
                ..
            } => (
                *source,
                *basis,
                *request_id,
                scope.as_ref(),
                payload_digest.as_str(),
                active_window.as_ref(),
                None,
                None,
                None,
            ),
            _ => return None,
        };
        let reject = |reject| {
            vec![OwnerCommand::RejectProposal {
                source,
                request_id,
                reject,
            }]
        };
        if let Err(err) = self
            .check_phase_and_gate()
            .and_then(|()| self.check_route_authority(source))
        {
            return Some(reject(err));
        }
        if basis.epoch != self.basis.epoch {
            return Some(reject(OwnerReject::StaleBasis));
        }
        let boundary_res = if let Some(seq) = sequence {
            self.check_boundaries(active_window, None, None)
                .and_then(|()| {
                    seq.steps
                        .iter()
                        .try_for_each(|step| self.check_action_points_in_boundaries(step))
                })
        } else if action.is_some_and(Action::is_safety_release) {
            Ok(())
        } else {
            self.check_boundaries(active_window, target_rect, action)
        };
        if let Err(err) = boundary_res {
            return Some(reject(err));
        }
        let fallback_scope;
        let scope = match (scope, request_id) {
            (Some(s), _) => s,
            (None, Some(_)) => {
                fallback_scope = self.default_scope(source);
                &fallback_scope
            }
            (None, None) => return None,
        };
        if let Err(err) = self.bind_session(&scope.instance_id, &scope.session_id) {
            return Some(reject(err));
        }
        let id = request_id?;
        match self.idempotency.lookup(scope, id, payload_digest) {
            RequestLookup::Replay(state) => Some(vec![OwnerCommand::SettleRequest {
                request_id: id,
                state,
            }]),
            _ => None,
        }
    }

    /// Preflight is common to all three submission kinds. Only a fresh request
    /// proceeds to press reservation, preview or native execution.
    fn admit(
        &mut self,
        source: ProposalSource,
        basis: ProposalBasis,
        request_id: Option<RequestId>,
        scope: Option<RequestScope>,
        payload_digest: String,
        validate: impl FnOnce(&Self) -> Result<(), OwnerReject>,
    ) -> Result<Option<FreshRequest>, Vec<OwnerCommand>> {
        let reject = |reject| {
            vec![OwnerCommand::RejectProposal {
                source,
                request_id,
                reject,
            }]
        };
        self.check_phase_and_gate().map_err(reject)?;
        self.check_route_authority(source).map_err(reject)?;
        if basis.epoch != self.basis.epoch {
            return Err(reject(OwnerReject::StaleBasis));
        }
        validate(self).map_err(reject)?;
        let scope = scope.or_else(|| request_id.map(|_| self.default_scope(source)));
        let Some(scope) = scope else {
            return if basis == self.basis {
                Ok(None)
            } else {
                Err(reject(OwnerReject::StaleBasis))
            };
        };
        self.bind_session(&scope.instance_id, &scope.session_id)
            .map_err(reject)?;
        let Some(id) = request_id else {
            return if basis == self.basis {
                Ok(None)
            } else {
                Err(reject(OwnerReject::StaleBasis))
            };
        };
        match self.idempotency.lookup(&scope, id, &payload_digest) {
            RequestLookup::Replay(state) => Err(vec![OwnerCommand::SettleRequest {
                request_id: id,
                state,
            }]),
            RequestLookup::Fresh | RequestLookup::Conflict { .. } if basis != self.basis => {
                Err(reject(OwnerReject::StaleBasis))
            }
            RequestLookup::Fresh => Ok(Some(FreshRequest {
                id,
                scope,
                payload_digest,
            })),
            RequestLookup::Conflict {
                expected_digest,
                actual_digest,
            } => Err(reject(OwnerReject::IdempotencyConflict(format!(
                "expected {expected_digest}, got {actual_digest}"
            )))),
        }
    }

    fn check_route_authority(&self, source: ProposalSource) -> Result<(), OwnerReject> {
        match source {
            ProposalSource::Mcp | ProposalSource::Cli => Ok(()),
            ProposalSource::Duplex => match self.topology {
                Topology::FullDuplex { .. } => Ok(()),
                Topology::Hybrid { .. } if self.active_route == ActiveRoute::Duplex => Ok(()),
                _ => Err(OwnerReject::InactiveRoute),
            },
            ProposalSource::Brain => match self.topology {
                Topology::BrainOnly { .. } | Topology::Split { .. } => Ok(()),
                Topology::Hybrid { .. } if self.active_route == ActiveRoute::Brain => Ok(()),
                _ => Err(OwnerReject::InactiveRoute),
            },
            ProposalSource::Actor => match self.topology {
                Topology::Split { .. } => Ok(()),
                _ => Err(OwnerReject::InactiveRoute),
            },
        }
    }

    fn check_phase_and_gate(&self) -> Result<(), OwnerReject> {
        match self.phase {
            SessionPhase::Closed => Err(OwnerReject::ClosedSession),
            _ if self.unresolved_release => Err(OwnerReject::Fenced),
            SessionPhase::Paused => Err(OwnerReject::PausedSession),
            SessionPhase::Open if self.gate == InputGate::Fenced => Err(OwnerReject::Fenced),
            SessionPhase::Open => Ok(()),
        }
    }

    fn check_boundaries(
        &self,
        active_window: Option<&ActiveWindowInfo>,
        target_rect: Option<NormalizedRect>,
        action: Option<&Action>,
    ) -> Result<(), OwnerReject> {
        if self.boundaries.is_empty() {
            return Ok(());
        }
        let matches_latest_private = self.latest_observation_private
            && match (
                active_window.and_then(|w| w.app_id.as_deref()),
                self.timeline
                    .latest_observation
                    .as_ref()
                    .and_then(|o| o.active_window.as_ref())
                    .and_then(|w| w.app_id.as_deref()),
            ) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                (None, _) => true,
                _ => false,
            };
        match self.boundaries.classify_window_privacy(active_window) {
            crate::PrivacyVerdict::MatchedPrivateApp => {
                return Err(OwnerReject::BoundaryBlocked(
                    "active window is restricted by private_apps".to_string(),
                ));
            }
            crate::PrivacyVerdict::UnverifiedForeground => {
                return Err(OwnerReject::BoundaryBlocked(
                    "foreground window identity unverified while private_apps is configured"
                        .to_string(),
                ));
            }
            crate::PrivacyVerdict::Clear
                if !self.boundaries.private_apps.is_empty() && matches_latest_private =>
            {
                return Err(OwnerReject::BoundaryBlocked(
                    "active window is restricted by private_apps".to_string(),
                ));
            }
            crate::PrivacyVerdict::Clear => {}
        }
        if let Some(win) = active_window
            && let Some(app) = win.app_id.as_deref()
            && self.boundaries.is_blocked_app(app)
        {
            return Err(OwnerReject::BoundaryBlocked(format!(
                "app `{app}` is restricted by boundaries"
            )));
        }
        if let Some(rect) = target_rect
            && self.rect_hits_blocked_region(rect)
        {
            return Err(OwnerReject::BoundaryBlocked(
                "target rect overlaps blocked_region".to_string(),
            ));
        }
        if let Some(act) = action {
            self.check_action_points_in_boundaries(act)?;
        }
        Ok(())
    }

    fn rect_hits_blocked_region(&self, rect: NormalizedRect) -> bool {
        self.boundaries.blocked_regions.iter().any(|b| {
            rect.x < b.x + b.width
                && rect.x + rect.width > b.x
                && rect.y < b.y + b.height
                && rect.y + rect.height > b.y
        })
    }

    fn check_action_points_in_boundaries(&self, action: &Action) -> Result<(), OwnerReject> {
        let check_pt = |pt: NormalizedPoint| -> Result<(), OwnerReject> {
            if self.boundaries.is_blocked_point(pt) {
                Err(OwnerReject::BoundaryBlocked(
                    "point lies in blocked_region".to_string(),
                ))
            } else {
                Ok(())
            }
        };
        match action {
            Action::Move { target }
            | Action::Click { target, .. }
            | Action::Scroll { target, .. } => {
                if let Target::Point(pt) = target {
                    check_pt(*pt)?;
                }
            }
            Action::Drag { from, to } => {
                if let Target::Point(pt) = from {
                    check_pt(*pt)?;
                }
                if let Target::Point(pt) = to {
                    check_pt(*pt)?;
                }
            }
            Action::Hold {
                inputs: HoldInputs::Button { anchor, .. },
                ..
            } => {
                check_pt(*anchor)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn reset_turn_for_new_proposal(&mut self) {
        if matches!(
            self.turn_outcome,
            TurnOutcome::Interrupted | TurnOutcome::Answered
        ) {
            self.effect_stage = EffectStage::Fresh;
            self.turn_outcome = TurnOutcome::Open;
        }
    }

    fn fence_press_edge(&mut self) {
        if self.gate == InputGate::Live {
            self.gate = InputGate::Fenced;
            match self.press_edge {
                PressEdgeState::Sending => self.press_edge = PressEdgeState::Crossing,
                PressEdgeState::Held => self.press_edge = PressEdgeState::Releasing,
                _ => {}
            }
        }
    }

    fn complete_press_clear(&mut self) {
        self.press_edge = PressEdgeState::Clear;
        self.active_press_effect = None;
    }

    fn complete_release_transition(&mut self) {
        match self.press_edge {
            PressEdgeState::Crossing => self.press_edge = PressEdgeState::EarlyUp,
            PressEdgeState::BothUp => self.press_edge = PressEdgeState::Releasing,
            PressEdgeState::Held | PressEdgeState::Releasing | PressEdgeState::Draining => {
                self.complete_press_clear();
            }
            _ => {}
        }
    }

    pub fn active_press_effect(&self) -> Option<LogicalEffectId> {
        self.active_press_effect
    }

    pub fn settle_matched_emergency_release(
        &mut self,
        expected_press: Option<LogicalEffectId>,
        outcome: ReleaseOutcome,
    ) -> Vec<OwnerCommand> {
        // Failure fences the entire session. Only a matching success can advance an edge.
        if outcome.held_after > 0 || outcome.error.is_some() {
            self.unresolved_release = true;
            self.gate = InputGate::Fenced;
        } else if self.active_press_effect == expected_press {
            self.complete_release_transition();
        }
        Vec::new()
    }

    pub fn expire_hold(&mut self, effect_id: LogicalEffectId) -> bool {
        if self.active_press_effect == Some(effect_id) && self.press_edge == PressEdgeState::Held {
            self.press_edge = PressEdgeState::Releasing;
            true
        } else {
            false
        }
    }

    fn maybe_flush_route_switch(&mut self, cmds: &mut Vec<OwnerCommand>) {
        if self.in_flight_effects.is_empty()
            && let Some(next_route) = self.pending_route_switch.take()
            && self.active_route != next_route
        {
            self.active_route = next_route;
            cmds.push(OwnerCommand::SwitchActiveRoute(next_route));
        }
    }

    fn begin_effect(&mut self) -> LogicalEffectId {
        self.reset_turn_for_new_proposal();
        let id = LogicalEffectId(self.next_effect_id);
        self.next_effect_id = self.next_effect_id.saturating_add(1);
        self.basis.observation_gen = self.basis.observation_gen.saturating_add(1);
        id
    }

    fn dispatch_actions(
        &mut self,
        source: ProposalSource,
        steps: impl IntoIterator<Item = Action>,
        foreground_pin: bool,
        mut info: InFlightEffect,
        request: Option<FreshRequest>,
        cmds: &mut Vec<OwnerCommand>,
    ) {
        let effect_id = self.begin_effect();
        let observation = self.timeline.latest_observation();
        let transform = observation.map(|o| o.transform.clone());
        let observation_mono_us = observation.map(|o| o.acquired.mono_us);
        let mut only_overlays = true;
        for action in steps {
            let event = TimelineEventKind::ActionProposed {
                effect_id,
                source,
                action: action.clone(),
            };
            self.timeline
                .push(TimeSpan::instant(self.last_mono_us), event.clone());
            cmds.push(OwnerCommand::RecordTimeline(event));

            if self.mode != ExecutionMode::Plan
                && let Action::Annotate { shapes } = action
            {
                info.steps += 1;
                cmds.push(OwnerCommand::RenderOverlay { effect_id, shapes });
            } else if self.mode != ExecutionMode::Run {
                cmds.push(OwnerCommand::PreviewAction { effect_id, action });
            } else {
                only_overlays = false;
                if action.is_safety_release() {
                    info.release_target = self.active_press_effect;
                    if info.release_target != Some(effect_id) {
                        match self.press_edge {
                            PressEdgeState::Sending => self.press_edge = PressEdgeState::Crossing,
                            PressEdgeState::Held => self.press_edge = PressEdgeState::Releasing,
                            _ => {}
                        }
                    }
                } else if action.is_hold() || action.is_drag() {
                    info.is_hold = action.is_hold();
                    self.press_edge = PressEdgeState::Sending;
                    self.active_press_effect = Some(effect_id);
                }
                info.steps += 1;
                cmds.push(OwnerCommand::DispatchInput {
                    effect_id,
                    cmd: InputCommand {
                        effect_id,
                        action,
                        transform: transform.clone(),
                        observation_mono_us,
                        foreground_pin,
                    },
                });
            }
        }
        if only_overlays {
            info.post_action = PostActionMode::ClientManaged;
            info.return_observation = false;
        }
        self.track_effect(effect_id, info, request, cmds);
    }

    fn track_effect(
        &mut self,
        effect_id: LogicalEffectId,
        info: InFlightEffect,
        request: Option<FreshRequest>,
        cmds: &mut Vec<OwnerCommand>,
    ) {
        if let Some(FreshRequest {
            id,
            scope,
            payload_digest,
        }) = request
        {
            let state = RequestState::Pending {
                effect_id,
                payload_digest,
            };
            self.idempotency.insert(scope, id, state.clone());
            if info.steps > 0 {
                cmds.push(OwnerCommand::SettleRequest {
                    request_id: id,
                    state,
                });
            }
        }
        if info.steps == 0 {
            self.finish_effect(effect_id, EffectDisposition::Planned, cmds);
        } else {
            self.effect_stage = EffectStage::Sent;
            self.in_flight_effects.insert(effect_id, info);
        }
    }

    fn finish_effect(
        &mut self,
        effect_id: LogicalEffectId,
        disposition: EffectDisposition,
        cmds: &mut Vec<OwnerCommand>,
    ) {
        let obs_id = self.timeline.latest_observation.as_ref().map(|o| o.id);
        if let Some((request_id, state)) =
            self.idempotency
                .update_by_effect(effect_id, disposition.clone(), obs_id)
        {
            cmds.push(OwnerCommand::SettleRequest { request_id, state });
        }
        self.timeline.blackboard.last_effect = Some(disposition.clone());
        let event = TimelineEventKind::ActionSettled {
            effect_id,
            disposition,
        };
        self.timeline
            .push(TimeSpan::instant(self.last_mono_us), event.clone());
        cmds.push(OwnerCommand::RecordTimeline(event));

        if self.turn_outcome != TurnOutcome::Interrupted && self.in_flight_effects.is_empty() {
            self.effect_stage = EffectStage::Resolved;
            if self.turn_outcome == TurnOutcome::FinalPending {
                self.turn_outcome = TurnOutcome::Answered;
            }
        }
        self.maybe_flush_route_switch(cmds);
    }

    /// Return the same disposition to the caller, timeline and request table.
    pub fn settle_input(
        &mut self,
        effect_id: LogicalEffectId,
        outcome: InputOutcome,
    ) -> (Vec<OwnerCommand>, EffectDisposition, Option<String>) {
        let mut cmds = Vec::new();
        let Some(mut info) = self.in_flight_effects.remove(&effect_id) else {
            // Late DOWN may still require a compensating UP. Never republish,
            // recapture, dispatch, or advance the current turn for a late reply.
            if self.active_press_effect == Some(effect_id)
                && matches!(
                    self.press_edge,
                    PressEdgeState::Crossing | PressEdgeState::EarlyUp
                )
            {
                cmds = self.handle(OwnerEvent::DownLanded { effect_id });
            }
            let saved = self
                .idempotency
                .settled_disposition(effect_id)
                .or_else(|| {
                    self.timeline
                        .entries
                        .iter()
                        .rev()
                        .find_map(|entry| match &entry.kind {
                            TimelineEventKind::ActionSettled {
                                effect_id: id,
                                disposition,
                            } if *id == effect_id => Some(disposition.clone()),
                            _ => None,
                        })
                })
                .unwrap_or(EffectDisposition::Interrupted);
            let reason = match &saved {
                EffectDisposition::AppliedUnverified { reason, cause, .. } => {
                    cause.as_ref().unwrap_or(reason).clone()
                }
                _ => "effect already settled".into(),
            };
            return (cmds, saved, Some(reason));
        };
        let (disposition, reason) = EffectDisposition::after_prefix(&outcome, info.completed);
        if matches!(outcome, InputOutcome::Applied { .. }) && info.completed + 1 < info.steps {
            info.completed += 1;
            self.in_flight_effects.insert(effect_id, info);
            return (cmds, disposition, reason);
        }

        if self.active_press_effect == Some(effect_id) {
            match self.press_edge {
                PressEdgeState::Sending
                    if !info.is_hold
                        || info.completed == 0
                            && matches!(
                                outcome,
                                InputOutcome::Rejected { .. }
                                    | InputOutcome::UnsupportedForegroundPin { .. }
                                    | InputOutcome::CancelledBeforeSubmit
                            ) =>
                {
                    self.complete_press_clear()
                }
                PressEdgeState::Sending if !matches!(outcome, InputOutcome::Applied { .. }) => {
                    self.press_edge = PressEdgeState::Releasing;
                    cmds.push(OwnerCommand::EmergencyRelease);
                }
                _ => cmds.extend(self.handle(OwnerEvent::DownLanded { effect_id })),
            }
        }
        if let Some(target) = info.release_target
            && matches!(outcome, InputOutcome::Applied { .. })
            && self.active_press_effect == Some(target)
        {
            self.complete_release_transition();
        }

        if matches!(outcome, InputOutcome::WrongTarget { .. }) {
            self.fence_press_edge();
            self.retire_effects(&mut cmds);
            if !cmds.contains(&OwnerCommand::EmergencyRelease) {
                cmds.push(OwnerCommand::EmergencyRelease);
            }
            cmds.push(OwnerCommand::CancelRemoteRequests {
                reason: "wrong_target".into(),
            });
        }
        self.finish_effect(effect_id, disposition.clone(), &mut cmds);
        if (info.post_action == PostActionMode::Automatic || info.return_observation)
            && matches!(
                disposition,
                EffectDisposition::Applied | EffectDisposition::AppliedUnverified { .. }
            )
            && self.phase == SessionPhase::Open
            && self.gate == InputGate::Live
            && self.capture_barrier != CaptureBarrier::Pending
        {
            self.capture_barrier = CaptureBarrier::Pending;
            self.pending_capture_min_us = Some(self.last_mono_us);
            cmds.push(OwnerCommand::RequestCapture(CaptureRequest {
                min_acquired_at_us: self.pending_capture_min_us,
                ..CaptureRequest::current(None)
            }));
        }
        (cmds, disposition, reason)
    }

    /// Pure state transition handler enforcing session ownership, cancellation, and effect invariants.
    pub fn handle(&mut self, event: OwnerEvent) -> Vec<OwnerCommand> {
        let mut cmds = Vec::new();
        match event {
            OwnerEvent::SpeculativeDraft {
                source,
                draft_key,
                action,
            } => {
                if let Err(reject) = self
                    .check_phase_and_gate()
                    .and_then(|()| self.check_route_authority(source))
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject,
                    });
                    return cmds;
                }
                if draft_key.epoch != self.basis.epoch {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject: OwnerReject::StaleBasis,
                    });
                    return cmds;
                }
                if let Some(prev) = self.active_draft {
                    let newer = draft_key.utterance > prev.utterance
                        || (draft_key.utterance == prev.utterance
                            && draft_key.revision > prev.revision);
                    if !newer {
                        cmds.push(OwnerCommand::RejectProposal {
                            source,
                            request_id: None,
                            reject: OwnerReject::StaleBasis,
                        });
                        return cmds;
                    }
                }
                if let Err(reject) = action.validate() {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject,
                    });
                    return cmds;
                }
                self.reset_turn_for_new_proposal();
                self.active_draft = Some(draft_key);
                self.staged_draft_action = Some(action);
                self.proposal_stage = ProposalStage::Speculative;
            }
            OwnerEvent::PromoteDraft { source, draft_key } => {
                if let Err(reject) = self
                    .check_phase_and_gate()
                    .and_then(|()| self.check_route_authority(source))
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject,
                    });
                    return cmds;
                }
                if draft_key.epoch != self.basis.epoch
                    || self.proposal_stage != ProposalStage::Speculative
                    || self.active_draft != Some(draft_key)
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject: OwnerReject::StaleBasis,
                    });
                    return cmds;
                }
                let Some(action) = self.staged_draft_action.take() else {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject: OwnerReject::NotDispatchable,
                    });
                    return cmds;
                };
                let active_window = self
                    .timeline
                    .latest_observation()
                    .and_then(|o| o.active_window.clone());
                if !action.is_safety_release()
                    && let Err(reject) =
                        self.check_boundaries(active_window.as_ref(), None, Some(&action))
                {
                    self.active_draft = None;
                    self.proposal_stage = ProposalStage::Empty;
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject,
                    });
                    return cmds;
                }
                if self.mode == ExecutionMode::Run
                    && (action.is_hold() || action.is_drag())
                    && self.press_edge != PressEdgeState::Clear
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id: None,
                        reject: OwnerReject::ReservationBusy,
                    });
                    return cmds;
                }
                self.active_draft = None;
                self.proposal_stage = ProposalStage::Ready;
                self.dispatch_actions(
                    source,
                    [action],
                    false,
                    InFlightEffect::default(),
                    None,
                    &mut cmds,
                );
                self.proposal_stage = ProposalStage::Empty;
            }
            OwnerEvent::SubmitAction {
                source,
                basis,
                request_id,
                scope,
                payload_digest,
                action,
                post_action,
                return_observation,
                active_window,
                target_rect,
            } => {
                let request =
                    match self.admit(source, basis, request_id, scope, payload_digest, |owner| {
                        action.validate()?;
                        if action.is_safety_release() {
                            return Ok(());
                        }
                        owner.check_boundaries(active_window.as_ref(), target_rect, Some(&action))
                    }) {
                        Ok(request) => request,
                        Err(reply) => return reply,
                    };
                if self.mode == ExecutionMode::Run
                    && (action.is_hold() || action.is_drag())
                    && self.press_edge != PressEdgeState::Clear
                {
                    return vec![OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject: OwnerReject::ReservationBusy,
                    }];
                }
                if !action.is_safety_release() {
                    self.active_draft = None;
                    self.staged_draft_action = None;
                    self.proposal_stage = ProposalStage::Empty;
                }
                let info = InFlightEffect {
                    post_action,
                    return_observation,
                    ..Default::default()
                };
                self.dispatch_actions(source, [action], false, info, request, &mut cmds);
            }
            OwnerEvent::SubmitSequence {
                source,
                basis,
                request_id,
                scope,
                payload_digest,
                sequence,
                active_window,
            } => {
                let request =
                    match self.admit(source, basis, request_id, scope, payload_digest, |owner| {
                        sequence.validate(owner.foreground_pin)?;
                        owner.check_boundaries(active_window.as_ref(), None, None)?;
                        sequence
                            .steps
                            .iter()
                            .try_for_each(|s| owner.check_action_points_in_boundaries(s))
                    }) {
                        Ok(request) => request,
                        Err(reply) => return reply,
                    };
                if self.mode == ExecutionMode::Run
                    && self.press_edge != PressEdgeState::Clear
                    && sequence.steps.iter().any(|s| s.is_hold() || s.is_drag())
                {
                    return vec![OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject: OwnerReject::ReservationBusy,
                    }];
                }
                let info = InFlightEffect {
                    return_observation: sequence.foreground_pin,
                    ..Default::default()
                };
                self.dispatch_actions(
                    source,
                    sequence.steps,
                    sequence.foreground_pin,
                    info,
                    request,
                    &mut cmds,
                );
            }
            OwnerEvent::SubmitSemantic {
                source,
                basis,
                request_id,
                scope,
                payload_digest,
                semantic,
                active_window,
            } => {
                let request =
                    match self.admit(source, basis, request_id, scope, payload_digest, |owner| {
                        semantic.validate()?;
                        owner.check_boundaries(active_window.as_ref(), None, None)
                    }) {
                        Ok(request) => request,
                        Err(reply) => return reply,
                    };
                let effect_id = self.begin_effect();
                let mut info = InFlightEffect::default();
                if self.mode == ExecutionMode::Run {
                    info.steps = 1;
                    cmds.push(OwnerCommand::DispatchSemantic {
                        effect_id,
                        action: semantic,
                    });
                } else {
                    cmds.push(OwnerCommand::PreviewAction {
                        effect_id,
                        action: Action::Inspect {
                            target: Some(Target::Query(semantic.target)),
                        },
                    });
                }
                self.track_effect(effect_id, info, request, &mut cmds);
            }
            OwnerEvent::DownLanded { effect_id } => {
                if self.active_press_effect == Some(effect_id) {
                    match (self.gate, self.press_edge) {
                        (InputGate::Live, PressEdgeState::Sending) => {
                            self.press_edge = PressEdgeState::Held;
                        }
                        (_, PressEdgeState::Crossing) => {
                            self.press_edge = PressEdgeState::BothUp;
                            cmds.push(OwnerCommand::EmergencyRelease);
                        }
                        (_, PressEdgeState::EarlyUp) => {
                            self.press_edge = PressEdgeState::Releasing;
                            cmds.push(OwnerCommand::EmergencyRelease);
                        }
                        _ => {}
                    }
                }
            }
            OwnerEvent::DownNotSent { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.gate == InputGate::Live
                    && self.press_edge == PressEdgeState::Sending
                {
                    self.complete_press_clear();
                }
            }
            OwnerEvent::DownUncertain { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.gate == InputGate::Live
                    && self.press_edge == PressEdgeState::Sending
                {
                    self.press_edge = PressEdgeState::Releasing;
                    cmds.push(OwnerCommand::EmergencyRelease);
                }
            }
            OwnerEvent::DownReplyLost { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.gate == InputGate::Live
                    && self.press_edge == PressEdgeState::Sending
                {
                    self.press_edge = PressEdgeState::Crossing;
                    cmds.push(OwnerCommand::EmergencyRelease);
                }
            }
            OwnerEvent::UpReturnedFirst { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.press_edge == PressEdgeState::Crossing
                {
                    self.press_edge = PressEdgeState::EarlyUp;
                }
            }
            OwnerEvent::OriginalReturned { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.press_edge == PressEdgeState::BothUp
                {
                    self.press_edge = PressEdgeState::Releasing;
                }
            }
            OwnerEvent::CompensationSucceeded { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.press_edge == PressEdgeState::BothUp
                {
                    self.press_edge = PressEdgeState::Draining;
                }
            }
            OwnerEvent::FinalUpSucceeded { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.press_edge == PressEdgeState::Releasing
                {
                    self.complete_press_clear();
                }
            }
            OwnerEvent::DrainOriginal { effect_id } => {
                if self.active_press_effect == Some(effect_id)
                    && self.press_edge == PressEdgeState::Draining
                {
                    self.complete_press_clear();
                }
            }
            OwnerEvent::PhysicalTakeover { mono_us, source } => {
                self.last_mono_us = self.last_mono_us.max(mono_us);
                if self.phase != SessionPhase::Closed {
                    self.phase = SessionPhase::Paused;
                }
                self.retire_effects(&mut cmds);
                self.fence_press_edge();
                cmds.push(OwnerCommand::EmergencyRelease);
                cmds.push(OwnerCommand::CancelRemoteRequests {
                    reason: format!("physical takeover via {source:?}"),
                });
            }
            OwnerEvent::EmergencyReleaseComplete(outcome) => {
                return self.settle_matched_emergency_release(self.active_press_effect, outcome);
            }
            OwnerEvent::RearmAuthority => {
                let reject = if self.press_edge != PressEdgeState::Clear || self.unresolved_release
                {
                    OwnerReject::Fenced
                } else if self.phase == SessionPhase::Closed {
                    OwnerReject::ClosedSession
                } else {
                    self.gate = InputGate::Live;
                    if self.phase == SessionPhase::Paused {
                        self.phase = SessionPhase::Open;
                    }
                    if self.turn_outcome == TurnOutcome::Interrupted {
                        self.effect_stage = EffectStage::Fresh;
                        self.turn_outcome = TurnOutcome::Open;
                    }
                    return cmds;
                };
                cmds.push(OwnerCommand::RejectProposal {
                    source: ProposalSource::Cli,
                    request_id: None,
                    reject,
                });
            }
            OwnerEvent::InputSettled { effect_id, outcome } => {
                return self.settle_input(effect_id, outcome).0;
            }
            OwnerEvent::ResponseAnswered {
                turn_id,
                pure_reply,
            } => {
                if self.turn_outcome == TurnOutcome::Interrupted {
                    return cmds;
                }
                if self.turn_outcome == TurnOutcome::Answered
                    && self.last_answered_turn == Some(turn_id)
                {
                    return cmds;
                }
                if pure_reply {
                    if self.effect_stage == EffectStage::Fresh
                        && self.turn_outcome == TurnOutcome::Open
                    {
                        self.turn_outcome = TurnOutcome::Answered;
                        self.last_answered_turn = Some(turn_id);
                    }
                } else {
                    match (self.effect_stage, self.turn_outcome) {
                        (EffectStage::Sent, TurnOutcome::Open) => {
                            self.turn_outcome = TurnOutcome::FinalPending;
                            self.last_answered_turn = Some(turn_id);
                        }
                        (EffectStage::Resolved, TurnOutcome::Open) => {
                            self.turn_outcome = TurnOutcome::Answered;
                            self.last_answered_turn = Some(turn_id);
                        }
                        _ => {}
                    }
                }
            }
            OwnerEvent::DelegateToBrain { task_id } => {
                if self.phase != SessionPhase::Open || self.gate == InputGate::Fenced {
                    cmds.push(OwnerCommand::RejectProposal {
                        source: ProposalSource::Brain,
                        request_id: None,
                        reject: if self.phase == SessionPhase::Closed {
                            OwnerReject::ClosedSession
                        } else {
                            OwnerReject::Fenced
                        },
                    });
                    return cmds;
                }
                if let Some(existing) = self.active_brain_task
                    && existing != task_id
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source: ProposalSource::Brain,
                        request_id: None,
                        reject: OwnerReject::ReservationBusy,
                    });
                    return cmds;
                }
                self.active_brain_task = Some(task_id);
                if matches!(self.topology, Topology::Hybrid { .. }) {
                    if self.in_flight_effects.is_empty() {
                        if self.active_route != ActiveRoute::Brain {
                            self.active_route = ActiveRoute::Brain;
                            cmds.push(OwnerCommand::SwitchActiveRoute(ActiveRoute::Brain));
                        }
                    } else {
                        self.pending_route_switch = Some(ActiveRoute::Brain);
                    }
                }
            }
            OwnerEvent::BrainTaskFinished { task_id } => {
                if self.active_brain_task == Some(task_id) {
                    self.active_brain_task = None;
                    if matches!(self.topology, Topology::Hybrid { .. }) {
                        if self.in_flight_effects.is_empty() {
                            if self.active_route != ActiveRoute::Duplex {
                                self.active_route = ActiveRoute::Duplex;
                                cmds.push(OwnerCommand::SwitchActiveRoute(ActiveRoute::Duplex));
                            }
                        } else {
                            self.pending_route_switch = Some(ActiveRoute::Duplex);
                        }
                    }
                }
            }
            OwnerEvent::DeciderAdvice { .. } => {}
            OwnerEvent::AuxiliaryStatus(health) => {
                self.auxiliary_health = health;
            }
            OwnerEvent::ObservationArrived {
                mut observation,
                target_invalidated,
            } => {
                self.last_mono_us = self.last_mono_us.max(observation.acquired.mono_us);
                self.latest_observation_private = self
                    .boundaries
                    .is_window_private(observation.active_window.as_ref());
                if self.latest_observation_private {
                    self.boundaries.mask_observation(&mut observation);
                }

                if self.capture_barrier == CaptureBarrier::Pending {
                    let min_us = self.pending_capture_min_us.unwrap_or(0);
                    if observation.acquired.mono_us >= min_us {
                        self.capture_barrier = CaptureBarrier::Served;
                        self.pending_capture_min_us = None;
                    } else {
                        self.capture_barrier = CaptureBarrier::Failed;
                        self.pending_capture_min_us = None;
                    }
                }

                if target_invalidated {
                    self.basis.observation_gen = self.basis.observation_gen.saturating_add(1);
                }

                let app_id = observation
                    .active_window
                    .as_ref()
                    .and_then(|w| w.app_id.clone());
                let ev = TimelineEventKind::Observation {
                    observation_id: observation.id,
                    dhash: observation.dhash,
                    app_id,
                };
                let span = TimeSpan::new(
                    observation.acquired.mono_us,
                    observation
                        .acquired
                        .bracket_end_us
                        .unwrap_or(observation.acquired.mono_us),
                );
                self.timeline.latest_observation = Some(observation);
                self.timeline.push(span, ev.clone());
                cmds.push(OwnerCommand::RecordTimeline(ev));
            }
            OwnerEvent::CaptureFailed { .. } => {
                if self.capture_barrier == CaptureBarrier::Pending {
                    self.capture_barrier = CaptureBarrier::Failed;
                    self.pending_capture_min_us = None;
                }
            }
            OwnerEvent::AudioDetected {
                origin,
                text,
                mono_us,
            } => {
                self.last_mono_us = self.last_mono_us.max(mono_us);
                self.last_audio_origin = origin;
                let ev = TimelineEventKind::Audio {
                    origin,
                    transcript: text,
                    sample_count: 0,
                };
                self.timeline.push(TimeSpan::instant(mono_us), ev.clone());
                cmds.push(OwnerCommand::RecordTimeline(ev));

                if origin == AudioOrigin::Operator && self.playback_active {
                    self.playback_active = false;
                    cmds.push(OwnerCommand::HaltPlayback { mono_us });
                }
            }
            OwnerEvent::PlaybackUpdated(fact) => {
                self.last_mono_us = self.last_mono_us.max(fact.span.end_mono_us);
                self.playback_active = !fact.interrupted;
                self.timeline.record_playback(fact.clone());
                cmds.push(OwnerCommand::RecordTimeline(TimelineEventKind::Playback(
                    fact,
                )));
            }
            OwnerEvent::UpdateBoundaries(boundaries) => {
                self.boundaries = boundaries;
                if let Some(obs) = self.timeline.latest_observation.as_mut() {
                    // A title-only match was already scrubbed. Keep it protected
                    // until a fresh observation can establish attribution.
                    self.latest_observation_private = !self.boundaries.private_apps.is_empty()
                        && (self.latest_observation_private
                            || self
                                .boundaries
                                .is_window_private(obs.active_window.as_ref()));
                    self.boundaries.mask_observation(obs);
                }
            }
            OwnerEvent::SetExecutionMode(mode) => {
                self.mode = mode;
            }
            OwnerEvent::VoiceStopRequested { origin, mono_us } => {
                self.last_mono_us = self.last_mono_us.max(mono_us);
                if !origin.has_command_authority() {
                    cmds.push(OwnerCommand::RejectProposal {
                        source: ProposalSource::Duplex,
                        request_id: None,
                        reject: OwnerReject::NotOperatorAudio,
                    });
                    return cmds;
                }
                self.last_audio_origin = AudioOrigin::None;
                self.stop_active_work(mono_us, "voice stop requested by operator", &mut cmds);
            }
            OwnerEvent::SessionStop => {
                let mono_us = self.last_mono_us;
                self.stop_active_work(mono_us, "session stop", &mut cmds);
            }
            OwnerEvent::SessionResumeCheck => {
                if self.phase != SessionPhase::Open
                    || self.gate != InputGate::Live
                    || self.press_edge != PressEdgeState::Clear
                {
                    let reason = if self.phase == SessionPhase::Closed {
                        "session is closed"
                    } else if self.gate == InputGate::Fenced {
                        "physical authority is fenced pending release/rearm"
                    } else if self.phase == SessionPhase::Paused {
                        "session is paused after physical takeover"
                    } else {
                        "native press edge is still draining"
                    };
                    cmds.push(OwnerCommand::ResumeBlocked {
                        reason: reason.to_string(),
                    });
                }
            }
            OwnerEvent::CloseSession => {
                self.phase = SessionPhase::Closed;
                self.retire_effects(&mut cmds);
                self.playback_active = false;
                self.fence_press_edge();
                cmds.push(OwnerCommand::EmergencyRelease);
                cmds.push(OwnerCommand::CancelRemoteRequests {
                    reason: "session closed".to_string(),
                });
                cmds.push(OwnerCommand::SessionClosed);
            }
        }
        cmds
    }

    fn retire_effects(&mut self, cmds: &mut Vec<OwnerCommand>) {
        self.basis.epoch = self.basis.epoch.saturating_add(1);
        self.basis.observation_gen = self.basis.observation_gen.saturating_add(1);
        self.active_draft = None;
        self.staged_draft_action = None;
        self.proposal_stage = ProposalStage::Empty;
        self.active_brain_task = None;
        self.pending_route_switch = None;
        if self.turn_outcome != TurnOutcome::Answered {
            self.turn_outcome = TurnOutcome::Interrupted;
        }
        if self.capture_barrier == CaptureBarrier::Pending {
            self.capture_barrier = CaptureBarrier::Failed;
            self.pending_capture_min_us = None;
        }
        // An outstanding dispatch may already have reached the device. Publish
        // the frozen receipt before rearm, even if the native reply never comes.
        let cut = InputOutcome::Uncertain {
            reason: "uncertain".into(),
        };
        for (id, info) in std::mem::take(&mut self.in_flight_effects) {
            self.finish_effect(
                id,
                EffectDisposition::after_prefix(&cut, info.completed).0,
                cmds,
            );
        }
    }

    fn stop_active_work(&mut self, mono_us: u64, reason: &str, cmds: &mut Vec<OwnerCommand>) {
        if self.phase == SessionPhase::Closed {
            cmds.push(OwnerCommand::RejectProposal {
                source: ProposalSource::Cli,
                request_id: None,
                reject: OwnerReject::ClosedSession,
            });
            return;
        }
        self.retire_effects(cmds);
        if self.playback_active {
            self.playback_active = false;
            cmds.push(OwnerCommand::HaltPlayback { mono_us });
        }
        if self.press_edge != PressEdgeState::Clear {
            self.fence_press_edge();
            cmds.push(OwnerCommand::EmergencyRelease);
        } else if self.phase == SessionPhase::Paused && self.gate == InputGate::Live {
            self.phase = SessionPhase::Open;
        }
        cmds.push(OwnerCommand::CancelRemoteRequests {
            reason: reason.to_string(),
        });
    }
}

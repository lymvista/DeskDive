use crate::action::{
    Action, ActionSequence, ExecutionMode, HoldInputs, OverlayShape, PostActionMode,
    SemanticAction, Target,
};
use crate::boundaries::{
    ActiveWindowInfo, NormalizedPoint, NormalizedRect, UserBoundaries, WindowPrivacy,
};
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
use std::collections::HashMap;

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

#[derive(Clone, Debug)]
struct InFlightEffect {
    post_action: PostActionMode,
    return_observation: bool,
    is_hold: bool,
    is_drag: bool,
    release_target: Option<LogicalEffectId>,
    remaining_steps: usize,
}

struct DispatchActionArgs {
    source: ProposalSource,
    action: Action,
    post_action: PostActionMode,
    return_observation: bool,
    request_id: Option<RequestId>,
    eff_scope: Option<RequestScope>,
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
    in_flight_effects: HashMap<LogicalEffectId, InFlightEffect>,
    pending_route_switch: Option<ActiveRoute>,
    playback_active: bool,
    last_decider_advice: Option<(u64, bool)>,
    pending_capture_min_us: Option<u64>,
    last_mono_us: u64,
    last_answered_turn: Option<u64>,
    native_wayland: bool,
    latest_observation_privacy: WindowPrivacy,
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
            in_flight_effects: HashMap::new(),
            pending_route_switch: None,
            playback_active: false,
            last_decider_advice: None,
            pending_capture_min_us: None,
            last_mono_us: 0,
            last_answered_turn: None,
            native_wayland: false,
            latest_observation_privacy: WindowPrivacy::Allowed,
        }
    }

    pub fn set_native_wayland(&mut self, native_wayland: bool) {
        self.native_wayland = native_wayland;
    }

    pub fn native_wayland(&self) -> bool {
        self.native_wayland
    }

    pub fn last_decider_advice(&self) -> Option<(u64, bool)> {
        self.last_decider_advice
    }

    fn alloc_effect_id(&mut self) -> LogicalEffectId {
        let id = LogicalEffectId(self.next_effect_id);
        self.next_effect_id = self.next_effect_id.saturating_add(1);
        id
    }

    fn default_scope(source: ProposalSource, epoch: u64) -> RequestScope {
        let client_id = match source {
            ProposalSource::Duplex => "duplex",
            ProposalSource::Brain => "brain",
            ProposalSource::Actor => "actor",
            ProposalSource::Mcp => "mcp",
            ProposalSource::Cli => "cli",
        };
        RequestScope {
            instance_id: "local".to_string(),
            session_id: "default".to_string(),
            client_id: client_id.to_string(),
            turn_id: epoch,
        }
    }

    fn check_idempotency(
        &self,
        source: ProposalSource,
        request_id: Option<RequestId>,
        scope: Option<&RequestScope>,
        payload_digest: &str,
        cmds: &mut Vec<OwnerCommand>,
    ) -> Option<RequestScope> {
        let req_id = request_id?;
        let eff_scope = scope
            .cloned()
            .unwrap_or_else(|| Self::default_scope(source, self.basis.epoch));
        match self.idempotency.lookup(&eff_scope, req_id, payload_digest) {
            RequestLookup::Fresh => Some(eff_scope),
            RequestLookup::Replay(state) => {
                cmds.push(OwnerCommand::SettleRequest {
                    request_id: req_id,
                    state,
                });
                None
            }
            RequestLookup::Conflict {
                expected_digest,
                actual_digest,
            } => {
                cmds.push(OwnerCommand::RejectProposal {
                    source,
                    request_id: Some(req_id),
                    reject: OwnerReject::IdempotencyConflict(format!(
                        "expected {expected_digest}, got {actual_digest}"
                    )),
                });
                None
            }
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
            SessionPhase::Closed => return Err(OwnerReject::ClosedSession),
            SessionPhase::Paused => return Err(OwnerReject::PausedSession),
            SessionPhase::Open => {}
        }
        if self.gate == InputGate::Fenced {
            return Err(OwnerReject::Fenced);
        }
        Ok(())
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
        let latest_app = self
            .timeline
            .latest_observation
            .as_ref()
            .and_then(|o| o.active_window.as_ref())
            .and_then(|w| w.app_id.as_deref())
            .filter(|a| !a.trim().is_empty());
        let current_app = active_window
            .and_then(|w| w.app_id.as_deref())
            .filter(|a| !a.trim().is_empty());
        let matches_latest = match (current_app, latest_app) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (None, _) => true,
            _ => false,
        };
        let current_privacy = self.boundaries.window_privacy(active_window);
        let latest_privacy = if !self.boundaries.private_apps.is_empty() && matches_latest {
            self.latest_observation_privacy
        } else {
            WindowPrivacy::Allowed
        };
        match (current_privacy, latest_privacy) {
            (WindowPrivacy::Restricted, _) | (_, WindowPrivacy::Restricted) => {
                return Err(OwnerReject::BoundaryBlocked(
                    "active window is restricted by private_apps".to_string(),
                ));
            }
            (WindowPrivacy::Unverified, _) | (_, WindowPrivacy::Unverified) => {
                return Err(OwnerReject::BoundaryBlocked(
                    "active window identity could not be verified while private_apps is configured"
                        .to_string(),
                ));
            }
            (WindowPrivacy::Allowed, WindowPrivacy::Allowed) => {}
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

    fn is_native_wayland(&self, active_window: Option<&ActiveWindowInfo>) -> bool {
        if self.native_wayland {
            return true;
        }
        active_window
            .and_then(|w| w.surface_id.as_deref())
            .is_some_and(|s| s.eq_ignore_ascii_case("wayland") || s.starts_with("wayland:"))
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

    fn current_transform(&self) -> Option<crate::timeline::ViewportTransform> {
        self.timeline
            .latest_observation
            .as_ref()
            .map(|o| o.transform.clone())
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
        if self.active_press_effect != expected_press {
            return Vec::new();
        }
        self.handle(OwnerEvent::EmergencyReleaseComplete(outcome))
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

    fn dispatch_single_action(&mut self, args: DispatchActionArgs, cmds: &mut Vec<OwnerCommand>) {
        let DispatchActionArgs {
            source,
            action,
            post_action,
            return_observation,
            request_id,
            eff_scope,
            payload_digest,
        } = args;
        self.reset_turn_for_new_proposal();
        let effect_id = self.alloc_effect_id();
        self.basis.observation_gen = self.basis.observation_gen.saturating_add(1);

        let proposed_event = TimelineEventKind::ActionProposed {
            effect_id,
            source,
            action: action.clone(),
        };
        self.timeline
            .push(TimeSpan::instant(self.last_mono_us), proposed_event.clone());
        cmds.push(OwnerCommand::RecordTimeline(proposed_event));

        match self.mode {
            ExecutionMode::Run => {
                if action.is_safety_release() {
                    match self.press_edge {
                        PressEdgeState::Sending => self.press_edge = PressEdgeState::Crossing,
                        PressEdgeState::Held => self.press_edge = PressEdgeState::Releasing,
                        _ => {}
                    }
                } else if action.is_hold() || action.is_drag() {
                    self.press_edge = PressEdgeState::Sending;
                    self.active_press_effect = Some(effect_id);
                }

                if let Action::Annotate { shapes } = action {
                    cmds.push(OwnerCommand::RenderOverlay { effect_id, shapes });
                    self.defer_overlay(effect_id, request_id, eff_scope, payload_digest, 1, cmds);
                } else {
                    self.effect_stage = EffectStage::Sent;
                    self.in_flight_effects.insert(
                        effect_id,
                        InFlightEffect {
                            post_action,
                            return_observation,
                            is_hold: action.is_hold(),
                            is_drag: action.is_drag(),
                            release_target: action
                                .is_safety_release()
                                .then_some(self.active_press_effect)
                                .flatten(),
                            remaining_steps: 1,
                        },
                    );
                    if let (Some(req_id), Some(scope)) = (request_id, eff_scope) {
                        let state = RequestState::Pending {
                            effect_id,
                            payload_digest,
                        };
                        self.idempotency.insert(scope, req_id, state.clone());
                        cmds.push(OwnerCommand::SettleRequest {
                            request_id: req_id,
                            state,
                        });
                    }
                    cmds.push(OwnerCommand::DispatchInput {
                        effect_id,
                        cmd: InputCommand {
                            effect_id,
                            action,
                            transform: self.current_transform(),
                            foreground_pin: false,
                        },
                    });
                }
            }
            ExecutionMode::Plan => {
                cmds.push(OwnerCommand::PreviewAction { effect_id, action });
                self.settle_immediate(
                    effect_id,
                    request_id,
                    eff_scope,
                    payload_digest,
                    EffectDisposition::Applied,
                    cmds,
                );
            }
            ExecutionMode::Guide => {
                let is_overlay = matches!(action, Action::Annotate { .. });
                if let Action::Annotate { shapes } = action {
                    cmds.push(OwnerCommand::RenderOverlay { effect_id, shapes });
                } else {
                    cmds.push(OwnerCommand::PreviewAction { effect_id, action });
                }
                if is_overlay {
                    self.defer_overlay(effect_id, request_id, eff_scope, payload_digest, 1, cmds);
                } else {
                    self.settle_immediate(
                        effect_id,
                        request_id,
                        eff_scope,
                        payload_digest,
                        EffectDisposition::Applied,
                        cmds,
                    );
                }
            }
        }
    }

    fn defer_overlay(
        &mut self,
        effect_id: LogicalEffectId,
        request_id: Option<RequestId>,
        eff_scope: Option<RequestScope>,
        payload_digest: String,
        remaining_steps: usize,
        cmds: &mut Vec<OwnerCommand>,
    ) {
        self.effect_stage = EffectStage::Sent;
        self.in_flight_effects.insert(
            effect_id,
            InFlightEffect {
                post_action: PostActionMode::ClientManaged,
                return_observation: false,
                is_hold: false,
                is_drag: false,
                release_target: None,
                remaining_steps,
            },
        );
        if let (Some(req_id), Some(scope)) = (request_id, eff_scope) {
            let state = RequestState::Pending {
                effect_id,
                payload_digest,
            };
            self.idempotency.insert(scope, req_id, state.clone());
            cmds.push(OwnerCommand::SettleRequest {
                request_id: req_id,
                state,
            });
        }
    }

    fn settle_immediate(
        &mut self,
        effect_id: LogicalEffectId,
        request_id: Option<RequestId>,
        eff_scope: Option<RequestScope>,
        payload_digest: String,
        disposition: EffectDisposition,
        cmds: &mut Vec<OwnerCommand>,
    ) {
        self.effect_stage = EffectStage::Resolved;
        self.timeline.blackboard.last_effect = Some(disposition.clone());
        let settled_event = TimelineEventKind::ActionSettled {
            effect_id,
            disposition: disposition.clone(),
        };
        self.timeline
            .push(TimeSpan::instant(self.last_mono_us), settled_event.clone());
        cmds.push(OwnerCommand::RecordTimeline(settled_event));
        if let (Some(req_id), Some(scope)) = (request_id, eff_scope) {
            let state = RequestState::Settled {
                effect_id,
                payload_digest,
                disposition,
                observation_id: self.timeline.latest_observation.as_ref().map(|o| o.id),
            };
            self.idempotency.insert(scope, req_id, state.clone());
            cmds.push(OwnerCommand::SettleRequest {
                request_id: req_id,
                state,
            });
        }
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
                    .latest_observation
                    .as_ref()
                    .and_then(|o| o.active_window.as_ref());
                if let Err(reject) = self.check_boundaries(active_window, None, Some(&action)) {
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
                let digest = format!(
                    "draft:{}:{}:{}",
                    draft_key.epoch, draft_key.utterance.0, draft_key.revision
                );
                self.dispatch_single_action(
                    DispatchActionArgs {
                        source,
                        action,
                        post_action: PostActionMode::Automatic,
                        return_observation: false,
                        request_id: None,
                        eff_scope: None,
                        payload_digest: digest,
                    },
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
                let eff_scope = if request_id.is_some() {
                    match self.check_idempotency(
                        source,
                        request_id,
                        scope.as_ref(),
                        &payload_digest,
                        &mut cmds,
                    ) {
                        Some(s) => Some(s),
                        None => return cmds,
                    }
                } else {
                    None
                };

                if action.is_safety_release() {
                    if self.phase == SessionPhase::Closed {
                        cmds.push(OwnerCommand::RejectProposal {
                            source,
                            request_id,
                            reject: OwnerReject::ClosedSession,
                        });
                        return cmds;
                    }
                    self.dispatch_single_action(
                        DispatchActionArgs {
                            source,
                            action,
                            post_action,
                            return_observation,
                            request_id,
                            eff_scope,
                            payload_digest,
                        },
                        &mut cmds,
                    );
                    return cmds;
                }

                if let Err(reject) = self
                    .check_phase_and_gate()
                    .and_then(|()| self.check_route_authority(source))
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject,
                    });
                    return cmds;
                }
                if basis != self.basis {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject: OwnerReject::StaleBasis,
                    });
                    return cmds;
                }
                if let Err(reject) = action.validate().and_then(|()| {
                    self.check_boundaries(active_window.as_ref(), target_rect, Some(&action))
                }) {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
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
                        request_id,
                        reject: OwnerReject::ReservationBusy,
                    });
                    return cmds;
                }

                self.active_draft = None;
                self.staged_draft_action = None;
                self.proposal_stage = ProposalStage::Empty;
                self.dispatch_single_action(
                    DispatchActionArgs {
                        source,
                        action,
                        post_action,
                        return_observation,
                        request_id,
                        eff_scope,
                        payload_digest,
                    },
                    &mut cmds,
                );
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
                let eff_scope = if request_id.is_some() {
                    match self.check_idempotency(
                        source,
                        request_id,
                        scope.as_ref(),
                        &payload_digest,
                        &mut cmds,
                    ) {
                        Some(s) => Some(s),
                        None => return cmds,
                    }
                } else {
                    None
                };

                if let Err(reject) = self
                    .check_phase_and_gate()
                    .and_then(|()| self.check_route_authority(source))
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject,
                    });
                    return cmds;
                }
                if basis != self.basis {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject: OwnerReject::StaleBasis,
                    });
                    return cmds;
                }
                let is_wayland = self.is_native_wayland(active_window.as_ref());
                if let Err(reject) = sequence.validate(is_wayland) {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject,
                    });
                    return cmds;
                }
                for step in &sequence.steps {
                    if let Err(reject) =
                        self.check_boundaries(active_window.as_ref(), None, Some(step))
                    {
                        cmds.push(OwnerCommand::RejectProposal {
                            source,
                            request_id,
                            reject,
                        });
                        return cmds;
                    }
                }
                let has_press = sequence.steps.iter().any(|s| s.is_hold() || s.is_drag());
                if self.mode == ExecutionMode::Run
                    && has_press
                    && self.press_edge != PressEdgeState::Clear
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject: OwnerReject::ReservationBusy,
                    });
                    return cmds;
                }

                self.reset_turn_for_new_proposal();
                let effect_id = self.alloc_effect_id();
                self.basis.observation_gen = self.basis.observation_gen.saturating_add(1);
                let transform = self.current_transform();

                for step in &sequence.steps {
                    let ev = TimelineEventKind::ActionProposed {
                        effect_id,
                        source,
                        action: step.clone(),
                    };
                    self.timeline
                        .push(TimeSpan::instant(self.last_mono_us), ev.clone());
                    cmds.push(OwnerCommand::RecordTimeline(ev));
                }

                match self.mode {
                    ExecutionMode::Run => {
                        if has_press {
                            self.press_edge = PressEdgeState::Sending;
                            self.active_press_effect = Some(effect_id);
                        }
                        let release_target = sequence
                            .steps
                            .last()
                            .is_some_and(Action::is_safety_release)
                            .then_some(self.active_press_effect)
                            .flatten();
                        self.effect_stage = EffectStage::Sent;
                        self.in_flight_effects.insert(
                            effect_id,
                            InFlightEffect {
                                post_action: if sequence
                                    .steps
                                    .iter()
                                    .all(|s| matches!(s, Action::Annotate { .. }))
                                {
                                    PostActionMode::ClientManaged
                                } else {
                                    PostActionMode::Automatic
                                },
                                return_observation: sequence.foreground_pin,
                                is_hold: sequence.steps.iter().any(Action::is_hold),
                                is_drag: sequence.steps.iter().any(Action::is_drag),
                                release_target,
                                remaining_steps: sequence.steps.len(),
                            },
                        );
                        if let (Some(req_id), Some(s)) = (request_id, eff_scope) {
                            let state = RequestState::Pending {
                                effect_id,
                                payload_digest,
                            };
                            self.idempotency.insert(s, req_id, state.clone());
                            cmds.push(OwnerCommand::SettleRequest {
                                request_id: req_id,
                                state,
                            });
                        }
                        for step in sequence.steps {
                            if let Action::Annotate { shapes } = step {
                                cmds.push(OwnerCommand::RenderOverlay { effect_id, shapes });
                            } else {
                                cmds.push(OwnerCommand::DispatchInput {
                                    effect_id,
                                    cmd: InputCommand {
                                        effect_id,
                                        action: step,
                                        transform: transform.clone(),
                                        foreground_pin: sequence.foreground_pin,
                                    },
                                });
                            }
                        }
                    }
                    ExecutionMode::Plan | ExecutionMode::Guide => {
                        let mut overlay_count = 0usize;
                        for step in sequence.steps {
                            if self.mode == ExecutionMode::Guide
                                && let Action::Annotate { shapes } = step
                            {
                                overlay_count += 1;
                                cmds.push(OwnerCommand::RenderOverlay { effect_id, shapes });
                            } else {
                                cmds.push(OwnerCommand::PreviewAction {
                                    effect_id,
                                    action: step,
                                });
                            }
                        }
                        if overlay_count > 0 {
                            self.defer_overlay(
                                effect_id,
                                request_id,
                                eff_scope,
                                payload_digest,
                                overlay_count,
                                &mut cmds,
                            );
                        } else {
                            self.settle_immediate(
                                effect_id,
                                request_id,
                                eff_scope,
                                payload_digest,
                                EffectDisposition::Applied,
                                &mut cmds,
                            );
                        }
                    }
                }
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
                let eff_scope = if request_id.is_some() {
                    match self.check_idempotency(
                        source,
                        request_id,
                        scope.as_ref(),
                        &payload_digest,
                        &mut cmds,
                    ) {
                        Some(s) => Some(s),
                        None => return cmds,
                    }
                } else {
                    None
                };

                if let Err(reject) = self
                    .check_phase_and_gate()
                    .and_then(|()| self.check_route_authority(source))
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject,
                    });
                    return cmds;
                }
                if basis != self.basis {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject: OwnerReject::StaleBasis,
                    });
                    return cmds;
                }
                if let Err(reject) = semantic
                    .validate()
                    .and_then(|()| self.check_boundaries(active_window.as_ref(), None, None))
                {
                    cmds.push(OwnerCommand::RejectProposal {
                        source,
                        request_id,
                        reject,
                    });
                    return cmds;
                }

                self.reset_turn_for_new_proposal();
                let effect_id = self.alloc_effect_id();
                self.basis.observation_gen = self.basis.observation_gen.saturating_add(1);

                match self.mode {
                    ExecutionMode::Run => {
                        self.effect_stage = EffectStage::Sent;
                        self.in_flight_effects.insert(
                            effect_id,
                            InFlightEffect {
                                post_action: PostActionMode::Automatic,
                                return_observation: false,
                                is_hold: false,
                                is_drag: false,
                                release_target: None,
                                remaining_steps: 1,
                            },
                        );
                        if let (Some(req_id), Some(s)) = (request_id, eff_scope) {
                            let state = RequestState::Pending {
                                effect_id,
                                payload_digest,
                            };
                            self.idempotency.insert(s, req_id, state.clone());
                            cmds.push(OwnerCommand::SettleRequest {
                                request_id: req_id,
                                state,
                            });
                        }
                        cmds.push(OwnerCommand::DispatchSemantic {
                            effect_id,
                            action: semantic,
                        });
                    }
                    ExecutionMode::Plan | ExecutionMode::Guide => {
                        cmds.push(OwnerCommand::PreviewAction {
                            effect_id,
                            action: Action::Inspect {
                                target: Some(Target::Query(semantic.target)),
                            },
                        });
                        self.settle_immediate(
                            effect_id,
                            request_id,
                            eff_scope,
                            payload_digest,
                            EffectDisposition::Applied,
                            &mut cmds,
                        );
                    }
                }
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
                }
                self.fence_press_edge();
                cmds.push(OwnerCommand::EmergencyRelease);
                cmds.push(OwnerCommand::CancelRemoteRequests {
                    reason: format!("physical takeover via {source:?}"),
                });
            }
            OwnerEvent::EmergencyReleaseComplete(outcome) => {
                if outcome.held_after == 0 && outcome.error.is_none() {
                    self.complete_release_transition();
                }
            }
            OwnerEvent::RearmAuthority => {
                if self.phase == SessionPhase::Closed {
                    cmds.push(OwnerCommand::RejectProposal {
                        source: ProposalSource::Cli,
                        request_id: None,
                        reject: OwnerReject::ClosedSession,
                    });
                } else if self.press_edge != PressEdgeState::Clear {
                    cmds.push(OwnerCommand::RejectProposal {
                        source: ProposalSource::Cli,
                        request_id: None,
                        reject: OwnerReject::Fenced,
                    });
                } else {
                    self.gate = InputGate::Live;
                    if self.phase == SessionPhase::Paused {
                        self.phase = SessionPhase::Open;
                    }
                    if self.turn_outcome == TurnOutcome::Interrupted {
                        self.effect_stage = EffectStage::Fresh;
                        self.turn_outcome = TurnOutcome::Open;
                    }
                }
            }
            OwnerEvent::InputSettled { effect_id, outcome } => {
                let Some(mut info) = self.in_flight_effects.remove(&effect_id) else {
                    return cmds;
                };
                if info.remaining_steps > 1 {
                    info.remaining_steps -= 1;
                    let is_err = matches!(
                        outcome,
                        InputOutcome::Partial { .. }
                            | InputOutcome::Uncertain { .. }
                            | InputOutcome::Rejected { .. }
                            | InputOutcome::UnsupportedWayland { .. }
                    );
                    if !is_err {
                        self.in_flight_effects.insert(effect_id, info);
                        return cmds;
                    }
                }

                let disposition = match &outcome {
                    InputOutcome::Applied { .. } => EffectDisposition::Applied,
                    InputOutcome::Partial { reason, .. } | InputOutcome::Uncertain { reason } => {
                        EffectDisposition::AppliedUnverified {
                            reason: reason.clone(),
                        }
                    }
                    InputOutcome::Rejected { reason }
                    | InputOutcome::UnsupportedWayland { reason } => EffectDisposition::Rejected {
                        reason: reason.clone(),
                    },
                };

                if self.active_press_effect == Some(effect_id) {
                    if info.is_hold {
                        match (self.gate, self.press_edge, &outcome) {
                            (
                                InputGate::Live,
                                PressEdgeState::Sending,
                                InputOutcome::Applied { .. },
                            ) => {
                                self.press_edge = PressEdgeState::Held;
                            }
                            (
                                InputGate::Live,
                                PressEdgeState::Sending,
                                InputOutcome::Rejected { .. }
                                | InputOutcome::UnsupportedWayland { .. },
                            ) => {
                                self.complete_press_clear();
                            }
                            (InputGate::Live, PressEdgeState::Sending, _) => {
                                self.press_edge = PressEdgeState::Releasing;
                                cmds.push(OwnerCommand::EmergencyRelease);
                            }
                            (_, PressEdgeState::Crossing, _) => {
                                self.press_edge = PressEdgeState::BothUp;
                                cmds.push(OwnerCommand::EmergencyRelease);
                            }
                            (_, PressEdgeState::EarlyUp, _) => {
                                self.press_edge = PressEdgeState::Releasing;
                                cmds.push(OwnerCommand::EmergencyRelease);
                            }
                            _ => {}
                        }
                    } else if info.is_drag {
                        match self.press_edge {
                            PressEdgeState::Sending => self.complete_press_clear(),
                            PressEdgeState::Crossing => {
                                self.press_edge = PressEdgeState::BothUp;
                                cmds.push(OwnerCommand::EmergencyRelease);
                            }
                            PressEdgeState::EarlyUp => {
                                self.press_edge = PressEdgeState::Releasing;
                                cmds.push(OwnerCommand::EmergencyRelease);
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(target_press) = info.release_target
                    && matches!(outcome, InputOutcome::Applied { .. })
                    && self.active_press_effect == Some(target_press)
                {
                    self.complete_release_transition();
                }

                let obs_id = self.timeline.latest_observation.as_ref().map(|o| o.id);
                if let Some((req_id, state)) =
                    self.idempotency
                        .update_by_effect(effect_id, disposition.clone(), obs_id)
                {
                    cmds.push(OwnerCommand::SettleRequest {
                        request_id: req_id,
                        state,
                    });
                }

                self.timeline.blackboard.last_effect = Some(disposition.clone());
                let settled_ev = TimelineEventKind::ActionSettled {
                    effect_id,
                    disposition,
                };
                self.timeline
                    .push(TimeSpan::instant(self.last_mono_us), settled_ev.clone());
                cmds.push(OwnerCommand::RecordTimeline(settled_ev));

                if self.turn_outcome != TurnOutcome::Interrupted
                    && self.in_flight_effects.is_empty()
                {
                    self.effect_stage = EffectStage::Resolved;
                    if self.turn_outcome == TurnOutcome::FinalPending {
                        self.turn_outcome = TurnOutcome::Answered;
                    }
                }

                self.maybe_flush_route_switch(&mut cmds);

                if (info.post_action == PostActionMode::Automatic || info.return_observation)
                    && self.phase == SessionPhase::Open
                    && self.gate == InputGate::Live
                    && self.capture_barrier != CaptureBarrier::Pending
                {
                    self.capture_barrier = CaptureBarrier::Pending;
                    self.pending_capture_min_us = Some(self.last_mono_us);
                    cmds.push(OwnerCommand::RequestCapture(CaptureRequest {
                        monitor_id: None,
                        roi: None,
                        max_size: None,
                        min_acquired_at_us: Some(self.last_mono_us),
                        include_image: true,
                    }));
                }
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
            OwnerEvent::DeciderAdvice { revision, allow } => {
                let current_rev = self.active_draft.map(|d| d.revision);
                if current_rev == Some(revision) || revision == self.basis.observation_gen {
                    self.last_decider_advice = Some((revision, allow));
                }
            }
            OwnerEvent::AuxiliaryStatus(health) => {
                self.auxiliary_health = health;
            }
            OwnerEvent::ObservationArrived {
                mut observation,
                target_invalidated,
            } => {
                self.last_mono_us = self.last_mono_us.max(observation.acquired.mono_us);
                let privacy = self
                    .boundaries
                    .window_privacy(observation.active_window.as_ref());
                self.latest_observation_privacy = privacy;
                if privacy != WindowPrivacy::Allowed {
                    observation.encoded = None;
                    if let Some(ref mut win) = observation.active_window {
                        win.title = None;
                    }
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
                self.latest_observation_privacy = self
                    .timeline
                    .latest_observation
                    .as_ref()
                    .map_or(WindowPrivacy::Allowed, |o| {
                        self.boundaries.window_privacy(o.active_window.as_ref())
                    });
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
                self.active_draft = None;
                self.staged_draft_action = None;
                self.proposal_stage = ProposalStage::Empty;
                self.active_brain_task = None;
                self.pending_route_switch = None;
                self.playback_active = false;
                if self.capture_barrier == CaptureBarrier::Pending {
                    self.capture_barrier = CaptureBarrier::Failed;
                    self.pending_capture_min_us = None;
                }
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

    fn stop_active_work(&mut self, mono_us: u64, reason: &str, cmds: &mut Vec<OwnerCommand>) {
        if self.phase == SessionPhase::Closed {
            cmds.push(OwnerCommand::RejectProposal {
                source: ProposalSource::Cli,
                request_id: None,
                reject: OwnerReject::ClosedSession,
            });
            return;
        }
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

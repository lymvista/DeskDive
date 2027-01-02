use crate::Desktop;
use deskdive_core::{
    Action, CaptureRequest, EffectDisposition, InputCommand, InputOutcome, LogicalEffectId,
    OverlayShape, Owner, OwnerCommand, OwnerEvent, OwnerReject, PressEdgeState, SemanticAction,
    TimelineEventKind,
};
use std::collections::VecDeque;

/// Hosts schedule I/O. Only the Owner decides which effects and follow-ups to run.
pub enum ExecStep {
    Inject(InputCommand),
    Semantic(SemanticAction),
    Overlay(Vec<OverlayShape>),
    Preview(Action),
    Capture(CaptureRequest),
    Release(Option<LogicalEffectId>),
    Cancel,
    Halt,
    Record(TimelineEventKind),
    Reject(OwnerReject),
}

pub struct OwnerFlow {
    pending: VecDeque<OwnerCommand>,
    pub(crate) epoch: u64,
    press: Option<LogicalEffectId>,
    pub effect_id: Option<LogicalEffectId>,
    pub disposition: EffectDisposition,
    pub reason: Option<String>,
    pub interrupted: bool,
}

impl OwnerFlow {
    pub fn plan(cmds: Vec<OwnerCommand>, epoch: u64, owner: &Owner) -> Self {
        Self {
            pending: cmds.into(),
            epoch,
            press: owner.active_press_effect(),
            effect_id: None,
            disposition: EffectDisposition::Applied,
            reason: None,
            interrupted: false,
        }
    }

    pub fn stale(&self, owner: &Owner, stopped: bool) -> bool {
        owner.action_stale_reason(self.epoch, stopped).is_some()
    }

    pub fn semantic_outcome(desktop: &Desktop, action: &SemanticAction) -> InputOutcome {
        desktop.execute_semantic(action)
    }

    pub fn settle(
        &mut self,
        owner: &mut Owner,
        step: &ExecStep,
        mut outcome: InputOutcome,
        stopped: bool,
    ) {
        let effect_id = self.effect_id.expect("dispatch has an effect id");
        self.interrupted = self.stale(owner, stopped);
        if self.interrupted
            && matches!(outcome, InputOutcome::Applied { .. })
            && !matches!(step, ExecStep::Inject(cmd) if cmd.action.is_safety_release())
        {
            outcome = InputOutcome::Uncertain {
                reason: "interrupted by takeover or stop".into(),
            };
        }
        let (mut cmds, disposition, reason) = owner.settle_input(effect_id, outcome);
        // A block may have more work after DOWN. Publish the edge now so expiry
        // and takeover can both account for it while the batch is outstanding.
        if matches!(step, ExecStep::Inject(cmd) if cmd.action.is_hold())
            && disposition == EffectDisposition::Applied
            && owner.press_edge == PressEdgeState::Sending
        {
            cmds.extend(owner.handle(OwnerEvent::DownLanded { effect_id }));
        }
        self.press = owner.active_press_effect();
        self.disposition = disposition;
        self.reason = reason;
        for cmd in cmds.into_iter().rev() {
            self.pending.push_front(cmd);
        }
    }
}

impl Iterator for OwnerFlow {
    type Item = ExecStep;

    fn next(&mut self) -> Option<ExecStep> {
        use OwnerCommand::*;
        while let Some(cmd) = self.pending.pop_front() {
            let (id, step) = match cmd {
                DispatchInput { effect_id, cmd } => (effect_id, ExecStep::Inject(cmd)),
                DispatchSemantic { effect_id, action } => (effect_id, ExecStep::Semantic(action)),
                RenderOverlay { effect_id, shapes } => (effect_id, ExecStep::Overlay(shapes)),
                PreviewAction { effect_id, action } => (effect_id, ExecStep::Preview(action)),
                EmergencyRelease => return Some(ExecStep::Release(self.press)),
                RequestCapture(req) => return Some(ExecStep::Capture(req)),
                CancelRemoteRequests { .. } => return Some(ExecStep::Cancel),
                HaltPlayback { .. } => return Some(ExecStep::Halt),
                RecordTimeline(kind) => return Some(ExecStep::Record(kind)),
                RejectProposal { reject, .. } => {
                    let reason = reject.to_string();
                    self.reason = Some(reason.clone());
                    self.disposition = EffectDisposition::Rejected { reason };
                    return Some(ExecStep::Reject(reject));
                }
                // Reflected in the Owner's request table, route and session state.
                SettleRequest { .. }
                | SwitchActiveRoute(_)
                | SessionClosed
                | ResumeBlocked { .. } => continue,
            };
            // Suppress dependent dispatches only. Always drain safety and capture commands.
            if self.reason.is_none() && !self.interrupted {
                self.effect_id = Some(id);
                if matches!(step, ExecStep::Preview(_)) {
                    self.disposition = EffectDisposition::Planned;
                }
                return Some(step);
            }
        }
        None
    }
}

//! Bounded proposals. Each elementary step still needs its own admission decision.

use std::{ops::ControlFlow, sync::Arc, time::Duration};
use tokio::time::Instant;

use serde::{Deserialize, Serialize};

use super::{Action, ControlError, ControlValidation, Reason, ResultMsg, SessionState};
use crate::{desktop::MouseButton, models::Target, overlay::PreviewGeometry};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<ActionBlockStep>")]
pub struct ActionBlock(Vec<ActionBlockStep>);

pub const MAX_WORKFLOW_STEPS: usize = 12;
pub const MAX_WORKFLOW_IMAGES: usize = 4;
pub const MAX_WORKFLOW_CHECKPOINTS: usize = MAX_WORKFLOW_IMAGES - 1;
pub const MAX_WORKFLOW_JPEG_BYTES: usize = 786_432;
pub const WORKFLOW_ENCODE_TIMEOUT: Duration = Duration::from_millis(100);
pub const MAX_WORKFLOW_BYTES: usize = 16_384;
pub const MAX_WORKFLOW_WAIT_MS: u64 = 1_000;
pub const MAX_WORKFLOW_TOTAL_WAIT_MS: u64 = 2_000;
pub const MAX_WORKFLOW_TEXT_SCALARS: usize = 256;
pub const MAX_WORKFLOW_CHORD_KEYS: usize = 8;
pub const MAX_WORKFLOW_CLICK_COUNT: u8 = 3;
pub const WORKFLOW_DEADLINE_SECS: u64 = 12;

pub type WorkflowStep = ActionBlockStep;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub steps: Vec<WorkflowStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkpoints: Vec<u8>,
}

impl ActionBlock {
    pub const MAX_STEPS: usize = 3;

    pub fn new(steps: Vec<ActionBlockStep>) -> Result<Self, ControlError> {
        let block = Self(steps);
        ControlValidation::action_block(&block)?;
        Ok(block)
    }

    pub fn steps(&self) -> &[ActionBlockStep] {
        &self.0
    }

    pub fn into_steps(self) -> Vec<ActionBlockStep> {
        self.0
    }
}

impl TryFrom<Vec<ActionBlockStep>> for ActionBlock {
    type Error = ControlError;

    fn try_from(steps: Vec<ActionBlockStep>) -> Result<Self, Self::Error> {
        Self::new(steps)
    }
}

fn default_mouse_button() -> MouseButton {
    MouseButton::Left
}

fn default_click_count() -> u8 {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ActionBlockStep {
    Move {
        target: Target,
    },
    Click {
        target: Target,
        #[serde(default = "default_mouse_button")]
        button: MouseButton,
        #[serde(default = "default_click_count")]
        count: u8,
    },
    TypeText {
        text: String,
    },
    PressKey {
        chord: Vec<String>,
    },
    Scroll {
        target: Target,
        delta: i32,
    },
    Wait {
        ms: u64,
    },
}

impl From<ActionBlockStep> for Action {
    fn from(step: ActionBlockStep) -> Self {
        match step {
            ActionBlockStep::Move { target } => Self::Move { target },
            ActionBlockStep::Click {
                target,
                button,
                count,
            } => Self::Click {
                target,
                button,
                count,
            },
            ActionBlockStep::TypeText { text } => Self::Text(text),
            ActionBlockStep::PressKey { chord } => Self::Key { chord },
            ActionBlockStep::Scroll { target, delta } => Self::Scroll { target, delta },
            ActionBlockStep::Wait { ms } => Self::Wait(Duration::from_millis(ms)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum BlockOutcome {
    Planned {
        planned_steps: usize,
    },
    Completed {
        completed_steps: usize,
    },
    Aborted {
        completed_steps: usize,
        planned_steps: usize,
        state: SessionState,
        reason: Reason,
    },
}

/// Immutable desktop evidence from the client's delivered source. Later
/// captures can refresh individual step pins, never the workflow's scope.
pub(super) struct WorkflowScope {
    pub deadline: Instant,
    pub binding: super::SurfaceBindingRef,
    pub topology: u64,
    pub layout: u64,
    pub window: crate::desktop::WindowIdentity,
    pub outer: crate::desktop::Rect,
    pub bounds: crate::desktop::Rect,
    pub monitors: Vec<crate::desktop::MonitorInfo>,
    pub excluded_apps: Vec<String>,
}

impl WorkflowScope {
    pub fn check_target(
        &self,
        target: &crate::desktop::TargetBinding,
    ) -> crate::desktop::CheckResult {
        let evidence = &target.evidence;
        if evidence.binding != self.binding
            || evidence.topology_revision != self.topology
            || evidence.layout_revision != self.layout
            || evidence.foreground.as_ref() != Some(&self.window)
            || evidence.geometry.map(|g| g.outer_bounds) != Some(self.outer)
        {
            return crate::desktop::CheckResult::Changed;
        }
        target.same_window()
    }
}

/// The owner holds exactly one cursor while an elementary job is in flight.
/// Removing it discards the tail, including when a step enters review.
pub(super) struct BlockRun {
    pub proposal_id: u64,
    pub workflow: Option<Arc<WorkflowScope>>,
    dry_run: bool,
    checkpoints: Vec<u8>,
    ordinal: u8,
    remaining: std::vec::IntoIter<ActionBlockStep>,
    observation_id: Option<u64>,
    total: usize,
    completed: usize,
    previews: Vec<super::ConfirmPreview>,
}

impl BlockRun {
    pub fn start(
        block: ActionBlock,
        observation_id: Option<u64>,
        proposal_id: u64,
        dry_run: bool,
    ) -> (Self, super::Update) {
        Self::from_steps(block.into_steps(), observation_id, proposal_id, dry_run)
    }

    /// Owner calls this only for a canonical, validated ExternalAction::Workflow.
    pub fn workflow(
        workflow: Workflow,
        observation_id: u64,
        proposal_id: u64,
        scope: WorkflowScope,
        dry_run: bool,
    ) -> (Self, super::Update) {
        let (mut run, first) =
            Self::from_steps(workflow.steps, Some(observation_id), proposal_id, dry_run);
        run.workflow = Some(Arc::new(scope));
        run.checkpoints = workflow.checkpoints;
        (run, first)
    }

    fn from_steps(
        steps: Vec<ActionBlockStep>,
        observation_id: Option<u64>,
        proposal_id: u64,
        dry_run: bool,
    ) -> (Self, super::Update) {
        let mut remaining = steps.into_iter();
        let total = remaining.len();
        let first = remaining.next().expect("validated nonempty block");
        (
            Self {
                proposal_id,
                workflow: None,
                dry_run,
                checkpoints: Vec::new(),
                ordinal: 0,
                remaining,
                observation_id,
                total,
                completed: 0,
                previews: Vec::new(),
            },
            super::Update::Ready(first.into()),
        )
    }

    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    pub fn checkpoint(&self) -> Option<u8> {
        let ordinal = self.ordinal + 1;
        self.checkpoints.contains(&ordinal).then_some(ordinal)
    }

    pub fn last_step(&self) -> bool {
        usize::from(self.ordinal) + 1 == self.total
    }

    pub fn index(&self) -> u8 {
        self.ordinal
    }

    pub fn progress(&self) -> crate::host::ReviewProgress {
        crate::host::ReviewProgress {
            completed_steps: self.completed,
            planned_steps: self.total - self.completed,
        }
    }

    pub fn observation_id(&self) -> Option<u64> {
        self.observation_id
    }

    pub fn next(&mut self) -> Option<super::Update> {
        let step = self.remaining.next()?;
        self.ordinal += 1;
        Some(super::Update::Ready(step.into()))
    }

    pub fn preview(
        &mut self,
        preview: Option<super::ConfirmPreview>,
        monitors: &[crate::desktop::MonitorInfo],
    ) {
        if let Some(mut preview) = preview {
            // Draw a path between successive spatial steps without adding a
            // badge for the connector or renumbering intervening waits/keys.
            if let Some(last) = self.previews.last()
                && let PreviewGeometry::Target(target) = preview.geometry
            {
                let from = match last.geometry {
                    PreviewGeometry::Target(previous) => previous.point,
                    PreviewGeometry::Drag { to, .. } => to,
                };
                let to = target.point;
                if from != to
                    && (monitors.is_empty()
                        || monitors.iter().any(|m| {
                            m.bounds.contains(from.0, from.1) && m.bounds.contains(to.0, to.1)
                        }))
                {
                    preview.geometry = PreviewGeometry::Drag { from, to };
                }
            }
            preview.step_index = std::num::NonZeroUsize::new(usize::from(self.ordinal) + 1);
            self.previews.push(preview);
        }
    }

    pub fn take_previews(&mut self) -> Vec<super::ConfirmPreview> {
        std::mem::take(&mut self.previews)
    }

    pub fn discard_tail(&mut self) {
        self.remaining = Default::default();
        self.checkpoints.clear();
    }

    pub fn abort(&self, state: SessionState, reason: Reason) -> ResultMsg {
        ResultMsg::Block(BlockOutcome::Aborted {
            completed_steps: self.completed,
            planned_steps: self.total - self.completed,
            state,
            reason,
        })
    }

    pub fn advance(
        &mut self,
        result: Result<ResultMsg, ControlError>,
        state: SessionState,
    ) -> ControlFlow<ResultMsg, super::Update> {
        match result {
            Ok(ResultMsg::Planned { .. }) => {
                return ControlFlow::Break(ResultMsg::Block(BlockOutcome::Planned {
                    planned_steps: self.total,
                }));
            }
            Ok(ResultMsg::Executed { .. }) => self.completed += 1,
            Ok(ResultMsg::Verified(evidence)) => {
                self.completed += 1;
                match evidence.verdict {
                    crate::models::Verdict::Confirmed { .. } => {}
                    crate::models::Verdict::Contradicted { reason }
                    | crate::models::Verdict::Uncertain { reason } => {
                        return ControlFlow::Break(self.abort(state, reason));
                    }
                }
            }
            Ok(ResultMsg::AppliedUnverified { reason, .. }) => {
                self.completed += 1;
                return ControlFlow::Break(self.abort(state, reason));
            }
            Ok(ResultMsg::Failed(reason) | ResultMsg::Nack { reason, .. }) => {
                return ControlFlow::Break(self.abort(state, reason));
            }
            Err(error) => return ControlFlow::Break(self.abort(state, error.to_string())),
            Ok(ResultMsg::Block(_) | ResultMsg::StillExported { .. }) => {
                unreachable!("invalid elementary result")
            }
        }
        if state == SessionState::Paused {
            return ControlFlow::Break(self.abort(state, super::gate::INEFFECTIVE_REASON.into()));
        }
        if self.completed == self.total {
            return ControlFlow::Break(ResultMsg::Block(BlockOutcome::Completed {
                completed_steps: self.completed,
            }));
        }
        match self.next() {
            Some(next) => ControlFlow::Continue(next),
            None => {
                ControlFlow::Break(self.abort(state, "Remaining steps cancelled for review".into()))
            }
        }
    }
}

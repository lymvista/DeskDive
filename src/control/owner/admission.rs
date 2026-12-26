use super::{Action, ControlError, Duration, Reason, Target, Update, Work, gate};
use crate::control::{ExecutionMode, ReviewPolicy, gate::RiskBand, policy::ActionClass};
use crate::desktop::TextEntryEvidence;
use crate::models::{
    ModelError, RiskEscalation, RiskInput,
    motor::{is_explicit, is_explicit_query},
};

/// Points and pixel bounds refer to the frame the model saw. Descriptive
/// queries can be resolved against a fresh capture on the first turn.
pub(super) fn uses_frame_coordinates(update: &Update) -> bool {
    match update {
        Update::SceneDelta { changes, .. } => !changes.is_empty(),
        Update::SemanticAction { intent, target, .. }
            if intent.eq_ignore_ascii_case("click") || gate::destructive(intent) =>
        {
            let query = if target.trim().is_empty() {
                intent
            } else {
                target
            };
            is_explicit_query(query)
        }
        Update::Ready(action) => match action {
            Action::Click { target, .. }
            | Action::Move { target }
            | Action::Scroll { target, .. }
            | Action::Inspect {
                target: Some(target),
            } => is_explicit(target),
            Action::Drag { from, to } => is_explicit(from) || is_explicit(to),
            Action::Circle { .. }
            | Action::Box { .. }
            | Action::Arrow { .. }
            | Action::Label { .. } => true,
            Action::Inspect { target: None }
            | Action::Clear
            | Action::Stop
            | Action::Wait(_)
            | Action::Key { .. }
            | Action::Text(_) => false,
        },
        Update::Block(block) => block
            .steps()
            .iter()
            .any(|step| uses_frame_coordinates(&Update::Ready(step.clone().into()))),
        _ => false,
    }
}

/// Final disposition of one step, including the repeat guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionDecision {
    Allow,
    Plan(crate::control::ResolvedAction),
    PlanButton { observation_id: u64 },
    Review { review_id: u64 },
    Block(Reason),
    RepeatBlocked,
}

pub(super) struct SafetyAdmission {
    pub review_id: u64,
    pub repeated: bool,
    pub visual_context: bool,
}

// A risk check needs fresh evidence without replacing a caller's observation.
async fn risk_capture(
    work: &mut Work,
    fresh: Option<&super::Observation>,
) -> Result<super::Observation, ControlError> {
    if let Some(frame) = fresh {
        return Ok(frame.clone());
    }
    let request = work.capture_request.clone();
    if work.last.is_some() {
        work.capture_raw(request, None).await
    } else {
        work.capture(request).await
    }
}

impl SafetyAdmission {
    pub async fn decide(
        &self,
        update: &Update,
        work: &mut Work,
    ) -> Result<AdmissionDecision, ControlError> {
        let nodes = update.node_ids().next().is_some();
        let mut base = self.safety(update, work, nodes).await?;
        // A streaming Motor can reveal the drop only after pickup. With no
        // advice or review to prepare, apply local rules at the sampled edges.
        let policy = &work.policy.gate.settings;
        let streaming_drag = work.continuous
            && matches!(update, Update::Ready(Action::Drag { .. }))
            && !uses_frame_coordinates(update)
            && base == AdmissionDecision::Allow
            && work.review_policy != ReviewPolicy::Standard
            && policy.external.is_none()
            && !policy.review_actions.contains(&ActionClass::Drag);
        // Local restrictions and native launch identity must be settled before
        // sending an otherwise admissible proposal to optional risk advice.
        let background = super::ControlValidation::background_target(update).is_some();
        let resolve_first = background
            || work.entry.is_some()
            || (!streaming_drag && *policy != Default::default())
            || matches!(update, Update::SemanticAction { intent, .. } if intent.eq_ignore_ascii_case("launch_app"));
        if !resolve_first && base == AdmissionDecision::Allow {
            base = self.advice(update, work, None).await?;
        }
        let review = matches!(base, AdmissionDecision::Review { .. });
        if !matches!(
            base,
            AdmissionDecision::Allow | AdmissionDecision::Review { .. }
        ) || (review && !work.overlay.supports_confirmation() && !resolve_first)
        {
            return Ok(base);
        }
        let Some(attempt) = work.attempt.clone() else {
            return Ok(base);
        };
        // Unrestricted native trajectories resolve at their actual motor edge.
        // A configured policy must see the resolved proposal before review.
        if !nodes
            && !resolve_first
            && attempt.hold.is_none()
            && attempt.effect == super::Effect::DesktopInput
            && (review
                || matches!(update, Update::Ready(_))
                || matches!(update,Update::SemanticAction{intent,..} if intent.eq_ignore_ascii_case("focus_window")))
        {
            return Ok(base);
        }
        let needs_frame = work.last.is_none();
        let frame = work.before().await?;
        let refusal = |err| match attempt.progress.lock().unwrap().refusal {
            Some(code) => Ok(AdmissionDecision::Block(code.label().into())),
            None => Err(err),
        };
        let decision = if background {
            let action = match work.resolve_button(update).await {
                Ok(action) => action,
                Err(err) => return refusal(err),
            };
            match work.evaluate_action(&frame, action, None).await {
                Ok(decision) => decision,
                Err(err) => return refusal(err),
            }
        } else {
            let pin = match work.resolve(update, &frame, frame.bounds).await {
                Ok(pin) => pin,
                Err(err) => return refusal(err),
            };
            if matches!(base, AdmissionDecision::Allow)
                && let super::ResolvedStep::LaunchApp(id) = &pin.step
                && gate::needs_builtin_review(
                    work.review_policy,
                    gate::risky_launch_id(id).then_some(RiskBand::HighImpact),
                )
            {
                base = AdmissionDecision::Review {
                    review_id: self.review_id,
                };
            }
            let decision = match work.evaluate(&frame, &pin).await {
                Ok(decision) => decision,
                Err(err) => return refusal(err),
            };
            let _ = attempt.resolved.set(pin);
            decision
        };
        if resolve_first
            && base == AdmissionDecision::Allow
            && decision == super::PolicyDecision::Pass
        {
            base = self
                .advice(update, work, needs_frame.then_some(&frame))
                .await?;
        }
        match decision.restrict(
            base,
            (work.overlay.supports_confirmation()
                && (!background || work.overlay.is_visible_surface()))
            .then_some(self.review_id),
        ) {
            Ok(AdmissionDecision::Allow) if nodes => {
                // Risk and policy checks can outlive the tree used to resolve
                // the pin. Reviewed actions repeat this check at confirmation.
                let live = work.capture(work.capture_request.clone()).await?;
                if live.bounds != frame.bounds {
                    let code = super::RefusalCode::StaleTarget;
                    attempt.refuse(code);
                    return Ok(AdmissionDecision::Block(code.label().into()));
                }
                if let Err(code) = work.check_nodes(update, &live).await {
                    attempt.refuse(code);
                    return Ok(AdmissionDecision::Block(code.label().into()));
                }
                Ok(AdmissionDecision::Allow)
            }
            Ok(admission) => Ok(admission),
            Err(code) => {
                attempt.refuse(code);
                Ok(AdmissionDecision::Block(code.label().into()))
            }
        }
    }

    async fn safety(
        &self,
        update: &Update,
        work: &mut Work,
        nodes: bool,
    ) -> Result<AdmissionDecision, ControlError> {
        if matches!(update, Update::StillExport) {
            return Ok(if work.ctx.execution_mode == ExecutionMode::StepConfirm {
                AdmissionDecision::Review {
                    review_id: self.review_id,
                }
            } else {
                AdmissionDecision::Allow
            });
        }
        super::ControlValidation::update(update)?;
        let mode = work.ctx.execution_mode;
        if mode == ExecutionMode::Guide {
            return Ok(AdmissionDecision::Block(
                "Desktop input is disabled in Guide mode".into(),
            ));
        }
        let mut high_impact = false;
        if nodes {
            let checked = if work.semantic.is_some() {
                let frame = work.capture(work.capture_request.clone()).await?;
                work.check_nodes(update, &frame).await
            } else {
                Err(super::RefusalCode::StaleContext)
            };
            match checked {
                Ok(review) => high_impact = review,
                Err(code) => {
                    if let Some(attempt) = &work.attempt {
                        attempt.refuse(code);
                    }
                    return Ok(AdmissionDecision::Block(code.label().into()));
                }
            }
        }
        if mode == ExecutionMode::DryRun {
            let frame = work.before().await?;
            if super::ControlValidation::background_target(update).is_some() {
                work.resolve_button(update).await?;
                return Ok(AdmissionDecision::PlanButton {
                    observation_id: frame.observation_id,
                });
            }
            let action = match update {
                Update::Ready(Action::Wait(delay)) => super::ResolvedAction::wait(&frame, *delay),
                _ => work.resolve(update, &frame, frame.bounds).await?,
            };
            return Ok(AdmissionDecision::Plan(action));
        }
        if self.repeated {
            return Ok(AdmissionDecision::RepeatBlocked);
        }
        #[cfg(windows)]
        if let Some(text) = gate::text_payload(update)
            && let Some(attempt) = &work.attempt
            && attempt.effect == super::Effect::DesktopInput
        {
            use crate::desktop::{win32, win32_plan::text::TextTarget};
            let multiline = text.contains(['\r', '\n']);
            let (entry, target) = work
                .wait(win32::admit_text(
                    attempt.step.clone(),
                    multiline,
                    work.desktop.text_entry_evidence(),
                ))
                .await?;
            work.entry = Some(entry);
            match target {
                Some(Ok(TextTarget::Terminal)) if multiline => high_impact = true,
                // Positive protection must still latch through the common path below.
                Some(Err(code)) if code != super::RefusalCode::ProtectedEntry => {
                    attempt.refuse(code);
                    return Ok(AdmissionDecision::Block(code.label().into()));
                }
                _ => {}
            }
        }
        if work.entry.is_none() && gate::protected_entry(update) {
            work.entry = Some(work.wait(work.desktop.text_entry_evidence()).await?);
        }
        let entry = &work.entry;
        if matches!(entry, Some(TextEntryEvidence::Protected)) {
            // The native probe can identify the window without acquiring pixels.
            let known = work
                .last
                .as_ref()
                .and_then(|frame| work.desktop.window_identity(frame));
            if let Some(window) = TextEntryEvidence::Protected.sampled_window(known) {
                work.policy
                    .remember_protected(work.binding.reference, window);
            }
            let code = super::RefusalCode::ProtectedEntry;
            if let Some(attempt) = &work.attempt {
                attempt.refuse(code);
            }
            return Ok(AdmissionDecision::Block(code.label().into()));
        }
        let mandatory_review = mode == ExecutionMode::StepConfirm
            || matches!(entry, Some(TextEntryEvidence::UnknownFocus { .. }))
            || (matches!(entry, Some(TextEntryEvidence::Unavailable))
                && work.policy.requires_clear());
        let single_backspace_exempt = !mandatory_review
            && work.review_policy == ReviewPolicy::Standard
            && work.attempt.as_ref().is_none_or(|a| a.hold.is_none())
            && gate::single_backspace(update)
            && gate::editable(&work.capture(work.capture_request.clone()).await?);
        let band = if high_impact {
            Some(RiskBand::HighImpact)
        } else if single_backspace_exempt {
            None
        } else if work.attempt.as_ref().is_some_and(|a| a.hold.is_some()) {
            // Holds use a key or click for admission but never count as routine edits.
            gate::requires_review(update).then_some(RiskBand::HighImpact)
        } else {
            gate::risk_band(update)
        };
        if mandatory_review || gate::needs_builtin_review(work.review_policy, band) {
            work.decider_calls_saved += 1;
            return Ok(AdmissionDecision::Review {
                review_id: self.review_id,
            });
        }
        Ok(AdmissionDecision::Allow)
    }

    async fn advice(
        &self,
        update: &Update,
        work: &mut Work,
        fresh: Option<&super::Observation>,
    ) -> Result<AdmissionDecision, ControlError> {
        if matches!(update, Update::StillExport) {
            return Ok(AdmissionDecision::Allow);
        }
        if work.review_policy != ReviewPolicy::Standard {
            work.decider_calls_saved += 1;
            return Ok(AdmissionDecision::Allow);
        }
        let (editable, frame) = match update {
            Update::Ready(Action::Text(_))
                if work.ctx.execution_mode == ExecutionMode::Standard =>
            {
                // Focus evidence is optional: unavailable capture stays None (fail-closed)
                // instead of aborting before execution or post-action verification.
                let editable = match risk_capture(work, fresh).await {
                    Ok(obs) => Some(gate::editable(&obs)),
                    Err(ControlError::Desktop(_)) => None,
                    Err(error) => return Err(error),
                };
                (editable, None)
            }
            Update::Ready(Action::Click {
                target: Target::Node(_),
                ..
            }) => (None, Some(work.before().await?.frame)),
            Update::Ready(Action::Click {
                target: Target::Point(_),
                ..
            }) if self.visual_context => (None, Some(risk_capture(work, fresh).await?.frame)),
            _ => (None, None),
        };
        let input = RiskInput {
            update: update.clone(),
            frame,
        };
        match work
            .decide(|decider, ctx| decider.risk_escalation_with_focus(ctx, input, editable))
            .await
        {
            Ok(RiskEscalation::Allow) => return Ok(AdmissionDecision::Allow),
            Ok(RiskEscalation::Review) | Err(ModelError::DeadlineExceeded) => {}
            Err(ModelError::Transport(_) | ModelError::Http { .. } | ModelError::Io { .. }) => {
                tracing::warn!("risk_advice_unavailable");
            }
            Err(error) => return Err(error.into()),
        }
        Ok(AdmissionDecision::Review {
            review_id: self.review_id,
        })
    }
}

impl super::ResolvedAction {
    pub(super) fn wait(frame: &super::Observation, delay: Duration) -> Self {
        Self {
            observation_id: frame.observation_id,
            bounds: frame.bounds,
            step: super::ResolvedStep::Wait(delay),
        }
    }
}

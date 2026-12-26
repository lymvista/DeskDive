use crate::overlay::ReviewPrompt;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewOrigin {
    PhysicalHud,
    PhysicalShortcut,
}

/// Evidence for one presentation of a review. Only control can mint it after
/// checking physical HUD activation or an exclusively consumed shortcut.
///
/// ```compile_fail
/// use deskdive::control::{ReviewApproval, ReviewOrigin};
/// let _ = ReviewApproval {
///     review_id: 1,
///     presentation_id: 2,
///     origin: ReviewOrigin::PhysicalHud,
/// };
/// ```
pub struct ReviewApproval {
    review_id: u64,
    presentation_id: u64,
    origin: ReviewOrigin,
    proposal: ProposalOrigin,
    pub(super) still_source: Option<Box<Observation>>,
}

impl ReviewApproval {
    pub fn review_id(&self) -> u64 {
        self.review_id
    }

    pub fn presentation_id(&self) -> u64 {
        self.presentation_id
    }

    pub fn origin(&self) -> ReviewOrigin {
        self.origin
    }
}

/// A background button stays in the attempt's immutable policy binding.
/// Its review has a source observation and no screen-space destination.
#[derive(Clone)]
pub(super) enum ReviewPin {
    Desktop(ResolvedAction),
    Button { observation_id: u64, bounds: Rect },
}

impl ReviewPin {
    fn baseline(&self) -> (u64, Rect) {
        match self {
            Self::Desktop(pin) => (pin.observation_id, pin.bounds),
            Self::Button {
                observation_id,
                bounds,
            } => (*observation_id, *bounds),
        }
    }
}

pub(super) struct Pending {
    pub prompt: ReviewPrompt,
    pub update: Update,
    pub(super) pin: Option<ReviewPin>,
    entry: Option<TextEntryEvidence>,
    pub(super) entry_due: Option<Instant>,
    pub(super) entry_watch: Option<BoxFuture<'static, Result<(), ReviewRejection>>>,
    origin: ProposalOrigin,
    tool: Option<String>,
    external: bool,
    exchange: Option<ExchangeRef>,
    pub(super) grant: Option<GrantLease>,
    options: SubmitOptions,
    pub(super) withdrawn: bool,
    /// Reserved for the interval between physical acceptance and dispatch.
    rechecking: bool,
}

impl Pending {
    pub(super) fn schedule_entry(&mut self) {
        self.entry_watch = None;
        self.entry_due = self
            .entry
            .as_ref()
            .map(|_| Instant::now() + Duration::from_millis(250));
    }

    pub(super) fn rechecking(&self) -> bool {
        self.rechecking
    }

    pub(super) fn withdraw(&mut self, id: Option<&str>) -> bool {
        // A model may withdraw its own proposal. The prompt belongs to the user.
        if let Some(tool) = &self.tool
            && id.is_none_or(|id| id == tool)
        {
            self.withdrawn = true;
            return true;
        }
        false
    }

    pub(super) fn matches_withdrawal(&self, tool: &ToolCall) -> bool {
        self.origin == tool.origin
            && self.exchange == tool.exchange
            && self.tool.as_ref() == Some(&tool.command_id)
    }
}

async fn check_entry(
    desktop: &dyn DesktopBackend,
    original: &TextEntryEvidence,
    policy: &Policy,
    attempt: &Attempt,
) -> Result<(), ReviewRejection> {
    TextEntryEvidence::with_probe(async {
        let live = desktop
            .text_entry_evidence()
            .await
            .map_err(|_| ReviewRejection::EntryBlocked)?;
        // A matching raw sample cannot override a newly protected target.
        match policy.check_entry(attempt, &live) {
            Err(code @ (RefusalCode::ProtectedEntry | RefusalCode::EntryEvidenceRequired)) => {
                attempt.refuse(code);
                Err(ReviewRejection::EntryBlocked)
            }
            _ if &live != original => Err(ReviewRejection::FocusChanged),
            Ok(PolicyDecision::Pass | PolicyDecision::RequireReview { .. }) => Ok(()),
            _ => Err(ReviewRejection::EntryBlocked),
        }
    })
    .await
}

impl Work {
    async fn refresh_review(
        &mut self,
        before: &Observation,
        pin: &ReviewPin,
        nodes: Option<&Update>,
    ) -> Result<Observation, ControlError> {
        let frame = self.capture(self.capture_request.clone()).await?;
        match pin {
            ReviewPin::Desktop(pin) => gate::recheck(self.desktop.as_ref(), before, &frame, pin)
                .map_err(ControlError::ReviewRejected)?,
            ReviewPin::Button { .. } => {
                self.recheck_button()
                    .await
                    .map_err(|_| ControlError::ReviewRejected(ReviewRejection::TargetChanged))?;
            }
        }
        if let Some(update) = nodes {
            self.check_nodes(update, &frame).await.map_err(|code| {
                self.attempt.as_ref().unwrap().refuse(code);
                ControlError::ReviewRejected(if code == RefusalCode::ProtectedEntry {
                    ReviewRejection::EntryBlocked
                } else {
                    ReviewRejection::TargetChanged
                })
            })?;
        }
        self.recheck_policy_target(&frame).await?;
        Ok(frame)
    }

    async fn recheck_entry(
        &self,
        original: Option<&TextEntryEvidence>,
    ) -> Result<(), ControlError> {
        let Some(original) = original else {
            return Ok(());
        };
        self.wait(async {
            check_entry(
                self.desktop.as_ref(),
                original,
                &self.policy,
                self.attempt.as_ref().unwrap(),
            )
            .await
            .map_err(ControlError::ReviewRejected)
        })
        .await
    }
}

impl Owner {
    // The timer owns no semantic capacity. Only an actually started query
    // moves to the approval job, which drains it before both fresh rechecks.
    pub(super) fn probe_idle_entry(&mut self) {
        let pending = self.pending.as_mut().unwrap();
        pending.entry_due = None;
        let original = pending.entry.clone().unwrap();
        let desktop = self.desktop.clone();
        let policy = self.policy.clone();
        let attempt = self.attempt.clone().unwrap();
        pending.entry_watch = Some(Box::pin(async move {
            check_entry(desktop.as_ref(), &original, &policy, &attempt).await
        }));
    }

    pub(super) fn propose(
        &mut self,
        update: Update,
        mut reply: Destination,
        review_id: u64,
        entry: Option<TextEntryEvidence>,
    ) {
        if !self.permits(&reply.origin) {
            self.finish_step(reply, None, Ok(self.nack("Execution authority expired")));
            return;
        }
        let application = if let Some(TextEntryEvidence::UnknownFocus {
            application,
            window_id,
        }) = &entry
        {
            if self.config.unknown_text_focus != UnknownTextFocus::Confirm
                || application.trim().is_empty()
                || window_id.trim().is_empty()
            {
                self.review_observation = None;
                self.finish_step(
                    reply,
                    None,
                    Ok(ResultMsg::Failed("Text entry blocked".into())),
                );
                return;
            }
            Some(application.clone())
        } else {
            self.attempt
                .as_ref()
                .and_then(|a| a.resolved.get())
                .and_then(|pin| match &pin.step {
                    ResolvedStep::LaunchApp(id) => Some(id.clone()),
                    _ => None,
                })
        };
        if let Some(run) = &mut self.block {
            run.discard_tail();
        }
        if let Some(m) = &mut self.remote.inflight {
            m.checkpoints.clear();
        }
        self.review_ctrl = false;
        self.revoke_connections(true);
        self.motion.clear();
        self.status.state = Reviewing;
        self.status.review_id = Some(review_id);
        let original_bounds = if reply.local() {
            self.client_observation.as_ref().or(self.last.as_ref())
        } else {
            self.last.as_ref()
        }
        .map(|o| o.bounds);
        // An overlay can outlive a session. Review numbers restart, presentations do not.
        static NEXT_PRESENTATION_ID: AtomicU64 = AtomicU64::new(1);
        let presentation_id =
            NEXT_PRESENTATION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut work = self.work();
        work.capture_request = self.target_capture(&reply);
        let scope = self.workflow();
        let timeout = self.config.review_timeout;
        let prompt = ReviewPrompt {
            presentation_id,
            review_id,
            // The overlay needs an absolute bound even during its first draw.
            // The owner only arms the operator timer when the pin is ready.
            deadline: work.ctx.deadline,
            details: gate::details(&update, application, self.local_locale),
        };
        self.pending = Some(Pending {
            prompt: prompt.clone(),
            update: update.clone(),
            pin: None,
            entry: entry.clone(),
            entry_due: None,
            entry_watch: None,
            origin: reply.origin.clone(),
            tool: reply.tool.take(),
            external: reply.external,
            exchange: reply.exchange,
            grant: reply.grant.take(),
            // Approval keeps the verification policy. execute() suppresses review images.
            options: reply.options,
            withdrawn: false,
            rechecking: false,
        });
        let mut scene = self.scene();
        let context = self.hud_context();
        self.job = Some(Box::pin(async move {
            let result = async {
                work.wait(hold::release(&work.desktop)).await?;
                let frame = work.capture(work.capture_request.clone()).await?;
                if let Some(TextEntryEvidence::UnknownFocus {
                    application,
                    window_id,
                }) = &entry
                    && !frame.active_window.as_ref().is_some_and(|window| {
                        window.app.as_ref() == Some(application) && window.id == *window_id
                    })
                {
                    return Err(ControlError::ReviewRejected(ReviewRejection::FocusChanged));
                }
                scene.bounds = frame.bounds;
                let (pin, preview) = if work.attempt.as_ref().and_then(|a| a.button()).is_some() {
                    work.recheck_button().await?;
                    work.recheck_policy_target(&frame).await?;
                    (
                        ReviewPin::Button {
                            observation_id: frame.observation_id,
                            bounds: frame.bounds,
                        },
                        None,
                    )
                } else {
                    let pin =
                        if let Some(pin) = work.attempt.as_ref().and_then(|a| a.resolved.get()) {
                            ResolvedAction {
                                observation_id: frame.observation_id,
                                ..pin.clone()
                            }
                        } else if let Update::Ready(Action::Wait(delay)) = update {
                            ResolvedAction::wait(&frame, delay)
                        } else {
                            work.resolve(&update, &frame, original_bounds.unwrap_or(frame.bounds))
                                .await?
                        };
                    if !gate::on_display(&pin, &frame.monitors) {
                        return Err(ControlError::InvalidRequest(
                            "Target outside captured display".into(),
                        ));
                    }
                    if work.attempt.is_some() {
                        work.evaluate(&frame, &pin).await?;
                    }
                    let preview = pin.preview();
                    (ReviewPin::Desktop(pin), preview)
                };
                if let Some(a) = &work.attempt {
                    a.progress.lock().unwrap().evidence.reviewed =
                        Some(work.target(&frame, None).await?.observation);
                }
                work.recheck_entry(entry.as_ref()).await?;
                if let Some(scope) = &scope {
                    scope.check(&work, false).await?;
                }
                work.present_review(
                    scene,
                    context,
                    prompt,
                    preview,
                    timeout,
                    scope.map(|s| s.deadline),
                )
                .await?;
                Ok(pin)
            }
            .await;
            (work, Completion::Proposed(reply, result))
        }));
    }

    pub(super) async fn cancel_review(&mut self, id: u64) -> Result<(), ControlError> {
        if self.status.review_id != Some(id) {
            return Err(ControlError::InvalidRequest("No matching review".into()));
        }
        self.pause_for(PauseCause::Operator).await
    }

    pub(super) fn finish_review(
        &mut self,
        approval: ReviewApproval,
        reply: Option<Destination>,
        result: Result<ResultMsg, ControlError>,
    ) {
        self.finalize_active_step(&result);
        let outcome_result = result.map_err(Arc::new);
        // The original submitter has already received its Nack. The brain and
        // instant command consume the same message as an unreviewed action.
        let mut message = match &outcome_result {
            Ok(message) => message.clone(),
            Err(error) => ResultMsg::Failed(error.to_string()),
        };
        if let Some(mut run) = self.block.take()
            && let std::ops::ControlFlow::Break(block_msg) =
                run.advance(Ok(message.clone()), self.status.state)
        {
            message = block_msg;
        }
        if let Some(reply) = reply {
            self.respond(reply, Ok(message));
        }
        let _ = self.outcomes.send((approval.review_id(), outcome_result));
    }

    pub(super) async fn reject_review(&mut self, reason: ReviewRejection) -> ResultMsg {
        let _ = self.pause_for(PauseCause::Review(reason)).await;
        let message = match reason {
            ReviewRejection::Withdrawn => "Tool call cancelled before confirmation",
            ReviewRejection::Expired => "Review expired",
            ReviewRejection::AuthorityLost => "Execution authority expired",
            _ => crate::ui_copy::ERR_DRIFT_CANCELLED,
        };
        ResultMsg::Failed(message.into())
    }

    async fn refuse_withdrawn(&mut self, approval: ReviewApproval) {
        let failure = self.reject_review(ReviewRejection::Withdrawn).await;
        self.finish_review(approval, None, Ok(failure));
    }

    pub(super) async fn activate_review(
        &mut self,
        id: u64,
        origin: ReviewOrigin,
        released_at: Instant,
    ) {
        if origin == ReviewOrigin::PhysicalShortcut
            && !self.desktop.capabilities().keyboard_confirmation
        {
            self.report_error("Keyboard confirmation unavailable. Click Confirm on the desktop.");
            return;
        }
        let Some(pending) = self.pending.as_ref().filter(|pending| {
            pending.prompt.review_id == id
                && Instant::now() < pending.prompt.deadline
                && self.permits(&pending.origin)
                && self.intervention_available()
        }) else {
            let _ = self.outcomes.send((
                id,
                Err(Arc::new(ControlError::InvalidRequest(
                    "No matching review".into(),
                ))),
            ));
            return;
        };
        // The first eligible activation owns recheck. Cancel remains independent.
        if self.job.is_some() {
            return;
        }
        let approval = ReviewApproval {
            review_id: id,
            presentation_id: pending.prompt.presentation_id,
            origin,
            proposal: pending.origin.clone(),
            still_source: self
                .last
                .as_ref()
                .filter(|_| matches!(pending.update, Update::StillExport))
                .cloned()
                .map(Box::new),
        };
        if pending.withdrawn {
            self.refuse_withdrawn(approval).await;
            return;
        }
        let Some(pin) = pending.pin.clone() else {
            return;
        };
        let entry = pending.entry.clone();
        let baseline = pin.baseline();
        let mut work = self.work();
        let nodes = pending
            .update
            .node_ids()
            .next()
            .map(|_| pending.update.clone());
        let mut scene = self.scene();
        scene.pill = PillState::Running;
        let context = self.hud_context();
        if let Some((source, started)) = self.motion.activate(released_at, self.config.deadband_px)
        {
            self.begin_takeover(started, source, "motion", true);
            let cause = if source == InputSource::Physical {
                PauseCause::PhysicalTakeover
            } else {
                PauseCause::ExternalInput
            };
            let _ = self.pause_for(cause).await;
            return;
        }
        let pending = self.pending.as_mut().unwrap();
        pending.rechecking = true;
        pending.entry_due = None;
        let probe = pending.entry_watch.take();
        self.job = Some(Box::pin(async move {
            let result = async {
                if let Some(query) = probe {
                    work.wait(async { query.await.map_err(ControlError::ReviewRejected) })
                        .await?;
                }
                let Some(before) = work
                    .last
                    .clone()
                    .filter(|o| (o.observation_id, o.bounds) == baseline)
                else {
                    return Err(ControlError::ReviewRejected(
                        ReviewRejection::EvidenceUnavailable,
                    ));
                };
                work.refresh_review(&before, &pin, nodes.as_ref()).await?;
                work.recheck_entry(entry.as_ref()).await?;
                work.wait(work.overlay.present_hud(scene, context)).await?;
                // Keep the original evidence, withdrawal and deadline live
                // through the last capture, before handing off to execution.
                let fresh = work.refresh_review(&before, &pin, nodes.as_ref()).await?;
                if let Some(a) = &work.attempt {
                    a.progress.lock().unwrap().evidence.rechecked =
                        Some(work.target(&fresh, None).await?.observation);
                }
                work.recheck_entry(entry.as_ref()).await
            }
            .await;
            (work, Completion::Rechecked(approval, result))
        }));
    }

    pub(super) async fn rechecked(
        &mut self,
        approval: ReviewApproval,
        result: Result<(), ControlError>,
    ) {
        let pending = self
            .pending
            .take()
            .expect("recheck belongs to active review");
        // A withdrawal can also arrive during the asynchronous screen capture.
        if pending.withdrawn {
            self.refuse_withdrawn(approval).await;
            return;
        }
        let reply = Destination {
            options: pending.options,
            still: matches!(pending.update, Update::StillExport),
            tool: pending.tool,
            external: pending.external,
            exchange: pending.exchange,
            grant: pending.grant,
            ..Destination::new(pending.origin)
        };
        self.status.review_id = None;
        let pin = pending
            .pin
            .expect("only a presented review can be approved");
        let reason = match result {
            Ok(()) if Instant::now() >= pending.prompt.deadline => ReviewRejection::Expired,
            Ok(())
                if !self.permits(&approval.proposal)
                    || approval.proposal != reply.origin
                    || !self.intervention_available()
                    || (matches!(pin, ReviewPin::Button { .. })
                        && (!self.overlay.supports_confirmation()
                            || !self.overlay.is_visible_surface()))
                    || approval.presentation_id() != pending.prompt.presentation_id =>
            {
                ReviewRejection::AuthorityLost
            }
            Ok(()) => {
                self.review_fact(approval.review_id(), ReviewDisposition::Accepted);
                if reply.external {
                    self.remote
                        .transition(crate::host::ExternalTurnState::Executing);
                }
                self.status.state = Running;
                self.execute(pending.update, reply, Some((approval, pin, pending.entry)));
                return;
            }
            Err(ControlError::ReviewRejected(reason)) => reason,
            Err(error) => {
                self.report_error(&error);
                let _ = self
                    .pause_for(PauseCause::Review(ReviewRejection::EvidenceUnavailable))
                    .await;
                self.finish_review(approval, Some(reply), Err(error));
                return;
            }
        };
        self.review_fact(approval.review_id(), ReviewDisposition::Rejected(reason));
        let mut node_refusal = None;
        if let Some(a) = &self.attempt {
            let code = a
                .progress
                .lock()
                .unwrap()
                .refusal
                .unwrap_or(RefusalCode::StaleTarget);
            if (a.semantic.is_some() || a.button().is_some())
                && matches!(
                    reason,
                    ReviewRejection::FocusChanged
                        | ReviewRejection::DisplayChanged
                        | ReviewRejection::TargetChanged
                        | ReviewRejection::EntryBlocked
                )
            {
                node_refusal = Some(ResultMsg::Failed(code.label().into()));
            }
            a.refuse(code);
        }
        let failure = self.reject_review(reason).await;
        self.finish_review(approval, Some(reply), Ok(node_refusal.unwrap_or(failure)));
    }
}

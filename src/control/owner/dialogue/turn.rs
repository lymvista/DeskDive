use super::*;

impl Owner {
    pub(in crate::control::owner) fn has_work(&self) -> bool {
        self.dialogue.is_some()
            || self.job.is_some()
            || self.playback.is_some()
            || self.speech.is_some()
    }

    fn deferred_withdrawn(&mut self) {
        if !self.command_acted {
            self.record_outcome(CommandOutcome::Cancelled);
        }
    }

    fn check_memory_reload(&self) -> Result<(), ControlError> {
        if self.dialogue.is_some() {
            self.models.brain.check_memory_reload()?;
        }
        Ok(())
    }

    pub(in crate::control::owner) fn apply_memory_snapshot(
        &mut self,
        snapshot: crate::config::MemorySnapshot,
    ) -> Result<(), ControlError> {
        self.check_memory_reload()?;
        self.install_memory_snapshot(snapshot)
    }

    fn install_memory_snapshot(
        &mut self,
        snapshot: crate::config::MemorySnapshot,
    ) -> Result<(), ControlError> {
        self.context
            .reload_memory(Some(snapshot.clone()))
            .map_err(|reason| ControlError::InvalidRequest(reason.into()))?;
        if let Some(brain) = &mut self.dialogue {
            self.context.begin_flush();
            let summary = self.context.conversation.summary();
            self.replacement_summary = Some(summary.clone());
            brain.memory_reload = Some(Arc::new(crate::config::EpochSnapshot {
                execution_mode: self.config.execution_mode,
                anchors: Default::default(),
                summary,
                memory: Some(snapshot),
            }));
            brain.flush_memory();
        }
        Ok(())
    }

    pub(in crate::control::owner) async fn command(
        &mut self,
        origin: CommandOrigin,
        text: String,
        reply: Option<CommandReply>,
    ) {
        self.route_command(origin, text, reply, false).await;
    }

    async fn route_command(
        &mut self,
        origin: CommandOrigin,
        text: String,
        reply: Option<CommandReply>,
        addressed: bool,
    ) {
        let instant = if origin == CommandOrigin::CommittedSpeech
            && let Some(literal) = dictation(&text)
        {
            Some(Update::Ready(Action::Text(literal.into())))
        } else if self.config.aliases.matches(&text) {
            // Window enumeration is cancellable and must never stall physical Stop.
            if self.shortcut_check.is_some() || self.shell.running() {
                self.reject_command(reply, ControlError::Blocked(self.status.state));
                return;
            }
            let work = self.work();
            let aliases = self.config.aliases.clone();
            self.shortcut_check = Some(Box::pin(async move {
                let result = work
                    .wait(async {
                        aliases
                            .resolve(origin, addressed, &text, work.desktop.as_ref())
                            .await
                            .and_then(|update| update.ok_or("Unknown alias"))
                            .map_err(|reason| ControlError::InvalidRequest(reason.into()))
                    })
                    .await;
                (origin, text, reply, result)
            }));
            return;
        } else {
            self.desktop
                .capabilities()
                .capture
                .then(|| instant::parse(&text))
                .flatten()
        };
        self.admit_command(origin, text, reply, instant).await;
    }

    pub(in crate::control::owner) fn reject_command(
        &self,
        reply: Option<CommandReply>,
        error: ControlError,
    ) {
        if let Some(reply) = reply {
            reply.reject(error);
        } else {
            self.report_error(error);
        }
    }

    pub(in crate::control::owner) async fn admit_command(
        &mut self,
        origin: CommandOrigin,
        text: String,
        reply: Option<CommandReply>,
        instant: Option<Update>,
    ) {
        let external_voice_grant = origin == CommandOrigin::CommittedSpeech
            && reply.is_some()
            && self.voice_grant.is_none()
            && self.authority.current_owner() == Some(GrantOwner::Voice);
        let error = if blocked(self.status.state) || !self.authority.is_active() {
            Some(ControlError::Blocked(self.status.state))
        } else if origin == CommandOrigin::CommittedSpeech
            && self.voice_grant.is_none()
            && !external_voice_grant
            && let Some(holder) = self.authority.current_owner()
        {
            Some(ControlError::Busy(holder))
        } else if !origin.can_remember() && gate::local_command(&text) {
            Some(ControlError::InvalidRequest(
                "Local command requires trusted input".into(),
            ))
        } else if text.trim().is_empty() {
            Some(ControlError::InvalidRequest("Empty command".into()))
        } else {
            instant
                .as_ref()
                .and_then(|update| self.input_error(update, true))
        };
        if let Some(error) = error {
            if let Some(reply) = reply {
                reply.reject(error);
            }
            return;
        }
        if let Some(intent) = RememberIntent::parse(&text) {
            // A refused reload must leave the note safe to retry.
            if let Err(error) = self.check_memory_reload() {
                self.reject_command(reply, error);
                return;
            }
            let temporary = origin == CommandOrigin::CommittedSpeech
                && self.voice_grant.is_none()
                && !external_voice_grant;
            if temporary && let Err(error) = self.acquire_voice_grant() {
                if let Some(reply) = reply {
                    reply.reject(error);
                }
                return;
            }
            let result = intent.persist(origin, &self.config.memory).await;
            if temporary {
                self.release_voice_grant();
            }
            match result {
                Ok(snapshot) => {
                    if let Err(error) = self.install_memory_snapshot(snapshot) {
                        self.reject_command(reply, error);
                        return;
                    }
                    self.overlay
                        .set_companion_outcome(CommandOutcome::Completed);
                    match reply {
                        Some(CommandReply::Accepted(tx)) => {
                            let _ = tx.send(Ok(()));
                        }
                        Some(CommandReply::Terminal(tx)) => {
                            let _ = tx.send(Ok(CommandReport::default()));
                        }
                        None => {}
                    }
                }
                Err(error) => self.reject_command(reply, error),
            }
            return;
        }
        if self.shell.running() {
            self.reject_command(reply, ControlError::InvalidRequest("shell_busy".into()));
            return;
        }
        if instant.is_none() && self.shell_selected() {
            match self.start_shell(Uuid::new_v4(), text, origin) {
                Ok(()) => match reply {
                    Some(CommandReply::Accepted(tx)) => {
                        let _ = tx.send(Ok(()));
                    }
                    Some(CommandReply::Terminal(tx)) => self.terminal = Some(tx),
                    None => {}
                },
                Err(code) => self.reject_command(reply, ControlError::InvalidRequest(code.into())),
            }
            return;
        }
        if instant.is_none() && brain::is_disabled(&self.models.brain) {
            let caps = self.desktop.capabilities();
            if caps.capture
                && caps.input_injection
                && self.shortcut_check.is_none()
                && browser_candidate(&text)
            {
                // A shortcut needs live focus. Keep the check cancellable and
                // leave the client's observation and current Turn untouched.
                let work = self.work();
                let request = self.config.capture.clone();
                self.shortcut_check = Some(Box::pin(async move {
                    let shortcut = work
                        .wait(work.desktop.observe_passive(request))
                        .await
                        .and_then(|frame| {
                            instant::parse_browser(&text, frame.active_window.as_ref())
                                .ok_or_else(|| brain::no_brain_selected().into())
                        });
                    (origin, text, reply, shortcut)
                }));
            } else {
                self.reject_command(reply, brain::no_brain_selected().into());
            }
            return;
        }
        let mut mic = self.speech.take();
        if let Some(microphone) = &mut mic {
            microphone.onset = SpeechOnset::default();
            microphone.clear_check("superseded");
        }
        if matches!(self.status.state, Ready | Listening)
            && self.job.is_none()
            && self.dialogue.as_ref().is_some_and(|brain| brain.dormant)
        {
            self.partial(String::new());
            self.repeats.reset();
            self.progress = gate::ProgressGuard::default();
            self.status.state = Running;
        } else if let Err(error) = self.interrupt(Running).await {
            if let Some(reply) = reply {
                reply.reject(error);
            }
            return;
        }
        if origin == CommandOrigin::CommittedSpeech
            && !external_voice_grant
            && let Err(error) = self.acquire_voice_grant()
        {
            if let Some(reply) = reply {
                reply.reject(error);
            }
            return;
        }
        self.begin_turn();
        // A local dictation contributes its typed action outcome only. The
        // objective is shared with live exchanges and later conversation.
        let private = self.config.aliases.matches(&text)
            || matches!(instant, Some(Update::Ready(Action::Text(_))));
        if !private {
            self.context.set_objective(self.turn_id, text.clone());
        }
        self.command_origin = Some(origin);
        self.command_acted = false;
        let reply = match reply {
            Some(CommandReply::Accepted(tx)) => Some(tx),
            Some(CommandReply::Terminal(tx)) => {
                self.terminal = Some(tx);
                None
            }
            None => None,
        };
        self.speech = mic;
        if self.speech.is_none() {
            self.listen();
        }
        let Some(update) = instant else {
            self.prepare_brain(BrainInput::Text(text), reply);
            return;
        };
        self.hud_command =
            (!private && origin != CommandOrigin::CommittedSpeech).then(|| Arc::from(text));
        self.submit_instant(update, reply).await;
    }

    pub(in crate::control::owner) async fn submit_instant(
        &mut self,
        update: Update,
        reply: Option<Reply<()>>,
    ) {
        self.instant_turn = true;
        self.submit(
            Envelope {
                session_id: self.status.session_id.clone(),
                generation_id: self.status.generation_id,
                seq: self.status.next_seq,
                command_id: format!("instant-{}", self.status.next_seq),
                observation_id: self.local_observation_id(),
                scene_revision: self.status.scene_revision,
            },
            update,
            Destination {
                command_reply: reply,
                ..Destination::new(self.proposal_origin())
            },
        )
        .await;
    }

    pub(in crate::control::owner) fn prepare_brain(
        &mut self,
        input: BrainInput,
        reply: Option<Reply<()>>,
    ) {
        self.hud_command = match &input {
            BrainInput::Text(text)
                if self.command_origin != Some(CommandOrigin::CommittedSpeech) =>
            {
                Some(Arc::from(text.as_str()))
            }
            _ => None,
        };
        let mut work = self.work();
        let request = self.config.capture.clone();
        let scene = self.scene();
        let context = self.hud_context();
        let cues = self.feedback();
        self.active_command = None;
        let origin = self.proposal_origin();
        self.job = Some(Box::pin(async move {
            let result = async {
                work.wait(work.overlay.present_hud(scene, context)).await?;
                cues.send(HudCueKind::Phase(HudPhase::Thinking));
                if work.desktop.capabilities().capture {
                    work.capture(request).await?;
                }
                Ok(input)
            }
            .await;
            (work, Completion::Prompt(origin, reply, result))
        }));
    }

    fn stream_context(&self, deadline: Instant) -> Ctx {
        let mut ctx = self.context(CancellationToken::new());
        if self.models.capabilities.brain_audio_input || self.config.memory.enabled {
            // The transport takes a fixed Instant. For retained streams only the
            // owner can enforce the renewable turn deadline, so park that timer
            // beyond the session lifetime. Dropping either stream cancels it.
            ctx.deadline = Instant::now() + Duration::from_secs(u32::MAX.into());
        } else {
            ctx.deadline = deadline;
        }
        ctx
    }

    pub(in crate::control::owner) fn start_turn(&mut self, prompt: BrainInput) {
        let still_enabled = self.still_enabled();
        let committed = self.proposal_origin();
        if let Some(brain) = &mut self.dialogue
            && brain.dormant
            && brain.still_enabled == still_enabled
            && brain.connected()
        {
            brain.committed = committed;
            brain.dormant = false;
            brain.deadline = self.turn.as_ref().map(|t| t.deadline);
        } else {
            self.dialogue = Some(self.open_brain());
        }
        let brain = self.dialogue.as_mut().unwrap();
        let exchange = brain.exchange;
        brain.enqueue(prompt, self.last.as_ref(), self.status.scene_revision);
        self.emit(SessionFact::ExchangeBound {
            origin: self.proposal_origin(),
            exchange,
        });
    }

    fn open_brain(&mut self) -> Dialogue {
        let (input, mut rx) = mpsc::channel(128);
        let unread_feedback = Arc::new(AtomicUsize::new(0));
        let feedback_drained = Arc::new(Notify::new());
        let deadline = self
            .turn
            .as_ref()
            .map_or_else(|| Instant::now() + self.brain_timeout, |turn| turn.deadline);
        let mut ctx = self.stream_context(deadline);
        ctx.command_origin = self.command_origin;
        self.next_exchange += 1;
        let exchange = ExchangeRef {
            connection_id: ConnectionId(self.next_exchange),
            prompt_epoch: EpochId(0),
            stream_turn: 1,
            exchange_id: self.next_exchange,
        };
        let cancel = ctx.cancellation_token.clone().drop_guard();
        let unread = unread_feedback.clone();
        let drained = feedback_drained.clone();
        let inputs = stream::poll_fn(move |cx| {
            let item = rx.poll_recv(cx);
            if matches!(&item, Poll::Ready(Some(input)) if feedback(input))
                && unread.fetch_sub(1, Ordering::AcqRel) == 1
            {
                drained.notify_one();
            }
            item
        });
        let still_enabled = self.still_enabled();
        let audio = self.audio.clone();
        let snapshot = ExchangeSnapshot {
            handover: Arc::new(
                self.context
                    .handover(CapabilityRole::Brain, ctx.execution_mode),
            ),
            response: ResponseBinding {
                exchange,
                origin: self.proposal_origin(),
            },
            surface: self.binding.reference,
            deadline: Some(deadline),
            playback_precision: audio
                .as_ref()
                .map(|a| a.playback_precision())
                .unwrap_or_default(),
            playback: None,
            heard_revision: self.heard_revision,
            tool: None,
        };
        let (projection, tool_delta, correction_reset, events) =
            ExchangeContext::open_with_tool_delta(
                snapshot,
                move || audio.as_ref()?.playback_position(),
                || {
                    brain::STILL_EXPORT.sync_scope(still_enabled, || {
                        self.models.brain.open(ctx, inputs.boxed())
                    })
                },
            );
        Dialogue {
            projection,
            tool_delta: Some(tool_delta),
            correction_reset,
            still_enabled,
            playing: None,
            epoch: None,
            memory_reload: None,
            frames: TransmittedObservations::default(),
            baseline: None,
            input,
            events: events.fuse().peekable(),
            pending_feedback: VecDeque::new(),
            unread_feedback,
            feedback_drained,
            pending_audio: VecDeque::new(),
            finishing: 0,
            eof: false,
            deferred: VecDeque::new(),
            stream_generation: self.status.generation_id,
            committed: self.proposal_origin(),
            exchange,
            _cancel: cancel,
            deadline: Some(deadline),
            dormant: false,
        }
    }

    async fn stop_playback(&mut self) {
        self.audio_queue.clear();
        self.clear_playback();
        if let Some(audio) = &self.audio
            && let Err(error) = audio.flush_playback().await
        {
            self.report_error(error);
        }
    }

    fn record_heard_prefix(&mut self) {
        if let Some(playing) = self
            .dialogue
            .as_mut()
            .and_then(|brain| brain.playing.take())
            && let Some(audio) = &self.audio
        {
            audio.interrupted(crate::audio::heard_prefix(
                playing.key,
                playing.submitted,
                audio.playback_position(),
            ));
        }
    }

    async fn cancel_stream_speech(&mut self) {
        let Some(mut speech) = self.stream_speech.take() else {
            return;
        };
        if let Some(turn) = &mut self.turn {
            turn.speech_interrupted = true;
            turn.answer.clear();
        }
        if self.playback.is_some() {
            self.clear_playback();
        }
        match speech.interrupt().await {
            Ok(heard) => {
                if self.protected_input || self.shell.running() {
                    return;
                }
                self.heard_revision = self.heard_revision.saturating_add(1);
                if let Some(turn) = &mut self.turn
                    && !heard.text.is_empty()
                {
                    let remaining =
                        SessionMemory::MAX_CHARS.saturating_sub(turn.heard.chars().count());
                    let separator = if turn.heard.is_empty() { "" } else { " " };
                    turn.heard
                        .extend(separator.chars().chain(heard.text.chars()).take(remaining));
                }
            }
            Err(error) => self.report_error(error),
        }
    }

    async fn barge_in(&mut self) {
        self.record_heard_prefix();
        self.cancel_stream_speech().await;
        if let Some(pending) = &mut self.pending {
            if pending.withdraw(None) {
                self.record_outcome(CommandOutcome::Cancelled);
            }
            if let Some(brain) = &mut self.dialogue {
                brain.deferred.clear();
            }
            self.stop_playback().await;
            return;
        }
        if self.models.capabilities.brain_audio_input
            && let Some(mut brain) = self.dialogue.take()
        {
            // The opening PCM is already on this socket. Detach it during
            // cleanup so a drained job cannot reply to a withdrawn tool.
            let microphone = self.speech.take();
            brain.deferred.clear();
            brain.pending_feedback.clear();
            brain.frames = TransmittedObservations::default();
            // The old turn's frame is gone, but the retained connection still
            // requires delivery receipts. Legacy streams never start an epoch.
            if brain.epoch.is_some() {
                brain.frames.begin_epoch(None, self.status.scene_revision);
            }
            brain.finishing = 0;
            // A redirect can retain the existing voice grant, never mint one.
            let voice = self.voice_grant.take();
            if self.interrupt(Running).await.is_ok() {
                self.voice_grant = voice;
                self.begin_turn();
                brain.deadline = self.turn.as_ref().map(|t| t.deadline);
                brain.committed = self.proposal_origin();
                self.dialogue = Some(brain);
                self.speech = microphone;
                if let Err(error) = self.present().await {
                    self.pause_with_error(error).await;
                }
            }
            return;
        }
        self.interrupt_speech().await;
    }

    async fn interrupt_speech(&mut self) {
        self.record_heard_prefix();
        self.cancel_stream_speech().await;
        // Local STT owns the start of the next utterance, even after closing
        // the previous HTTP brain.
        let microphone = self.speech.take();
        let state = if microphone.is_some() {
            Listening
        } else {
            Ready
        };
        if self.interrupt(state).await.is_ok() {
            self.speech = microphone;
        }
    }

    pub(in crate::control::owner) fn respond(
        &mut self,
        mut reply: Destination,
        mut result: Result<ResultMsg, ControlError>,
    ) {
        if self.resume_gate == ResumeGate::HandoffPending {
            reply.inline = None;
            reply.post_frame = None;
            reply.tool = None;
        }
        if let Some(lease) = reply.grant.take() {
            self.authority.release(lease.id);
        }
        if reply.external {
            if self.shell.running()
                && matches!(
                    result,
                    Ok(ResultMsg::Planned { .. } | ResultMsg::Block(BlockOutcome::Planned { .. }))
                )
            {
                self.record_outcome(CommandOutcome::Planned);
            }
            self.external_result(result, reply.inline.map(|image| *image));
            return;
        }
        if !reply.local() && (self.instant_turn || reply.tool.is_some()) {
            match &result {
                Err(ControlError::Model(ModelError::Cancelled)) => {
                    self.record_outcome(CommandOutcome::Cancelled)
                }
                Ok(
                    ResultMsg::AppliedUnverified { .. }
                    | ResultMsg::Verified(Evidence {
                        verdict: Verdict::Uncertain { .. },
                        ..
                    }),
                ) => self.record_outcome(CommandOutcome::AppliedUnverified),
                Ok(ResultMsg::Planned { .. } | ResultMsg::Block(BlockOutcome::Planned { .. })) => {
                    self.record_outcome(CommandOutcome::Planned)
                }
                Ok(ResultMsg::Nack { .. }) if self.pending.is_some() || reply.discovery => {}
                Ok(
                    ResultMsg::Verified(Evidence {
                        verdict: Verdict::Confirmed { .. },
                        ..
                    })
                    | ResultMsg::Executed { .. }
                    | ResultMsg::StillExported { .. }
                    | ResultMsg::Block(BlockOutcome::Completed {
                        completed_steps: 1..,
                    }),
                ) => self.command_acted = true,
                Err(error) => self.record_failure(FailureDetail::from_control(error)),
                _ => self.record_outcome(CommandOutcome::Failed),
            }
        }
        if let Ok(ResultMsg::Executed { timings, .. }) = &mut result {
            timings.queued = reply.queued;
        }
        if let (Some(command_id), Some(brain)) = (reply.tool, &mut self.dialogue)
            && brain.connected()
        {
            // Even refusal must not implicitly upload the clean source or a local error.
            let result = match &result {
                Ok(msg @ ResultMsg::StillExported { .. }) => msg.clone(),
                _ if reply.still => ResultMsg::Failed(STILL_EXPORT_UNAVAILABLE.into()),
                Ok(msg) => msg.clone(),
                Err(error) => ResultMsg::Failed(error.to_string()),
            };
            let frame = self.last.as_ref().filter(|_| {
                !reply.still
                    && !reply.discovery
                    && !matches!(result, ResultMsg::StillExported { .. })
            });
            brain.enqueue(
                BrainInput::ToolResult { command_id, result },
                frame,
                self.status.scene_revision,
            );
            self.reset_response();
        }
        if let Some(caller) = reply.caller {
            let _ =
                caller.send(result.map(|message| (message, reply.post_frame.map(|frame| *frame))));
        } else if reply.command_reply.is_some() || (self.instant_turn && self.pending.is_none()) {
            let outcome = result.and_then(|msg| match msg {
                ResultMsg::AppliedUnverified { .. } if reply.command_reply.is_some() => Ok(()),
                ResultMsg::Failed(reason)
                | ResultMsg::AppliedUnverified { reason, .. }
                | ResultMsg::Block(BlockOutcome::Aborted { reason, .. }) => {
                    Err(ControlError::InvalidRequest(reason))
                }
                ResultMsg::Nack { reason, .. } if self.pending.is_none() && !reply.discovery => {
                    Err(ControlError::InvalidRequest(reason))
                }
                _ => Ok(()),
            });
            if let Some(caller) = reply.command_reply {
                let _ = caller.send(outcome);
            } else if let Err(error) = outcome {
                self.report_error(error);
            }
        }
    }

    async fn brain_error(&mut self, error: DialogueError) {
        let detail = match &error {
            DialogueError::Model(e) => FailureDetail::from_model(e),
            DialogueError::Limit(_) => {
                FailureDetail::new(FailureStage::Brain, FailureKind::Rejected)
            }
        };
        if let Some(pending) = &mut self.pending {
            pending.withdraw(None);
            self.record_failure(detail);
            self.dialogue = None;
            self.stop_playback().await;
            self.report_error(error);
        } else {
            if matches!(error, DialogueError::Model(ModelError::NoProgress(_))) {
                self.status.pause_cause = Some(PauseCause::NoProgress);
            }
            self.pause_failure(error, detail).await;
        }
    }

    // A tool result or a correction starts a fresh response in the same turn.
    fn reset_response(&mut self) {
        if let Some(mut speech) = self.stream_speech.take() {
            speech.abort_now();
        }
        self.stream_speech_closed = false;
        if let Some(turn) = &mut self.turn {
            turn.speech_interrupted = false;
            turn.answer.clear();
        }
    }

    pub(in crate::control::owner) async fn brain_event(
        &mut self,
        step: Result<BrainStep, DialogueError>,
    ) {
        let (event, stream) = match step {
            Ok(BrainStep::Cancelled) => {
                self.record_outcome(CommandOutcome::Cancelled);
                if let Some(pending) = &mut self.pending {
                    pending.withdraw(None);
                    self.dialogue = None;
                    self.stop_playback().await;
                } else {
                    let _ = self
                        .interrupt_with(Paused, ModelError::Cancelled.into())
                        .await;
                }
                return;
            }
            Ok(BrainStep::ToolDelta) => {
                self.stream_speech_closed = true;
                self.cancel_stream_speech().await;
                if let Some(turn) = &mut self.turn {
                    turn.answer.clear();
                }
                return;
            }
            Ok(BrainStep::CorrectionReset(ack)) => {
                self.reset_response();
                let _ = ack.send(());
                return;
            }
            Ok(BrainStep::Event(event, origin)) => (event, origin),
            Ok(BrainStep::Reject(envelope, origin, still)) => {
                self.respond(
                    Destination {
                        tool: Some(envelope.command_id),
                        still,
                        ..Destination::new(origin.proposal)
                    },
                    Ok(self.nack("Too many queued updates")),
                );
                return;
            }
            Err(error) => {
                self.brain_error(error).await;
                return;
            }
        };
        let origin = stream.proposal;
        let exchange = stream.exchange;
        if matches!(event, BrainEvent::Update { ref update, .. }
            if !matches!(update, Update::Cancelled(_) | Update::Ready(Action::Stop)))
            && self.spending_limit_reached()
        {
            self.pause_with_error("Session spending limit reached")
                .await;
            return;
        }
        let event = match event {
            BrainEvent::FrameReceipt { epoch, delivery } => {
                let brain = self.dialogue.as_mut().unwrap();
                if brain.epoch != Some(epoch)
                    || delivery.source.surface_id != self.binding.reference.surface_id
                    || delivery.recipient
                        != crate::models::FrameRecipient::Inference(brain.exchange)
                    || brain.baseline.is_some_and(|base| {
                        base.frame.stream_generation == delivery.frame.stream_generation
                            && delivery.frame.sequence <= base.frame.sequence
                    })
                {
                    return;
                }
                let Some(ack) =
                    delivery.inference_ack(brain.exchange, delivery.frame, brain.baseline)
                else {
                    return;
                };
                if delivery.acknowledged_baseline.is_none() {
                    brain.baseline = Some(delivery);
                }
                self.emit(SessionFact::ViewDelivered {
                    view_id: crate::desktop::ViewId(delivery.frame.sequence),
                    delivery,
                });
                BrainEvent::FrameDelivery {
                    epoch,
                    delivery: ack,
                }
            }
            event => event,
        };
        match event {
            BrainEvent::FrameReceipt { .. } => unreachable!(),
            BrainEvent::WaitingOnModel { elapsed_ms } => {
                tracing::warn!(target: "deskdive::control", elapsed_ms, "waiting_on_model");
                self.feedback().send(HudCueKind::Phase(HudPhase::Waiting));
            }
            BrainEvent::InputTranscript(text) => {
                if let Some(emit) = &self.runtime.transcript {
                    emit(TranscriptEntry::Final(&text));
                }
                if self.permits(&origin) && self.context.objective.is_none() {
                    self.context.set_objective(
                        self.turn_id,
                        text.chars()
                            .take(SessionMemory::MAX_CHARS)
                            .collect::<String>(),
                    );
                }
            }
            BrainEvent::FrameDelivery { epoch, delivery } => {
                let brain = self.dialogue.as_mut().unwrap();
                if brain.epoch == Some(epoch) {
                    let revision = self.status.scene_revision;
                    let skipped = self.last.as_ref().filter(|frame| {
                        matches!(delivery, crate::frame::FrameDelivery::Unchanged { observation_id, .. }
                            if observation_id == frame.observation_id && brain.frames.visible_id(observation_id, revision).is_none())
                    });
                    brain.frames.acknowledge(delivery);
                    if let Some(frame) = skipped
                        && brain
                            .frames
                            .visible_id(frame.observation_id, revision)
                            .is_some()
                    {
                        // Count the actual RGBA payload suppressed before encoding.
                        self.bytes_avoided += frame.frame.as_raw().len() as u64;
                    }
                }
            }
            BrainEvent::EpochStarted {
                connection_id,
                prompt_epoch,
            } => {
                let brain = self.dialogue.as_mut().unwrap();
                let started = PromptEpoch {
                    connection_id,
                    prompt_epoch,
                };
                if brain.epoch != Some(started) {
                    brain
                        .frames
                        .begin_epoch(self.last.as_ref(), self.status.scene_revision);
                    if brain
                        .epoch
                        .is_some_and(|old| old.connection_id != connection_id)
                    {
                        brain.exchange.stream_turn = 1;
                    }
                    brain.epoch = Some(started);
                    brain.baseline = None;
                    brain.exchange.connection_id = connection_id;
                    brain.exchange.prompt_epoch = prompt_epoch;
                    brain.flush_memory();
                    let exchange = brain.exchange;
                    if let Some(summary) = self.replacement_summary.take() {
                        self.context.finish_flush(&summary);
                    }
                    if self.permits(&origin) {
                        self.emit(SessionFact::ExchangeBound { origin, exchange });
                    }
                    if matches!(self.input_use, InputUse::Pointing(_)) {
                        self.remote.hint = None;
                        self.input_use = InputUse::Free;
                        if let Err(error) = self.paint_pointing().await {
                            self.report_error(error);
                        }
                    }
                }
            }
            BrainEvent::BarrierReady(rotation) => {
                // The socket can revoke a grant without emitting a turn event.
                // Recheck each offer. An empty input queue excludes a queued grant.
                let brain = self.dialogue.as_mut().unwrap();
                if brain.epoch == Some(rotation.epoch())
                    && brain.idle()
                    && brain.pending_audio.is_empty()
                    && brain.input.capacity() == brain.input.max_capacity()
                    && self.job.is_none()
                    && self.pending.is_none()
                    && self.active_command.is_none()
                    && !self.has_partial
                    && self.playback.is_none()
                    && self.audio_queue.is_empty()
                    && !self.audio.as_ref().is_some_and(|audio| audio.is_playing())
                {
                    let _ = brain.input.try_send(BrainInput::RotateEpoch(rotation));
                }
            }
            BrainEvent::Update { envelope, update } => {
                if !matches!(update, Update::Cancelled(_))
                    && (self.stream_speech.is_some() || !self.stream_speech_closed)
                    && self
                        .runtime
                        .voice_output
                        .as_ref()
                        .is_some_and(|v| v.stream_sentences())
                {
                    self.stream_speech_closed = true;
                    self.cancel_stream_speech().await;
                }
                if matches!(update, Update::Cancelled(_))
                    && self
                        .dialogue
                        .as_mut()
                        .is_some_and(|brain| brain.prune(&envelope))
                {
                    self.deferred_withdrawn();
                    return;
                }
                if matches!(update, Update::Cancelled(_))
                    && let Some(pending) = &mut self.pending
                {
                    if pending.withdraw(Some(&envelope.command_id)) {
                        self.record_outcome(CommandOutcome::Cancelled);
                    }
                    return;
                }
                let tool = (!matches!(
                    update,
                    Update::Begin(_) | Update::Delta(_) | Update::Cancelled(_)
                ))
                .then(|| envelope.command_id.clone());
                self.submit(
                    envelope,
                    update,
                    Destination {
                        tool,
                        exchange: Some(exchange),
                        ..Destination::new(origin)
                    },
                )
                .await;
            }
            BrainEvent::Audio(pcm) => {
                if self.audio.is_none() {
                    return;
                }
                let queued_samples: usize = self.audio_queue.iter().map(|(_, pcm)| pcm.len()).sum();
                if self.audio_queue.len() >= MAX_AUDIO_CHUNKS
                    || queued_samples.saturating_add(pcm.len()) > MAX_AUDIO_SAMPLES
                {
                    self.brain_error(DialogueError::Limit("Too many queued audio chunks"))
                        .await;
                    return;
                }
                self.audio_queue.push_back((exchange.stream_turn, pcm));
                self.start_playback();
            }
            BrainEvent::Finished => {
                if matches!(self.input_use, InputUse::Pointing(_)) {
                    self.retire_pointing();
                    if let Err(error) = self.paint_pointing().await {
                        self.report_error(error);
                    }
                }
                let brain = self.dialogue.as_mut().unwrap();
                if brain.dormant && brain.eof {
                    self.dialogue = None;
                } else {
                    brain.finishing += 1;
                }
            }
            BrainEvent::Interrupted => {
                let brain = self.dialogue.as_mut().unwrap();
                brain.advance_finished_turns();
                brain.exchange.stream_turn += 1;
                self.barge_in().await;
            }
            BrainEvent::ToolWithdrawn {
                command_id,
                turn_id,
            } => {
                let Some(brain) = &mut self.dialogue else {
                    return;
                };
                let authority = &brain.committed;
                if authority.session_id != self.status.session_id
                    || authority.generation_id != self.status.generation_id
                {
                    return;
                }
                let tool = ToolCall {
                    command_id,
                    origin,
                    exchange: Some(ExchangeRef {
                        stream_turn: turn_id,
                        ..exchange
                    }),
                };
                if let Some(pending) = &mut self.pending
                    && pending.matches_withdrawal(&tool)
                {
                    pending.withdraw(None);
                    self.record_outcome(CommandOutcome::Cancelled);
                    return;
                }
                if self.active_command.as_ref() == Some(&tool) {
                    // Sibling calls in the same turn still need their own results.
                    brain.deferred.retain(|step| {
                        !step.envelope().is_some_and(|(e, queued_turn)| {
                            queued_turn == turn_id && e.command_id == tool.command_id
                        })
                    });
                    brain.deadline = self.turn.as_ref().map(|t| t.deadline);
                    self.cancel_work();
                    self.audio_queue
                        .retain(|(chunk_turn, _)| *chunk_turn != turn_id);
                    let stop_audio = self.playing_turn == Some(turn_id);
                    if stop_audio {
                        self.clear_playback();
                    }
                    if self
                        .drain_cancelled(stop_audio, ModelError::Cancelled.into())
                        .await
                        .is_err()
                    {
                        let _ = self.interrupt(Paused).await;
                    } else {
                        self.start_playback();
                        self.feedback().send(HudCueKind::ActionFinished);
                    }
                    return;
                }
                let queued = brain.deferred.len();
                brain.deferred.retain(|step| {
                    !step.envelope().is_some_and(|(e, queued_turn)| {
                        queued_turn == turn_id
                            && e.command_id == tool.command_id
                            && e.session_id == authority.session_id
                            && e.generation_id == authority.generation_id
                    })
                });
                if brain.deferred.len() != queued {
                    self.deferred_withdrawn();
                }
            }
            BrainEvent::TextDelta(text) => {
                let stream_slice =
                    if let Some(turn) = self.turn.as_mut().filter(|turn| turn.origin == origin) {
                        turn.answer.extend(text.chars().take(
                            SessionMemory::MAX_CHARS.saturating_sub(turn.answer.chars().count()),
                        ));
                        (!self.stream_speech_closed
                            && !blocked(self.status.state)
                            && !self.protected_input
                            && !self.shell.running()
                            && !self.models.capabilities.brain_audio_output
                            && self.audio.is_some()
                            && self
                                .runtime
                                .voice_output
                                .as_ref()
                                .is_some_and(|v| v.stream_sentences()))
                        .then(|| turn.answer.clone())
                    } else {
                        None
                    };
                if let Some(slice) = stream_slice
                    && let Some(audio) = self.audio.clone()
                {
                    if self.stream_speech.is_none() {
                        let key = self.playback_key();
                        if let Ok(Some(speech)) = crate::models::voice_output::stream_sentences(
                            self.runtime.voice_output.clone(),
                            false,
                            audio,
                            key,
                            false,
                        ) {
                            self.stream_speech = Some(speech);
                        }
                    }
                    if let Some(speech) = &mut self.stream_speech {
                        speech.on_visible_text(&slice);
                    }
                }
                let _ = self.events.send(SessionEvent::Text(text));
            }
        }
    }

    fn playback_key(&self) -> PlaybackKey {
        static NEXT_OUTPUT: AtomicU64 = AtomicU64::new(1);
        PlaybackKey {
            epoch: self
                .dialogue
                .as_ref()
                .and_then(|brain| brain.epoch)
                .map(|e| e.prompt_epoch)
                .unwrap_or_default(),
            output_id: OutputId(NEXT_OUTPUT.fetch_add(1, Ordering::Relaxed)),
        }
    }

    pub(in crate::control::owner) fn speak_final(&mut self, text: &str) {
        use crate::models::voice_output;
        let brain_audio = self.models.capabilities.brain_audio_output;
        let (Some(output), Some(audio)) = (self.runtime.voice_output.clone(), self.audio.clone())
        else {
            return;
        };
        if !voice_output::eligible(true, brain_audio, text) {
            return;
        }
        let key = self.playback_key();
        let text = text.to_owned();
        // Owner drops this future on interruption, just like queued Brain audio.
        self.playback = Some(Box::pin(async move {
            if let Err(_error) = voice_output::play_final(
                Some(output.as_ref()),
                brain_audio,
                &text,
                audio.as_ref(),
                key,
            )
            .await
            {
                tracing::warn!(
                    target: "deskdive::control::owner::dialogue",
                    "voice_output_unavailable"
                );
            }
            Ok(())
        }));
    }

    pub(in crate::control::owner) fn start_playback(&mut self) {
        if self.playback.is_none()
            && let Some((turn_id, pcm)) = self.audio_queue.pop_front()
            && let Some(audio) = self.audio.clone()
        {
            self.playing_turn = Some(turn_id);
            let key = self.playback_key();
            let brain = self.dialogue.as_mut().expect("queued brain audio");
            let epoch = brain.epoch.map(|e| e.prompt_epoch).unwrap_or_default();
            if brain
                .playing
                .as_ref()
                .is_none_or(|p| p.turn != turn_id || p.key.epoch != epoch)
            {
                brain.playing = Some(Playing {
                    turn: turn_id,
                    key,
                    submitted: 0,
                });
            }
            let playing = brain.playing.as_mut().unwrap();
            playing.submitted += pcm.len();
            let key = playing.key;
            self.playback = Some(Box::pin(
                async move { audio.play_keyed_24k(key, pcm).await },
            ));
        }
    }

    pub(in crate::control::owner) fn draining_audio(&self) -> bool {
        self.dialogue
            .as_ref()
            .is_some_and(|brain| brain.finishing > 0 && brain.idle())
            && self.job.is_none()
            && self.pending.is_none()
            && self.playback.is_none()
            && self.audio.as_ref().is_some_and(|audio| audio.is_playing())
    }

    pub(in crate::control::owner) async fn dialogue_ready(&mut self) -> bool {
        if let Some(brain) = &self.dialogue
            && !brain.dormant
        {
            if brain.pending_feedback.len() > MAX_PENDING_FEEDBACK {
                self.brain_error(DialogueError::Limit("Too many pending responses"))
                    .await;
                return false;
            }
            if brain.finishing == 0 || !brain.idle() {
                return false;
            }
        }
        true
    }

    pub(in crate::control::owner) fn retire_dialogue(&mut self) {
        // Standalone submissions keep the client's observation, work generation
        // and progress guard across calls, including a series of queued steps.
        if !self.instant_turn && self.dialogue.as_ref().is_none_or(|brain| brain.dormant) {
            return;
        }
        // Keep the epoch channel available for local memory reloads between turns.
        if (self.models.capabilities.brain_audio_input || self.config.memory.enabled)
            && self
                .dialogue
                .as_ref()
                .is_some_and(|brain| brain.epoch.is_some() && brain.connected())
        {
            self.clear_turn();
            let brain = self.dialogue.as_mut().unwrap();
            brain.advance_finished_turns();
            brain.playing = None;
            brain.pending_audio.clear();
            brain.dormant = true;
            brain.deadline = None;
            self.progress = gate::ProgressGuard::default();
        } else if self.dialogue.is_some() {
            // The recognizer owns the next utterance, even as the old turn ends.
            let microphone = self.speech.take();
            self.retire_generation();
            self.speech = microphone;
        } else if self.instant_turn {
            self.status.generation_id += 1;
            self.repeats.reset();
            self.progress = gate::ProgressGuard::default();
            self.hud_command = None;
        }
        self.instant_turn = false;
    }
}

impl Owner {
    pub(in crate::control) fn listen(&mut self) {
        if self.muted {
            return;
        }
        let Some(audio) = self.audio.clone() else {
            return;
        };
        if !self.models.capabilities.speech_input {
            return;
        }
        let duplex = self.models.capabilities.brain_audio_input && !self.shell_selected();
        let events = self.events.clone();
        let pcm = audio
            .capture_16k()
            .inspect(move |chunk| {
                if let Err(error) = chunk {
                    tracing::warn!(
                        target: "deskdive::control::owner::dialogue",
                        "microphone_stopped"
                    );
                    let _ = events.send(SessionEvent::Error(error.to_string()));
                }
            })
            .take_while(|chunk| futures::future::ready(chunk.is_ok()))
            .filter_map(|chunk| futures::future::ready(chunk.ok()))
            .boxed();
        let ctx = self.context(CancellationToken::new());
        let (signal, stop) = mpsc::channel(1);
        self.stop = stop;
        self.speech = Some(Microphone {
            _cancel: ctx.cancellation_token.clone().drop_guard(),
            started_in: None,
            interrupted_running: None,
            check: None,
            transcript: self.runtime.transcript.clone(),

            onset: SpeechOnset::default(),
            events: SPEECH_STOP.sync_scope(signal, || {
                crate::models::speech::open_microphone(
                    self.models.speech.as_ref(),
                    ctx,
                    pcm,
                    &self.config,
                    None,
                    (!duplex).then_some(audio),
                )
            }),
        });
        if self.status.state == Ready {
            self.status.state = Listening;
        }
    }

    fn voice(&mut self, make: impl FnOnce(u64, u64) -> crate::overlay::VoiceLine) {
        if self.config.voice_transcript
            && !self.muted
            && !self.protected_input
            && matches!(self.status.state, Listening | Running | Ready)
        {
            self.voice_active = true;
            self.voice_revision += 1;
            let line = make(self.status.generation_id, self.voice_revision);
            self.feedback().send(HudCueKind::Voice(Some(line)));
        }
    }

    pub(in crate::control::owner) fn clear_voice(&mut self) {
        self.has_partial = false;
        if std::mem::take(&mut self.voice_active) {
            self.feedback().send(HudCueKind::Voice(None));
        }
    }

    pub(in crate::control::owner) fn partial(&mut self, text: String) {
        if text.is_empty() {
            if self.has_partial {
                self.clear_voice();
            }
        } else if self.status.state == Listening {
            self.has_partial = true;
            // A prefix may still become dictation. Only complete, local
            // scroll and clear phrases are eligible to show as a draft.
            let command = (!self.config.aliases.matches(&text)
                && matches!(
                    instant::parse(&text),
                    Some(Update::Ready(Action::Clear | Action::Scroll { .. }))
                ))
            .then_some(text.as_str());
            self.voice(|g, r| crate::overlay::VoiceLine::draft(g, r, command));
        }
    }

    fn ignored_voice(&mut self, reason: &str) {
        use crate::i18n::MsgKey;
        let key = match reason {
            "not_addressed" => MsgKey::SpeechNotAddressed,
            "check_failed" => MsgKey::CheckFailed,
            "check_timed_out" => MsgKey::TuiTimedOut,
            _ => return self.clear_voice(),
        };
        self.voice(|g, r| crate::overlay::VoiceLine::ignored(g, r, key));
    }

    fn check_address(&mut self, check_text: String, command_text: String) {
        if command_text.trim().is_empty() {
            self.speech
                .as_ref()
                .unwrap()
                .ignored("not_addressed", &check_text);
            self.ignored_voice("not_addressed");
            return;
        }
        let token = CancellationToken::new();
        let mut ctx = self.context(token.clone());
        ctx.command_origin = Some(CommandOrigin::CommittedSpeech);
        let origin = self.provisional_origin();
        let destination_generation = self.shell.generation;
        let mic = self.speech.as_mut().unwrap();
        let deadline = ctx.deadline;
        let transcript = mic.transcript.as_ref().map(|_| check_text.clone());
        let decision = self.models.decider.addressability_with_context(
            ctx,
            check_text,
            self.context.decider_projection().to_vec(),
        );
        let cancel = token.drop_guard();
        mic.check = Some(AddressCheck {
            transcript,
            decision: Box::pin(async move {
                let _cancel = cancel;
                let outcome = match tokio::time::timeout_at(deadline, decision).await {
                    Ok(Ok(AddressabilityVerdict::Command)) => AddressOutcome::Command,
                    Ok(Ok(AddressabilityVerdict::Uncertain)) => AddressOutcome::Uncertain,
                    Ok(Ok(AddressabilityVerdict::Ignore)) => AddressOutcome::NotAddressed,
                    Err(_) | Ok(Err(ModelError::DeadlineExceeded)) => AddressOutcome::CheckTimedOut,
                    Ok(Err(_)) => AddressOutcome::CheckFailed,
                };
                VoiceInput::Decided {
                    origin,
                    destination_generation,
                    text: command_text,
                    outcome,
                }
            }),
        });
    }

    pub(in crate::control::owner) async fn speech_event(&mut self, input: VoiceInput) {
        let event = match input {
            VoiceInput::Raw(Some(Ok(SpeechEvent::EmergencyStop))) => {
                let _ = self.interrupt(Terminated).await;
                return;
            }
            VoiceInput::Raw(event) => event,
            VoiceInput::Decided {
                origin,
                destination_generation,
                text,
                outcome,
            } => {
                let alias = self.config.aliases.matches(&text);
                let positive = matches!(outcome, AddressOutcome::Command);
                let ignored = if origin != self.provisional_origin()
                    || destination_generation != self.shell.generation
                {
                    Some("superseded")
                } else if !self.authority.is_active()
                    || self.status.state == Reviewing
                    || (self.voice_grant.is_none() && self.authority.current_owner().is_some())
                {
                    Some("interrupted")
                } else {
                    match outcome {
                        AddressOutcome::Uncertain if self.shell_selected() || alias => {
                            Some("not_addressed")
                        }
                        AddressOutcome::Command | AddressOutcome::Uncertain => None,
                        AddressOutcome::NotAddressed => Some("not_addressed"),
                        AddressOutcome::CheckFailed => Some("check_failed"),
                        AddressOutcome::CheckTimedOut => Some("check_timed_out"),
                    }
                };
                let mic = self.speech.as_mut().unwrap();
                if let Some(reason) = ignored {
                    mic.clear_check(reason);
                    self.ignored_voice(reason);
                    return;
                }
                mic.check = None;
                let show = self.config.voice_transcript
                    && positive
                    && !alias
                    && !gate::local_command(&text)
                    && !browser_candidate(&text)
                    && !matches!(instant::parse(&text), Some(Update::SemanticAction { .. }));
                let spoken = show.then(|| text.clone());
                if alias
                    || self.shell_selected()
                    || brain::is_disabled(&self.models.brain)
                    || self.status.state == Running
                    || self.job.is_some()
                    || (self.desktop.capabilities().capture && instant::parse(&text).is_some())
                {
                    self.route_command(CommandOrigin::CommittedSpeech, text, None, positive)
                        .await;
                } else {
                    if self.acquire_voice_grant().is_err() {
                        return;
                    }
                    self.begin_turn();
                    self.context.set_objective(self.turn_id, text.clone());
                    self.command_acted = false;
                    self.command_origin = Some(CommandOrigin::CommittedSpeech);
                    self.status.state = Running;
                    self.prepare_brain(BrainInput::Text(text), None);
                }
                if let Some(spoken) = spoken {
                    self.voice(|g, r| crate::overlay::VoiceLine::final_command(g, r, &spoken));
                }
                return;
            }
        };
        if let Some(emit) = &self.runtime.transcript {
            match &event {
                Some(Ok(SpeechEvent::Partial(text))) => emit(TranscriptEntry::Partial(text)),
                Some(Ok(SpeechEvent::Final(text))) => emit(TranscriptEntry::Final(text)),
                _ => {}
            }
        }
        if (matches!(self.status.state, Running | Reviewing)
            || self
                .speech
                .as_ref()
                .is_some_and(|mic| mic.interrupted_running == Some(self.status.generation_id)))
            && let Some(Ok(speech)) = &event
        {
            if let SpeechEvent::Partial(text) | SpeechEvent::Final(text) = speech {
                match addressed(&self.config, text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(text)
                    .trim()
                    .trim_end_matches(['.', '!', '。', '！'])
                    .to_lowercase()
                    .as_str()
                {
                    "stop"
                    | "emergency stop"
                    | "停止"
                    | "停"
                    | "стоп"
                    | "остановись"
                    | "экстренная остановка" => {
                        let _ = self.interrupt(Terminated).await;
                        return;
                    }
                    "cancel" | "取消" | "отмена" | "отмени" | "отменить" => {
                        let _ = self.interrupt(Paused).await;
                        return;
                    }
                    _ => {}
                }
            }
            if self.status.state == Reviewing {
                let mic = self.speech.as_mut().unwrap();
                mic.clear_check("interrupted");
                if let SpeechEvent::Final(text) = speech {
                    mic.ignored("interrupted", text);
                }
                return;
            }
        }
        let prompt = match event {
            Some(Ok(SpeechEvent::Partial(text))) => {
                let generation = self.status.generation_id;
                let mic = self.speech.as_mut().unwrap();
                if *mic.started_in.get_or_insert(generation) != generation {
                    return;
                }
                let command = addressed(&self.config, &text)
                    .unwrap_or_default()
                    .to_owned();
                self.partial(command);
                return;
            }
            Some(Ok(SpeechEvent::Final(text))) => {
                self.partial(String::new());
                let mic = self.speech.as_mut().unwrap();
                mic.interrupted_running = None;
                mic.clear_check("superseded");
                if mic
                    .started_in
                    .take()
                    .is_some_and(|generation| generation != self.status.generation_id)
                {
                    mic.ignored("superseded", &text);
                    return;
                }
                let command = addressed(&self.config, &text)
                    .unwrap_or_default()
                    .to_owned();
                if RememberIntent::parse(&command).is_some() || dictation(&command).is_some() {
                    self.record_heard_prefix();
                    self.command(CommandOrigin::CommittedSpeech, command, None)
                        .await;
                } else {
                    self.check_address(text, command);
                }
                return;
            }
            Some(Ok(SpeechEvent::SpeechEnded)) => {
                let mic = self.speech.as_mut().unwrap();
                mic.started_in = None;
                mic.interrupted_running = None;
                // The recognizer emits SpeechEnded immediately after Final.
                // The final still owns its pending decision until the next onset.
                self.partial(String::new());
                return;
            }
            Some(Ok(SpeechEvent::Audio(pcm)))
                if self.models.capabilities.brain_audio_input
                    && !self.shell_selected()
                    && !self.config.wake_enabled =>
            {
                if self.dialogue.as_ref().is_some_and(|brain| !brain.dormant)
                    && self.spending_limit_reached()
                {
                    self.pause_with_error("Session spending limit reached")
                        .await;
                    return;
                }
                let audio_playing = self.audio.as_ref().is_some_and(|audio| audio.is_playing());
                if self.job.is_none()
                    && self.playback.is_none()
                    && !audio_playing
                    && let Some(brain) = &mut self.dialogue
                    && brain.finished_now()
                {
                    brain.finishing = brain.finishing.max(1);
                    let _ = self.settle_turn().await;
                }
                if let Some(brain) = &mut self.dialogue
                    && !brain.dormant
                    && !brain.eof
                    && matches!(
                        self.authority.current_owner(),
                        None | Some(crate::control::GrantOwner::Voice)
                    )
                {
                    brain.send_audio(pcm);
                    return;
                }
                let gate = &mut self.speech.as_mut().unwrap().onset;
                if audio_playing {
                    *gate = SpeechOnset::default();
                    return;
                }
                let Some(onset) = gate.push(pcm) else {
                    return;
                };
                if self.voice_grant.is_none() && self.authority.current_owner().is_some() {
                    return;
                }
                self.partial(String::new());
                if self.job.is_some() || self.dialogue.as_ref().is_some_and(|brain| !brain.dormant)
                {
                    let microphone = self.speech.take();
                    if self.interrupt(Running).await.is_err() {
                        return;
                    }
                    self.speech = microphone;
                }
                if self.acquire_voice_grant().is_err() {
                    return;
                }
                self.begin_turn();
                BrainInput::Audio(onset)
            }
            Some(Ok(SpeechEvent::SpeechStarted)) => {
                self.clear_voice();
                self.speech.as_mut().unwrap().clear_check("superseded");
                let audio_playing = self.audio.as_ref().is_some_and(|audio| audio.is_playing());
                let interrupted =
                    (self.status.state == Running || self.playback.is_some() || audio_playing)
                        && !self.shell.running()
                        && !self.config.wake_enabled;
                if interrupted {
                    self.interrupt_speech().await;
                }
                if let Some(mic) = &mut self.speech {
                    mic.interrupted_running = interrupted.then_some(self.status.generation_id);
                    mic.started_in = Some(self.status.generation_id);
                }
                return;
            }
            Some(Err(ModelError::DeadlineExceeded)) => {
                self.partial(String::new());
                self.speech = None;
                self.listen();
                return;
            }
            None | Some(Err(_)) => {
                self.partial(String::new());
                if let Some(Err(_)) = event {
                    tracing::warn!(
                        target: "deskdive::control::owner::dialogue",
                        "voice_input_stopped"
                    );
                }
                self.speech = None;
                if self.status.state == Listening {
                    self.status.state = Ready;
                    let _ = self.present().await;
                }
                return;
            }
            _ => return,
        };
        self.command_acted = false;
        self.command_origin = None;
        self.status.state = Running;
        self.prepare_brain(prompt, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio::{MockAudio, PlaybackPosition},
        models::{
            Brain, Input, PlaybackPrecision, VoiceOutput,
            routing::{RoutingConfig, build_models},
        },
    };

    struct Replies;

    impl Brain for Replies {
        fn open(&self, _: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
            input
                .map(|item| {
                    Ok(BrainEvent::TextDelta(match item {
                        BrainInput::Text(text) => text,
                        BrainInput::ToolResult { .. } => "Done".into(),
                        _ => panic!("unexpected input"),
                    }))
                })
                .boxed()
        }
    }

    #[derive(Default)]
    struct Voice {
        stream_sentences: bool,
        spoken: Mutex<Vec<String>>,
    }

    impl VoiceOutput for Voice {
        fn stream_sentences(&self) -> bool {
            self.stream_sentences
        }

        fn synthesize<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<Pcm, ModelError>> {
            self.spoken.lock().unwrap().push(text.to_owned());
            Box::pin(async { Ok(vec![1; 480]) })
        }

        fn play_stream<'a>(
            &'a self,
            text: &'a str,
            audio: &'a dyn AudioBackend,
            key: PlaybackKey,
        ) -> BoxFuture<'a, Result<usize, ModelError>> {
            Box::pin(async move {
                let pcm = self.synthesize(text).await?;
                let samples = pcm.len();
                audio.play_keyed_24k(key, pcm).await.unwrap();
                if !self.stream_sentences {
                    // Hold the final response open after the first packet.
                    return std::future::pending().await;
                }
                Ok(samples)
            })
        }
    }

    fn speaking_owner(text: &str, stream_sentences: bool) -> (Owner, Arc<MockAudio>) {
        speaking_owner_with(
            text,
            Arc::new(Replies),
            Arc::new(Voice {
                stream_sentences,
                ..Default::default()
            }),
        )
    }

    fn speaking_owner_with(
        text: &str,
        brain: Arc<dyn Brain>,
        voice: Arc<Voice>,
    ) -> (Owner, Arc<MockAudio>) {
        let audio = Arc::new(MockAudio::new());
        let mut models = build_models(&RoutingConfig::default()).unwrap();
        models.brain = brain;
        models.capabilities.speech_input = true;
        let mut owner = Owner::new(
            ControlConfig::default(),
            Arc::new(crate::desktop::FakeDesktop::new()),
            Arc::new(crate::overlay::FakeOverlay::new()),
            Some(audio.clone()),
            models,
            ControlRuntime {
                voice_output: Some(voice),
                ..Default::default()
            },
        );
        owner.status.state = Running;
        owner.begin_turn();
        owner.start_turn(BrainInput::Text(text.into()));
        (owner, audio)
    }

    async fn next_reply(owner: &mut Owner) {
        let reply = owner
            .dialogue
            .as_mut()
            .unwrap()
            .next_event(false, false, false, &owner.status)
            .now_or_never()
            .unwrap();
        owner.brain_event(reply).await;
    }

    #[tokio::test]
    async fn late_tool_keeps_only_confirmed_narration_in_history_and_final_text_in_report() {
        for (precision, expected) in [
            (PlaybackPrecision::Confirmed, "assistant: First. Done"),
            (PlaybackPrecision::Unknown, "assistant: Done"),
        ] {
            let (mut owner, audio) = speaking_owner("First. Unheard.", true);
            next_reply(&mut owner).await;
            tokio::task::yield_now().await;
            assert_eq!(audio.playback().len(), 2);
            audio.set_playback_position(Some(PlaybackPosition {
                key: audio.playback_key().unwrap(),
                precision,
                samples: 600,
            }));
            owner.brain_event(Ok(BrainStep::ToolDelta)).await;
            assert!(!audio.is_playing());
            owner.respond(
                Destination {
                    tool: Some("export".into()),
                    ..Destination::new(owner.proposal_origin())
                },
                Ok(ResultMsg::StillExported { observation_id: 1 }),
            );
            next_reply(&mut owner).await;
            let (tx, rx) = oneshot::channel();
            owner.terminal = Some(tx);
            owner.finish_command();
            let report = rx.await.unwrap().unwrap();
            assert_eq!(report.text.as_deref(), Some("Done"));
            assert_eq!(owner.context.conversation.summary(), expected);
        }
    }

    #[tokio::test]
    async fn corrected_tool_batch_replaces_buffered_narration_in_report_history_and_speech() {
        use crate::models::{ProfileConfig, exchange::http_reply};
        use serde_json::json;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let brain = brain::build(
            &ProfileConfig {
                adapter: "openai-compat".into(),
                endpoint: Some(format!("http://{}/v1", listener.local_addr().unwrap())),
                model: Some("local".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let voice = Arc::new(Voice {
            stream_sentences: true,
            ..Default::default()
        });
        let (mut owner, _) = speaking_owner_with("Inspect", brain, voice.clone());
        let (tx, mut rx) = oneshot::channel();
        owner.terminal = Some(tx);
        let server = async {
            let call = json!({"index":0,"id":"bad","function":{"name":"inspect","arguments":"{"}});
            let delta = json!({"content":"narration.","tool_calls":[call]});
            http_reply(
                &listener,
                &[
                    json!({"choices":[{"delta":{"content":"Draft "}}]}),
                    json!({"choices":[{"delta":delta,"finish_reason":"tool_calls"}]}),
                ],
            )
            .await;
            http_reply(
                &listener,
                &[json!({"choices":[{"delta":{"content":"Final answer"},"finish_reason":"stop"}]})],
            )
            .await;
        };
        let run = async {
            loop {
                let step = owner
                    .dialogue
                    .as_mut()
                    .unwrap()
                    .next_event(false, false, false, &owner.status)
                    .await;
                let finished = matches!(step, Ok(BrainStep::Event(BrainEvent::Finished, _)));
                owner.brain_event(step).await;
                if finished {
                    break;
                }
            }
            owner.settle_turn().await;
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(run, server) })
            .await
            .unwrap();
        let report = rx.try_recv().unwrap().unwrap();
        assert_eq!(report.text.as_deref(), Some("Final answer"));
        assert_eq!(
            owner.context.conversation.summary(),
            "assistant: Final answer"
        );
        owner.playback.take().unwrap().await.unwrap();
        assert_eq!(*voice.spoken.lock().unwrap(), ["Final answer"]);
    }

    #[tokio::test]
    async fn interrupted_unverified_turn_commits_only_the_heard_prefix() {
        let (mut owner, audio) = speaking_owner("First. Unheard.", true);
        owner.record_outcome(CommandOutcome::AppliedUnverified);
        next_reply(&mut owner).await;
        tokio::task::yield_now().await;
        assert_eq!(audio.playback().len(), 2);
        audio.set_playback_position(Some(PlaybackPosition {
            key: audio.playback_key().unwrap(),
            precision: PlaybackPrecision::Confirmed,
            samples: 600,
        }));
        let (tx, rx) = oneshot::channel();
        owner.terminal = Some(tx);
        owner.interrupt_speech().await;
        let report = rx.await.unwrap().unwrap();
        assert_eq!(report.outcome, CommandOutcome::AppliedUnverified);
        assert_eq!(owner.context.conversation.summary(), "assistant: First.");
        assert_eq!(report.text, None);
        assert!(!audio.is_playing());
    }

    #[tokio::test]
    async fn paused_unverified_turn_commits_only_the_heard_prefix() {
        let (mut owner, audio) = speaking_owner("First. Unheard.", true);
        owner.record_outcome(CommandOutcome::AppliedUnverified);
        next_reply(&mut owner).await;
        tokio::task::yield_now().await;
        assert_eq!(audio.playback().len(), 2);
        audio.set_playback_position(Some(PlaybackPosition {
            key: audio.playback_key().unwrap(),
            precision: PlaybackPrecision::Confirmed,
            samples: 600,
        }));
        let (tx, rx) = oneshot::channel();
        owner.terminal = Some(tx);
        owner.interrupt(Paused).await.unwrap();
        let report = rx.await.unwrap().unwrap();
        assert_eq!(report.outcome, CommandOutcome::AppliedUnverified);
        assert_eq!(owner.context.conversation.summary(), "assistant: First.");
        assert_eq!(report.text, None);
        assert!(!audio.is_playing());
    }

    #[tokio::test]
    async fn cancelled_brain_unverified_turn_commits_only_the_heard_prefix() {
        let (mut owner, audio) = speaking_owner("First. Unheard.", true);
        owner.record_outcome(CommandOutcome::AppliedUnverified);
        next_reply(&mut owner).await;
        tokio::task::yield_now().await;
        assert_eq!(audio.playback().len(), 2);
        audio.set_playback_position(Some(PlaybackPosition {
            key: audio.playback_key().unwrap(),
            precision: PlaybackPrecision::Confirmed,
            samples: 600,
        }));
        let (tx, rx) = oneshot::channel();
        owner.terminal = Some(tx);
        owner.brain_event(Ok(BrainStep::Cancelled)).await;
        let report = rx.await.unwrap().unwrap();
        assert_eq!(report.outcome, CommandOutcome::AppliedUnverified);
        assert_eq!(owner.context.conversation.summary(), "assistant: First.");
        assert_eq!(report.text, None);
        assert!(!audio.is_playing());
    }

    async fn final_playback(stream_sentences: bool) -> (Owner, Arc<MockAudio>) {
        let (mut owner, audio) = speaking_owner("Done", stream_sentences);
        next_reply(&mut owner).await;
        let origin = owner.dialogue.as_ref().unwrap().origin();
        owner
            .brain_event(Ok(BrainStep::Event(BrainEvent::Finished, origin)))
            .await;
        owner.settle_turn().await;
        assert_eq!(owner.status.state, Listening);
        (owner, audio)
    }

    #[tokio::test]
    async fn speech_started_flushes_device_after_playback_submission_finishes() {
        let (mut owner, audio) = final_playback(true).await;
        owner.playback.take().unwrap().await.unwrap();
        assert!(audio.is_playing());

        owner
            .speech_event(VoiceInput::Raw(Some(Ok(SpeechEvent::SpeechStarted))))
            .await;
        assert!(!audio.is_playing());
        assert!(owner.speech.is_some());
        assert_eq!(owner.status.state, Listening);
    }

    #[tokio::test]
    async fn speech_started_stops_final_playback_after_returning_to_listening() {
        let (mut owner, audio) = final_playback(false).await;
        assert!(owner.playback.as_mut().unwrap().now_or_never().is_none());
        assert!(audio.is_playing());

        owner
            .speech_event(VoiceInput::Raw(Some(Ok(SpeechEvent::SpeechStarted))))
            .await;
        assert!(!audio.is_playing());
        assert!(owner.playback.is_none());
        assert!(owner.speech.is_some());
        assert_eq!(owner.status.state, Listening);
    }
}

#[path = "control_support.rs"]
pub mod support;

use deskdive::{
    control::*,
    desktop::*,
    models::{BrainEvent, BrainInput, ModelBundle, NoopDecider, Target, brain::MotorMode},
    overlay::HudPresentation,
    session_events::{SessionEvent, SessionEventStream, SessionFact},
};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::BoxStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use support::{Harness, config, envelope};
use tokio::time::{Duration, timeout};
use tokio_util::sync::CancellationToken;

fn text(value: &str) -> ActionBlockStep {
    ActionBlockStep::TypeText { text: value.into() }
}

fn move_step() -> ActionBlockStep {
    ActionBlockStep::Move {
        target: Target::Point(NormPoint { x: 0.5, y: 0.5 }),
    }
}

async fn start(mode: ExecutionMode, enabled: bool) -> (Arc<Harness>, ControlHandle) {
    let io = Arc::new(Harness::default());
    let handle = io
        .start_with_config(ControlConfig {
            execution_mode: mode,
            action_block_enabled: enabled,
            ..config()
        })
        .await;
    (io, handle)
}

async fn submit(handle: &ControlHandle, steps: Vec<ActionBlockStep>) -> ResultMsg {
    handle
        .submit(
            envelope(&handle.status().await.unwrap()),
            Update::Block(ActionBlock::new(steps).unwrap()),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn bounded_opt_in_only() {
    for steps in [vec![], vec![text("a"); 4], vec![text("a"), text("")]] {
        assert!(ActionBlock::new(steps).is_err());
    }
    for (mode, enabled) in [
        (ExecutionMode::Standard, false),
        (ExecutionMode::Guide, true),
    ] {
        let (io, h) = start(mode, enabled).await;
        assert!(matches!(
            submit(&h, vec![text("a"); 3]).await,
            ResultMsg::Failed(_)
        ));
        assert!(io.applied.lock().unwrap().is_empty());
        assert_eq!(io.captures.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn dry_run_previews_without_actuation() {
    let (io, h) = start(ExecutionMode::DryRun, true).await;
    let click = |x| ActionBlockStep::Click {
        target: deskdive::models::Target::Point(NormPoint { x, y: 0.5 }),
        button: MouseButton::Left,
        count: 1,
    };
    let steps = vec![click(0.), ActionBlockStep::Wait { ms: 60000 }, click(1.)];
    assert_eq!(
        submit(&h, steps).await,
        ResultMsg::Block(BlockOutcome::Planned { planned_steps: 3 })
    );
    assert!(io.applied.lock().unwrap().is_empty());
    assert!(io.goals.lock().unwrap().is_empty());
    let HudPresentation::DryRun(previews) = io.preview_surface.presentation() else {
        panic!("missing preview")
    };
    assert_eq!(
        previews
            .iter()
            .map(|p| p.step_index.unwrap().get())
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert!(matches!(
        previews[1].geometry,
        deskdive::overlay::PreviewGeometry::Drag {
            from: (-20, _),
            to: (619, _)
        }
    ));
}

#[tokio::test]
async fn standard_executes_in_order() {
    let (io, h) = start_editor(ExecutionMode::Standard).await;
    assert_eq!(
        submit(
            &h,
            vec![text("a"), ActionBlockStep::Wait { ms: 1 }, text("b")]
        )
        .await,
        ResultMsg::Block(BlockOutcome::Completed { completed_steps: 3 })
    );
    let applied = io.applied.lock().unwrap();
    assert!(
        matches!(&applied[..], [(_,Primitive::Text(a)),(_,Primitive::Text(b))] if a=="a" && b=="b")
    );
}

#[tokio::test(start_paused = true)]
async fn popup_during_block_preserves_prior_and_partial_dispatch_receipts() {
    for between_presses in [false, true] {
        let io = Arc::new(Harness::default());
        let bounds = Rect {
            x: -100,
            y: 0,
            width: 100,
            height: 100,
        };
        let desktop = Arc::new(
            FakeDesktop::with_monitors(vec![MonitorInfo {
                id: "primary".into(),
                primary: true,
                bounds,
                scale_factor: 1.,
                work_area: None,
            }])
            .unwrap(),
        );
        let window = WindowInfo {
            id: "editor".into(),
            title: "Draft".into(),
            app: Some("Editor".into()),
            bounds: Some(bounds),
            editable: None,
        };
        desktop.set_active_window(Some(window.clone()));
        let mut cfg = ControlConfig {
            action_block_enabled: true,
            ..config()
        };
        cfg.session_events.enabled = true;
        let control = start_control(
            cfg,
            desktop.clone(),
            io.clone(),
            None,
            ModelBundle {
                brain: io.clone(),
                speech: io.clone(),
                motor: io.clone(),
                verify: io.clone(),
                decider: Arc::new(NoopDecider),
                capabilities: io.capabilities,
            },
        )
        .await
        .unwrap();
        control.observe(Default::default()).await.unwrap();
        let mut frame = image::RgbaImage::new(100, 100);
        frame.get_pixel_mut(50, 50).0[0] = 255;
        desktop.set_frame(frame).unwrap();
        let mut events = desktop.events();
        let steps = vec![
            ActionBlockStep::PressKey {
                chord: vec!["Tab".into()],
            },
            ActionBlockStep::Click {
                target: Target::Point(NormPoint { x: 1., y: 0.5 }),
                button: MouseButton::Left,
                count: 2,
            },
            text("tail"),
        ];
        let mut task = Box::pin(submit(&control, steps));
        let mut keys = Vec::new();
        let mut buttons = Vec::new();
        loop {
            tokio::select! {
                result = &mut task => panic!("block finished before popup: {result:?}"),
                event = events.next() => {
                    let event = event.unwrap().unwrap();
                    match event.kind {
                        InputKind::Key { key, pressed } => keys.push((key, pressed)),
                        InputKind::Motion { .. } if !between_presses => break,
                        InputKind::Button { pressed, .. } => {
                            assert!(between_presses && pressed);
                            buttons.push(pressed);
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        assert_eq!(keys, [("Tab".into(), true), ("Tab".into(), false)]);
        desktop.set_active_window(Some(WindowInfo {
            id: "popup".into(),
            ..window
        }));
        let result = timeout(Duration::from_secs(2), task).await.unwrap();
        assert!(matches!(result, ResultMsg::Block(BlockOutcome::Aborted {
            completed_steps: 1, planned_steps: 2, reason, ..
        }) if reason == "stale_target"));
        while let Some(Some(event)) = events.next().now_or_never() {
            match event.unwrap().kind {
                InputKind::Button { pressed, .. } => buttons.push(pressed),
                InputKind::Motion { .. } => {}
                other => panic!("unintended input after popup: {other:?}"),
            }
        }
        assert_eq!(
            buttons,
            if between_presses {
                vec![true, false]
            } else {
                vec![]
            }
        );
        assert_eq!(
            desktop.recorded(),
            [Primitive::Key {
                chord: vec!["Tab".into()]
            }]
        );
        assert!(desktop.held_inputs().unwrap().clear());
        assert!(io.checks.lock().unwrap().is_empty());

        let reader = control.session_events().await.unwrap();
        let settled = reader
            .read_after(0)
            .into_iter()
            .filter(|event| matches!(event.fact, SessionFact::ActuationSettled { .. }))
            .collect::<Vec<_>>();
        let [first, second] = settled.as_slice() else {
            panic!("{settled:?}")
        };
        let SessionFact::ActuationSettled {
            step: first_step,
            dispatch,
            evidence,
            reason,
            held_inputs,
            ..
        } = &first.fact
        else {
            unreachable!()
        };
        assert_eq!(first_step.step_index, 0);
        assert_eq!(*dispatch, DispatchDisposition::Dispatched);
        assert!(evidence.dispatched_against.is_some());
        assert_eq!(*reason, None);
        assert_eq!(*held_inputs, (&HeldInputs::default()).into());
        let SessionFact::ActuationSettled {
            step: second_step,
            dispatch,
            evidence,
            reason,
            held_inputs,
            ..
        } = &second.fact
        else {
            unreachable!()
        };
        assert_eq!(second_step.origin, first_step.origin);
        assert_eq!(second_step.proposal_id, first_step.proposal_id);
        assert_eq!(second_step.step_index, 1);
        assert_eq!(
            *dispatch,
            if between_presses {
                DispatchDisposition::Partial
            } else {
                DispatchDisposition::NotDispatched
            }
        );
        assert_eq!(evidence.dispatched_against.is_some(), between_presses);
        assert_eq!(*reason, Some(RefusalCode::StaleTarget));
        assert_eq!(*held_inputs, (&HeldInputs::default()).into());
        assert_eq!(evidence.observed_after, None);

        // A canonical settlement must carry held-input counts even when zero.
        for event in &settled {
            let mut wire = serde_json::to_value(event).unwrap();
            assert_eq!(
                serde_json::from_value::<SessionEvent>(wire.clone()).unwrap(),
                *event
            );
            assert!(
                wire["fact"]["actuation_settled"]
                    .as_object_mut()
                    .unwrap()
                    .remove("held_inputs")
                    .is_some()
            );
            assert!(serde_json::from_value::<SessionEvent>(wire).is_err());
        }
        control.observe(Default::default()).await.unwrap();
        let retained = reader
            .read_after(0)
            .into_iter()
            .filter(|event| matches!(event.fact, SessionFact::ActuationSettled { .. }))
            .collect::<Vec<_>>();
        assert_eq!(retained, settled);
    }
}

// Let a real input edge set the dispatch marker, then fail the next unit.
#[derive(Default)]
struct InterruptedText(FakeDesktop);

impl DesktopBackend for InterruptedText {
    fn preflight<'a>(&'a self, target: &'a TargetBinding) -> BoxFuture<'a, CheckResult> {
        self.0.preflight(target)
    }
    fn text_entry_evidence(&self) -> BoxFuture<'_, Result<TextEntryEvidence, DesktopError>> {
        self.0.text_entry_evidence()
    }
    fn observe(&self, request: CaptureRequest) -> BoxFuture<'_, Result<Observation, DesktopError>> {
        self.0.observe(request)
    }
    fn apply(
        &self,
        id: u64,
        p: Primitive,
        token: CancellationToken,
    ) -> BoxFuture<'_, Result<Receipt, DesktopError>> {
        Box::pin(async move {
            let Primitive::Text(text) = p else {
                panic!("expected text")
            };
            self.0
                .apply(id, Primitive::Text(text[..1].into()), token.clone())
                .await?;
            if text == "short" {
                return Err(DesktopError::Backend("short write".into()));
            }
            self.0.set_active_window(None);
            self.0
                .apply(id, Primitive::Text(text[1..].into()), token)
                .await
        })
    }
    fn events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        self.0.events()
    }
    fn release_all_inputs(&self) -> BoxFuture<'_, Result<(), DesktopError>> {
        self.0.release_all_inputs()
    }
    fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }
}

async fn interrupted_text(
    mode: ExecutionMode,
    review_policy: ReviewPolicy,
) -> (ControlHandle, Arc<InterruptedText>, Arc<Harness>) {
    let io = Arc::new(Harness::default());
    let desktop = Arc::new(InterruptedText::default());
    let mut cfg = ControlConfig {
        execution_mode: mode,
        review_policy,
        action_block_enabled: true,
        ..config()
    };
    cfg.session_events.enabled = true;
    let c = start_control(
        cfg,
        desktop.clone(),
        io.clone(),
        None,
        ModelBundle {
            brain: io.clone(),
            speech: io.clone(),
            motor: io.clone(),
            verify: io.clone(),
            decider: Arc::new(NoopDecider),
            capabilities: io.capabilities,
        },
    )
    .await
    .unwrap();
    (c, desktop, io)
}

#[tokio::test]
async fn partial_text_aborts_the_block_without_counting_the_prefix_or_running_the_tail() {
    for review_policy in [
        ReviewPolicy::Standard,
        ReviewPolicy::Reduced,
        ReviewPolicy::Unattended,
    ] {
        check_partial_text(review_policy).await;
    }
}

async fn check_partial_text(review_policy: ReviewPolicy) {
    let (c, desktop, _) = interrupted_text(ExecutionMode::Standard, review_policy).await;
    let outcome = submit(
        &c,
        vec![
            ActionBlockStep::Wait { ms: 1 },
            text("prefix"),
            text("tail"),
        ],
    )
    .await;
    assert!(
        matches!(&outcome, ResultMsg::Block(BlockOutcome::Aborted {
        completed_steps: 1, planned_steps: 2, reason, ..
    }) if reason == "stale_target"),
        "{outcome:?}"
    );
    assert_eq!(desktop.0.recorded(), [Primitive::Text("p".into())]);
    assert!(desktop.0.held_inputs().unwrap().clear());
    let facts = c.session_events().await.unwrap().read_after(0);
    assert!(facts.iter().any(|event| matches!(
        event.fact,
        SessionFact::ActuationSettled {
            dispatch: DispatchDisposition::Partial,
            reason: Some(RefusalCode::StaleTarget),
            ..
        }
    )));
    assert!(facts.iter().any(|event| matches!(
        event.fact,
        SessionFact::TurnClosed {
            outcome: CommandOutcome::AppliedUnverified,
            ..
        }
    )));
}

#[tokio::test]
async fn reviewed_prefix_wins_over_stale_target_and_short_writes_remain_uncertain() {
    for (value, dispatch) in [
        ("prefix", DispatchDisposition::Partial),
        ("short", DispatchDisposition::Uncertain),
    ] {
        let (c, desktop, io) =
            interrupted_text(ExecutionMode::StepConfirm, ReviewPolicy::Standard).await;
        let mut outcomes = c.review_outcomes();
        let message = c
            .submit(
                envelope(&c.status().await.unwrap()),
                Update::Ready(Action::Text(value.into())),
            )
            .await
            .unwrap();
        assert!(matches!(message, ResultMsg::Nack { .. }));
        io.confirm(io.last_review().review_id);
        let (_, message) = timeout(Duration::from_secs(2), outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        let message = message.unwrap();
        assert!(
            matches!(message, ResultMsg::AppliedUnverified { .. }),
            "{message:?}"
        );
        assert_eq!(message.wire_payload()["retryable"], false);
        assert_eq!(desktop.0.recorded().len(), 1);
        assert!(io.checks.lock().unwrap().is_empty());
        assert!(c.session_events().await.unwrap().read_after(0).iter().any(|e| matches!(
            e.fact, SessionFact::ActuationSettled {dispatch: actual, ..} if actual == dispatch
        )));
    }
}

#[tokio::test]
async fn correlated_partial_text_returns_the_same_non_retryable_receipt_on_lookup() {
    use deskdive::host::{
        ActRequest, Assessment, ExternalAction, ExternalHost, ExternalReply,
        ExternalRequest as Request, RequestId, RequestState, SubmissionOutcome,
    };
    let (c, desktop, _) = interrupted_text(ExecutionMode::Standard, ReviewPolicy::Standard).await;
    let ExternalReply::Registered(caps) = c.request(Request::RegisterClient).await.unwrap() else {
        panic!()
    };
    let client = caps.client_scope;
    c.request(Request::BeginTurn {
        client,
        request_id: RequestId(1),
    })
    .await
    .unwrap();
    let ExternalReply::Image { viewport, .. } = c
        .request(Request::Observe {
            client,
            include_image: true,
            monitor_id: None,
            roi: None,
            max_size: None,
            since_observation_id: None,
        })
        .await
        .unwrap()
    else {
        panic!()
    };
    let request_id = RequestId(2);
    let request = Request::Act {
        client,
        request_id,
        action: ActRequest {
            action: ExternalAction::Update(Update::Ready(Action::Text("prefix".into()))),
            observation: viewport.source,
            options: Default::default(),
            coordinates: Default::default(),
        },
    };
    let result = c.request(request.clone()).await.unwrap();
    assert!(
        matches!(&result, ExternalReply::Result(RequestState::Submitted(reply))
        if matches!(reply.outcome, SubmissionOutcome::Applied {verification:Assessment::Unavailable(_), ..})),
        "{result:?}"
    );
    assert_eq!(
        c.request(Request::GetResult { client, request_id })
            .await
            .unwrap(),
        result
    );
    assert_eq!(c.request(request).await.unwrap(), result);
    assert_eq!(desktop.0.recorded(), [Primitive::Text("p".into())]);
}

#[tokio::test]
async fn physical_review_only_authorizes_the_held_step() {
    for (mode, completed) in [
        (ExecutionMode::StepConfirm, 0),
        (ExecutionMode::Standard, 1),
    ] {
        let (io, h) = start_editor(mode).await;
        let mut outcomes = h.review_outcomes();
        let message = submit(
            &h,
            vec![
                text("first"),
                ActionBlockStep::PressKey {
                    chord: vec!["Enter".into()],
                },
                text("tail"),
            ],
        )
        .await;
        assert!(
            matches!(message,ResultMsg::Block(BlockOutcome::Aborted{completed_steps,planned_steps,state:SessionState::Reviewing,..}) if completed_steps==completed && planned_steps==3-completed)
        );
        assert_eq!(io.applied.lock().unwrap().len(), completed);
        io.confirm(io.last_review().review_id);
        let (_, result) = tokio::time::timeout(std::time::Duration::from_secs(2), outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Ok(ResultMsg::Verified(_))));
        assert_eq!(io.applied.lock().unwrap().len(), completed + 1);
    }
}

#[tokio::test]
async fn escape_drains_the_current_step_and_reports_only_applied_input() {
    let (io, h) = start_editor(ExecutionMode::Standard).await;
    let stop = async {
        while !io.trace.lock().unwrap().contains(&"holding") {
            tokio::task::yield_now().await;
        }
        io.physical(InputKind::Key {
            key: "Escape".into(),
            pressed: true,
        });
    };
    let (message, ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(
            submit(&h, vec![text("a"), text("slow"), text("tail")]),
            stop
        )
    })
    .await
    .unwrap();
    assert!(matches!(
        message,
        ResultMsg::Block(BlockOutcome::Aborted {
            completed_steps: 1,
            planned_steps: 2,
            state: SessionState::Paused,
            ..
        })
    ));
    assert_eq!(io.applied.lock().unwrap().len(), 1);
}

struct Editor(Arc<Harness>);
impl DesktopBackend for Editor {
    fn text_entry_evidence(&self) -> BoxFuture<'_, Result<TextEntryEvidence, DesktopError>> {
        self.0.text_entry_evidence()
    }
    fn preflight<'a>(
        &'a self,
        target: &'a deskdive::desktop::TargetBinding,
    ) -> BoxFuture<'a, deskdive::desktop::CheckResult> {
        self.0.preflight(target)
    }
    fn observe(&self, request: CaptureRequest) -> BoxFuture<'_, Result<Observation, DesktopError>> {
        self.0.observe(request)
    }
    fn apply(
        &self,
        id: u64,
        p: Primitive,
        token: CancellationToken,
    ) -> BoxFuture<'_, Result<Receipt, DesktopError>> {
        match &p {
            Primitive::Text(t) if t == "fail" => {
                return Box::pin(async { Err(DesktopError::Backend("input failed".into())) });
            }
            Primitive::Text(t) if t == "unverified" => {
                self.0.fail_capture.store(true, Ordering::Relaxed)
            }
            _ => {}
        }
        Box::pin(async move {
            let receipt = self.0.apply(id, p, token).await?;
            self.0.pixel.fetch_add(37, Ordering::Relaxed);
            Ok(receipt)
        })
    }
    fn events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        self.0.events()
    }
    fn release_all_inputs(&self) -> BoxFuture<'_, Result<(), DesktopError>> {
        self.0.release_all_inputs()
    }
    fn capabilities(&self) -> Capabilities {
        let mut caps = self.0.capabilities();
        if matches!(self.0.entry, Some(TextEntryEvidence::UnknownFocus { .. })) {
            caps.intervention.as_mut().unwrap().source = InterventionSource::QuartzEventTap;
        }
        caps
    }
}

async fn start_editor(mode: ExecutionMode) -> (Arc<Harness>, ControlHandle) {
    let io = Arc::new(Harness::default());
    let cfg = ControlConfig {
        execution_mode: mode,
        ..config()
    };
    let h = editor_control(&io, cfg).await;
    (io, h)
}

async fn editor_control(io: &Arc<Harness>, mut cfg: ControlConfig) -> ControlHandle {
    cfg.action_block_enabled = true;
    start_control(
        cfg,
        Arc::new(Editor(io.clone())),
        io.clone(),
        None,
        ModelBundle {
            decider: Arc::new(NoopDecider),
            brain: io.clone(),
            motor: io.clone(),
            speech: io.clone(),
            verify: io.clone(),
            capabilities: io.capabilities,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn skipping_enter_review_never_authorizes_the_second_step_or_its_tail() {
    for review_policy in [ReviewPolicy::Reduced, ReviewPolicy::Unattended] {
        for require_review in [false, true] {
            let io = Arc::new(Harness {
                entry: Some(TextEntryEvidence::UnknownFocus {
                    application: "Editor".into(),
                    window_id: "0".into(),
                }),
                ..Default::default()
            });
            let mut cfg = ControlConfig {
                review_policy,
                unknown_text_focus: UnknownTextFocus::Confirm,
                ..config()
            };
            cfg.policy.allowed_apps = vec!["Editor".into()];
            let control = editor_control(&io, cfg).await;
            let enter = ActionBlockStep::PressKey {
                chord: vec!["Enter".into()],
            };
            // The pointer target has no app identity. Text has a known window but unknown focus.
            let second = if require_review {
                text("draft")
            } else {
                move_step()
            };
            let result = submit(&control, vec![enter, second, text("tail")]).await;
            let ResultMsg::Block(BlockOutcome::Aborted {
                completed_steps: 1,
                planned_steps: 2,
                state,
                reason,
            }) = result
            else {
                panic!("{review_policy:?}: {result:?}")
            };
            assert!(matches!(io.applied.lock().unwrap().as_slice(),
                [(_, Primitive::Key { chord })] if chord == &["Enter"]));
            if require_review {
                assert_eq!(state, SessionState::Reviewing);
                let mut outcomes = control.review_outcomes();
                io.confirm(io.last_review().review_id);
                let (_, result) = timeout(Duration::from_secs(2), outcomes.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(result, Ok(ResultMsg::Verified(_))), "{result:?}");
                assert!(matches!(io.applied.lock().unwrap().as_slice(),
                    [_, (_, Primitive::Text(value))] if value == "draft"));
                assert_eq!(control.status().await.unwrap().state, SessionState::Ready);
            } else {
                assert_eq!(reason, "policy_denied");
                assert_eq!(control.status().await.unwrap().review_id, None);
            }
        }
    }
}

#[tokio::test]
async fn abort_counts_input_that_landed_even_if_capture_failed() {
    for (fault, count) in [("fail", 1), ("unverified", 2)] {
        let (io, h) = start_editor(ExecutionMode::Standard).await;
        let message = submit(&h, vec![text("a"), text(fault), text("tail")]).await;
        assert!(
            matches!(message,ResultMsg::Block(BlockOutcome::Aborted{completed_steps,planned_steps,..}) if completed_steps==count && planned_steps==3-count)
        );
        assert_eq!(io.applied.lock().unwrap().len(), count);
    }
}

#[test]
fn terse_proposals_are_complete_and_mode_checked() {
    let parse = |line: &str| ActionBlock::parse_terse(line, MotorMode::Grounded);
    assert_eq!(
        parse(r#"type text=" a ; b ""#).unwrap().steps(),
        &[text(" a ; b ")]
    );
    assert!(matches!(
        parse(r#"click target="Save as""#).unwrap().steps(),
        [ActionBlockStep::Click {
            button: MouseButton::Left,
            count: 1,
            ..
        }]
    ));
    assert!(
        matches!(parse(r#"key name="Enter""#).unwrap().steps(),[ActionBlockStep::PressKey{chord}] if chord==&["Enter"])
    );
    for line in [
        "",
        "type text=\"no end",
        "key name=\"\"",
        "click target=\"a\" junk",
        "key name=\"a\"\ntype text=\"b\"",
        "stop",
        r#"type text="ok"; key name="""#,
        r#"key name="a"; key name="b"; key name="c"; key name="d""#,
    ] {
        assert!(parse(line).is_err(), "{line}");
    }
    for line in [
        r#"click target="0.3,0.4""#,
        r#"click x=0.3 y=0.4"#,
        r#"click target="{\"point\":{\"x\":0,\"y\":1}}""#,
    ] {
        assert!(
            parse(line)
                .unwrap_err()
                .to_string()
                .contains("TARGET_MODE_MISMATCH"),
            "{line}"
        );
    }
}

#[tokio::test]
async fn three_ineffective_actions_pause_even_across_blocks() {
    let (io, h) = start(ExecutionMode::Standard, true).await;
    submit(&h, vec![move_step(), move_step()]).await;
    let message = submit(&h, vec![text("c"), text("tail")]).await;
    assert!(matches!(
        message,
        ResultMsg::Block(BlockOutcome::Aborted {
            completed_steps: 1,
            planned_steps: 1,
            state: SessionState::Paused,
            ..
        })
    ));
    assert_eq!(h.status().await.unwrap().state, SessionState::Paused);
    assert_eq!(io.applied.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn progress_and_reset_session_break_the_streak() {
    let (io, h) = start(ExecutionMode::Standard, true).await;
    for i in 0..4 {
        if i == 1 {
            io.pixel.store(235, Ordering::Relaxed);
        }
        if i == 2 {
            io.window.store(2, Ordering::Relaxed);
        }
        if i == 3 {
            h.reset_session(SessionResetReason::UserRequested)
                .await
                .unwrap();
        }
        assert_eq!(
            submit(&h, vec![move_step(), move_step()]).await,
            ResultMsg::Block(BlockOutcome::Completed { completed_steps: 2 })
        );
        assert_eq!(h.status().await.unwrap().state, SessionState::Ready);
    }
    assert_eq!(io.applied.lock().unwrap().len(), 8);
}

#[tokio::test]
async fn step_confirm_also_holds_a_leading_wait() {
    let (io, h) = start(ExecutionMode::StepConfirm, true).await;
    let message = submit(&h, vec![ActionBlockStep::Wait { ms: 1 }, text("tail")]).await;
    assert!(matches!(
        message,
        ResultMsg::Block(BlockOutcome::Aborted {
            completed_steps: 0,
            planned_steps: 2,
            state: SessionState::Reviewing,
            ..
        })
    ));
    let mut outcomes = h.review_outcomes();
    io.confirm(io.last_review().review_id);
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), outcomes.recv())
            .await
            .unwrap()
            .unwrap()
            .1,
        Ok(ResultMsg::Executed { .. })
    ));
    assert!(io.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn brain_receives_block_counts_after_review_without_executing_the_tail() {
    let (io, h) = start_editor(ExecutionMode::Standard).await;
    h.command("fill form".into()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while io.brain_inputs.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
        let envelope = envelope(&h.status().await.unwrap());
        let update = Update::Block(
            ActionBlock::parse_terse(
                r#"type text="first"; key name="Enter"; type text="tail""#,
                MotorMode::Grounded,
            )
            .unwrap(),
        );
        io.brains
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .1
            .unbounded_send(BrainEvent::Update { envelope, update })
            .unwrap();
        while h.status().await.unwrap().state != SessionState::Reviewing {
            tokio::task::yield_now().await;
        }
        io.confirm(io.last_review().review_id);
        while io.brain_inputs.lock().unwrap().len() < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        &io.brain_inputs.lock().unwrap()[2],
        BrainInput::ToolResult {
            result: ResultMsg::Block(BlockOutcome::Aborted {
                completed_steps: 2,
                planned_steps: 1,
                ..
            }),
            ..
        }
    ));
    assert_eq!(io.applied.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn standalone_clicks_count_and_new_focus_between_actions_resets_progress() {
    let (io, h) = start(ExecutionMode::Standard, false).await;
    for i in 0..5 {
        if i == 2 {
            io.window.store(9, Ordering::Relaxed);
            h.observe(CaptureRequest::default()).await.unwrap();
        }
        let header = envelope(&h.status().await.unwrap());
        assert!(matches!(
            h.submit(header, support::query_click("File")).await,
            Ok(ResultMsg::Verified(_))
        ));
        let expected = if i == 4 {
            SessionState::Paused
        } else {
            SessionState::Ready
        };
        assert_eq!(h.status().await.unwrap().state, expected);
    }
}

#[tokio::test]
async fn confirmed_keys_count_once_per_physical_approval() {
    let (io, h) = start(ExecutionMode::StepConfirm, true).await;
    let mut outcomes = h.review_outcomes();
    for index in 1..=3 {
        submit(&h, vec![text("confirmed")]).await;
        io.confirm(io.last_review().review_id);
        let (_, result) = tokio::time::timeout(std::time::Duration::from_secs(2), outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Ok(ResultMsg::AppliedUnverified { .. })));
        assert_eq!(io.applied.lock().unwrap().len(), index);
    }
    assert_eq!(h.status().await.unwrap().state, SessionState::Paused);
}

#[tokio::test]
async fn unconfirmed_step_aborts_block_after_counting_landed_click() {
    use deskdive::models::{Check, Ctx, ModelError, Verdict, Verify};

    struct Verification(Verdict);
    impl Verify for Verification {
        fn assess(&self, _: Ctx, _: Check) -> BoxFuture<'static, Result<Verdict, ModelError>> {
            Box::pin(futures::future::ready(Ok(self.0.clone())))
        }
    }

    for (verdict, expected) in [
        (
            Verdict::Contradicted {
                reason: "click missed".into(),
            },
            "click missed",
        ),
        (
            Verdict::Uncertain {
                reason: "unclear".into(),
            },
            "unclear",
        ),
    ] {
        let io = Arc::new(Harness::default());
        let h = start_control(
            ControlConfig {
                action_block_enabled: true,
                ..config()
            },
            io.clone(),
            io.clone(),
            None,
            ModelBundle {
                decider: Arc::new(NoopDecider),
                brain: io.clone(),
                motor: io.clone(),
                speech: io.clone(),
                verify: Arc::new(Verification(verdict)),
                capabilities: io.capabilities,
            },
        )
        .await
        .unwrap();
        let click = ActionBlockStep::Click {
            target: deskdive::models::Target::Query("Save".into()),
            button: MouseButton::Left,
            count: 1,
        };
        let outcome = submit(&h, vec![click, text("never")]).await;
        assert!(matches!(
            outcome,
            ResultMsg::Block(BlockOutcome::Aborted {
                completed_steps: 1,
                planned_steps: 1,
                reason,
                ..
            }) if reason == expected
        ));
        assert_eq!(io.applied.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn final_ineffective_block_step_reports_paused_instead_of_completed() {
    let (io, h) = start(ExecutionMode::Standard, true).await;
    let outcome = submit(&h, vec![move_step(), move_step(), move_step()]).await;
    assert!(matches!(
        outcome,
        ResultMsg::Block(BlockOutcome::Aborted {
            completed_steps: 3,
            planned_steps: 0,
            state: SessionState::Paused,
            ..
        })
    ));
    assert_eq!(h.status().await.unwrap().state, SessionState::Paused);
    assert_eq!(io.applied.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn brain_can_cancel_block_using_starting_observation_after_step_one() {
    let (io, h) = start_editor(ExecutionMode::Standard).await;
    h.command("fill".into()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while io.brain_inputs.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let start_status = h.status().await.unwrap();
    let start_env = envelope(&start_status);
    let tx = io.brains.lock().unwrap()[0].1.clone();
    let block = ActionBlock::new(vec![text("first"), ActionBlockStep::Wait { ms: 2000 }]).unwrap();
    tx.unbounded_send(BrainEvent::Update {
        envelope: start_env.clone(),
        update: Update::Block(block),
    })
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while h.status().await.unwrap().observation_id == start_status.observation_id {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut cancel_env = start_env;
    cancel_env.seq += 1;
    tx.unbounded_send(BrainEvent::Update {
        envelope: cancel_env,
        update: Update::Cancelled("abort block".into()),
    })
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while h.status().await.unwrap().state != SessionState::Paused {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

mod still {
    use super::*;
    use deskdive::{
        i18n::MsgKey,
        overlay::{
            FakeOverlay, HudContext, NoopOverlay, Overlay, OverlayError, OverlayEvent, PillState,
            PresentationSlot, ReviewAction, Scene,
        },
    };
    use futures::channel::mpsc::UnboundedSender;
    use std::{path::Path, time::Duration};
    use tokio::{
        sync::{mpsc, oneshot},
        time::timeout,
    };

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn provision(mode: ExecutionMode, dir: &Path) -> ControlConfig {
        let mut cfg = config();
        cfg.execution_mode = mode;
        cfg.screenshots.dir = Some(dir.canonicalize().unwrap());
        cfg
    }

    async fn until(ready: impl Fn() -> bool) {
        timeout(TIMEOUT, async {
            while !ready() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    async fn request(io: &Harness, h: &ControlHandle) -> (UnboundedSender<BrainEvent>, Envelope) {
        h.command("describe this window".into()).await.unwrap();
        until(|| io.brain_inputs.lock().unwrap().len() == 2).await;
        let brain = io.brains.lock().unwrap()[0].1.clone();
        let mut envelope = envelope(&h.status().await.unwrap());
        envelope.command_id = "save".into();
        brain
            .unbounded_send(BrainEvent::Update {
                envelope: envelope.clone(),
                update: Update::StillExport,
            })
            .unwrap();
        (brain, envelope)
    }

    async fn receipt(io: &Harness) -> ResultMsg {
        until(|| io.brain_inputs.lock().unwrap().len() >= 3).await;
        let inputs = io.brain_inputs.lock().unwrap();
        let [BrainInput::ToolResult { command_id, result }] = &inputs[2..] else {
            panic!("expected only the correlated tool result, without a frame");
        };
        assert_eq!(command_id, "save");
        result.clone()
    }

    async fn review(io: &Harness) -> u64 {
        until(|| {
            io.scenes
                .lock()
                .unwrap()
                .iter()
                .any(|scene| matches!(scene.pill, PillState::Reviewing(_)))
        })
        .await;
        let prompt = io.last_review();
        assert_eq!(prompt.details.action, ReviewAction::StillExport);
        prompt.review_id
    }

    // Keep the initial prompt and the frame to save distinguishable.
    async fn queue_frames(io: &Harness) -> Arc<image::RgbaImage> {
        let samples = Harness::default();
        let prompt = samples.observe(Default::default()).await.unwrap();
        samples.pixel.store(120, Ordering::Relaxed);
        let original = samples.observe(Default::default()).await.unwrap();
        io.observations
            .lock()
            .unwrap()
            .extend([prompt, original.clone()]);
        original.frame
    }

    fn only_png(dir: &Path) -> image::RgbaImage {
        let mut files = dir.read_dir().unwrap();
        let file = files.next().unwrap().unwrap().path();
        assert!(files.next().is_none());
        assert_eq!(file.extension().unwrap(), "png");
        image::open(file).unwrap().to_rgba8()
    }

    #[tokio::test]
    async fn step_confirm_saves_only_the_original_reviewed_raster() {
        for policy in [
            ReviewPolicy::Standard,
            ReviewPolicy::Reduced,
            ReviewPolicy::Unattended,
        ] {
            check_reviewed_raster(policy).await;
        }
    }

    async fn check_reviewed_raster(review_policy: ReviewPolicy) {
        let dir = tempfile::tempdir().unwrap();
        let io = Arc::new(Harness::default());
        let mut cfg = provision(ExecutionMode::StepConfirm, dir.path());
        cfg.review_policy = review_policy;
        let h = io.start_with_config(cfg).await;
        let original = queue_frames(&io).await;
        // All rechecks differ within the gate's per-channel rounding tolerance.
        io.pixel.store(122, Ordering::Relaxed);
        request(&io, &h).await;
        let id = review(&io).await;
        let reviewed = h.status().await.unwrap().observation_id.unwrap();
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        io.confirm(id);
        assert_eq!(
            receipt(&io).await,
            ResultMsg::StillExported {
                observation_id: reviewed
            }
        );
        assert!(h.status().await.unwrap().observation_id.unwrap() > reviewed);
        assert_eq!(only_png(dir.path()), *original);
        assert!(io.applied.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn withdrawal_during_review_refresh_prevents_save_and_feedback() {
        let dir = tempfile::tempdir().unwrap();
        let io = Arc::new(Harness::default());
        let h = io
            .start_with_config(provision(ExecutionMode::StepConfirm, dir.path()))
            .await;
        let (brain, envelope) = request(&io, &h).await;
        let id = review(&io).await;
        let mut outcomes = h.review_outcomes();
        io.stall_capture.store(true, Ordering::Relaxed);
        io.confirm(id);
        until(|| io.trace.lock().unwrap().contains(&"capturing")).await;
        brain
            .unbounded_send(BrainEvent::ToolWithdrawn {
                command_id: envelope.command_id,
                turn_id: 1,
            })
            .unwrap();
        io.stall_capture.store(false, Ordering::Relaxed);
        io.resume_capture.notify_one();
        let (attempt, result) = timeout(TIMEOUT, outcomes.recv()).await.unwrap().unwrap();
        assert_eq!(attempt, id);
        assert!(matches!(result, Ok(ResultMsg::Failed(_))));
        assert_eq!(
            h.status().await.unwrap().pause_cause,
            Some(PauseCause::Review(ReviewRejection::Withdrawn))
        );
        assert_eq!(io.brain_inputs.lock().unwrap().len(), 2);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[tokio::test]
    async fn guide_dry_run_no_dir_hidden_and_headless_only_capture_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let visible = Arc::new(FakeOverlay::new());
        let hidden = Arc::new(FakeOverlay::new());
        hidden.hide_for_capture().await.unwrap();
        let standard = provision(ExecutionMode::Standard, dir.path());
        for (cfg, overlay) in [
            (config(), visible.clone() as Arc<dyn Overlay>),
            (provision(ExecutionMode::Guide, dir.path()), visible.clone()),
            (provision(ExecutionMode::DryRun, dir.path()), visible),
            (standard.clone(), hidden),
            (standard, Arc::new(NoopOverlay::new())),
        ] {
            let io = Arc::new(Harness::default());
            let h = io.start_with_overlay(cfg, overlay).await;
            request(&io, &h).await;
            assert_eq!(
                receipt(&io).await,
                ResultMsg::Failed("Still export unavailable".into())
            );
            assert_eq!(io.captures.load(Ordering::Relaxed), 1, "prompt only");
            assert!(io.applied.lock().unwrap().is_empty());
            assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn provisioned_brain_does_not_grant_still_export_to_submissions_or_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let io = Arc::new(Harness::default());
        let mut cfg = provision(ExecutionMode::Standard, dir.path());
        cfg.action_block_enabled = true;
        let h = io.start_with_config(cfg).await;
        h.command("describe this window".into()).await.unwrap();
        let before = h.status().await.unwrap();
        assert!(matches!(
            h.submit(envelope(&before), Update::StillExport).await,
            Err(ControlError::InvalidRequest(_))
        ));
        for name in ["save_screenshot", "still_export"] {
            let alias = Update::SemanticAction {
                intent: name.into(),
                target: "screen".into(),
                expected_effect: "saved".into(),
            };
            assert!(matches!(
                h.submit_with_owner(GrantOwner::Mcp, envelope(&before), alias)
                    .await,
                Err(ControlError::InvalidRequest(_))
            ));
            let steps = serde_json::json!([{"type_text":{"text":"first"}}, {(name):{}}]);
            assert!(serde_json::from_value::<ActionBlock>(steps).is_err());
            assert!(ActionBlock::parse_terse(name, MotorMode::Direct).is_err());
        }
        assert_eq!(h.status().await.unwrap(), before);
        assert_eq!(io.captures.load(Ordering::Relaxed), 1);
        assert!(io.applied.lock().unwrap().is_empty());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    // Hold each HUD acknowledgement so the test can inspect the actual
    // directory both before paint and at the instant success is reported.
    struct NoticeHud {
        surface: Arc<Harness>,
        notices: mpsc::UnboundedSender<(MsgKey, oneshot::Sender<Result<(), OverlayError>>)>,
    }

    impl Overlay for NoticeHud {
        fn presentation_slot(&self) -> &PresentationSlot {
            self.surface.presentation_slot()
        }
        fn supports_confirmation(&self) -> bool {
            self.surface.supports_confirmation()
        }
        fn present_hud(
            &self,
            scene: Scene,
            context: HudContext,
        ) -> BoxFuture<'_, Result<(), OverlayError>> {
            Box::pin(async move {
                if let Some(key) = context.notice {
                    let (ack, painted) = oneshot::channel();
                    self.notices.send((key, ack)).unwrap();
                    painted.await.unwrap()?;
                }
                self.surface.present_hud(scene, context).await
            })
        }
        fn present(&self, scene: Scene) -> BoxFuture<'_, Result<(), OverlayError>> {
            self.surface.present(scene)
        }
        fn events(&self) -> BoxStream<'static, Result<OverlayEvent, OverlayError>> {
            Overlay::events(self.surface.as_ref())
        }
        fn hide_for_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
            self.surface.hide_for_capture()
        }
        fn restore_after_capture(&self) -> BoxFuture<'_, Result<(), OverlayError>> {
            self.surface.restore_after_capture()
        }
    }

    #[tokio::test]
    async fn saving_notice_must_be_painted_before_writing_and_success_follows_publication() {
        for painted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let io = Arc::new(Harness::default());
            let (notices, mut rx) = mpsc::unbounded_channel();
            let hud = Arc::new(NoticeHud {
                surface: io.clone(),
                notices,
            });
            let h = io
                .start_with_overlay(provision(ExecutionMode::Standard, dir.path()), hud)
                .await;
            let original = queue_frames(&io).await;
            request(&io, &h).await;
            let (notice, ack) = timeout(TIMEOUT, rx.recv()).await.unwrap().unwrap();
            assert_eq!(notice, MsgKey::StillExportSaving);
            assert_eq!(dir.path().read_dir().unwrap().count(), 0);
            io.pixel.store(240, Ordering::Relaxed);
            ack.send(if painted {
                Ok(())
            } else {
                Err(OverlayError::Unavailable(dir.path().display().to_string()))
            })
            .unwrap();
            let (notice, ack) = timeout(TIMEOUT, rx.recv()).await.unwrap().unwrap();
            let expected = if painted {
                assert_eq!(notice, MsgKey::StillExportSaved);
                assert_eq!(only_png(dir.path()), *original);
                ResultMsg::StillExported { observation_id: 2 }
            } else {
                assert_eq!(notice, MsgKey::StillExportFailed);
                ResultMsg::Failed("Still export unavailable".into())
            };
            ack.send(Ok(())).unwrap();
            assert_eq!(receipt(&io).await, expected);
            assert_eq!(dir.path().read_dir().unwrap().count(), usize::from(painted));
        }
    }

    #[tokio::test]
    async fn cancellation_on_the_starting_observation_stops_an_approved_export() {
        let dir = tempfile::tempdir().unwrap();
        let io = Arc::new(Harness::default());
        let (notices, mut rx) = mpsc::unbounded_channel();
        let hud = Arc::new(NoticeHud {
            surface: io.clone(),
            notices,
        });
        let h = io
            .start_with_overlay(provision(ExecutionMode::StepConfirm, dir.path()), hud)
            .await;
        let (brain, mut envelope) = request(&io, &h).await;
        let mut outcomes = h.review_outcomes();
        io.confirm(review(&io).await);
        let (notice, ack) = timeout(TIMEOUT, rx.recv()).await.unwrap().unwrap();
        assert_eq!(notice, MsgKey::StillExportSaving);
        assert_ne!(
            envelope.observation_id,
            h.status().await.unwrap().observation_id
        );
        envelope.seq += 1;
        brain
            .unbounded_send(BrainEvent::Update {
                envelope,
                update: Update::Cancelled("withdraw".into()),
            })
            .unwrap();
        ack.send(Ok(())).unwrap();
        timeout(TIMEOUT, async {
            tokio::select! {
                outcome = outcomes.recv() => assert!(outcome.unwrap().1.is_err()),
                Some((notice, _)) = rx.recv() => panic!("unexpected notice after cancellation: {notice:?}"),
            }
        }).await.unwrap();
        assert_eq!(h.status().await.unwrap().state, SessionState::Paused);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert_eq!(io.brain_inputs.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn waits_keep_step_ordinals_and_each_accepted_block_has_its_own_proposal() {
    let io = Arc::new(Harness::default());
    let mut cfg = config();
    cfg.session_events.enabled = true;
    let c = editor_control(&io, cfg).await;
    for steps in [
        vec![text("a"), ActionBlockStep::Wait { ms: 1 }, text("b")],
        vec![ActionBlockStep::Wait { ms: 1 }, text("c")],
        vec![ActionBlockStep::Wait { ms: 1 }, text("d")],
    ] {
        let result = submit(&c, steps).await;
        assert!(
            matches!(result, ResultMsg::Block(BlockOutcome::Completed { .. })),
            "{result:?}"
        );
    }
    let steps = c
        .session_events()
        .await
        .unwrap()
        .read_after(0)
        .into_iter()
        .filter_map(|e| match e.fact {
            SessionFact::ActuationSettled { step, .. } => Some((step.proposal_id, step.step_index)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(steps, [(1, 0), (1, 2), (2, 1), (3, 1)]);
}

#[test]
fn completed_wait_is_not_actuating_progress_in_a_refused_batch() {
    let wait = ActionBlockStep::Wait { ms: 10 };
    let update = Update::Block(ActionBlock::new(vec![wait.clone(), text("a")]).unwrap());
    let read = Update::Block(ActionBlock::new(vec![wait]).unwrap());
    let aborted = ResultMsg::Block(BlockOutcome::Aborted {
        completed_steps: 1,
        planned_steps: 1,
        state: SessionState::Ready,
        reason: "refused".into(),
    });
    let waited = ResultMsg::Block(BlockOutcome::Completed { completed_steps: 1 });
    let mut streak = 0;
    for _ in 0..2 {
        ResultMsg::check_refused_batch(&mut streak, [(&update, &aborted)]).unwrap();
        ResultMsg::check_refused_batch(&mut streak, [(&read, &waited)]).unwrap();
    }
    assert!(matches!(
        ResultMsg::check_refused_batch(&mut streak, [(&update, &aborted)]),
        Err(deskdive::models::ModelError::NoProgress(_))
    ));
}

#[tokio::test]
async fn headless_confirmation_failure_reports_the_executed_prefix() {
    let io = Arc::new(Harness::default());
    let mut cfg = config();
    cfg.action_block_enabled = true;
    let c = io
        .start_with_overlay(cfg, Arc::new(deskdive::overlay::NoopOverlay::new()))
        .await;
    let result = submit(
        &c,
        vec![
            text("first"),
            ActionBlockStep::PressKey {
                chord: vec!["Enter".into()],
            },
            text("tail"),
        ],
    )
    .await;
    let data = result.wire_payload();
    assert_eq!(data["code"], "confirmation_unavailable", "{result:?}");
    assert_eq!(data["completed_steps"], 1);
    assert_eq!(data["executed"], true);
    assert_eq!(io.applied.lock().unwrap().len(), 1);
}

#[test]
fn workflow_bounds_do_not_change_legacy_block_limits() {
    let valid =
        |steps, checkpoints| ControlValidation::workflow(&Workflow { steps, checkpoints }).is_ok();
    for count in [0, 1, 12, 13] {
        assert_eq!(
            valid(vec![move_step(); count], vec![]),
            matches!(count, 1 | 12)
        );
    }
    for checkpoints in [vec![0], vec![2, 1], vec![1, 1], vec![5], vec![1, 2, 3, 4]] {
        assert!(!valid(vec![move_step(); 5], checkpoints));
    }
    assert!(valid(vec![move_step(); 4], vec![1, 2, 3]));
    let wait = |ms| ActionBlockStep::Wait { ms };
    assert!(!valid(vec![wait(0)], vec![]));
    assert!(valid(
        vec![wait(1000), wait(1000), wait(0), move_step()],
        vec![]
    ));
    assert!(!valid(vec![wait(1001), move_step()], vec![]));
    assert!(!valid(
        vec![move_step(), wait(1000), wait(1000), wait(1)],
        vec![]
    ));
    for len in [255, 256] {
        assert_eq!(
            valid(vec![text(&"字".repeat(len)), text("😀")], vec![]),
            len == 255
        );
    }
    for n in [0, 1, 8, 9] {
        assert_eq!(
            valid(
                vec![ActionBlockStep::PressKey {
                    chord: vec!["a".into(); n]
                }],
                vec![]
            ),
            matches!(n, 1 | 8)
        );
    }
    assert!(!valid(
        vec![ActionBlockStep::PressKey {
            chord: vec!["　".into()]
        }],
        vec![]
    ));
    let target = Target::Point(NormPoint { x: 0.5, y: 0.5 });
    for count in [0, 1, 3, 4, 255] {
        let click = ActionBlockStep::Click {
            target: target.clone(),
            button: MouseButton::Left,
            count,
        };
        assert_eq!(valid(vec![click.clone()], vec![]), (1..=3).contains(&count));
        assert_eq!(ActionBlock::new(vec![click]).is_ok(), count != 0);
    }
    for delta in [-21, -20, -1, 0, 1, 20, 21] {
        assert_eq!(
            valid(
                vec![ActionBlockStep::Scroll {
                    target: target.clone(),
                    delta
                }],
                vec![]
            ),
            delta != 0 && (-20..=20).contains(&delta)
        );
    }
}

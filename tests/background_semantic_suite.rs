#[path = "control_support.rs"]
pub mod support;

use deskdive::session_events::{SessionEventStream, SessionFact};
use deskdive::{
    config::{BackgroundActionsConfig, BackgroundConfirmMode},
    control::*,
    desktop::{DesktopError, EntryEvidence, SemanticSnapshot, semantic::*},
    models::{BrainEvent, BrainInput, ModelBundle, NoopDecider},
    overlay::{HudCueKind, HudPhase, NoopOverlay, Overlay, OverlayEvent, ReviewActivation},
};
use futures::future::BoxFuture;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;
use support::{Harness, Recorder, envelope};
use tokio::{
    sync::Notify,
    time::{Instant, timeout},
};

fn settings() -> ControlConfig {
    ControlConfig {
        review_policy: ReviewPolicy::Unattended,
        background_actions: BackgroundActionsConfig {
            enabled: true,
            allowed_apps: vec!["Player".into()],
            confirm: BackgroundConfirmMode::Destructive,
        },
        ..support::config()
    }
}

fn press(target: &str) -> Update {
    Update::SemanticAction {
        intent: "press_button".into(),
        target: target.into(),
        expected_effect: "Playback changes".into(),
    }
}

#[derive(Default)]
struct Buttons {
    lookups: AtomicUsize,
    checks: AtomicUsize,
    presses: AtomicUsize,
    stale: AtomicBool,
    preparing: AtomicBool,
    prepared: Notify,
    proceed: Notify,
    stall: AtomicBool,
    entered: Notify,
    finish: Notify,
}

impl SemanticProvider for Buttons {
    fn snapshot<'a>(
        &'a self,
        _: SurfaceBindingRef,
        _: u64,
        _: &'a [String],
        _: SnapshotLimits,
    ) -> BoxFuture<'a, Result<SemanticSnapshot, DesktopError>> {
        panic!("background lookup requested the foreground tree")
    }

    fn focused_entry(&self) -> BoxFuture<'_, Result<EntryEvidence, DesktopError>> {
        panic!("background lookup requested the foreground editor")
    }

    fn discover_buttons<'a>(
        &'a self,
        app: &'a str,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<BackgroundDiscovery, DesktopError>> {
        self.lookups.fetch_add(1, SeqCst);
        Box::pin(async move {
            let labels = ["", "?", "Bad\nLabel", "Bad\u{202e}Label", "private_button"]
                .into_iter()
                .map(str::to_owned)
                .chain((0..40).map(|i| format!("{} {i}", "播放".repeat(18))))
                .collect();
            Ok(BackgroundDiscovery {
                application: app.into(),
                labels,
                truncated: false,
            })
        })
    }

    fn resolve_press<'a>(
        &'a self,
        app: &'a str,
        label: &'a str,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<BackgroundTargetBinding, DesktopError>> {
        self.lookups.fetch_add(1, SeqCst);
        Box::pin(async move {
            if label == "Protected" {
                return Err(DesktopError::Preflight(RefusalCode::ProtectedEntry));
            }
            Ok(BackgroundTargetBinding {
                application: if label == "Wrong app" { "Other" } else { app }.into(),
                pid: 42,
                label: label.into(),
                window_id: Some("window-9".into()),
                element_token: "pause-1".into(),
                destructive_or_ambiguous: label == "Mute",
                webview_interior: label == "Page",
            })
        })
    }

    fn recheck_press<'a>(
        &'a self,
        pin: &'a BackgroundTargetBinding,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<(), DesktopError>> {
        self.checks.fetch_add(1, SeqCst);
        assert_eq!(pin.element_token, "pause-1");
        Box::pin(async {
            if self.stale.load(SeqCst) {
                return Err(DesktopError::Preflight(RefusalCode::StaleTarget));
            }
            Ok(())
        })
    }

    fn press<'a>(
        &'a self,
        pin: &'a BackgroundTargetBinding,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<BackgroundPressOutcome, DesktopError>> {
        assert_eq!(pin.application, "Player");
        assert_eq!(pin.pid, 42);
        assert_eq!(pin.element_token, "pause-1");
        assert!(self.checks.load(SeqCst) > 0);
        self.presses.fetch_add(1, SeqCst);
        Box::pin(async {
            self.entered.notify_one();
            if self.stall.load(SeqCst) {
                self.finish.notified().await;
            }
            Ok(BackgroundPressOutcome::AppliedUnverified)
        })
    }

    fn press_fenced<'a>(
        &'a self,
        pin: &'a BackgroundTargetBinding,
        excluded: &'a [String],
        fence: PressFence,
    ) -> BoxFuture<'a, Result<BackgroundPressOutcome, DesktopError>> {
        Box::pin(async move {
            if self.preparing.load(SeqCst) {
                self.prepared.notify_one();
                self.proceed.notified().await;
            }
            if !fence.enter() {
                return Ok(BackgroundPressOutcome::NotDispatched);
            }
            self.press(pin, excluded).await
        })
    }
}

async fn start(
    config: ControlConfig,
    io: &Arc<Harness>,
    hud: Arc<dyn Overlay>,
    provider: Arc<Buttons>,
) -> ControlHandle {
    ControlHandle::start_with_background_provider(
        config,
        io.clone(),
        hud,
        None,
        ModelBundle {
            decider: Arc::new(NoopDecider),
            speech: io.clone(),
            brain: io.clone(),
            motor: io.clone(),
            verify: io.clone(),
            capabilities: io.capabilities,
        },
        provider,
    )
    .await
    .unwrap()
}

async fn submit(owner: &ControlHandle, target: &str) -> Result<ResultMsg, ControlError> {
    owner
        .submit(envelope(&owner.status().await.unwrap()), press(target))
        .await
}

#[tokio::test]
async fn preliminary_checks_reject_malformed_changed_and_protected_buttons() {
    for target in [
        "/Pause",
        "*/Pause",
        " Player/Pause",
        "Player/ ",
        "Player/Pause\n",
        "Player/\u{202e}Pause",
    ] {
        assert!(matches!(
            ControlValidation::update(&press(target)),
            Err(ControlError::InvalidRequest(_))
        ));
    }
    assert!(ControlValidation::update(&press("Player/Play/Pause")).is_ok());
    for (label, reason) in [
        ("Wrong app", "stale_target"),
        ("Protected", "protected_entry"),
    ] {
        let io = Arc::new(Harness::default());
        let buttons = Arc::new(Buttons::default());
        let mut cfg = settings();
        cfg.session_events.enabled = true;
        let owner = start(cfg, &io, io.clone(), buttons.clone()).await;
        let events = owner.session_events().await.unwrap();
        assert_eq!(
            submit(&owner, &format!("Player/{label}")).await.unwrap(),
            ResultMsg::Failed(reason.into())
        );
        if label == "Protected" {
            assert!(
                !events
                    .read_after(0)
                    .iter()
                    .any(|e| matches!(e.fact, SessionFact::ActionProposed { .. }))
            );
        }
        assert_eq!(buttons.presses.load(SeqCst), 0);
        assert!(io.applied.lock().unwrap().is_empty());
        assert!(
            !io.scenes
                .lock()
                .unwrap()
                .iter()
                .any(|s| matches!(s.pill, deskdive::overlay::PillState::Reviewing(_)))
        );
        owner.stop().await.unwrap();
    }
}

#[tokio::test]
async fn background_press_honors_guide_dry_run_step_confirmation_and_local_action_rules() {
    for mode in [
        ExecutionMode::Guide,
        ExecutionMode::DryRun,
        ExecutionMode::StepConfirm,
        ExecutionMode::Standard,
    ] {
        let io = Arc::new(Harness::default());
        let buttons = Arc::new(Buttons::default());
        let mut cfg = settings();
        cfg.execution_mode = mode;
        if mode == ExecutionMode::Standard {
            cfg.policy.review_actions.push(policy::ActionClass::Click);
        }
        let owner = start(cfg, &io, io.clone(), buttons.clone()).await;
        let result = submit(&owner, "Player/Pause").await.unwrap();
        match mode {
            ExecutionMode::Guide => {
                assert!(matches!(result, ResultMsg::Failed(_)));
                assert_eq!(buttons.lookups.load(SeqCst), 0);
            }
            ExecutionMode::DryRun => {
                assert!(matches!(result, ResultMsg::Planned { preview: None, .. }))
            }
            _ => {
                assert!(matches!(result, ResultMsg::Nack { .. }));
                assert_eq!(owner.status().await.unwrap().state, SessionState::Reviewing);
            }
        }
        assert!(io.applied.lock().unwrap().is_empty());
        assert_eq!(buttons.presses.load(SeqCst), 0);
        owner.stop().await.unwrap();
    }
}

#[tokio::test]
async fn benign_press_preserves_foreground_and_reports_only_native_acknowledgement() {
    let hud = Arc::new(Recorder::default());
    let buttons = Arc::new(Buttons::default());
    let mut cfg = settings();
    cfg.policy.allowed_apps.push("Player".into());
    cfg.session_events.enabled = true;
    let owner = start(cfg, &hud.io, hud.clone(), buttons.clone()).await;
    let events = owner.session_events().await.unwrap();
    let result = submit(&owner, "Player/Pause").await.unwrap();
    assert_eq!(
        events
            .read_after(0)
            .iter()
            .filter(|e| matches!(e.fact, SessionFact::ActionProposed { .. }))
            .count(),
        1
    );
    assert!(
        matches!(result, ResultMsg::AppliedUnverified { .. }),
        "{result:?}"
    );
    assert_eq!(result.wire_payload()["retryable"], false);
    assert_eq!(buttons.presses.load(SeqCst), 1);
    assert!(hud.io.applied.lock().unwrap().is_empty());
    assert!(hud.io.goals.lock().unwrap().is_empty());
    assert!(hud.io.checks.lock().unwrap().is_empty());
    assert!(hud.io.probes.lock().unwrap().is_empty());
    assert_eq!(hud.io.window.load(SeqCst), 0);
    assert!(
        hud.cues
            .lock()
            .unwrap()
            .iter()
            .any(|cue| matches!(cue.kind, HudCueKind::Phase(HudPhase::BackgroundAction)))
    );
    owner.stop().await.unwrap();
}

#[tokio::test]
async fn disabled_empty_and_unlisted_apps_never_reach_the_provider() {
    for mode in 0..3 {
        let mut cfg = settings();
        match mode {
            0 => cfg.background_actions.enabled = false,
            1 => cfg.background_actions.allowed_apps.clear(),
            _ => cfg.background_actions.allowed_apps = vec!["Player Pro".into()],
        }
        let io = Arc::new(Harness::default());
        let buttons = Arc::new(Buttons::default());
        let owner = start(cfg, &io, Arc::new(NoopOverlay::new()), buttons.clone()).await;
        for target in ["Player/Pause", "Player/?", "Player", "Player/"] {
            assert!(matches!(
                submit(&owner, target).await,
                Err(ControlError::Desktop(DesktopError::Unavailable(_)))
            ));
        }
        assert_eq!(buttons.lookups.load(SeqCst), 0);
        assert_eq!(io.captures.load(SeqCst), 0);
        assert!(io.applied.lock().unwrap().is_empty());
        owner.stop().await.unwrap();
    }
}

#[tokio::test]
async fn unattended_cannot_waive_destructive_ambiguous_or_always_confirmation() {
    for (label, mode) in [
        ("Delete", BackgroundConfirmMode::Destructive),
        ("Continue", BackgroundConfirmMode::Destructive),
        ("Cancel", BackgroundConfirmMode::Destructive),
        ("取消", BackgroundConfirmMode::Destructive),
        ("Mute", BackgroundConfirmMode::Destructive),
        ("Pause", BackgroundConfirmMode::Always),
    ] {
        let mut cfg = settings();
        cfg.background_actions.confirm = mode;
        let io = Arc::new(Harness::default());
        let buttons = Arc::new(Buttons::default());
        let owner = start(cfg, &io, Arc::new(NoopOverlay::new()), buttons.clone()).await;
        let result = submit(&owner, &format!("Player/{label}"))
            .await
            .unwrap()
            .wire_payload();
        assert_eq!(result["code"], "confirmation_unavailable", "{label}");
        assert_eq!(result["executed"], false);
        assert_eq!(buttons.presses.load(SeqCst), 0);
        assert!(io.applied.lock().unwrap().is_empty());
        owner.stop().await.unwrap();
    }
}

#[tokio::test]
async fn local_confirmation_keeps_the_reviewed_button_and_refuses_stale_identity() {
    for stale in [true, false] {
        let io = Arc::new(Harness::default());
        let buttons = Arc::new(Buttons::default());
        let owner = start(settings(), &io, io.clone(), buttons.clone()).await;
        let mut outcomes = owner.review_outcomes();
        assert!(matches!(
            submit(&owner, "Player/Delete").await.unwrap(),
            ResultMsg::Nack { .. }
        ));
        let prompt = io.last_review();
        assert!(prompt.details.application.is_none());
        assert_eq!(
            prompt.details.target.as_deref(),
            Some("Background action  Player/Delete")
        );
        io.hud.push(OverlayEvent::ConfirmClicked(ReviewActivation {
            released_at: Instant::now(),
            review_id: prompt.review_id,
            presentation_id: prompt.presentation_id,
            verified_origin: false,
        }));
        tokio::task::yield_now().await;
        assert_eq!(owner.status().await.unwrap().state, SessionState::Reviewing);
        assert_eq!(buttons.presses.load(SeqCst), 0);
        buttons.stale.store(stale, SeqCst);
        io.confirm(prompt.review_id);
        let (id, result) = tokio::time::timeout(std::time::Duration::from_secs(2), outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(id, prompt.review_id);
        if stale {
            assert!(matches!(result, Ok(ResultMsg::Failed(_))));
        } else {
            assert!(matches!(result, Ok(ResultMsg::AppliedUnverified { .. })));
        }
        assert_eq!(buttons.lookups.load(SeqCst), 1);
        assert_eq!(buttons.presses.load(SeqCst), usize::from(!stale));
        assert!(io.applied.lock().unwrap().is_empty());
        owner.stop().await.unwrap();
    }
}

#[tokio::test]
async fn excluded_app_overrides_exact_allowlist_for_lookup_and_press() {
    let mut cfg = settings();
    cfg.privacy.excluded_apps.push(" pLaYer ".into());
    let desktop = Arc::new(deskdive::desktop::FakeDesktop::new());
    let buttons = Arc::new(Buttons::default());
    let owner = ControlHandle::start_with_background_provider(
        cfg,
        desktop.clone(),
        Arc::new(NoopOverlay::new()),
        None,
        deskdive::models::routing::build_models(&Default::default()).unwrap(),
        buttons.clone(),
    )
    .await
    .unwrap();
    for target in ["Player", "Player/?", "Player/Pause"] {
        assert!(matches!(
            submit(&owner, target).await,
            Err(ControlError::Desktop(DesktopError::Unavailable(_)))
        ));
    }
    assert_eq!(buttons.lookups.load(SeqCst), 0);
    assert!(desktop.recorded().is_empty());
    owner.stop().await.unwrap();
}

#[tokio::test]
async fn discovery_returns_only_bounded_choices_without_traces_or_session_labels() {
    #[derive(Clone, Default)]
    struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = Logs::default();
    let writer = logs.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish(),
    );
    tracing::info!("discovery_test_start");
    let io = Arc::new(Harness::default());
    let buttons = Arc::new(Buttons::default());
    let mut cfg = settings();
    cfg.session_events.enabled = true;
    let owner = start(cfg, &io, io.clone(), buttons.clone()).await;
    let events = owner.session_events().await.unwrap();
    for target in ["Player", "Player/?", "Player/"] {
        let result = submit(&owner, target).await.unwrap();
        let ResultMsg::Nack { reason, .. } = result else {
            panic!("expected button choices")
        };
        assert!(reason.len() <= MAX_DISCOVERY_BYTES);
        let choices: BackgroundDiscovery = serde_json::from_str(&reason).unwrap();
        assert!(choices.truncated && choices.labels.len() <= MAX_DISCOVERY_LABELS);
        assert_eq!(choices.labels[0], "private_button");
        assert!(!reason.contains("Bad"));
    }
    owner.stop().await.unwrap();
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("discovery_test_start"));
    assert!(!logs.contains("private_button"));
    let facts = events.read_after(0);
    assert!(!format!("{facts:?}").contains("private_button"));
    assert!(
        !facts
            .iter()
            .any(|e| matches!(e.fact, SessionFact::ActuationSettled { .. }))
    );
    assert_eq!(buttons.lookups.load(SeqCst), 3);
    assert_eq!(buttons.presses.load(SeqCst), 0);
    assert_eq!(io.captures.load(SeqCst), 0);
}

#[tokio::test]
async fn discovery_is_a_read_only_tool_result_and_does_not_fail_the_turn() {
    let io = Arc::new(Harness::default());
    let buttons = Arc::new(Buttons::default());
    let owner = start(settings(), &io, io.clone(), buttons.clone()).await;
    let caller = owner.clone();
    let turn = tokio::spawn(async move {
        caller
            .command_with_origin(CommandOrigin::LocalText, "List the player controls".into())
            .await
    });
    timeout(Duration::from_secs(2), async {
        while io.brains.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        let brain = io.brains.lock().unwrap()[0].1.clone();
        let mut request = envelope(&owner.status().await.unwrap());
        request.observation_id = None;
        brain.unbounded_send(BrainEvent::Update { envelope: request, update: press("Player/?") }).unwrap();
        while !io.brain_inputs.lock().unwrap().iter().any(|input| {
            matches!(input, BrainInput::ToolResult { result: ResultMsg::Nack { reason, .. }, .. } if reason.contains("private_button"))
        }) {
            tokio::task::yield_now().await;
        }
        brain.unbounded_send(BrainEvent::TextDelta("Controls listed".into())).unwrap();
        brain.unbounded_send(BrainEvent::Finished).unwrap();
        assert_eq!(turn.await.unwrap().unwrap(), CommandOutcome::Completed);
    }).await.unwrap();
    assert_eq!(buttons.presses.load(SeqCst), 0);
    owner.stop().await.unwrap();
}

#[tokio::test]
async fn takeover_before_native_entry_revokes_the_pending_press() {
    let io = Arc::new(Harness::default());
    let buttons = Arc::new(Buttons::default());
    buttons.preparing.store(true, SeqCst);
    let mut cfg = settings();
    cfg.session_events.enabled = true;
    let owner = start(cfg, &io, io.clone(), buttons.clone()).await;
    let events = owner.session_events().await.unwrap();
    let submitter = owner.clone();
    let task = tokio::spawn(async move { submit(&submitter, "Player/Pause").await });
    timeout(Duration::from_secs(2), buttons.prepared.notified())
        .await
        .unwrap();
    io.physical(deskdive::desktop::InputKind::Key {
        key: "Escape".into(),
        pressed: true,
    });
    assert!(
        timeout(Duration::from_millis(100), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(io.trace.lock().unwrap().contains(&"release"));
    assert_eq!(owner.status().await.unwrap().state, SessionState::Paused);
    buttons.proceed.notify_one();
    tokio::task::yield_now().await;
    let dispatches: Vec<_> = events
        .read_after(0)
        .into_iter()
        .filter_map(|e| match e.fact {
            SessionFact::ActuationSettled { dispatch, .. } => Some(dispatch),
            _ => None,
        })
        .collect();
    assert_eq!(dispatches, [DispatchDisposition::NotDispatched]);
    assert_eq!(buttons.presses.load(SeqCst), 0);
    owner.stop().await.unwrap();
}

#[tokio::test]
async fn stalled_native_press_does_not_delay_physical_takeover_or_retry() {
    let io = Arc::new(Harness::default());
    let buttons = Arc::new(Buttons::default());
    buttons.stall.store(true, SeqCst);
    let mut cfg = settings();
    cfg.session_events.enabled = true;
    let owner = start(cfg, &io, io.clone(), buttons.clone()).await;
    let events = owner.session_events().await.unwrap();
    let submitter = owner.clone();
    let task = tokio::spawn(async move { submit(&submitter, "Player/Pause").await });
    timeout(Duration::from_secs(2), buttons.entered.notified())
        .await
        .unwrap();
    let start = Instant::now();
    io.physical(deskdive::desktop::InputKind::Key {
        key: "Escape".into(),
        pressed: true,
    });
    let result = timeout(Duration::from_millis(100), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(io.trace.lock().unwrap().contains(&"release"));
    assert!(start.elapsed() <= Duration::from_millis(100));
    assert!(matches!(result, ResultMsg::AppliedUnverified { .. }));
    assert_eq!(owner.status().await.unwrap().state, SessionState::Paused);
    let dispatches: Vec<_> = events
        .read_after(0)
        .into_iter()
        .filter_map(|e| match e.fact {
            SessionFact::ActuationSettled { dispatch, .. } => Some(dispatch),
            _ => None,
        })
        .collect();
    assert_eq!(dispatches, [DispatchDisposition::Uncertain]);
    buttons.finish.notify_one();
    owner.stop().await.unwrap();
    assert_eq!(buttons.presses.load(SeqCst), 1);
    assert!(io.applied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn page_content_and_denied_clicks_never_fall_back_to_input() {
    for page in [true, false] {
        let io = Arc::new(Harness::default());
        let buttons = Arc::new(Buttons::default());
        let mut cfg = settings();
        if !page {
            cfg.policy.denied_actions.push(policy::ActionClass::Click);
        }
        let owner = start(cfg, &io, io.clone(), buttons.clone()).await;
        if page {
            let error = submit(&owner, "Player/Page").await.unwrap_err();
            assert!(error.to_string().contains("WebView"));
        } else {
            assert_eq!(
                submit(&owner, "Player/Pause").await.unwrap(),
                ResultMsg::Failed("policy_denied".into())
            );
        }
        assert!(io.applied.lock().unwrap().is_empty());
        assert!(io.goals.lock().unwrap().is_empty());
        assert_eq!(buttons.presses.load(SeqCst), 0);
        owner.stop().await.unwrap();
    }
}

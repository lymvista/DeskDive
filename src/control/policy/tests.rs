use super::*;
use crate::{
    config::PolicySettings,
    control::{
        AdmissionDecision::*, EntryEvidenceRef, ExecutionEpoch, HeldGroup, HeldKeys, HoldSpec,
        ProposalOrigin, ResolvedTarget, SurfaceBindingRef, SurfaceGesture,
    },
    desktop::{
        EntryReason, EntrySource, EntryState, MouseButton, NormPoint, ObservationRef,
        SurfaceEvidence, WindowIdentity,
    },
};
use PolicyDecision::*;
use PolicyReason::*;

mod evaluator;

fn gate() -> PolicyGate {
    PolicyGate {
        settings: PolicySettings::default(),
        revision: 7,
    }
}

fn window(app: &str) -> WindowIdentity {
    WindowIdentity {
        id: "w".into(),
        app: Some(app.into()),
        process_id: Some(23),
        lifetime: Some("first".into()),
    }
}

fn hold() -> HoldSpec {
    HoldSpec {
        duration_ms: 20.try_into().unwrap(),
        inputs: HeldGroup::Keys {
            keys: HeldKeys::One(["Left".into()]),
            modifier: None,
        },
    }
}

async fn local(gate: &PolicyGate, state: &mut PolicyState, req: PolicyRequest) -> PolicyDecision {
    gate.evaluate(state, req, None, CancellationToken::new())
        .await
        .decision()
}

fn request(action: PolicyAction) -> PolicyRequest {
    PolicyRequest {
        step: StepRef {
            origin: ProposalOrigin {
                session_id: "session".into(),
                epoch: ExecutionEpoch(1),
                generation_id: 2,
                turn_id: 3,
            },
            proposal_id: 4,
            step_index: 0,
        },
        action,
        target: TargetBinding {
            observation: ObservationRef {
                surface_id: 1,
                observation_id: 5.try_into().unwrap(),
            },
            evidence: SurfaceEvidence {
                binding: SurfaceBindingRef {
                    surface_id: 1,
                    binding_generation: 2,
                },
                topology_revision: 1,
                layout_revision: 1,
                source_revision: 1,
                foreground: Some(window("editor")),
                geometry: None,
                hit: None,
            },
            anchor: None,
        },
        destination: None,
        entry: None,
        expires_at: Instant::now() + std::time::Duration::from_secs(2),
    }
}

fn entry(source: EntrySource, state: EntryState, time: u64) -> EntryEvidence {
    EntryEvidence {
        window: Some(window("editor")),
        sample: EntryEvidenceRef {
            sampled_mono_us: time,
            source,
            state,
            reason: match state {
                EntryState::Unavailable => Some(EntryReason::Timeout),
                EntryState::UnknownFocus => Some(EntryReason::NoValue),
                _ => None,
            },
        },
    }
}

#[tokio::test]
async fn entry_policy_preserves_platform_floors_and_strict_overrides_review() {
    let mut gate = gate();
    let mut req = request(PolicyAction::Native(ResolvedStep::Text("x".into())));
    for (platform, source) in [
        (EntryPlatform::MacOs, EntrySource::Ax),
        (EntryPlatform::Windows, EntrySource::Uia),
        (EntryPlatform::Linux, EntrySource::AtSpi),
    ] {
        for strict in [false, true] {
            gate.settings.require_verified_non_protected_entry = strict;
            let mut state = PolicyState {
                platform,
                ..Default::default()
            };
            let unavailable = if strict || platform == EntryPlatform::MacOs {
                Deny(EntryEvidenceRequired)
            } else {
                Pass
            };
            req.entry = None;
            assert_eq!(local(&gate, &mut state, req.clone()).await, unavailable);
            req.entry = Some(entry(source, EntryState::Unavailable, 1));
            assert_eq!(local(&gate, &mut state, req.clone()).await, unavailable);
            req.entry = Some(entry(source, EntryState::Clear, 2));
            assert_eq!(local(&gate, &mut state, req.clone()).await, Pass);
            req.entry = Some(entry(source, EntryState::UnknownFocus, 3));
            assert_eq!(
                local(&gate, &mut state, req.clone()).await,
                Deny(EntryEvidenceRequired)
            );
            state.unknown_text_focus = UnknownTextFocus::Confirm;
            let expected = if platform == EntryPlatform::MacOs && !strict {
                RequireReview {
                    source: ReviewSource::EntryEvidence,
                    reason: ReviewReason::UnknownFocus,
                }
            } else {
                Deny(EntryEvidenceRequired)
            };
            assert_eq!(local(&gate, &mut state, req.clone()).await, expected);
            req.entry.as_mut().unwrap().sample.reason = Some(EntryReason::QueryFailed);
            assert_eq!(
                local(&gate, &mut state, req.clone()).await,
                Deny(EntryEvidenceRequired)
            );
            req.entry = Some(entry(source, EntryState::Protected, 4));
            assert_eq!(
                local(&gate, &mut state, req.clone()).await,
                Deny(ProtectedEntry)
            );
        }
    }
}

#[tokio::test]
async fn runtime_app_and_window_ids_reject_bidi_and_control_characters() {
    let mut gate = gate();
    gate.settings.denied_apps.push("Editor".into());
    let mut state = PolicyState::default();
    for c in ['\n', '\u{061c}', '\u{200f}', '\u{202e}', '\u{2066}'] {
        let id = format!("Editor{c}");
        for identity in [
            window(&id),
            WindowIdentity {
                id,
                ..window("Other")
            },
        ] {
            let mut req = request(PolicyAction::Hold(hold()));
            req.target.evidence.foreground = Some(identity);
            assert_eq!(
                local(&gate, &mut state, req).await,
                Deny(IdentityUnavailable)
            );
        }
    }
}

#[tokio::test]
async fn identity_errors_take_precedence_without_losing_positive_entry_evidence() {
    let mut gate = gate();
    gate.settings.denied_apps.push("editor".into());
    gate.settings.denied_actions.push(ActionClass::Text);
    let mut state = PolicyState {
        platform: EntryPlatform::Linux,
        ..Default::default()
    };
    let mut req = request(PolicyAction::Native(ResolvedStep::Text("x".into())));
    req.target.evidence.foreground = None;
    req.entry = Some(entry(EntrySource::AtSpi, EntryState::Protected, 1));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(IdentityUnavailable)
    );

    req.target.evidence.foreground = Some(window("editor"));
    req.entry = Some(entry(EntrySource::AtSpi, EntryState::Unavailable, 2));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(ProtectedEntry)
    );
    req.entry = Some(entry(EntrySource::AtSpi, EntryState::Clear, 3));
    assert_eq!(local(&gate, &mut state, req).await, Deny(AppNotAllowed));
}

#[tokio::test]
async fn protection_survives_timeouts_for_the_same_window_until_newer_clear_evidence() {
    let gate = gate();
    let mut state = PolicyState {
        platform: EntryPlatform::Windows,
        ..Default::default()
    };
    let mut req = request(PolicyAction::Native(ResolvedStep::Text("x".into())));
    req.entry = Some(entry(EntrySource::Uia, EntryState::Protected, 10));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(ProtectedEntry)
    );
    req.entry = Some(entry(EntrySource::Uia, EntryState::Unavailable, 11));
    req.entry.as_mut().unwrap().window = None;
    req.target.observation.observation_id = 6.try_into().unwrap();
    for chord in [vec!["x"], vec!["Ctrl", "v"], vec!["Shift", "Insert"]] {
        req.action = PolicyAction::Native(ResolvedStep::Key {
            chord: chord.into_iter().map(String::from).collect(),
        });
        assert_eq!(
            local(&gate, &mut state, req.clone()).await,
            Deny(ProtectedEntry)
        );
    }
    let mut other = req.clone();
    other.target.evidence.binding.binding_generation += 1;
    assert_eq!(local(&gate, &mut state, other).await, Pass);
    req.entry = None;
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(ProtectedEntry)
    );
    req.entry = Some(entry(EntrySource::Uia, EntryState::Clear, 9));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(ProtectedEntry)
    );
    req.entry = Some(entry(EntrySource::Uia, EntryState::Clear, 12));
    assert_eq!(local(&gate, &mut state, req).await, Pass);
}

#[tokio::test]
async fn review_cannot_reuse_an_unchanged_probe_after_a_positive_finding() {
    let gate = gate();
    let mut state = PolicyState {
        platform: EntryPlatform::Linux,
        ..Default::default()
    };
    let mut printable = hold();
    printable.inputs = HeldGroup::Keys {
        keys: HeldKeys::One(["x".into()]),
        modifier: None,
    };
    let mut req = request(PolicyAction::External(SurfaceGesture::Hold(printable)));
    req.entry = Some(entry(EntrySource::AtSpi, EntryState::Unavailable, 1));
    let bound = gate
        .evaluate(&mut state, req.clone(), None, CancellationToken::new())
        .await;
    assert_eq!(bound.decision(), Pass);
    let mut live = req.clone();
    live.entry = Some(entry(EntrySource::AtSpi, EntryState::Protected, 2));
    for evidence in [&live, &req] {
        assert_eq!(
            gate.recheck(&mut state, &bound, evidence),
            Err(RefusalCode::ProtectedEntry)
        );
    }
}

#[tokio::test]
async fn open_url_uses_host_and_action_rules_independently_of_app_lists() {
    let open = |url: &str| request(PolicyAction::Native(ResolvedStep::OpenUrl(url.into())));
    for (allow, deny) in [(false, false), (true, false), (false, true), (true, true)] {
        for (host, expected) in [
            (None, Pass),
            (Some("docs.example"), Pass),
            (Some("other.example"), Deny(UrlHostNotAllowed)),
        ] {
            let mut state = PolicyState::default();
            let mut gate = gate();
            if allow {
                gate.settings.allowed_apps.push("other".into());
            }
            if deny {
                gate.settings.denied_apps.push("editor".into());
                state.config.denied_apps.push("browser".into());
            }
            gate.settings.allowed_url_hosts = host.into_iter().map(String::from).collect();
            let mut req = open("HTTP://Docs.Example:8080/a?private");
            req.target.evidence.foreground = None;
            assert_eq!(local(&gate, &mut state, req.clone()).await, expected);
            gate.settings.denied_actions.push(ActionClass::OpenUrl);
            assert_eq!(local(&gate, &mut state, req).await, Deny(ActionNotAllowed));
            for url in [
                "not a URL",
                "https://",
                "file://docs.example/a",
                "http://docs.\nexample",
            ] {
                assert_eq!(
                    local(&gate, &mut state, open(url)).await,
                    Deny(IdentityUnavailable),
                    "{url:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn url_allowlist_checks_only_explicit_open_url_destinations() {
    let mut gate = gate();
    gate.settings.allowed_url_hosts.push("Docs.Example".into());
    let mut state = PolicyState {
        platform: EntryPlatform::Linux,
        ..Default::default()
    };
    for (step, expected) in [
        (
            ResolvedStep::OpenUrl("https://docs.example:443/a?q=x".into()),
            Pass,
        ),
        (
            ResolvedStep::OpenUrl("https://docs.example@other.example".into()),
            Deny(UrlHostNotAllowed),
        ),
        (
            ResolvedStep::OpenUrl("https://sub.docs.example".into()),
            Deny(UrlHostNotAllowed),
        ),
        (
            ResolvedStep::OpenUrl("not a URL".into()),
            Deny(IdentityUnavailable),
        ),
        (ResolvedStep::Text("https://other.example".into()), Pass),
        (ResolvedStep::LaunchApp("browser".into()), Pass),
    ] {
        let req = request(PolicyAction::Native(step));
        let bound = gate
            .evaluate(&mut state, req, None, CancellationToken::new())
            .await;
        assert_eq!(bound.decision(), expected);
    }
}

#[test]
fn policy_only_tightens_safety_admission() {
    let review = Review { review_id: 42 };
    assert_eq!(Pass.restrict(Allow, None), Ok(Allow));
    assert_eq!(
        PolicyDecision::RequireReview.restrict(Allow, Some(42)),
        Ok(review.clone())
    );
    for decision in [Pass, PolicyDecision::RequireReview] {
        assert_eq!(
            decision.restrict(review.clone(), Some(99)),
            Ok(review.clone())
        );
        assert_eq!(
            decision.restrict(review.clone(), None),
            Err(RefusalCode::ConfirmationUnavailable)
        );
    }
    for base in [Allow, review] {
        assert_eq!(
            Deny(ExternalDenied).restrict(base, Some(42)),
            Err(RefusalCode::PolicyDenied)
        );
    }
    for blocked in [
        Block("input_unavailable".into()),
        Block("still disabled".into()),
        RepeatBlocked,
    ] {
        for decision in [Pass, PolicyDecision::RequireReview, Deny(ExternalDenied)] {
            assert_eq!(
                decision.restrict(blocked.clone(), Some(42)),
                Ok(blocked.clone())
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn decisions_expire_and_cannot_transfer_to_another_step_effect_or_binding() {
    let mut gate = gate();
    let mut state = PolicyState {
        platform: EntryPlatform::Linux,
        ..Default::default()
    };
    let req = request(PolicyAction::Native(ResolvedStep::Text("x".into())));
    let bound = gate
        .evaluate(&mut state, req.clone(), None, CancellationToken::new())
        .await;
    assert_eq!(gate.recheck(&mut state, &bound, &req), Ok(Pass));

    let mut changed = req.clone();
    changed.step.step_index += 1;
    assert_eq!(
        gate.recheck(&mut state, &bound, &changed),
        Err(RefusalCode::StaleContext)
    );
    changed = req.clone();
    changed.action = PolicyAction::External(SurfaceGesture::Text("x".into()));
    assert_eq!(
        gate.recheck(&mut state, &bound, &changed),
        Err(RefusalCode::StaleContext)
    );
    changed = req.clone();
    changed
        .target
        .evidence
        .foreground
        .as_mut()
        .unwrap()
        .lifetime = Some("second".into());
    assert_eq!(
        gate.recheck(&mut state, &bound, &changed),
        Err(RefusalCode::StaleTarget)
    );
    changed = req.clone();
    changed.target.evidence.binding.binding_generation += 1;
    assert_eq!(
        gate.recheck(&mut state, &bound, &changed),
        Err(RefusalCode::StaleTarget)
    );
    changed = req.clone();
    changed.target.evidence.layout_revision += 1;
    assert_eq!(
        gate.recheck(&mut state, &bound, &changed),
        Err(RefusalCode::StaleTarget)
    );
    gate.revision += 1;
    assert_eq!(
        gate.recheck(&mut state, &bound, &req),
        Err(RefusalCode::StaleContext)
    );
    gate.revision -= 1;
    tokio::time::sleep_until(req.expires_at).await;
    assert_eq!(bound.decision(), Deny(Expired));
    assert_eq!(
        gate.recheck(&mut state, &bound, &req),
        Err(RefusalCode::StaleContext)
    );
    let expired = gate
        .evaluate(&mut state, req, None, CancellationToken::new())
        .await;
    assert_eq!(expired.decision(), Deny(Expired));
}

#[tokio::test]
async fn overlapping_app_rules_block_high_impact_keys_in_every_review_tier() {
    use crate::{
        control::{
            Action, ControlConfig, Envelope, GrantOwner, ResultMsg, ReviewPolicy, Update,
            start_control,
        },
        desktop::FakeDesktop,
        models::routing::build_models,
        overlay::FakeOverlay,
        session_events::{SessionEventStream, SessionFact},
    };

    for review_policy in [
        ReviewPolicy::Standard,
        ReviewPolicy::Reduced,
        ReviewPolicy::Unattended,
    ] {
        let mut config = ControlConfig {
            review_policy,
            ..Default::default()
        };
        config.session_events.enabled = true;
        config.policy.allowed_apps.push("Fake".into());
        config.policy.denied_apps.push("Fake".into());
        let desktop = Arc::new(FakeDesktop::new());
        let owner = start_control(
            config,
            desktop.clone(),
            Arc::new(FakeOverlay::new()),
            None,
            build_models(&Default::default()).unwrap(),
        )
        .await
        .unwrap();
        let status = owner.status().await.unwrap();
        assert_eq!(
            status.supervision.unwrap().review.unwrap().review_policy,
            review_policy
        );
        let result = owner
            .submit_with_owner(
                GrantOwner::Mcp,
                Envelope {
                    session_id: status.session_id,
                    generation_id: status.generation_id,
                    scene_revision: status.scene_revision,
                    observation_id: status.observation_id,
                    seq: status.next_seq,
                    command_id: "delete".into(),
                },
                Update::Ready(Action::Key {
                    chord: vec!["Shift".into(), "Delete".into()],
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            result,
            ResultMsg::Failed("policy_denied".into()),
            "{review_policy:?}"
        );
        assert!(owner.status().await.unwrap().review_id.is_none());
        assert!(desktop.recorded().is_empty());
        let events = owner.session_events().await.unwrap().read_after(0);
        assert!(events.iter().any(|e| matches!(
            e.fact,
            SessionFact::PolicyEvaluated {
                decision: Deny(AppNotAllowed),
                ..
            }
        )));
        owner.stop().await.unwrap();
    }
}

#[tokio::test]
async fn overlapping_app_rules_deny_before_review_or_evaluation() {
    let mut gate = evaluator::configured();
    gate.settings.allowed_apps = vec!["editor".into(), "browser".into()];
    gate.settings.denied_apps.push("editor".into());
    gate.settings.review_actions.push(ActionClass::LaunchApp);
    let mut state = PolicyState::default();
    state.config.denied_apps.push("browser".into());
    for app in ["editor", "browser"] {
        let req = request(PolicyAction::Native(ResolvedStep::LaunchApp(app.into())));
        let bound = gate
            .evaluate(
                &mut state,
                req,
                Some(Arc::new(evaluator::Mock::NoIo)),
                CancellationToken::new(),
            )
            .await;
        assert_eq!(bound.decision(), Deny(AppNotAllowed), "{app}");
    }
}

#[tokio::test]
async fn app_denials_match_exact_platform_identities_and_allowlists_stay_literal() {
    use EntryPlatform::{Linux, MacOs, Windows};
    let blocked = Deny(AppNotAllowed);
    for (platform, app, rule, expected) in [
        (Windows, "CMD.EXE", "cmd", blocked),
        (Windows, "cmd.exe", "CmD.ExE", blocked),
        (Windows, "mycmd.exe", "cmd", Pass),
        (Windows, "cmd.exe.bak", "cmd", Pass),
        (Windows, "Acme.Editor.Helper.exe", "Editor", Pass),
        (
            Windows,
            "Acme.Editor.Helper.EXE",
            "acme.editor.helper",
            blocked,
        ),
        (Windows, "Éditor.exe", "éditor", Pass),
        (MacOs, "org.acme.Editor", "org.acme.Editor", blocked),
        (MacOs, "org.acme.Editor", "Editor", Pass),
        (MacOs, "org.acme.Editor", "org.acme.editor", Pass),
        (Linux, "Editor.exe", "Editor", Pass),
        (Linux, "Editor", "editor", Pass),
        (Linux, "  Editor  ", "Editor", blocked),
        (Linux, " ", "Editor", Deny(IdentityUnavailable)),
        (Linux, "Ed\0itor", "Editor", Deny(IdentityUnavailable)),
    ] {
        let mut gate = gate();
        let mut state = PolicyState {
            platform,
            ..Default::default()
        };
        let mut req = request(PolicyAction::Hold(hold()));
        req.target.evidence.foreground = Some(window(app));
        gate.settings.denied_apps.push(rule.into());
        assert_eq!(
            local(&gate, &mut state, req.clone()).await,
            expected,
            "{app:?} / {rule}"
        );
        state.config.denied_apps = std::mem::take(&mut gate.settings.denied_apps);
        assert_eq!(
            local(&gate, &mut state, req).await,
            expected,
            "{app:?} / {rule}"
        );
    }

    let mut state = PolicyState {
        platform: Windows,
        ..Default::default()
    };
    let mut gate = gate();
    gate.settings.denied_apps.push("cmd".into());
    for (path, expected) in [
        (r"C:\Windows\System32\cmd.exe", blocked),
        (r#""C:\Windows\System32\CMD.EXE""#, blocked),
        (r"C:\Tools\mycmd.exe", Pass),
        (r"C:\Tools\cmd\other.exe", Pass),
        (r"{12345678-1234-1234-1234-123456789abc}\cmd.exe", Pass),
        (r"..\cmd.exe", Deny(IdentityUnavailable)),
    ] {
        let req = request(PolicyAction::Native(ResolvedStep::LaunchApp(path.into())));
        assert_eq!(local(&gate, &mut state, req).await, expected, "{path}");
    }
    gate.settings.denied_apps.clear();
    gate.settings.allowed_apps.push("cmd.exe".into());
    for (app, expected) in [
        ("cmd.exe", Pass),
        ("cmd", blocked),
        ("CMD.EXE", blocked),
        (" ", Deny(IdentityUnavailable)),
    ] {
        let req = request(PolicyAction::Native(ResolvedStep::LaunchApp(app.into())));
        assert_eq!(local(&gate, &mut state, req).await, expected, "{app:?}");
    }
    gate.settings.allowed_apps = vec!["cmd".into()];
    let req = request(PolicyAction::Native(ResolvedStep::LaunchApp(
        "cmd.exe".into(),
    )));
    assert_eq!(local(&gate, &mut state, req).await, blocked);
}

#[tokio::test]
async fn app_rules_require_the_actual_destination_and_denial_wins() {
    let mut gate = gate();
    gate.settings.allowed_apps = vec!["editor".into(), "blocked".into()];
    let mut state = PolicyState::default();
    state.config.denied_apps.push("blocked".into());
    let mut req = request(PolicyAction::Native(ResolvedStep::FocusWindow(
        "editor".into(),
    )));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(IdentityUnavailable)
    );
    req.destination = Some(window("blocked"));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(AppNotAllowed)
    );
    req.destination = Some(window("editor"));
    assert_eq!(local(&gate, &mut state, req.clone()).await, Pass);
    req.action = PolicyAction::Native(ResolvedStep::LaunchApp("other".into()));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(AppNotAllowed)
    );
    req.action = PolicyAction::Hold(hold());
    req.target.evidence.foreground = None;
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(IdentityUnavailable)
    );
    req.target.evidence.foreground = Some(window("  "));
    assert_eq!(
        local(&gate, &mut state, req).await,
        Deny(IdentityUnavailable)
    );
}

#[tokio::test]
async fn keyboard_targets_the_foreground_and_pointer_input_requires_a_hit() {
    let mut gate = gate();
    gate.settings.allowed_apps.push("editor".into());
    let mut state = PolicyState::default();
    let mut req = request(PolicyAction::Native(ResolvedStep::Key {
        chord: vec!["Left".into()],
    }));
    req.target.anchor = Some((10, 10));
    req.target.evidence.hit = Some(window("editor"));
    req.target.evidence.foreground = Some(window("other"));
    assert_eq!(
        local(&gate, &mut state, req.clone()).await,
        Deny(AppNotAllowed)
    );

    req.action = PolicyAction::External(SurfaceGesture::Scroll {
        target: NormPoint { x: 0.5, y: 0.5 },
        delta: 1,
    });
    assert_eq!(local(&gate, &mut state, req.clone()).await, Pass);
    req.target.evidence.foreground = Some(window("editor"));
    req.target.anchor = None;
    req.target.evidence.hit = None;
    assert_eq!(
        local(&gate, &mut state, req).await,
        Deny(IdentityUnavailable)
    );
}

#[tokio::test]
async fn drag_requires_both_app_identities_and_checks_both_lists() {
    let mut gate = gate();
    gate.settings.allowed_apps = vec!["editor".into(), "files".into(), "blocked".into()];
    gate.settings.denied_apps.push("blocked".into());
    let mut state = PolicyState::default();
    for action in [
        PolicyAction::Native(ResolvedStep::Drag {
            from: ResolvedTarget {
                point: (5, 5),
                bounds: None,
            },
            to: ResolvedTarget {
                point: (10, 10),
                bounds: None,
            },
        }),
        PolicyAction::External(SurfaceGesture::Drag {
            from: NormPoint { x: 0.25, y: 0.25 },
            to: NormPoint { x: 0.5, y: 0.5 },
            button: MouseButton::Left,
        }),
    ] {
        for (from, to, expected) in [
            (Some("editor"), Some("files"), Pass),
            (Some("blocked"), Some("editor"), Deny(AppNotAllowed)),
            (Some("editor"), Some("blocked"), Deny(AppNotAllowed)),
            (Some("other"), Some("files"), Deny(AppNotAllowed)),
            (Some("editor"), Some("other"), Deny(AppNotAllowed)),
            (None, Some("files"), Deny(IdentityUnavailable)),
            (Some("editor"), None, Deny(IdentityUnavailable)),
            (Some("blocked"), Some(" "), Deny(IdentityUnavailable)),
        ] {
            let mut req = request(action.clone());
            req.target.evidence.hit = from.map(window);
            req.destination = to.map(window);
            assert_eq!(
                local(&gate, &mut state, req).await,
                expected,
                "{from:?} -> {to:?}"
            );
        }
    }
}

#[tokio::test]
async fn configured_rules_restrict_each_public_action_including_both_hold_kinds() {
    use ActionClass as Class;
    use PolicyAction::{Hold, Native};
    use ResolvedStep as Step;

    let target = ResolvedTarget {
        point: (5, 5),
        bounds: None,
    };
    let to = ResolvedTarget {
        point: (10, 10),
        bounds: None,
    };
    let button = MouseButton::Left;
    let button_hold = HoldSpec {
        inputs: HeldGroup::Button {
            button,
            anchor: NormPoint { x: 0.5, y: 0.5 },
        },
        ..hold()
    };
    let mut state = PolicyState {
        platform: EntryPlatform::Linux,
        ..Default::default()
    };
    for (class, action) in [
        (Class::Move, Native(Step::Move(target))),
        (
            Class::Click,
            Native(Step::Click {
                target,
                button,
                count: 1,
            }),
        ),
        (Class::Drag, Native(Step::Drag { from: target, to })),
        (Class::Scroll, Native(Step::Scroll { target, delta: 1 })),
        (
            Class::Key,
            Native(Step::Key {
                chord: vec!["Ctrl".into(), "v".into()],
            }),
        ),
        (Class::Text, Native(Step::Text("paste".into()))),
        (Class::Hold, Hold(hold())),
        (Class::Hold, Hold(button_hold)),
        (
            Class::FocusWindow,
            Native(Step::FocusWindow("Draft".into())),
        ),
        (Class::LaunchApp, Native(Step::LaunchApp("editor".into()))),
        (
            Class::OpenUrl,
            Native(Step::OpenUrl("https://docs.example".into())),
        ),
        (Class::StillExport, Native(Step::StillExport)),
    ] {
        let mut gate = gate();
        let req = request(action);
        gate.settings.review_actions.push(class);
        assert_eq!(
            local(&gate, &mut state, req.clone()).await,
            RequireReview {
                source: ReviewSource::LocalPolicy,
                reason: ReviewReason::ActionRestricted,
            },
            "{class:?}"
        );
        gate.settings.denied_actions.push(class);
        assert_eq!(
            local(&gate, &mut state, req).await,
            Deny(ActionNotAllowed),
            "{class:?}"
        );
    }
}

#[tokio::test]
async fn review_first_required_at_dispatch_refuses_unreviewed_input() {
    use crate::{
        control::{
            ControlConfig, ExecutionMode,
            execution::{Attempt, Policy},
            work::Work,
        },
        desktop::{DesktopBackend, FakeDesktop, Primitive},
        host::PostAction,
        models::{Ctx, routing::build_models},
        overlay::FakeOverlay,
    };
    let desktop = Arc::new(FakeDesktop::new());
    let frame = desktop.observe(Default::default()).await.unwrap();
    let mut config = ControlConfig::default();
    config.policy.review_actions.push(ActionClass::Key);
    let models = build_models(&Default::default()).unwrap();
    let req = request(PolicyAction::Native(ResolvedStep::Key {
        chord: vec!["Left".into()],
    }));
    let attempt = Arc::new(Attempt::new(
        req.step.clone(),
        Effect::DesktopInput,
        Default::default(),
        req.expires_at,
    ));
    let work = Work {
        ctx: Ctx {
            budget: None,
            memory: Default::default(),
            execution_mode: ExecutionMode::Standard,
            command_origin: None,
            session_id: req.step.origin.session_id,
            generation_id: req.step.origin.generation_id,
            deadline: req.expires_at,
            cancellation_token: CancellationToken::new(),
        },
        attempt: Some(attempt.clone()),
        binding: desktop.binding(),
        topology: 1,
        semantic: None,
        policy: Arc::new(Policy::new(&config, desktop.as_ref())),
        review_policy: config.review_policy,
        pacing: config.pacing,
        post_action: PostAction::Automatic,
        entry: None,
        desktop: desktop.clone(),
        verify: models.verify,
        motor: models.motor,
        decider: models.decider,
        decider_calls_saved: 0,
        continuous: false,
        marker: None,
        location: None,
        overlay: Arc::new(FakeOverlay::new()),
        capture_request: Default::default(),
        capture_failed: Default::default(),
        client_frame: false,
        last: Some(frame.clone()),
    };
    let result = work
        .apply_now(
            &frame,
            Primitive::Key {
                chord: vec!["Left".into()],
            },
        )
        .await;
    assert!(result.is_err());
    assert_eq!(
        attempt.progress.lock().unwrap().refusal,
        Some(RefusalCode::ConfirmationUnavailable)
    );
    assert!(desktop.recorded().is_empty());
}

#[tokio::test]
async fn action_rules_cover_all_effects_and_both_kinds_of_hold() {
    let gate = gate();
    let mut state = PolicyState::default();
    for (action, effect, class) in [
        (
            PolicyAction::ReadOnly,
            Effect::ReadOnly,
            ActionClass::ReadOnly,
        ),
        (
            PolicyAction::Hold(hold()),
            Effect::DesktopInput,
            ActionClass::Hold,
        ),
        (
            PolicyAction::External(SurfaceGesture::Hold(hold())),
            Effect::ExternalInput,
            ActionClass::Hold,
        ),
        (
            PolicyAction::Native(ResolvedStep::StillExport),
            Effect::StillExport,
            ActionClass::StillExport,
        ),
    ] {
        assert_eq!(action.classification(), Some((effect, class)));
        let req = request(action);
        state.config.review_actions = vec![class];
        assert_eq!(
            local(&gate, &mut state, req.clone()).await,
            RequireReview {
                source: ReviewSource::LocalPolicy,
                reason: ReviewReason::ActionRestricted
            }
        );
        state.config.denied_actions.push(class);
        assert_eq!(local(&gate, &mut state, req).await, Deny(ActionNotAllowed));
        state.config.denied_actions.clear();
    }
}

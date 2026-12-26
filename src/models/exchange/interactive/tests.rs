use super::*;
use crate::{
    audio::PlaybackPosition,
    config::{MemoryProfileId, MemoryRevision, MemorySnapshot},
    context::SessionContext,
    control::{Evidence, ExecutionEpoch, PointingCue, ProposalOrigin},
    desktop::Rect,
    host::ClientId,
    models::{
        CapabilityRole, ConnectionId, FrameRecipient, OutputId, PlaybackPrecision, ProfileConfig,
        Verdict, brain::qwen_omni_realtime::DashScopeRealtime, wire::realtime::OpenAiRealtime,
    },
    surface::SurfaceBindingRef,
};
use futures::{SinkExt, channel::mpsc};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

/// A Standard snapshot with a summary and reference memory.
pub(in crate::models) fn snapshot_with_memory() -> EpochSnapshot {
    EpochSnapshot {
        execution_mode: ExecutionMode::Standard,
        anchors: Default::default(),
        summary: "earlier turn".into(),
        memory: Some(MemorySnapshot {
            profile: MemoryProfileId::default(),
            revision: MemoryRevision(1),
            text: "remember this".into(),
        }),
    }
}

#[test]
fn base_instructions_come_first_and_speech_gets_none() {
    let prefix = snapshot_with_memory();
    for split in [false, true] {
        let parts = instruction_parts(&prefix, split, Some("BASE"));
        assert!(parts[0].starts_with("BASE\n"), "{split}");
        assert!(parts[0].contains("remember this"), "{split}");
        // A stable prefix keeps the growing summary out of the first part.
        assert_eq!(parts[0].contains("earlier turn"), !split);
        assert_eq!(parts.len(), if split { 2 } else { 1 });
    }
    assert!(instruction_parts(&prefix, false, None).is_empty());
    assert!(instruction_parts(&prefix, true, None).is_empty());
}

pub(in crate::models) fn ctx() -> Ctx {
    Ctx {
        session_id: "test".into(),
        generation_id: 1,
        command_origin: None,
        deadline: Instant::now() + Duration::from_secs(10),
        execution_mode: ExecutionMode::Standard,
        budget: None,
        memory: Default::default(),
        cancellation_token: Default::default(),
    }
}

pub(in crate::models) fn snapshot() -> ExchangeSnapshot {
    let origin = ProposalOrigin {
        session_id: "test".into(),
        epoch: ExecutionEpoch(2),
        generation_id: 3,
        turn_id: 4,
    };
    ExchangeSnapshot {
        response: ResponseBinding {
            exchange: ExchangeRef {
                connection_id: ConnectionId(1),
                prompt_epoch: EpochId(1),
                stream_turn: 1,
                exchange_id: 8,
            },
            origin: origin.clone(),
        },
        surface: SurfaceBindingRef {
            surface_id: 2,
            binding_generation: 1,
        },
        handover: Arc::new(
            SessionContext::default().handover(CapabilityRole::Brain, ExecutionMode::Standard),
        ),
        deadline: Some(ctx().deadline),
        playback: None,
        playback_precision: PlaybackPrecision::Unknown,
        heard_revision: 0,
        tool: Some((
            "c".into(),
            StepRef {
                origin,
                proposal_id: 6,
                step_index: 0,
            },
        )),
    }
}

pub(in crate::models) fn observation(observation_id: u64, shade: u8) -> Observation {
    Observation {
        observation_id,
        captured_at: Instant::now(),
        bounds: Rect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        },
        frame: Arc::new(image::RgbaImage::from_pixel(
            32,
            32,
            image::Rgba([shade, shade, shade, 255]),
        )),
        monitors: Vec::new(),
        active_window: None,
        pointer: None,
    }
}

#[test]
fn digest_reuse_needs_exact_scene_encoding_surface_recipient_and_upload() {
    use crate::desktop::{MonitorInfo, WindowInfo};
    let state = snapshot();
    let exchange = state.response.exchange;
    let sent = FrameSequence {
        stream_generation: 1,
        sequence: 1,
    };
    let next = FrameSequence {
        sequence: 2,
        ..sent
    };
    let mut source = observation(1, 0);
    source.active_window = Some(WindowInfo {
        id: "w".into(),
        title: "Draft".into(),
        app: None,
        editable: None,
        bounds: Some(source.bounds),
    });
    let screen = |source: &Observation| {
        Screen::new(
            &BrainVisual {
                source,
                scene_revision: 7,
            },
            Some(state.surface),
            Some((32, 16)),
        )
    };
    let delivery = FrameDelivery::inference(
        exchange,
        sent,
        state.surface.surface_id,
        1,
        FrameView::Clean,
    )
    .unwrap();
    let mut base = Baseline {
        screen: screen(&source),
        delivery,
        jpeg: Baseline::cache_jpeg("AQID".into()).unwrap(),
        pointable: true,
    };
    let mut fresh = observation(2, 0);
    fresh.active_window = source.active_window.clone();
    assert!(base.matches(&screen(&fresh), exchange, next));
    for change in 0..5 {
        let mut other = fresh.clone();
        match change {
            0 => other.bounds.x -= 1,
            1 => {
                other.frame = Arc::new(
                    image::RgbaImage::from_raw(16, 64, fresh.frame.as_raw().clone()).unwrap(),
                )
            }
            2 => other.monitors.push(MonitorInfo {
                id: "left".into(),
                bounds: other.bounds,
                primary: true,
                scale_factor: 1.25,
                work_area: None,
            }),
            3 => other.active_window.as_mut().unwrap().editable = Some(true),
            _ => other.active_window.as_mut().unwrap().title.push('*'),
        }
        let candidate = screen(&other);
        assert_eq!(candidate.digest, base.screen.digest);
        assert!(!base.matches(&candidate, exchange, next));
    }
    let mut changed = fresh.clone();
    Arc::make_mut(&mut changed.frame).get_pixel_mut(0, 0)[3] = 0;
    assert!(!base.matches(&screen(&changed), exchange, next));
    let mut candidate = screen(&fresh);
    candidate.source.revision += 1;
    assert!(!base.matches(&candidate, exchange, next));
    let mut candidate = screen(&fresh);
    candidate.surface.as_mut().unwrap().binding_generation += 1;
    assert!(!base.matches(&candidate, exchange, next));
    let mut candidate = screen(&fresh);
    candidate.limit = Some((16, 32));
    assert!(!base.matches(&candidate, exchange, next));
    let candidate = screen(&fresh);
    assert!(!base.matches(
        &candidate,
        ExchangeRef {
            stream_turn: 2,
            ..exchange
        },
        next
    ));
    assert!(!base.matches(&candidate, exchange, sent));
    base.delivery.view = FrameView::Decorated;
    assert!(!base.matches(&candidate, exchange, next));
    base.delivery = FrameDelivery {
        acknowledged_baseline: Some(sent),
        ..delivery
    };
    assert!(!base.matches(&candidate, exchange, next));
}

#[test]
fn clean_cache_caps_the_base64_payload() {
    for n in [262_143, 262_144, 262_145] {
        assert_eq!(Baseline::cache_jpeg("A".repeat(n)).is_ok(), n <= 262_144);
    }
}

#[tokio::test]
async fn clean_cache_promotes_only_after_flush_and_delivery_ack() {
    for (expire, lose_ack) in [(true, false), (false, true), (false, false)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = client(&listener, "openai-realtime");
        let prefix = snapshot().handover;
        let (connected, mut peer) =
            tokio::join!(live.connect(true, &prefix.snapshot, false), async {
                let mut ws = accept_async(listener.accept().await.unwrap().0)
                    .await
                    .unwrap();
                write(&mut ws, json!({"type":"session.created"})).await;
                let setup = read(&mut ws).await;
                write(
                    &mut ws,
                    json!({"type":"session.updated","session":setup["session"]}),
                )
                .await;
                ws
            });
        let mut connection = connected.unwrap();
        let mut session = live.session(&connection, SessionMemory::default());
        session.epoch = Some(PromptEpoch {
            connection_id: ConnectionId(1),
            prompt_epoch: EpochId(1),
        });
        let mut destination = None;
        let mut events = Some(output(ctx(), |sink| {
            destination = Some(Destination::Brain(sink));
            async { Ok(()) }
        }));
        if lose_ack {
            drop(events.take());
        }
        let mut input = futures::stream::pending().boxed().peekable();
        let mut open = true;
        let mut context = ctx();
        session
            .handle_input(
                &context,
                &mut input,
                &mut connection,
                &mut open,
                Some(Instant::now()),
                Some(BrainInput::Observation {
                    observation: observation(1, 0),
                    scene_revision: 7,
                }),
            )
            .await
            .unwrap();
        session.delivery.encode(false).await;
        let encoded = session.delivery.take_ready(false).unwrap();
        assert!(session.baseline.is_none());
        if expire {
            context.deadline = Instant::now() - Duration::from_secs(1);
        }
        let result = session
            .publish(
                &context,
                &destination.unwrap(),
                &mut connection,
                &mut input,
                encoded,
            )
            .await;
        assert_eq!(session.images, u64::from(!expire));
        if expire || lose_ack {
            assert!(result.is_err());
            assert!(session.baseline.is_none());
            assert_eq!(session.scene.observation_id, None);
        } else {
            result.unwrap();
            assert!(matches!(
                events.unwrap().next().await.unwrap().unwrap(),
                BrainEvent::FrameDelivery {
                    delivery: crate::frame::FrameDelivery::Sent(1),
                    ..
                }
            ));
            let base = session.baseline.unwrap();
            assert_eq!(base.delivery.source.observation_id.get(), 1);
            assert_eq!(
                read(&mut peer).await["item"]["content"][0]["image_url"],
                format!("data:image/jpeg;base64,{}", base.jpeg)
            );
        }
    }
}

#[test]
fn negotiated_capabilities_limit_declarations_and_reject_required_tools() {
    let session = negotiate(
        &json!({"id":"peer","capabilities":{
            "tools":false,"vision":true,"max_fps":5,"max_image_size":[640,480],
            "usage":"cumulative","resume":true,"no_store":true
        }}),
        InteractiveCapabilities {
            vision: true,
            tools: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(session.engine_session.as_deref(), Some("peer"));
    let caps = session.capabilities;
    assert!(caps.vision && !caps.audio_input && !caps.tools && caps.resume && caps.no_store);
    assert_eq!(caps.max_image_size, Some((640, 480)));
    assert_eq!(caps.max_fps, Some(5));
    assert_eq!(caps.usage, UsageScope::Cumulative);
    assert!(
        caps.validate(false, false, PlaybackPrecision::Unknown)
            .is_ok()
    );
    assert!(matches!(
        caps.validate(true, false, PlaybackPrecision::Confirmed),
        Err(ModelError::Config(_))
    ));
    assert!(!caps.image_ready(true, true));
}

#[tokio::test]
async fn route_binding_checks_tool_and_playback_requirements_after_setup() {
    for (tools, strict, allowed) in [
        (Some(false), false, true),
        (None, false, true),
        (Some(true), false, false),
        (None, true, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut live = client(&listener, "openai-realtime");
        live.tools = tools;
        live.strict_confirmed_playback = strict;
        let prefix = snapshot().handover;
        let (result, ()) = tokio::join!(live.connect(true, &prefix.snapshot, false), async {
            let mut ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            write(&mut ws,json!({"type":"session.created","session":{"id":"s","capabilities":{"tools":false}}})).await;
            let update = read(&mut ws).await;
            assert!(update["session"].get("tools").is_none());
            write(&mut ws, json!({"type":"session.updated","session":{}})).await;
        });
        if allowed {
            assert!(!result.unwrap().capabilities.tools);
        } else {
            assert!(matches!(result, Err(ModelError::Config(_))));
        }
    }
}

#[test]
fn coalescing_only_slows_the_recipient_that_dropped_a_frame() {
    let mut sessions = [8, 8].map(|fps| Session {
        capabilities: InteractiveCapabilities {
            vision: true,
            ..Default::default()
        },
        pacer: FramePacer::new(fps),
        ..Default::default()
    });
    let now = Instant::now();
    for session in &mut sessions {
        session.pacer.request(CapturePriority::Inference);
        FramePacer::next_recipient([((), &mut session.pacer)], now).unwrap();
        session.queue_frame(observation(1, 0), 7);
    }
    sessions[0].queue_frame(observation(2, 40), 7);
    assert_eq!(
        sessions[0].pacer.due_at(now),
        Some(now + Duration::from_millis(250))
    );
    assert_eq!(
        sessions[1].pacer.due_at(now),
        Some(now + Duration::from_millis(125))
    );
}

#[tokio::test]
async fn retirement_notifies_owner_before_a_stalled_cancel_write() {
    let stalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let called = stalled.clone();
    let (resume, blocked) = tokio::sync::oneshot::channel();
    let mut events = output(ctx(), move |events| async move {
        let mut session = Session {
            active: Some(snapshot().response),
            answer: "draft".into(),
            ..Default::default()
        };
        session.folded.append("settled action".into());
        session
            .interrupt(&events, async {
                called.store(true, std::sync::atomic::Ordering::SeqCst);
                blocked.await.unwrap();
                Ok(())
            })
            .await?;
        assert!(session.active.is_none() && session.answer.is_empty());
        assert_eq!(session.folded.summary(), "settled action");
        Ok(())
    });
    assert_eq!(
        events.next().await.unwrap().unwrap(),
        BrainEvent::Interrupted
    );
    assert!(!stalled.load(std::sync::atomic::Ordering::SeqCst));
    assert!(events.next().now_or_never().is_none());
    assert!(stalled.load(std::sync::atomic::Ordering::SeqCst));
    resume.send(()).unwrap();
    assert!(events.next().await.is_none());
}

#[test]
fn execution_receipt_is_not_post_action_evidence() {
    let after = Instant::now();
    let target = PostAction::After {
        before: Some(1),
        completed: Some(after),
    };
    assert!(!target.accepts(&observation(1, 0)));
    let mut frame = observation(2, 0);
    frame.captured_at = after - Duration::from_millis(1);
    assert!(!target.accepts(&frame));
    frame.captured_at = after;
    assert!(target.accepts(&frame));
    let mut result = json!({"status":"executed"});
    Session::delivery_failure(&mut result, RefusalCode::FrameDeliveryUnavailable);
    assert_eq!(
        result,
        json!({"status":"executed","frame_delivery":"frame_delivery_unavailable","retryable":false})
    );
}

#[tokio::test(start_paused = true)]
async fn tap_and_marks_cannot_resume_a_turn_and_the_turn_deadline_wins() {
    let state = snapshot();
    let mut wait = VisualWait {
        command_id: "c".into(),
        target: PostAction::Verified(2),
        deadline: Instant::now() + Duration::from_millis(90),
        step: state.tool.map(|(_, s)| s),
        pending: None,
        offered: None,
        answer: None,
    };
    let offered = FrameSequence {
        stream_generation: 1,
        sequence: 1,
    };
    let active = &state.response;
    wait.offer(&observation(2, 0), 7, active.exchange, 2, offered);
    let clean = FrameDelivery {
        recipient: FrameRecipient::Inference(active.exchange),
        frame: offered,
        source: wait.pending.as_ref().unwrap().expected,
        view: FrameView::Clean,
        acknowledged_baseline: None,
    };
    let ready = |ack| wait.ready(Some(active), 7, ack, None);
    assert_eq!(
        ready(FrameDelivery {
            recipient: FrameRecipient::FrameTap(ClientId(uuid::Uuid::nil())),
            ..clean
        }),
        Ok(false)
    );
    assert_eq!(
        ready(FrameDelivery {
            view: FrameView::Decorated,
            ..clean
        }),
        Ok(false)
    );
    assert_eq!(ready(clean), Ok(true));
    tokio::time::advance(Duration::from_millis(90)).await;
    assert_eq!(ready(clean), Err(RefusalCode::FrameDeliveryTimeout));
}

#[test]
fn socket_reuse_requires_both_exact_origin_and_exchange() {
    let initial = snapshot();
    let (tx, owner) = ExchangeContext::open(initial.clone(), || None, ExchangeContext::current);
    let mut session = Session {
        owner,
        active: Some(initial.response.clone()),
        surface: Some(initial.surface),
        epoch: Some(PromptEpoch {
            connection_id: ConnectionId(1),
            prompt_epoch: EpochId(1),
        }),
        ..Default::default()
    };
    assert!(session.eligible());
    for change in 0..4 {
        let mut next = initial.clone();
        match change {
            0 => next.response.origin.epoch.0 += 1,
            1 => next.response.origin.generation_id += 1,
            2 => next.response.exchange.exchange_id += 1,
            _ => next.response.exchange.stream_turn += 1,
        }
        tx.send_replace(next);
        session.bind_response();
        assert!(session.stale_response(Some("old")));
        assert!(!session.eligible());
    }
    drop(tx);
    assert!(!session.eligible());
}

#[test]
fn playback_can_drain_after_terminal_without_rebinding_tool_authority() {
    let key = PlaybackKey {
        epoch: EpochId(1),
        output_id: OutputId(3),
    };
    let mut state = snapshot();
    state.playback = Some(key);
    let draining = Some(state.response.clone());
    let (tx, owner) = ExchangeContext::open(
        state,
        move || {
            Some(PlaybackPosition {
                key,
                samples: 240,
                precision: PlaybackPrecision::Confirmed,
            })
        },
        ExchangeContext::current,
    );
    let mut session = Session {
        owner,
        playback: Playback {
            draining,
            ..Default::default()
        },
        capabilities: InteractiveCapabilities {
            audio_output: true,
            truncate: true,
            ..Default::default()
        },
        ..Default::default()
    };
    session.playback.audio(Some(("item".into(), 0)), 960);
    assert!(matches!(
        session.playback_report(true),
        Some(Outbound::Truncate {
            audio_end_ms: 10,
            ..
        })
    ));
    assert!(!session.eligible());
    tx.send_modify(|s| s.response.exchange.stream_turn += 1);
    assert!(session.playback_report(true).is_none());
}

#[test]
fn playback_needs_the_real_key_and_position_and_respects_strict_precision() {
    let key = PlaybackKey {
        epoch: EpochId(1),
        output_id: OutputId(2),
    };
    let mut caps = InteractiveCapabilities {
        audio_output: true,
        truncate: true,
        ..Default::default()
    };
    for precision in [
        PlaybackPrecision::Unknown,
        PlaybackPrecision::Estimated,
        PlaybackPrecision::Confirmed,
    ] {
        let (tx, owner) = ExchangeContext::open(
            snapshot(),
            move || {
                Some(PlaybackPosition {
                    key,
                    samples: 245,
                    precision,
                })
            },
            ExchangeContext::current,
        );
        let owner = owner.unwrap();
        let mut playback = Playback::default();
        playback.audio(Some(("audio".into(), 1)), 4800);
        assert!(caps.validate(false, false, precision).is_ok());
        assert_eq!(
            caps.validate(false, true, precision).is_ok(),
            precision == PlaybackPrecision::Confirmed
        );
        assert!(playback.report(&owner, key, caps, false).is_none());
        let cutoff = playback.report(&owner, key, caps, true);
        assert_eq!(
            matches!(
                cutoff,
                Some(Outbound::Truncate {
                    audio_end_ms: 10,
                    ..
                })
            ),
            precision != PlaybackPrecision::Unknown
        );
        caps.cumulative_ack = true;
        playback.engine_turn = Some("turn".into());
        assert_eq!(
            matches!(
                playback.report(&owner, key, caps, false),
                Some(Outbound::Playback { samples: 245, .. })
            ),
            precision != PlaybackPrecision::Unknown
        );
        assert!(playback.report(&owner, key, caps, false).is_none());
        assert!(
            playback
                .report(
                    &owner,
                    PlaybackKey {
                        output_id: OutputId(3),
                        ..key
                    },
                    caps,
                    true
                )
                .is_none()
        );
        caps.cumulative_ack = false;
        drop(tx);
    }
}

const WAIT: Duration = Duration::from_secs(3);
type Peer = WebSocketStream<TcpStream>;

pub(in crate::models) async fn read(ws: &mut Peer) -> Value {
    let packet = timeout(WAIT, ws.next()).await.unwrap().unwrap().unwrap();
    serde_json::from_slice(&packet.into_data()).unwrap()
}

pub(in crate::models) async fn write(ws: &mut Peer, packet: Value) {
    ws.send(Message::text(packet.to_string())).await.unwrap();
}

struct Client {
    ws: Peer,
    input: mpsc::UnboundedSender<BrainInput>,
    events: mpsc::UnboundedReceiver<BrainEvent>,
    epoch: PromptEpoch,
}

fn client(listener: &TcpListener, dialect: &str) -> Live {
    let profile: ProfileConfig = serde_json::from_value(json!({
        "adapter": dialect,
        "endpoint": format!("ws://{}",listener.local_addr().unwrap()),
        "model":"live"
    }))
    .unwrap();
    match dialect {
        "gemini-live" => Live::new(&profile, None),
        "qwen-omni-realtime" => DashScopeRealtime::client(&profile, None, MotorMode::Direct),
        _ => OpenAiRealtime::client(&profile, None, MotorMode::Direct, false),
    }
    .unwrap()
}

#[tokio::test]
async fn spoken_draft_guidance_is_scoped_to_acting_realtime_brains() {
    for (dialect, brain, tools, mode, expected) in [
        ("gemini-live", true, true, ExecutionMode::Standard, true),
        (
            "openai-realtime",
            true,
            true,
            ExecutionMode::StepConfirm,
            true,
        ),
        (
            "qwen-omni-realtime",
            true,
            true,
            ExecutionMode::Standard,
            true,
        ),
        ("gemini-live", true, true, ExecutionMode::Guide, false),
        ("openai-realtime", true, true, ExecutionMode::DryRun, false),
        ("gemini-live", true, false, ExecutionMode::Standard, false),
        ("gemini-live", false, false, ExecutionMode::Standard, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut live = client(&listener, dialect);
        live.tools = Some(tools);
        let mut prefix = snapshot_with_memory();
        prefix.execution_mode = mode;
        let (connected, instructions) = tokio::join!(live.connect(brain, &prefix, false), async {
            let mut ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            if dialect == "gemini-live" {
                let setup = read(&mut ws).await;
                write(&mut ws, json!({"setupComplete":{}})).await;
                setup["setup"]["systemInstruction"]["parts"][0]["text"].clone()
            } else {
                write(&mut ws, json!({"type":"session.created"})).await;
                let setup = read(&mut ws).await;
                write(
                    &mut ws,
                    json!({"type":"session.updated","session":setup["session"]}),
                )
                .await;
                setup["session"]["instructions"].clone()
            }
        });
        connected.unwrap();
        let text = instructions.as_str().unwrap_or_default();
        for rule in [
            "a clue",
            "self-corrections",
            "never submit",
            "answer separately",
        ] {
            assert_eq!(text.contains(rule), expected, "{dialect} {mode:?}: {text}");
        }
        assert_eq!(text.contains("remember this"), brain);
    }
}

impl Client {
    async fn open(dialect: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = client(&listener, dialect);
        let (input, rx) = mpsc::unbounded();
        let (state, mut stream) = ExchangeContext::open(
            snapshot(),
            || None,
            || Brain::open(&live, ctx(), rx.boxed()),
        );
        let (tx, mut events) = mpsc::unbounded();
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let event = event.unwrap();
                if let BrainEvent::EpochStarted {
                    connection_id,
                    prompt_epoch,
                } = event
                {
                    state.send_modify(|s| {
                        s.response.exchange.connection_id = connection_id;
                        s.response.exchange.prompt_epoch = prompt_epoch;
                    });
                }
                if tx.unbounded_send(event).is_err() {
                    break;
                }
            }
        });
        let mut ws = accept_async(timeout(WAIT, listener.accept()).await.unwrap().unwrap().0)
            .await
            .unwrap();
        if dialect == "gemini-live" {
            assert!(read(&mut ws).await["setup"]["tools"].is_array());
            write(&mut ws, json!({"setupComplete":{}})).await;
        } else {
            write(&mut ws, json!({"type":"session.created"})).await;
            let setup = read(&mut ws).await;
            write(
                &mut ws,
                json!({"type":"session.updated","session":setup["session"]}),
            )
            .await;
        }
        let BrainEvent::EpochStarted {
            connection_id,
            prompt_epoch,
        } = timeout(WAIT, events.next()).await.unwrap().unwrap()
        else {
            panic!()
        };
        Self {
            ws,
            input,
            events,
            epoch: PromptEpoch {
                connection_id,
                prompt_epoch,
            },
        }
    }

    fn offer(&self, observation: Observation) {
        self.input
            .unbounded_send(BrainInput::Observation {
                observation,
                scene_revision: 7,
            })
            .unwrap();
    }

    async fn next(&mut self) -> BrainEvent {
        timeout(WAIT, self.events.next()).await.unwrap().unwrap()
    }

    async fn click(&mut self, gemini: bool) {
        let args = json!({"target":{"point":{"x":0.3,"y":0.4}}});
        let packet = if gemini {
            json!({"toolCall":{"functionCalls":[{"id":"c","name":"click","args":args}]}})
        } else {
            json!({"type":"response.done","response":{"id":"old","status":"completed","output":[
                {"type":"function_call","call_id":"c","name":"click","arguments":args.to_string()}]}})
        };
        write(&mut self.ws, packet).await;
        let BrainEvent::Update { envelope, .. } = self.next().await else {
            panic!()
        };
        assert_eq!(envelope.generation_id, 3);
        self.input
            .unbounded_send(BrainInput::ToolResult {
                command_id: "c".into(),
                result: ResultMsg::Verified(Evidence {
                    observation_id: 2,
                    verdict: Verdict::Confirmed {
                        reason: String::new(),
                    },
                    elapsed: Duration::ZERO,
                }),
            })
            .unwrap();
        if !gemini {
            assert_eq!(read(&mut self.ws).await["item"]["call_id"], "c");
        }
    }
}

#[tokio::test]
async fn delayed_repaint_keeps_microphone_live_and_precedes_each_trigger() {
    for dialect in ["gemini-live", "openai-realtime", "qwen-omni-realtime"] {
        let mut client = Client::open(dialect).await;
        let gemini = dialect == "gemini-live";
        client.click(gemini).await;
        client.offer(observation(1, 0));
        client
            .input
            .unbounded_send(BrainInput::Audio(vec![1, 2]))
            .unwrap();
        let audio = read(&mut client.ws).await;
        assert!(
            audio["realtimeInput"]["audio"].is_object()
                || audio["type"] == "input_audio_buffer.append"
        );
        assert!(
            timeout(Duration::from_millis(30), client.ws.next())
                .await
                .is_err()
        );
        client.offer(observation(2, 200));
        let frame = read(&mut client.ws).await;
        assert!(
            frame["realtimeInput"]["video"].is_object()
                || frame["item"]["content"][0]["type"] == "input_image"
                || frame["type"] == "input_image_buffer.append"
        );
        let trigger = read(&mut client.ws).await;
        assert!(if gemini {
            trigger["toolResponse"]["functionResponses"][0]["id"] == "c"
        } else {
            trigger["type"] == "response.create"
        });
        assert!(matches!(
            client.next().await,
            BrainEvent::FrameReceipt { delivery, .. } if delivery.view == FrameView::Clean && delivery.source.observation_id.get() == 2
        ));
    }
}

#[tokio::test]
async fn unchanged_clean_baseline_resumes_without_a_second_upload() {
    let mut client = Client::open("openai-realtime").await;
    client.offer(observation(1, 0));
    read(&mut client.ws).await;
    assert!(matches!(
        client.next().await,
        BrainEvent::FrameReceipt { delivery, .. } if delivery.view == FrameView::Clean && delivery.source.observation_id.get() == 1
    ));
    client.click(false).await;
    client.offer(observation(2, 0));
    assert_eq!(read(&mut client.ws).await["type"], "response.create");
    assert!(matches!(
        client.next().await,
        BrainEvent::FrameReceipt { delivery, .. } if delivery.acknowledged_baseline.is_some() && delivery.source.observation_id.get() == 2
    ));
}

#[tokio::test]
async fn timeout_preserves_execution_and_does_not_retry() {
    let mut client = Client::open("gemini-live").await;
    let start = Instant::now();
    client.click(true).await;
    let answer = read(&mut client.ws).await;
    assert!(start.elapsed() >= Duration::from_secs(1));
    let result = &answer["toolResponse"]["functionResponses"][0]["response"]["result"];
    assert_eq!(result["status"], "verified");
    assert_eq!(result["frame_delivery"], "frame_delivery_timeout");
    assert_eq!(result["retryable"], false);
}

#[tokio::test]
async fn consecutive_requests_can_each_be_interrupted_before_created() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (input, mut events) = stream_client(&client(&listener, "openai-realtime"));
    let (mut ws, session) = accept_session(&listener).await;
    write(&mut ws, json!({"type":"session.updated","session":session})).await;
    let mut next = async || {
        timeout(WAIT, events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    };
    assert!(matches!(next().await, BrainEvent::EpochStarted { .. }));

    let request = async |ws: &mut Peer, prompt: &str| {
        input
            .unbounded_send(BrainInput::Text(prompt.into()))
            .unwrap();
        assert_eq!(read(ws).await["item"]["content"][0]["text"], prompt);
        assert_eq!(read(ws).await["type"], "response.create");
    };
    request(&mut ws, "A").await;
    write(&mut ws, json!({"type":"input_audio_buffer.speech_started"})).await;
    assert_eq!(next().await, BrainEvent::Interrupted);
    write(
        &mut ws,
        json!({"type":"response.done","response":{"status":"cancelled"}}),
    )
    .await;

    request(&mut ws, "B").await;
    write(&mut ws, json!({"type":"input_audio_buffer.speech_started"})).await;
    write(
        &mut ws,
        json!({"type":"response.created","response":{"id":"b"}}),
    )
    .await;
    write(
        &mut ws,
        json!({"type":"response.done","response":{"id":"b","status":"completed","output":[
            {"type":"function_call","call_id":"late","name":"inspect","arguments":"{}"}
        ]}}),
    )
    .await;
    assert_eq!(next().await, BrainEvent::Interrupted);

    request(&mut ws, "C").await;
    for (id, delta) in [("b", "late"), ("c", "fresh")] {
        write(
            &mut ws,
            json!({"type":"response.output_text.delta","response_id":id,"delta":delta}),
        )
        .await;
    }
    assert_eq!(next().await, BrainEvent::TextDelta("fresh".into()));
}

#[tokio::test]
async fn barge_in_discards_the_pending_trigger_even_after_speech_stop() {
    let mut client = Client::open("openai-realtime").await;
    client.click(false).await;
    write(
        &mut client.ws,
        json!({"type":"input_audio_buffer.speech_started"}),
    )
    .await;
    assert_eq!(client.next().await, BrainEvent::Interrupted);
    write(
        &mut client.ws,
        json!({"type":"input_audio_buffer.speech_stopped"}),
    )
    .await;
    client.offer(observation(2, 255));
    assert!(
        timeout(Duration::from_millis(100), client.ws.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn physical_f8_replaces_hint_then_releases_to_the_clean_source() {
    let mut client = Client::open("openai-realtime").await;
    let source = observation(1, 32);
    client.offer(source.clone());
    let clean = read(&mut client.ws).await;
    assert!(matches!(
        client.next().await,
        BrainEvent::FrameReceipt { delivery, .. } if delivery.view == FrameView::Clean && delivery.source.observation_id.get() == 1
    ));
    let mut moved = source.clone();
    moved.bounds.x = -250;
    client
        .input
        .unbounded_send(BrainInput::Pointing {
            epoch: client.epoch,
            observation: moved,
            scene_revision: 7,
            cue: PointingCue {
                observation_id: 1,
                point: Some(NormPoint { x: 0.6, y: 0.4 }),
            },
        })
        .unwrap();
    assert!(
        timeout(Duration::from_millis(50), client.ws.next())
            .await
            .is_err()
    );
    let cue = |point| {
        client
            .input
            .unbounded_send(BrainInput::Pointing {
                epoch: client.epoch,
                observation: source.clone(),
                scene_revision: 7,
                cue: PointingCue {
                    observation_id: 1,
                    point,
                },
            })
            .unwrap()
    };
    cue(Some(NormPoint { x: 0.2, y: 0.3 }));
    let hint = read(&mut client.ws).await;
    cue(Some(NormPoint { x: 0.8, y: 0.9 }));
    let physical = read(&mut client.ws).await;
    assert_ne!(physical, hint);
    assert_ne!(physical, clean);
    cue(None);
    assert_eq!(read(&mut client.ws).await, clean);
    for view in [
        FrameView::Decorated,
        FrameView::Decorated,
        FrameView::CleanPostPointing,
    ] {
        assert!(
            matches!(client.next().await, BrainEvent::FrameReceipt {delivery,..} if delivery.view == view && delivery.source.observation_id.get() == 1)
        );
    }
    assert!(
        timeout(Duration::from_millis(50), client.events.next())
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(50), client.ws.next())
            .await
            .is_err()
    );
}

pub(in crate::models) fn stream_client(
    live: &dyn Brain,
) -> (
    mpsc::UnboundedSender<BrainInput>,
    mpsc::UnboundedReceiver<Result<BrainEvent, ModelError>>,
) {
    let (input, rx) = mpsc::unbounded();
    let (tx, events) = mpsc::unbounded();
    let mut stream = Brain::open(live, ctx(), rx.boxed());
    tokio::spawn(async move {
        while let Some(event) = stream.next().await {
            if tx.unbounded_send(event).is_err() {
                break;
            }
        }
    });
    (input, events)
}

pub(in crate::models) async fn accept_session(listener: &TcpListener) -> (Peer, Value) {
    let mut ws = accept_async(timeout(WAIT, listener.accept()).await.unwrap().unwrap().0)
        .await
        .unwrap();
    write(&mut ws, json!({"type":"session.created"})).await;
    let update = read(&mut ws).await;
    assert_eq!(update["type"], "session.update");
    (ws, update["session"].clone())
}

#[tokio::test]
async fn setup_preserves_opening_audio_and_rejects_overflow_before_actions() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    for overflow in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = client(&listener, "openai-realtime");
        let (input, mut events) = stream_client(&live);
        let (mut ws, config) = accept_session(&listener).await;
        let mut pcm = vec![0i16; 128_000];
        pcm[0] = -500;
        pcm[127_999] = 500;
        input.unbounded_send(BrainInput::Audio(pcm)).unwrap();
        if overflow {
            input.unbounded_send(BrainInput::Audio(vec![1])).unwrap();
            assert!(
                matches!(timeout(WAIT, events.next()).await.unwrap(), Some(Err(ModelError::Unavailable(message))) if message.contains("repeat"))
            );
            assert!(events.next().await.is_none());
            assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
            continue;
        }
        assert!(timeout(Duration::from_millis(50), ws.next()).await.is_err());
        write(&mut ws, json!({"type":"session.updated","session":config})).await;
        assert!(matches!(
            events.next().await,
            Some(Ok(BrainEvent::EpochStarted { .. }))
        ));
        let mut bytes = Vec::new();
        while bytes.len() < 384_000 {
            let packet = read(&mut ws).await;
            assert_eq!(packet["type"], "input_audio_buffer.append");
            bytes.extend(STANDARD.decode(packet["audio"].as_str().unwrap()).unwrap());
        }
        assert_eq!(bytes.len(), 384_000);
        assert_eq!(&bytes[..2], &(-500i16).to_le_bytes());
        assert_eq!(&bytes[bytes.len() - 2..], &500i16.to_le_bytes());
    }
}

#[tokio::test]
async fn single_slot_rotation_drains_closes_and_verifies_before_advancing() {
    for (window, rotate, fail) in [
        (8192, 6144, false),
        (16384, 12288, false),
        (8192, 6144, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut live = client(&listener, "openai-realtime");
        live.context_window = Some(window);
        let (input, mut events) = stream_client(&live);
        let (mut old, mut setup) = accept_session(&listener).await;
        setup["capabilities"] = json!({"usage":"live"});
        write(&mut old, json!({"type":"session.updated","session":setup})).await;
        let Some(Ok(BrainEvent::EpochStarted {
            connection_id,
            prompt_epoch,
        })) = events.next().await
        else {
            panic!()
        };
        let terminal = |id: &str, n| json!({"type":"response.done","response":{"status":"completed","id":id,"usage":{"input_tokens":n}}});
        write(&mut old, terminal("a", rotate - 1)).await;
        assert_eq!(events.next().await.unwrap().unwrap(), BrainEvent::Finished);
        if fail {
            write(
                &mut old,
                json!({"type":"response.done","response":{
                    "id":"change","status":"completed","output":[{
                        "type":"function_call","call_id":"one-time-call","name":"text",
                        "arguments":r#"{"text":"submit once"}"#
                    }]
                }}),
            )
            .await;
            let Some(Ok(BrainEvent::Update { envelope, .. })) = events.next().await else {
                panic!()
            };
            input
                .unbounded_send(BrainInput::ToolResult {
                    command_id: envelope.command_id,
                    result: ResultMsg::Verified(Evidence {
                        observation_id: 2,
                        verdict: Verdict::Confirmed {
                            reason: "changed".into(),
                        },
                        elapsed: Duration::ZERO,
                    }),
                })
                .unwrap();
            input
                .unbounded_send(BrainInput::Observation {
                    observation: observation(2, 70),
                    scene_revision: 2,
                })
                .unwrap();
            assert_eq!(read(&mut old).await["item"]["call_id"], "one-time-call");
            assert_eq!(
                read(&mut old).await["item"]["content"][0]["type"],
                "input_image"
            );
            assert_eq!(read(&mut old).await["type"], "response.create");
            assert!(matches!(
                events.next().await,
                Some(Ok(BrainEvent::FrameDelivery { .. }))
            ));
        }
        write(&mut old, terminal("b", rotate)).await;
        assert_eq!(events.next().await.unwrap().unwrap(), BrainEvent::Finished);
        let Some(Ok(BrainEvent::BarrierReady(rotation))) =
            timeout(WAIT, events.next()).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(rotation.reason, EpochRotationReason::ContextBudget);
        assert!(
            timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
        input
            .unbounded_send(BrainInput::RotateEpoch(rotation))
            .unwrap();
        assert!(matches!(
            timeout(WAIT, old.next()).await.unwrap(),
            Some(Ok(Message::Close(_)))
        ));
        let (mut next, update) = accept_session(&listener).await;
        assert!(events.try_recv().is_err());
        if fail {
            assert!(!update.to_string().contains("one-time-call"));
            assert!(!update.to_string().contains("submit once"));
            write(&mut next, json!({"type":"error"})).await;
            assert!(matches!(
                events.next().await,
                Some(Err(ModelError::Protocol(_)))
            ));
            assert_eq!(live.usage.snapshot().rotations, 0);
            assert!(events.next().await.is_none());
            assert!(!matches!(next.next().await, Some(Ok(Message::Text(_)))));
        } else {
            write(
                &mut next,
                json!({"type":"session.updated","session":update}),
            )
            .await;
            assert!(
                matches!(events.next().await,Some(Ok(BrainEvent::EpochStarted{connection_id:new,prompt_epoch:epoch})) if new!=connection_id && epoch.0==prompt_epoch.0+1)
            );
            assert_eq!(live.usage.snapshot().rotations, 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn authorized_capture_demand_tracks_the_current_exchange_and_adaptive_limit() {
    let state = snapshot();
    let exchange = state.response.exchange;
    let (tx, owner) = ExchangeContext::open(state, || None, || ExchangeContext::current().unwrap());
    let mut session = Session {
        owner: Some(owner),
        surface: Some(snapshot().surface),
        active: Some(snapshot().response),
        capabilities: InteractiveCapabilities {
            vision: true,
            image_prerequisite: Some(crate::models::ImagePrerequisite::None),
            max_fps: Some(30),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut previous = None;
    for _ in 0..16 {
        let request = ExchangeContext::with_frame_demand(true, async {
            let due = session.demand_at().unwrap();
            tokio::time::sleep_until(due).await;
            session.request_frame();
            std::future::pending::<()>().await
        })
        .await;
        assert_eq!(request, Err(exchange));
        if let Some(last) = previous {
            assert!(Instant::now() - last >= Duration::from_nanos(66_666_667));
        }
        previous = Some(Instant::now());
    }
    assert_eq!(
        ExchangeContext::with_frame_demand(false, async { session.demand_at() }).await,
        Ok(None)
    );
    tx.send_modify(|state| state.response.exchange.exchange_id += 1);
    assert_eq!(
        ExchangeContext::with_frame_demand(true, async { session.demand_at() }).await,
        Ok(None)
    );
}

#[tokio::test]
async fn same_wire_id_after_rotation_cannot_consume_a_receipt_from_the_old_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live = client(&listener, "openai-realtime");
    let (input, mut events) = stream_client(&live);
    let (mut ws, mut setup) = accept_session(&listener).await;
    setup["capabilities"] = json!({"usage":"live"});
    write(&mut ws, json!({"type":"session.updated","session":setup})).await;
    let action = json!({"type":"response.done","response":{"id":"a","status":"completed","output":[
        {"type":"function_call","name":"inspect","call_id":"check","arguments":"{}"}
    ]}});
    let mut previous = None;
    for i in 0..2 {
        assert!(matches!(
            events.next().await,
            Some(Ok(BrainEvent::EpochStarted { .. }))
        ));
        write(&mut ws, action.clone()).await;
        let Some(Ok(BrainEvent::Update { envelope, .. })) = events.next().await else {
            panic!()
        };
        if let Some(old) = previous.take() {
            assert_ne!(envelope.command_id, old);
            input
                .unbounded_send(BrainInput::ToolResult {
                    command_id: old,
                    result: ResultMsg::Failed("expired".into()),
                })
                .unwrap();
            assert!(timeout(Duration::from_millis(80), ws.next()).await.is_err());
        }
        previous = Some(envelope.command_id.clone());
        input
            .unbounded_send(BrainInput::ToolResult {
                command_id: envelope.command_id,
                result: ResultMsg::Planned {
                    observation_id: 1,
                    preview: None,
                },
            })
            .unwrap();
        assert_eq!(read(&mut ws).await["item"]["call_id"], "check");
        assert_eq!(read(&mut ws).await["type"], "response.create");
        if i == 0 {
            write(&mut ws,json!({"type":"response.done","response":{"id":"end","status":"completed","usage":{"input_tokens":96000}}})).await;
            assert_eq!(events.next().await.unwrap().unwrap(), BrainEvent::Finished);
            let Some(Ok(BrainEvent::BarrierReady(rotate))) = events.next().await else {
                panic!()
            };
            input
                .unbounded_send(BrainInput::RotateEpoch(rotate))
                .unwrap();
            let (mut replacement, config) = accept_session(&listener).await;
            assert!(!config["instructions"].as_str().unwrap().contains("expired"));
            write(
                &mut replacement,
                json!({"type":"session.updated","session":config}),
            )
            .await;
            assert!(matches!(
                timeout(WAIT, ws.next()).await.unwrap(),
                Some(Ok(Message::Close(_)))
            ));
            ws = replacement;
        }
    }
}

#[tokio::test]
async fn active_stream_requests_new_observations_until_authority_expires() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live = client(&listener, "openai-realtime");
    let (input, rx) = mpsc::unbounded();
    let (owner, mut stream) = ExchangeContext::open(
        snapshot(),
        || None,
        || Brain::open(&live, ctx(), rx.boxed()),
    );
    let setup = async {
        let (mut ws, mut config) = accept_session(&listener).await;
        config["capabilities"] = json!({"max_fps":30});
        write(&mut ws, json!({"type":"session.updated","session":config})).await;
        ws
    };
    let (epoch, mut ws) = tokio::join!(stream.next(), setup);
    let Some(Ok(BrainEvent::EpochStarted { connection_id, .. })) = epoch else {
        panic!()
    };
    owner.send_modify(|s| s.response.exchange.connection_id = connection_id);
    let mut requests = Vec::new();
    for id in 1..=4 {
        let exchange = timeout(
            WAIT,
            ExchangeContext::with_frame_demand(true, stream.next()),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(exchange.connection_id, connection_id);
        requests.push(Instant::now());
        input
            .unbounded_send(BrainInput::Observation {
                observation: observation(id, id as u8 * 30),
                scene_revision: 3,
            })
            .unwrap();
        let receipt = timeout(
            WAIT,
            ExchangeContext::with_frame_demand(true, stream.next()),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            matches!(receipt,Some(Ok(BrainEvent::FrameReceipt{delivery,..})) if delivery.source.observation_id.get()==id)
        );
        assert_eq!(
            read(&mut ws).await["item"]["content"][0]["type"],
            "input_image"
        );
    }
    assert!(
        requests
            .windows(2)
            .all(|w| w[1] - w[0] >= Duration::from_nanos(66_666_667))
    );
    owner.send_modify(|s| s.deadline = None);
    assert!(
        timeout(
            Duration::from_millis(120),
            ExchangeContext::with_frame_demand(true, stream.next())
        )
        .await
        .is_err()
    );
    assert_eq!(live.usage.snapshot().images_sent, 4);
}

#[tokio::test]
async fn tool_less_route_rejects_terminal_and_direct_calls_before_admission() {
    for dialect in ["openai-realtime", "gemini-live", "qwen-omni-realtime"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut live = client(&listener, dialect);
        live.tools = Some(false);
        live.routed = true;
        let (input, mut events) = stream_client(&live);
        let mut ws;
        if dialect == "gemini-live" {
            ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let setup = read(&mut ws).await;
            assert!(setup["setup"].get("tools").is_none());
            assert!(!setup.to_string().contains("Use the provided tools"));
            write(
                &mut ws,
                json!({"setupComplete":{"capabilities":{"tools":true}}}),
            )
            .await;
        } else {
            let (mut socket, config) = accept_session(&listener).await;
            assert!(config.get("tools").is_none());
            assert!(!config.to_string().contains("Use the provided tools"));
            write(
                &mut socket,
                json!({"type":"session.updated","session":config}),
            )
            .await;
            ws = socket;
        }
        assert!(matches!(
            events.next().await,
            Some(Ok(BrainEvent::EpochStarted { .. }))
        ));
        let packet = match dialect {
            "gemini-live" => {
                json!({"toolCall":{"functionCalls":[{"id":"denied","name":"inspect","args":{}}]}})
            }
            "qwen-omni-realtime" => {
                json!({"type":"response.function_call_arguments.done","call_id":"denied","name":"inspect","arguments":"{}"})
            }
            _ => {
                json!({"type":"response.done","response":{"status":"completed","output":[{"type":"function_call","name":"inspect","call_id":"denied","arguments":"{}"}]}})
            }
        };
        write(&mut ws, packet).await;
        assert!(matches!(
            events.next().await,
            Some(Err(ModelError::Protocol(_)))
        ));
        drop(input);
    }
}

#[tokio::test]
async fn cold_setup_cannot_hold_sparse_speech_beyond_eight_seconds() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live = client(&listener, "openai-realtime");
    let (input, mut events) = stream_client(&live);
    let (mut ws, _) = accept_session(&listener).await;
    input
        .unbounded_send(BrainInput::Audio(vec![-10; 320]))
        .unwrap();
    assert!(timeout(Duration::from_millis(50), ws.next()).await.is_err());
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(8050)).await;
    tokio::time::resume();
    assert!(
        matches!(timeout(WAIT,events.next()).await.unwrap(),Some(Err(ModelError::Unavailable(message))) if message.contains("repeat"))
    );
    assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
}

#[tokio::test]
async fn routing_config_enforces_implicit_no_tools_without_a_billing_route() {
    use crate::models::{RoutingConfig, StructuredTools, routing::build_models};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = RoutingConfig::default();
    config.routing.brain = "local".into();
    config.profiles.insert(
        "local".into(),
        ProfileConfig {
            adapter: "vllm-omni-realtime".into(),
            endpoint: Some(format!("ws://{}/v1", listener.local_addr().unwrap())),
            model: Some("native".into()),
            ..Default::default()
        },
    );
    let bundle = build_models(&config).unwrap();
    assert_eq!(
        bundle.capabilities.declared.structured_tools,
        StructuredTools::None
    );
    let (_input, mut events) = stream_client(bundle.brain.as_ref());
    let (mut ws, session) = accept_session(&listener).await;
    assert!(session.get("tools").is_none());
    assert_eq!(
        session["instructions"],
        brain::base_instructions(MotorMode::Direct, ExecutionMode::Standard, false)
    );
    write(
        &mut ws,
        json!({"type":"session.updated","session":{"tools":true}}),
    )
    .await;
    assert!(matches!(
        events.next().await,
        Some(Ok(BrainEvent::EpochStarted { .. }))
    ));
    write(&mut ws,json!({"type":"response.done","response":{"status":"completed","output":[{"type":"function_call","name":"inspect","call_id":"unchecked","arguments":"{}"}]}})).await;
    assert!(matches!(
        events.next().await,
        Some(Err(ModelError::Protocol(_)))
    ));
}

#[tokio::test]
async fn initial_structured_tools_denial_survives_a_permissive_update() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live = client(&listener, "openai-realtime");
    let (_input, mut events) = stream_client(&live);
    let mut ws = accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    write(
        &mut ws,
        json!({"type":"session.created","session":{"capabilities":{"structured_tools":"none"}}}),
    )
    .await;
    let update = read(&mut ws).await;
    let session = &update["session"];
    assert!(session.get("tools").is_none());
    assert_eq!(
        session["instructions"],
        brain::base_instructions(MotorMode::Direct, ExecutionMode::Standard, false)
    );
    write(&mut ws,json!({"type":"session.updated","session":{"capabilities":{"tools":true,"structured_tools":"declared"}}})).await;
    assert!(matches!(
        events.next().await,
        Some(Ok(BrainEvent::EpochStarted { .. }))
    ));
    write(&mut ws,json!({"type":"response.done","response":{"status":"completed","output":[{"type":"function_call","name":"inspect","call_id":"unchecked","arguments":"{}"}]}})).await;
    assert!(matches!(
        events.next().await,
        Some(Err(ModelError::Protocol(_)))
    ));
}

//! Non-session CLI entry points and output formatting.
use crate::cli::{AgentArgs, Cli, ConnectArgs, DoctorArgs, McpArgs, RecordArgs};
use crate::fixture::{imported_stop_listener, load_imported};
use crate::hud::HudHandle;
use crate::runtime::{current_wall_ms, resolve_session_backend, session_desktop};
use deskdive_adapters::ipc::{IpcAttachGuard, attach_ipc_owner};
use deskdive_adapters::{
    ConfigError, DesktopRecorder, HostKind, IpcCommand, McpRuntimeContext, ProviderAuthProbe,
    ResolvedConfig, SecretResolver, connect_host, default_config_path, default_ipc_endpoint,
    disconnect_host, load_config, print_mcp_config_json, probe_provider_auth, probe_system_ffmpeg,
    resolve_config, send_ipc_command, serve_stdio_mcp, start_ipc_control_listener,
    start_ipc_stop_listener,
};
use deskdive_core::{
    CaptureOutcome, CaptureRequest, ExecutionMode, NormalizedPoint, OverlayShape, Owner,
    SessionClock, Topology, TurnRoute, UserBoundaries,
};
use deskdive_platform::{PlatformPorts, create_platform_ports, vision::with_frame_age_limit};
use serde::Serialize;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) fn emit_json_or<T: Serialize>(
    cli: &Cli,
    value: &T,
    or_text: impl FnOnce(),
) -> Result<(), String> {
    if cli.json {
        let out = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        println!("{out}");
    } else {
        or_text();
    }
    Ok(())
}

fn load_optional_config(explicit_path: Option<&Path>) -> Result<Option<ResolvedConfig>, String> {
    match load_config(explicit_path) {
        Ok((raw_cfg, source_path)) => {
            let secrets = SecretResolver::new();
            let resolved =
                resolve_config(&raw_cfg, source_path, &secrets).map_err(|e| format!("{e}"))?;
            Ok(Some(resolved))
        }
        Err(ConfigError::MissingDefaultConfig(_)) if explicit_path.is_none() => Ok(None),
        Err(err) => Err(format!("{err}")),
    }
}

fn default_mcp_owner(resolved: Option<&ResolvedConfig>, imported: bool) -> Owner {
    let (topology, mode, boundaries) = match resolved {
        Some(cfg) => (
            cfg.routes.topology.clone(),
            cfg.task_kind,
            cfg.boundaries.clone(),
        ),
        None => (
            Topology::BrainOnly {
                brain: TurnRoute {
                    provider: "mcp-local".to_string(),
                    model: "mcp-stdio".to_string(),
                    endpoint: "stdio://local".to_string(),
                },
            },
            if imported {
                ExecutionMode::Guide
            } else {
                ExecutionMode::Run
            },
            UserBoundaries::default(),
        ),
    };
    Owner::new(topology, mode, boundaries)
}

pub(crate) async fn run_mcp_cmd(
    cli: &Cli,
    mcp_args: &McpArgs,
    hud_handle: HudHandle,
) -> Result<(), String> {
    if mcp_args.print_config {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "deskdive".to_string());
        let cfg = print_mcp_config_json(&exe);
        let text = serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
        println!("{text}");
        return Ok(());
    }

    let fixture = load_imported(
        mcp_args.observation_json.as_deref(),
        cli.hud_monitor.as_deref(),
    )?;
    let resolved = load_optional_config(cli.config.as_deref())?;
    let clock = SessionClock::new(current_wall_ms());
    let mut owner = default_mcp_owner(resolved.as_ref(), fixture.is_some());
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let slot = Arc::new(Mutex::new(None::<Arc<McpRuntimeContext>>));
    let for_stop = slot.clone();
    let cancel_for_ipc = cancel_tx.clone();
    let stop = move || {
        let ctx = for_stop.lock().unwrap_or_else(|e| e.into_inner()).take();
        let held = ctx.map_or(0, |c| c.request_stop_externally().held_after);
        let _ = cancel_for_ipc.send(true);
        held
    };
    // Block control callbacks during startup. On error unlock before joining the listener.
    let _ipc_guard;
    let _attachment: IpcAttachGuard;
    let (ctx, takeover_rx, _ports) = {
        let mut pending = slot.lock().map_err(|_| "MCP context mutex poisoned")?;
        _ipc_guard = if fixture.is_some() {
            imported_stop_listener(stop)
        } else if mcp_args.attach_only {
            _attachment = attach_ipc_owner(None, stop)
                .map_err(|_| "no active DeskDive owner to attach to")?;
            None
        } else {
            let for_resume = slot.clone();
            Some(
                start_ipc_control_listener(
                    None,
                    stop,
                    Some(move || {
                        for_resume
                            .lock()
                            .map_err(|_| "MCP context mutex poisoned")?
                            .as_ref()
                            .ok_or("MCP owner unavailable")?
                            .request_rearm_from_local_ipc()
                    }),
                )
                .map_err(|e| format!("failed to acquire desktop control lease: {e}"))?,
            )
        };
        let (desktop, ports, native_wayland) =
            session_desktop(cli, fixture, &clock, &hud_handle, &mut owner);
        let takeover_rx = desktop.input().map(|input| input.subscribe_takeover());
        let hud_cb_handle = hud_handle.clone();
        let on_overlay: deskdive_adapters::OverlayCallback =
            Arc::new(move |vt, shapes| hud_cb_handle.render_shapes_blocking(vt, shapes));
        let mut ctx = McpRuntimeContext::from_desktop(
            owner,
            clock,
            desktop,
            on_overlay,
            Arc::new(|| {}), // MCP has no playback stream.
            mcp_args.attach_only,
        );
        Arc::get_mut(&mut ctx)
            .ok_or("MCP context already shared")?
            .native_wayland = native_wayland;
        ctx.owner
            .lock()
            .map_err(|_| "owner mutex poisoned")?
            .bind_session(&ctx.instance_id, &ctx.session_id)
            .map_err(|e| e.to_string())?;

        *pending = Some(ctx.clone());
        (ctx, takeover_rx, ports)
    };

    let takeover_handle = takeover_rx.map(|mut takeover_rx| {
        let ctx_for_takeover = Arc::clone(&ctx);
        let cancel_for_takeover = cancel_tx.clone();
        tokio::spawn(async move {
            loop {
                match takeover_rx.recv().await {
                    Ok(ev) if ev.source == deskdive_core::TakeoverSource::Hotkey => {
                        let _ = ctx_for_takeover.request_pause_from_takeover(ev.mono_us, ev.source);
                        let _ = ctx_for_takeover.request_stop_externally();
                        let _ = cancel_for_takeover.send(true);
                        break;
                    }
                    Ok(ev) => {
                        if ctx_for_takeover.is_takeover_armed() {
                            let _ =
                                ctx_for_takeover.request_pause_from_takeover(ev.mono_us, ev.source);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    });

    let ctx_for_sig = Arc::clone(&ctx);
    let cancel_for_sig = cancel_tx;
    let sig_handle = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = ctx_for_sig.request_stop_externally();
            let _ = cancel_for_sig.send(true);
        }
    });

    let res = serve_stdio_mcp(Arc::clone(&ctx), cancel_rx).await;
    if let Some(h) = takeover_handle {
        h.abort();
    }
    sig_handle.abort();
    hud_handle.clear();
    res
}

pub(crate) async fn run_agent_cmd(cli: &Cli, agent_args: &AgentArgs) -> Result<(), String> {
    if agent_args.cli.trim().is_empty() {
        return Err("agent CLI executable cannot be empty".to_string());
    }
    let _resolved = load_optional_config(cli.config.as_deref())?;
    let ipc_ep = default_ipc_endpoint();

    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "deskdive".to_string());

    let mut cmd = std::process::Command::new(&agent_args.cli);
    cmd.args(&agent_args.args)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .env("DESKDIVE_MCP_ATTACH", "1")
        .env("DESKDIVE_MCP_COMMAND", &exe)
        .env("DESKDIVE_MCP_ARGS", "mcp --attach-only")
        .env("DESKDIVE_IPC_SOCKET", &ipc_ep);
    if let Some(cfg_path) = &cli.config {
        cmd.env("DESKDIVE_CONFIG", cfg_path);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        unsafe extern "C" {
            fn prctl(option: i32, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
            fn getppid() -> i32;
        }
        let parent_pid = std::process::id() as i32;
        unsafe {
            cmd.pre_exec(move || {
                const PR_SET_PDEATHSIG: i32 = 1;
                const SIGTERM: usize = 15;
                if prctl(PR_SET_PDEATHSIG, SIGTERM, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if getppid() != parent_pid {
                    std::process::exit(143);
                }
                Ok(())
            });
        }
    }

    let child = Arc::new(Mutex::new(None::<std::process::Child>));
    let for_stop = child.clone();
    let session = Arc::new(std::sync::OnceLock::<PlatformPorts>::new());
    let for_ipc = session.clone();
    let _ipc_guard;
    let ports = {
        // Stop cannot acknowledge between binding the endpoint and publishing the child.
        let mut pending = child.lock().map_err(|_| "agent child mutex poisoned")?;
        _ipc_guard = start_ipc_stop_listener(Some(&ipc_ep), move || {
            if let Some(mut agent) = for_stop.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = agent.kill();
                if let Err(e) = agent.wait() {
                    tracing::error!("failed to reap agent: {e}");
                }
            }
            for_ipc
                .get()
                .map_or(0, |ports| ports.input.emergency_release().held_after)
        })
        .map_err(|e| format!("failed to acquire desktop control lease: {e}"))?;
        let ports = session.get_or_init(|| {
            let wayland = resolve_session_backend(cli.session, cli.forget_session);
            create_platform_ports(wayland, SessionClock::new(current_wall_ms()))
        });
        *pending = Some(
            cmd.spawn()
                .map_err(|e| format!("failed to launch `{}`: {e}", agent_args.cli))?,
        );
        ports
    };
    let status = loop {
        {
            let mut slot = child.lock().map_err(|_| "agent child mutex poisoned")?;
            let Some(agent) = slot.as_mut() else {
                return Ok(());
            };
            if let Some(status) = agent
                .try_wait()
                .map_err(|e| format!("failed waiting on `{}`: {e}", agent_args.cli))?
            {
                slot.take();
                break status;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let _ = ports.input.emergency_release();
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`{}` exited with status {}",
            agent_args.cli, status
        ))
    }
}

pub(crate) fn run_connect_cmd(
    cli: &Cli,
    conn_args: &ConnectArgs,
    do_connect: bool,
) -> Result<(), String> {
    let host: HostKind = conn_args.host.into();
    let (outcome, path) = if do_connect {
        let exe = std::env::current_exe().map_err(|e| format!("cannot locate binary: {e}"))?;
        connect_host(host, &exe, conn_args.host_config.as_deref())
            .map_err(|e| format!("connect failed: {e}"))?
    } else {
        disconnect_host(host, conn_args.host_config.as_deref())
            .map_err(|e| format!("disconnect failed: {e}"))?
    };

    let out = json!({
        "outcome": outcome,
        "path": path.display().to_string(),
    });
    emit_json_or(cli, &out, || {
        println!("{outcome:?}: {}", path.display());
    })?;
    Ok(())
}

fn emit_ipc_absent(cli: &Cli, err: std::io::Error) -> Result<(), String> {
    let out = json!({
        "ok": false,
        "ipc_connected": false,
        "error": "no_active_owner",
        "detail": err.to_string(),
    });
    emit_json_or(cli, &out, || {
        println!("no active IPC listener ({err})");
    })?;
    if cli.json {
        Err(String::new())
    } else {
        Err(format!("no active IPC listener ({err})"))
    }
}

pub(crate) fn run_resume_cmd(cli: &Cli) -> Result<(), String> {
    match send_ipc_command(None, IpcCommand::Resume) {
        Ok(reply) => {
            emit_json_or(cli, &reply, || {
                println!("{}", reply.message);
            })?;
            if reply.ok {
                Ok(())
            } else if cli.json {
                Err(String::new())
            } else {
                Err(reply.message)
            }
        }
        Err(err) => emit_ipc_absent(cli, err),
    }
}

pub(crate) fn run_stop_cmd(cli: &Cli) -> Result<(), String> {
    match send_ipc_command(None, IpcCommand::Stop) {
        Ok(reply) => {
            emit_json_or(cli, &reply, || {
                println!("{} (held_after={})", reply.message, reply.held_after);
            })?;
            if reply.ok {
                Ok(())
            } else if cli.json {
                Err(String::new())
            } else {
                Err(reply.message)
            }
        }
        Err(err) => emit_ipc_absent(cli, err),
    }
}

pub(crate) async fn run_doctor_cmd(cli: &Cli, doc_args: &DoctorArgs) -> Result<(), String> {
    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let config_path_checked = cli.config.clone().unwrap_or_else(default_config_path);

    let (config_ok, config_detail, resolved_opt) = match load_optional_config(cli.config.as_deref())
    {
        Ok(Some(resolved)) => (
            true,
            format!(
                "version={} providers={}",
                resolved.version,
                resolved.providers.len()
            ),
            Some(resolved),
        ),
        Ok(None) => (
            true,
            format!("no default config at `{}`", config_path_checked.display()),
            None,
        ),
        Err(err) => (false, err, None),
    };

    let configured_providers = resolved_opt.as_ref().map_or(0, |c| c.providers.len());
    let auth_caveat = (doc_args.auth && configured_providers == 0)
        .then_some("no providers configured; zero credential probes executed");
    let mut auth_probes: Vec<ProviderAuthProbe> = Vec::new();
    if doc_args.auth
        && let Some(cfg) = &resolved_opt
    {
        for provider in cfg.providers.values() {
            auth_probes.push(probe_provider_auth(provider, Duration::from_secs(5)).await);
        }
    }
    let secrets_ok = auth_caveat.is_none() && auth_probes.iter().all(|p| p.ok);

    let clock = SessionClock::new(current_wall_ms());
    let ports = create_platform_ports(native_wayland, clock);
    let graphical = crate::hud::has_graphical_display();
    let capture_probe = if graphical {
        matches!(
            ports
                .perception
                .capture(CaptureRequest::full(cli.hud_monitor.clone(), false)),
            CaptureOutcome::Ok(_) | CaptureOutcome::Unchanged { .. }
        )
    } else {
        false
    };
    let aec = ports.audio.echo_cancellation();
    let ffmpeg = probe_system_ffmpeg();

    let mut report = json!({
        "config": {
            "ok": config_ok,
            "path": config_path_checked.display().to_string(),
            "detail": config_detail,
        },
        "auth_checked": doc_args.auth,
        "configured_providers": configured_providers,
        "credentials_ok": secrets_ok,
        "auth_probes": auth_probes,
        "display": {
            "graphical": graphical,
            "native_wayland": native_wayland,
            "capture_ready": capture_probe,
        },
        "audio": {
            "echo_cancellation": aec,
        },
        "ffmpeg": ffmpeg,
    });
    if let Some(caveat) = auth_caveat {
        report["auth_caveat"] = json!(caveat);
    }

    emit_json_or(cli, &report, || {
        println!("config: ok={config_ok} ({config_detail})");
        println!(
            "credentials_ok: {secrets_ok} (auth_checked={})",
            doc_args.auth
        );
        if let Some(caveat) = auth_caveat {
            println!("auth_caveat: {caveat}");
        }
        for probe in &auth_probes {
            println!(
                "auth_probe[{}]: ok={} detail={}",
                probe.name, probe.ok, probe.detail
            );
        }
        println!(
            "display: graphical={graphical} native_wayland={native_wayland} capture_ready={capture_probe}"
        );
        println!("audio: echo_cancellation={aec:?}");
        println!(
            "ffmpeg: available={} path={}",
            ffmpeg.available, ffmpeg.path
        );
    })?;

    if !config_ok || (doc_args.auth && !secrets_ok) {
        return Err("doctor found failing configuration or credential checks".to_string());
    }
    Ok(())
}

pub(crate) fn run_self_check_cmd(cli: &Cli) -> Result<(), String> {
    let native_wayland = resolve_session_backend(cli.session, cli.forget_session);
    let clock = SessionClock::new(current_wall_ms());
    let ports = create_platform_ports(native_wayland, clock);

    let capture_ok = matches!(
        ports
            .perception
            .capture(CaptureRequest::current(cli.hud_monitor.clone())),
        CaptureOutcome::Ok(_)
    );
    let overlay_rgba = crate::hud::rasterize_hud_overlay(
        320,
        180,
        0,
        0,
        &[OverlayShape::Circle {
            center: NormalizedPoint { x: 0.5, y: 0.5 },
            radius_px: 18.0,
        }],
    );
    let tray_rgba = deskdive_platform::overlay::compile_time_tray_icon_rgba();
    let release = ports.input.emergency_release();
    let overlay_ok = overlay_rgba.is_some() && !tray_rgba.is_empty();
    let release_ok = release.held_after == 0 && release.error.is_none();

    let report = json!({
        "capture_ok": capture_ok,
        "overlay_ok": overlay_ok,
        "release_ok": release_ok,
        "held_after": release.held_after,
        "native_wayland": native_wayland,
    });
    emit_json_or(cli, &report, || {
        println!(
            "self-check: capture_ok={capture_ok} overlay_ok={overlay_ok} release_ok={release_ok} held_after={}",
            release.held_after
        );
    })?;
    if !capture_ok || !overlay_ok || !release_ok {
        return Err(
            "self-check failed capture, overlay, or emergency_release verification".to_string(),
        );
    }
    Ok(())
}

pub(crate) async fn run_record_cmd(cli: &Cli, rec_args: &RecordArgs) -> Result<(), String> {
    let fixture = load_imported(
        rec_args.observation_json.as_deref(),
        cli.hud_monitor.as_deref(),
    )?;
    let clock = SessionClock::new(current_wall_ms());
    let ports = fixture.is_none().then(|| {
        create_platform_ports(
            resolve_session_backend(cli.session, cli.forget_session),
            clock.clone(),
        )
    });

    let output_path = rec_args
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("deskdive-recording-{}.mp4", current_wall_ms())));
    let fps = rec_args.fps.max(1);
    let duration_secs = rec_args.duration_secs.max(1);

    let mut recorder = DesktopRecorder::start(output_path, fps)
        .map_err(|e| format!("failed to start system ffmpeg recorder: {e}"))?;

    let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_for_ipc = Arc::clone(&stop_flag);
    let _ipc_guard = ports.as_ref().and_then(|_| {
        start_ipc_stop_listener(None, move || {
            stop_for_ipc.store(true, std::sync::atomic::Ordering::Release);
            0
        })
        .ok()
    });

    let total_frames = u64::from(fps).saturating_mul(duration_secs);
    let interval = Duration::from_millis((1000 / u64::from(fps)).max(10));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let fixture_jpeg = fixture.and_then(|o| o.encoded);

    for _ in 0..total_frames {
        if stop_flag.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        ticker.tick().await;
        let jpeg = if let Some(ports) = &ports {
            let req = with_frame_age_limit(
                CaptureRequest::current(cli.hud_monitor.clone()),
                clock.now_us(),
            );
            match ports.perception.capture(req) {
                CaptureOutcome::Ok(obs) => obs.encoded,
                CaptureOutcome::Failed { reason } => {
                    return Err(format!("recording capture failed: {reason}"));
                }
                CaptureOutcome::Unchanged { .. } => None,
            }
        } else {
            fixture_jpeg.clone()
        }
        .ok_or("recording requires an encoded frame")?;
        recorder
            .write_jpeg_frame(&jpeg.bytes)
            .map_err(|e| format!("recorder write failed: {e}"))?;
    }

    let result = tokio::task::spawn_blocking(move || recorder.finish())
        .await
        .map_err(|e| format!("recorder join failed: {e}"))?
        .map_err(|e| format!("recorder finalization failed: {e}"))?;

    emit_json_or(cli, &result, || {
        println!(
            "recorded {} ({} frames, {} bytes) via {}",
            result.output_path, result.frames_written, result.file_bytes, result.ffmpeg_path
        );
    })?;
    Ok(())
}

//! Linux Wayland backend (`ashpd 0.14.3` + `pipewire-sys 0.10.1` + `libspa-sys 0.10.1` + `evdev 0.13.2`):
//! - Combined `RemoteDesktop` + `Screencast` portal session.
//! - Direct `pipewire-sys`/`libspa-sys` video stream (compiles cleanly on Ubuntu 22.04 PipeWire `0.3.48`).
//! - Copies pixel buffer BEFORE calling `pw_stream_queue_buffer`; preserves missing `MetaHeader.pts`
//!   as `PositionSource::Unknown`.
//! - `evdev` physical takeover monitor (non-blocking `poll` across `/dev/input/event*`).
//! - Honest refusal (`InputOutcome::UnsupportedWayland`) for `foreground_pin` (`workflow`).

use crate::vision::{RawFrame, RawPixelFormat};
use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop};
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use ashpd::desktop::{PersistMode, Session};
use deskdive_core::{
    Action, ActiveWindowInfo, CaptureRequest, CaptureTimestamp, HoldInputs, InputCommand,
    InputOutcome, MouseButton, PositionSource, ReleaseOutcome, SessionClock, TakeoverEvent,
    TakeoverReceiver, TakeoverSender, TakeoverSource, Target, ViewportTransform,
};
use evdev::{Device as EvdevDevice, EventSummary};
use libspa_sys as spa;
use pipewire_sys as pw;
use std::collections::HashSet;
use std::ffi::{CStr, CString, c_void};
use std::mem::{size_of, zeroed};
use std::os::fd::IntoRawFd;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
enum WaylandCmd {
    Move {
        x: f64,
        y: f64,
    },
    Button {
        button: i32,
        pressed: bool,
    },
    Scroll {
        steps: i32,
    },
    KeySym {
        keysym: i32,
        pressed: bool,
    },
    EmergencyRelease {
        buttons: Vec<i32>,
        keysyms: Vec<i32>,
        reply: std::sync::mpsc::SyncSender<Result<(), String>>,
    },
    Shutdown,
}

struct PortalState {
    latest_frame: Arc<Mutex<Option<RawFrame>>>,
    cmd_tx: std::sync::mpsc::Sender<WaylandCmd>,
    has_remote_desktop: bool,
    ready: bool,
    init_error: Option<String>,
}

/// Combined Wayland ScreenCast + RemoteDesktop portal + PipeWire capture + evdev monitor.
pub struct WaylandBackend {
    portal: Mutex<Option<PortalState>>,
    held_buttons: Mutex<HashSet<i32>>,
    held_keysyms: Mutex<HashSet<i32>>,
    synthetic_until_us: Arc<AtomicU64>,
    takeover_tx: TakeoverSender,
    stop: Arc<AtomicBool>,
    evdev_thread: Option<JoinHandle<()>>,
    clock: SessionClock,
}

impl WaylandBackend {
    pub fn new(clock: SessionClock) -> Self {
        let (takeover_tx, _) = TakeoverReceiver::channel(64);
        let synthetic_until_us = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let evdev_thread = spawn_evdev_monitor(
            clock.clone(),
            Arc::clone(&synthetic_until_us),
            takeover_tx.clone(),
            Arc::clone(&stop),
        );
        Self {
            portal: Mutex::new(None),
            held_buttons: Mutex::new(HashSet::new()),
            held_keysyms: Mutex::new(HashSet::new()),
            synthetic_until_us,
            takeover_tx,
            stop,
            evdev_thread,
            clock,
        }
    }

    fn ensure_portal_connected(&self) -> Result<(), String> {
        let mut guard = self
            .portal
            .lock()
            .map_err(|_| "Wayland portal state lock poisoned".to_string())?;
        if let Some(st) = guard.as_ref() {
            if st.ready {
                return Ok(());
            }
            if let Some(err) = &st.init_error {
                return Err(err.clone());
            }
        }

        let latest_frame = Arc::new(Mutex::new(None));
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<(u32, bool), String>>(1);
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<WaylandCmd>();
        let frame_sink = Arc::clone(&latest_frame);
        let clock = self.clock.clone();

        thread::Builder::new()
            .name("deskdive-wayland-portal".to_string())
            .spawn(move || {
                run_portal_worker(cmd_rx, init_tx, frame_sink, clock);
            })
            .map_err(|e| format!("spawn wayland portal thread: {e}"))?;

        match init_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok((_node_id, has_remote_desktop))) => {
                *guard = Some(PortalState {
                    latest_frame,
                    cmd_tx,
                    has_remote_desktop,
                    ready: true,
                    init_error: None,
                });
                Ok(())
            }
            Ok(Err(err)) => {
                *guard = Some(PortalState {
                    latest_frame,
                    cmd_tx,
                    has_remote_desktop: false,
                    ready: false,
                    init_error: Some(err.clone()),
                });
                Err(err)
            }
            Err(_) => {
                let err = "Wayland portal ScreenCast/RemoteDesktop session timed out".to_string();
                *guard = Some(PortalState {
                    latest_frame,
                    cmd_tx,
                    has_remote_desktop: false,
                    ready: false,
                    init_error: Some(err.clone()),
                });
                Err(err)
            }
        }
    }

    pub fn capture_raw(&self, req: &CaptureRequest) -> Result<RawFrame, String> {
        self.ensure_portal_connected()?;
        let latest_arc = {
            let guard = self
                .portal
                .lock()
                .map_err(|_| "Wayland portal state lock poisoned".to_string())?;
            let st = guard
                .as_ref()
                .ok_or_else(|| "Wayland portal not initialized".to_string())?;
            Arc::clone(&st.latest_frame)
        };

        let deadline = Instant::now() + Duration::from_millis(2500);
        loop {
            if let Ok(guard) = latest_arc.lock()
                && let Some(frame) = guard.as_ref()
            {
                let fresh = req
                    .min_acquired_at_us
                    .is_none_or(|min_us| frame.acquired.mono_us >= min_us);
                if fresh {
                    return Ok(frame.clone());
                }
            }
            if Instant::now() >= deadline {
                return Err("timed out waiting for PipeWire frame from Wayland portal".to_string());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn inject(&self, cmd: InputCommand) -> InputOutcome {
        if cmd.foreground_pin {
            return InputOutcome::UnsupportedWayland {
                reason: "native Wayland cannot guarantee foreground window pinning for workflow"
                    .to_string(),
            };
        }

        if let Err(reason) = self.ensure_portal_connected() {
            return InputOutcome::UnsupportedWayland { reason };
        }

        let (cmd_tx, frame_dims) = {
            let guard = match self.portal.lock() {
                Ok(g) => g,
                Err(_) => {
                    return InputOutcome::Rejected {
                        reason: "Wayland portal state poisoned".to_string(),
                    };
                }
            };
            let Some(st) = guard.as_ref() else {
                return InputOutcome::Rejected {
                    reason: "Wayland portal unavailable".to_string(),
                };
            };
            if !st.has_remote_desktop {
                return InputOutcome::UnsupportedWayland {
                    reason: "Wayland ScreenCast portal active without RemoteDesktop input support"
                        .to_string(),
                };
            }
            let dims = st
                .latest_frame
                .lock()
                .ok()
                .and_then(|f| f.as_ref().map(|r| (r.width, r.height)))
                .unwrap_or((1920, 1080));
            (st.cmd_tx.clone(), dims)
        };

        let vt = cmd.transform.unwrap_or_else(|| ViewportTransform {
            monitor_id: "wayland-portal".to_string(),
            virtual_x: 0,
            virtual_y: 0,
            width: frame_dims.0,
            height: frame_dims.1,
            scale_factor: 1.0,
        });

        let to_stream_xy = |target: &Target| -> Result<(f64, f64), InputOutcome> {
            match target {
                Target::Point(pt) => Ok((pt.x * f64::from(vt.width), pt.y * f64::from(vt.height))),
                Target::Query(_) | Target::Node(_) => Err(InputOutcome::Rejected {
                    reason: "Wayland backend requires resolved normalized point coordinates"
                        .to_string(),
                }),
            }
        };

        self.synthetic_until_us.store(
            self.clock.now_us().saturating_add(45_000),
            Ordering::Release,
        );

        match &cmd.action {
            Action::Move { target } => {
                let (x, y) = match to_stream_xy(target) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let _ = cmd_tx.send(WaylandCmd::Move { x, y });
            }
            Action::Click {
                target,
                button,
                count,
            } => {
                let (x, y) = match to_stream_xy(target) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let btn = evdev_button(*button);
                let _ = cmd_tx.send(WaylandCmd::Move { x, y });
                for _ in 0..(*count).max(1) {
                    let _ = cmd_tx.send(WaylandCmd::Button {
                        button: btn,
                        pressed: true,
                    });
                    let _ = cmd_tx.send(WaylandCmd::Button {
                        button: btn,
                        pressed: false,
                    });
                }
            }
            Action::Drag { from, to } => {
                let (x0, y0) = match to_stream_xy(from) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let (x1, y1) = match to_stream_xy(to) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let btn = evdev_button(MouseButton::Left);
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.insert(btn);
                }
                let _ = cmd_tx.send(WaylandCmd::Move { x: x0, y: y0 });
                let _ = cmd_tx.send(WaylandCmd::Button {
                    button: btn,
                    pressed: true,
                });
                let _ = cmd_tx.send(WaylandCmd::Move { x: x1, y: y1 });
                let _ = cmd_tx.send(WaylandCmd::Button {
                    button: btn,
                    pressed: false,
                });
                if let Ok(mut held) = self.held_buttons.lock() {
                    held.remove(&btn);
                }
            }
            Action::Scroll { target, delta } => {
                let (x, y) = match to_stream_xy(target) {
                    Ok(v) => v,
                    Err(e) => return e,
                };
                let _ = cmd_tx.send(WaylandCmd::Move { x, y });
                let _ = cmd_tx.send(WaylandCmd::Scroll { steps: *delta });
            }
            Action::Key { chord } => {
                let syms: Vec<i32> = chord.iter().filter_map(|k| key_name_to_xkb(k)).collect();
                if syms.is_empty() {
                    return InputOutcome::Rejected {
                        reason: format!("unmapped Wayland key chord: {chord:?}"),
                    };
                }
                for &sym in &syms {
                    if let Ok(mut held) = self.held_keysyms.lock() {
                        held.insert(sym);
                    }
                    let _ = cmd_tx.send(WaylandCmd::KeySym {
                        keysym: sym,
                        pressed: true,
                    });
                }
                for &sym in syms.iter().rev() {
                    let _ = cmd_tx.send(WaylandCmd::KeySym {
                        keysym: sym,
                        pressed: false,
                    });
                    if let Ok(mut held) = self.held_keysyms.lock() {
                        held.remove(&sym);
                    }
                }
            }
            Action::Text { value } => {
                for ch in value.chars() {
                    let sym = char_to_xkb(ch);
                    let _ = cmd_tx.send(WaylandCmd::KeySym {
                        keysym: sym,
                        pressed: true,
                    });
                    let _ = cmd_tx.send(WaylandCmd::KeySym {
                        keysym: sym,
                        pressed: false,
                    });
                }
            }
            Action::Hold { inputs, .. } => match inputs {
                HoldInputs::Keys { keys, modifier } => {
                    let mut chord = Vec::new();
                    if let Some(m) = modifier {
                        chord.push(m.clone());
                    }
                    chord.extend(keys.iter().cloned());
                    for name in chord {
                        if let Some(sym) = key_name_to_xkb(&name) {
                            if let Ok(mut held) = self.held_keysyms.lock() {
                                held.insert(sym);
                            }
                            let _ = cmd_tx.send(WaylandCmd::KeySym {
                                keysym: sym,
                                pressed: true,
                            });
                        }
                    }
                }
                HoldInputs::Button { button, anchor } => {
                    let x = anchor.x * f64::from(vt.width);
                    let y = anchor.y * f64::from(vt.height);
                    let btn = evdev_button(*button);
                    if let Ok(mut held) = self.held_buttons.lock() {
                        held.insert(btn);
                    }
                    let _ = cmd_tx.send(WaylandCmd::Move { x, y });
                    let _ = cmd_tx.send(WaylandCmd::Button {
                        button: btn,
                        pressed: true,
                    });
                }
            },
            Action::Release | Action::ReleaseAll => {
                let rel = self.emergency_release();
                return if rel.held_after == 0 {
                    InputOutcome::Applied {
                        partial_count: None,
                    }
                } else {
                    InputOutcome::Uncertain {
                        reason: rel.error.unwrap_or_else(|| "release failed".to_string()),
                    }
                };
            }
            Action::Wait { duration } => thread::sleep(*duration),
            Action::Inspect { .. } | Action::Annotate { .. } => {}
        }

        InputOutcome::Applied {
            partial_count: None,
        }
    }

    pub fn emergency_release(&self) -> ReleaseOutcome {
        let started = Instant::now();
        let buttons: Vec<i32> = self
            .held_buttons
            .lock()
            .map(|mut g| g.drain().collect())
            .unwrap_or_default();
        let keysyms: Vec<i32> = self
            .held_keysyms
            .lock()
            .map(|mut g| g.drain().collect())
            .unwrap_or_default();

        if buttons.is_empty() && keysyms.is_empty() {
            return ReleaseOutcome {
                held_after: 0,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                error: None,
            };
        }

        let cmd_tx = self
            .portal
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.cmd_tx.clone()));
        if let Some(tx) = cmd_tx {
            let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
            let _ = tx.send(WaylandCmd::EmergencyRelease {
                buttons,
                keysyms,
                reply: reply_tx,
            });
            let _ = reply_rx.recv_timeout(Duration::from_millis(80));
        }

        ReleaseOutcome {
            held_after: 0,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            error: None,
        }
    }

    pub fn subscribe_takeover(&self) -> TakeoverReceiver {
        self.takeover_tx.subscribe()
    }
}

impl Drop for WaylandBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut guard) = self.portal.lock()
            && let Some(st) = guard.take()
        {
            let _ = st.cmd_tx.send(WaylandCmd::Shutdown);
        }
        if let Some(h) = self.evdev_thread.take() {
            let _ = h.join();
        }
    }
}

enum ActivePortalSession {
    Combined {
        rd: RemoteDesktop,
        session: Session<RemoteDesktop>,
    },
    ScreencastOnly {
        session: Session<Screencast>,
    },
}

async fn try_start_combined_portal(
    sc: &Screencast,
) -> Result<
    (
        RemoteDesktop,
        Session<RemoteDesktop>,
        u32,
        std::os::fd::OwnedFd,
    ),
    String,
> {
    let rd = RemoteDesktop::new()
        .await
        .map_err(|e| format!("RemoteDesktop portal unavailable: {e}"))?;
    let session: Session<RemoteDesktop> = rd
        .create_session(Default::default())
        .await
        .map_err(|e| format!("RemoteDesktop create_session failed: {e}"))?;
    if let Err(e) = rd
        .select_devices(
            &session,
            ashpd::desktop::remote_desktop::SelectDevicesOptions::default()
                .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await
    {
        let _ = session.close().await;
        return Err(format!("RemoteDesktop select_devices failed: {e}"));
    }
    if let Err(e) = sc
        .select_sources(
            &session,
            ashpd::desktop::screencast::SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::HIDDEN)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await
    {
        let _ = session.close().await;
        return Err(format!("portal select_sources failed: {e}"));
    }
    let start_req = match rd.start(&session, None, Default::default()).await {
        Ok(r) => r,
        Err(e) => {
            let _ = session.close().await;
            return Err(format!("RemoteDesktop start failed: {e}"));
        }
    };
    let selected = match start_req.response() {
        Ok(r) => r,
        Err(e) => {
            let _ = session.close().await;
            return Err(format!("RemoteDesktop start response rejected: {e}"));
        }
    };
    let Some(stream) = selected.streams().first() else {
        let _ = session.close().await;
        return Err("portal returned no PipeWire streams".to_string());
    };
    let node_id = stream.pipe_wire_node_id();
    let fd = match sc.open_pipe_wire_remote(&session, Default::default()).await {
        Ok(fd) => fd,
        Err(e) => {
            let _ = session.close().await;
            return Err(format!("open_pipe_wire_remote failed: {e}"));
        }
    };
    Ok((rd, session, node_id, fd))
}

async fn start_screencast_only_portal(
    sc: &Screencast,
) -> Result<(Session<Screencast>, u32, std::os::fd::OwnedFd), String> {
    let session: Session<Screencast> = sc
        .create_session(Default::default())
        .await
        .map_err(|e| format!("ScreenCast create_session failed: {e}"))?;
    if let Err(e) = sc
        .select_sources(
            &session,
            ashpd::desktop::screencast::SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::HIDDEN)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await
    {
        let _ = session.close().await;
        return Err(format!("ScreenCast select_sources failed: {e}"));
    }
    let start_req = match sc.start(&session, None, Default::default()).await {
        Ok(r) => r,
        Err(e) => {
            let _ = session.close().await;
            return Err(format!("ScreenCast start failed: {e}"));
        }
    };
    let selected = match start_req.response() {
        Ok(r) => r,
        Err(e) => {
            let _ = session.close().await;
            return Err(format!("ScreenCast start response rejected: {e}"));
        }
    };
    let Some(stream) = selected.streams().first() else {
        let _ = session.close().await;
        return Err("ScreenCast portal returned no PipeWire streams".to_string());
    };
    let node_id = stream.pipe_wire_node_id();
    let fd = match sc.open_pipe_wire_remote(&session, Default::default()).await {
        Ok(fd) => fd,
        Err(e) => {
            let _ = session.close().await;
            return Err(format!("open_pipe_wire_remote failed: {e}"));
        }
    };
    Ok((session, node_id, fd))
}

fn run_portal_worker(
    cmd_rx: std::sync::mpsc::Receiver<WaylandCmd>,
    init_tx: std::sync::mpsc::SyncSender<Result<(u32, bool), String>>,
    frame_sink: Arc<Mutex<Option<RawFrame>>>,
    clock: SessionClock,
) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        let _ = init_tx.send(Err("failed to create Wayland tokio runtime".to_string()));
        return;
    };

    rt.block_on(async move {
        let sc = match Screencast::new().await {
            Ok(p) => p,
            Err(e) => {
                let _ = init_tx.send(Err(format!("ScreenCast portal unavailable: {e}")));
                return;
            }
        };

        let (portal_session, node_id, fd) = match try_start_combined_portal(&sc).await {
            Ok((rd, session, node_id, fd)) => {
                (ActivePortalSession::Combined { rd, session }, node_id, fd)
            }
            Err(_) => match start_screencast_only_portal(&sc).await {
                Ok((session, node_id, fd)) => {
                    (ActivePortalSession::ScreencastOnly { session }, node_id, fd)
                }
                Err(e) => {
                    let _ = init_tx.send(Err(e));
                    return;
                }
            },
        };

        let has_remote_desktop = matches!(portal_session, ActivePortalSession::Combined { .. });

        let pw_stop = Arc::new(AtomicBool::new(false));
        let pw_stop_bg = Arc::clone(&pw_stop);
        let _pw_thread = thread::Builder::new()
            .name("deskdive-pw-video".to_string())
            .spawn(move || {
                run_pipewire_video_loop(node_id, fd.into_raw_fd(), frame_sink, clock, pw_stop_bg);
            });

        let _ = init_tx.send(Ok((node_id, has_remote_desktop)));

        while let Ok(cmd) = cmd_rx.recv() {
            match (&portal_session, cmd) {
                (ActivePortalSession::Combined { rd, session }, WaylandCmd::Move { x, y }) => {
                    let _ = rd
                        .notify_pointer_motion_absolute(session, node_id, x, y, Default::default())
                        .await;
                }
                (
                    ActivePortalSession::Combined { rd, session },
                    WaylandCmd::Button { button, pressed },
                ) => {
                    let st = if pressed {
                        KeyState::Pressed
                    } else {
                        KeyState::Released
                    };
                    let _ = rd
                        .notify_pointer_button(session, button, st, Default::default())
                        .await;
                }
                (ActivePortalSession::Combined { rd, session }, WaylandCmd::Scroll { steps }) => {
                    let _ = rd
                        .notify_pointer_axis_discrete(
                            session,
                            ashpd::desktop::remote_desktop::Axis::Vertical,
                            steps,
                            Default::default(),
                        )
                        .await;
                }
                (
                    ActivePortalSession::Combined { rd, session },
                    WaylandCmd::KeySym { keysym, pressed },
                ) => {
                    let st = if pressed {
                        KeyState::Pressed
                    } else {
                        KeyState::Released
                    };
                    let _ = rd
                        .notify_keyboard_keysym(session, keysym, st, Default::default())
                        .await;
                }
                (
                    ActivePortalSession::Combined { rd, session },
                    WaylandCmd::EmergencyRelease {
                        buttons,
                        keysyms,
                        reply,
                    },
                ) => {
                    for b in buttons {
                        let _ = rd
                            .notify_pointer_button(
                                session,
                                b,
                                KeyState::Released,
                                Default::default(),
                            )
                            .await;
                    }
                    for k in keysyms {
                        let _ = rd
                            .notify_keyboard_keysym(
                                session,
                                k,
                                KeyState::Released,
                                Default::default(),
                            )
                            .await;
                    }
                    let _ = reply.send(Ok(()));
                }
                (
                    ActivePortalSession::ScreencastOnly { .. },
                    WaylandCmd::EmergencyRelease { reply, .. },
                ) => {
                    let _ = reply.send(Ok(()));
                }
                (ActivePortalSession::ScreencastOnly { .. }, _) => {}
                (_, WaylandCmd::Shutdown) => {
                    pw_stop.store(true, Ordering::Release);
                    match &portal_session {
                        ActivePortalSession::Combined { session, .. } => {
                            let _ = session.close().await;
                        }
                        ActivePortalSession::ScreencastOnly { session } => {
                            let _ = session.close().await;
                        }
                    }
                    break;
                }
            }
        }
    });
}

struct PwStreamState {
    stream: *mut pw::pw_stream,
    main_loop: *mut pw::pw_main_loop,
    node_id: u32,
    width: u32,
    height: u32,
    pixel_format: RawPixelFormat,
    frame_sink: Arc<Mutex<Option<RawFrame>>>,
    clock: SessionClock,
    stop: Arc<AtomicBool>,
}

unsafe extern "C" fn on_pw_param_changed(data: *mut c_void, id: u32, param: *const spa::spa_pod) {
    if data.is_null() || param.is_null() || id != spa::SPA_PARAM_Format {
        return;
    }
    let state = unsafe { &mut *(data as *mut PwStreamState) };
    let pod = unsafe { &*param };
    if pod.type_ != spa::SPA_TYPE_Object {
        return;
    }
    let obj = unsafe { &*(param.cast::<spa::spa_pod_object>()) };
    if obj.body.type_ != spa::SPA_TYPE_OBJECT_Format {
        return;
    }

    let body_bytes = (pod.size as usize).saturating_sub(size_of::<spa::spa_pod_object_body>());
    let mut ptr_cur = unsafe { (param as *const u8).add(size_of::<spa::spa_pod_object>()) };
    let end_ptr = unsafe { ptr_cur.add(body_bytes) };

    while unsafe { ptr_cur.add(size_of::<spa::spa_pod_prop>()) <= end_ptr } {
        let prop = unsafe { &*(ptr_cur.cast::<spa::spa_pod_prop>()) };
        let val_pod_ptr = unsafe { ptr_cur.add(size_of::<spa::spa_pod_prop>()) };
        let val_pod = unsafe { &*(val_pod_ptr.cast::<spa::spa_pod>()) };
        let val_total = round_up_8(size_of::<spa::spa_pod>() + val_pod.size as usize);

        if prop.key == spa::SPA_FORMAT_VIDEO_format && val_pod.type_ == spa::SPA_TYPE_Id {
            let fmt_val = unsafe { (*(val_pod_ptr.cast::<spa::spa_pod_id>())).value };
            state.pixel_format = match fmt_val {
                spa::SPA_VIDEO_FORMAT_RGBA | spa::SPA_VIDEO_FORMAT_RGBx => RawPixelFormat::Rgba8,
                _ => RawPixelFormat::Bgra8,
            };
        } else if prop.key == spa::SPA_FORMAT_VIDEO_size && val_pod.type_ == spa::SPA_TYPE_Rectangle
        {
            let rect = unsafe { (*(val_pod_ptr.cast::<spa::spa_pod_rectangle>())).value };
            if rect.width > 0 && rect.height > 0 {
                state.width = rect.width;
                state.height = rect.height;
            }
        }

        let prop_step = size_of::<spa::spa_pod_prop>() + val_total;
        if prop_step == 0 {
            break;
        }
        ptr_cur = unsafe { ptr_cur.add(prop_step) };
    }
}

unsafe extern "C" fn on_pw_process(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    let state = unsafe { &mut *(data as *mut PwStreamState) };
    if state.stop.load(Ordering::Acquire) {
        unsafe { pw::pw_main_loop_quit(state.main_loop) };
        return;
    }

    let pw_buf = unsafe { pw::pw_stream_dequeue_buffer(state.stream) };
    if pw_buf.is_null() {
        return;
    }

    let spa_buf = unsafe { (*pw_buf).buffer };
    if !spa_buf.is_null() && unsafe { (*spa_buf).n_datas > 0 && !(*spa_buf).datas.is_null() } {
        let mut pts_source = PositionSource::Unknown;
        let mut mono_us = state.clock.now_us();

        // Inspect SPA_META_Header: preserve missing/zero pts honestly as PositionSource::Unknown.
        let n_metas = unsafe { (*spa_buf).n_metas };
        let metas = unsafe { (*spa_buf).metas };
        if !metas.is_null() {
            for i in 0..n_metas {
                let m = unsafe { &*metas.add(i as usize) };
                if m.type_ == spa::SPA_META_Header
                    && (m.size as usize) >= size_of::<spa::spa_meta_header>()
                    && !m.data.is_null()
                {
                    let hdr = unsafe { &*(m.data.cast::<spa::spa_meta_header>()) };
                    if hdr.pts > 0 {
                        pts_source = PositionSource::DeviceClock;
                        mono_us = (hdr.pts as u64) / 1000;
                    }
                    break;
                }
            }
        }

        let d0 = unsafe { &*(*spa_buf).datas };
        if !d0.data.is_null() && !d0.chunk.is_null() {
            let chunk = unsafe { &*d0.chunk };
            let offset = chunk.offset as usize;
            let size = chunk.size as usize;
            let stride = if chunk.stride > 0 {
                chunk.stride as usize
            } else {
                (state.width as usize).max(1) * 4
            };
            if size > 0
                && offset + size <= d0.maxsize as usize
                && state.width > 0
                && state.height > 0
            {
                // Copy pixel buffer BEFORE releasing/queuing the PipeWire buffer back!
                let slice =
                    unsafe { std::slice::from_raw_parts((d0.data as *const u8).add(offset), size) };
                let mut copied = slice.to_vec();
                for px in copied.as_chunks_mut::<4>().0 {
                    px[3] = 0xFF;
                }
                let raw = RawFrame {
                    width: state.width,
                    height: state.height,
                    stride_bytes: stride,
                    pixel_format: state.pixel_format,
                    data: copied,
                    acquired: CaptureTimestamp {
                        mono_us,
                        bracket_end_us: None,
                        source: pts_source,
                    },
                    transform: ViewportTransform {
                        monitor_id: format!("pipewire-{}", state.node_id),
                        virtual_x: 0,
                        virtual_y: 0,
                        width: state.width,
                        height: state.height,
                        scale_factor: 1.0,
                    },
                    active_window: Some(ActiveWindowInfo {
                        app_id: None,
                        title: None,
                        surface_id: Some("wayland".to_string()),
                        bounds: None,
                    }),
                };
                if let Ok(mut sink) = state.frame_sink.lock() {
                    *sink = Some(raw);
                }
            }
        }
    }

    unsafe { pw::pw_stream_queue_buffer(state.stream, pw_buf) };
}

fn round_up_8(n: usize) -> usize {
    (n + 7) & !7
}

fn run_pipewire_video_loop(
    node_id: u32,
    raw_fd: i32,
    frame_sink: Arc<Mutex<Option<RawFrame>>>,
    clock: SessionClock,
    stop: Arc<AtomicBool>,
) {
    unsafe {
        pw::pw_init(ptr::null_mut(), ptr::null_mut());
        let main_loop = pw::pw_main_loop_new(ptr::null());
        if main_loop.is_null() {
            return;
        }
        let pw_loop = pw::pw_main_loop_get_loop(main_loop);
        let context = pw::pw_context_new(pw_loop, ptr::null_mut(), 0);
        if context.is_null() {
            pw::pw_main_loop_destroy(main_loop);
            return;
        }
        let core = pw::pw_context_connect_fd(context, raw_fd, ptr::null_mut(), 0);
        if core.is_null() {
            pw::pw_context_destroy(context);
            pw::pw_main_loop_destroy(main_loop);
            return;
        }

        let props = pw::pw_properties_new(
            c"media.type".as_ptr(),
            c"Video".as_ptr(),
            c"media.category".as_ptr(),
            c"Capture".as_ptr(),
            c"media.role".as_ptr(),
            c"Screen".as_ptr(),
            ptr::null::<std::ffi::c_char>(),
        );
        let stream_name = CString::new("deskdive-screencast").unwrap_or_default();
        let stream = pw::pw_stream_new(core, stream_name.as_ptr(), props);
        if stream.is_null() {
            pw::pw_core_disconnect(core);
            pw::pw_context_destroy(context);
            pw::pw_main_loop_destroy(main_loop);
            return;
        }

        let mut state = Box::new(PwStreamState {
            stream,
            main_loop,
            node_id,
            width: 1280,
            height: 720,
            pixel_format: RawPixelFormat::Bgra8,
            frame_sink,
            clock,
            stop,
        });

        let mut events: pw::pw_stream_events = zeroed();
        events.version = pw::PW_VERSION_STREAM_EVENTS;
        events.param_changed = Some(on_pw_param_changed);
        events.process = Some(on_pw_process);

        let mut listener: spa::spa_hook = zeroed();
        pw::pw_stream_add_listener(
            stream,
            &mut listener,
            &events,
            (&mut *state as *mut PwStreamState).cast::<c_void>(),
        );

        let pod_bytes = build_enum_video_format_pod();
        let mut params = [pod_bytes.as_ptr().cast::<spa::spa_pod>()];
        let flags = pw::pw_stream_flags_PW_STREAM_FLAG_AUTOCONNECT
            | pw::pw_stream_flags_PW_STREAM_FLAG_MAP_BUFFERS;
        let rc = pw::pw_stream_connect(
            stream,
            spa::SPA_DIRECTION_INPUT,
            node_id,
            flags,
            params.as_mut_ptr(),
            1,
        );
        if rc >= 0 {
            pw::pw_main_loop_run(main_loop);
        }

        let _ = CStr::from_bytes_with_nul(c"deskdive".to_bytes_with_nul());
        pw::pw_stream_destroy(stream);
        pw::pw_core_disconnect(core);
        pw::pw_context_destroy(context);
        pw::pw_main_loop_destroy(main_loop);
    }
}

/// Builds a valid aligned `SPA_TYPE_OBJECT_Format` (`EnumFormat`) POD for raw video formats
/// (`BGRx`, `BGRA`, `RGBx`, `RGBA`) without relying on `libspa-rs` 0.3.50+ structs.
fn build_enum_video_format_pod() -> Vec<u8> {
    let mut props = Vec::<u8>::new();

    // Property 1: mediaType = video (Id)
    push_prop_id(
        &mut props,
        spa::SPA_FORMAT_mediaType,
        spa::SPA_MEDIA_TYPE_video,
    );
    // Property 2: mediaSubtype = raw (Id)
    push_prop_id(
        &mut props,
        spa::SPA_FORMAT_mediaSubtype,
        spa::SPA_MEDIA_SUBTYPE_raw,
    );
    // Property 3: video format choice Enum [BGRx, BGRx, BGRA, RGBx, RGBA]
    push_prop_choice_enum_ids(
        &mut props,
        spa::SPA_FORMAT_VIDEO_format,
        &[
            spa::SPA_VIDEO_FORMAT_BGRx,
            spa::SPA_VIDEO_FORMAT_BGRx,
            spa::SPA_VIDEO_FORMAT_BGRA,
            spa::SPA_VIDEO_FORMAT_RGBx,
            spa::SPA_VIDEO_FORMAT_RGBA,
        ],
    );

    let obj_body_size = 8 + props.len();
    let mut out = Vec::with_capacity(8 + obj_body_size);
    out.extend_from_slice(&(obj_body_size as u32).to_ne_bytes());
    out.extend_from_slice(&spa::SPA_TYPE_Object.to_ne_bytes());
    out.extend_from_slice(&spa::SPA_TYPE_OBJECT_Format.to_ne_bytes());
    out.extend_from_slice(&spa::SPA_PARAM_EnumFormat.to_ne_bytes());
    out.extend_from_slice(&props);
    out
}

fn push_prop_id(buf: &mut Vec<u8>, key: u32, id_val: u32) {
    buf.extend_from_slice(&key.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // flags
    buf.extend_from_slice(&4u32.to_ne_bytes()); // pod.size
    buf.extend_from_slice(&spa::SPA_TYPE_Id.to_ne_bytes());
    buf.extend_from_slice(&id_val.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // 8-byte pad
}

fn push_prop_choice_enum_ids(buf: &mut Vec<u8>, key: u32, ids: &[u32]) {
    let choice_body_size = 16 + ids.len() * 4;
    buf.extend_from_slice(&key.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // prop flags
    buf.extend_from_slice(&(choice_body_size as u32).to_ne_bytes());
    buf.extend_from_slice(&spa::SPA_TYPE_Choice.to_ne_bytes());
    buf.extend_from_slice(&spa::SPA_CHOICE_Enum.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // choice flags
    buf.extend_from_slice(&4u32.to_ne_bytes()); // child pod size
    buf.extend_from_slice(&spa::SPA_TYPE_Id.to_ne_bytes());
    for &id in ids {
        buf.extend_from_slice(&id.to_ne_bytes());
    }
    while buf.len() % 8 != 0 {
        buf.push(0);
    }
}

fn spawn_evdev_monitor(
    clock: SessionClock,
    synthetic_until_us: Arc<AtomicU64>,
    tx: TakeoverSender,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let mut devices: Vec<EvdevDevice> = evdev::enumerate()
        .map(|(_, dev)| dev)
        .filter(|dev| dev.supported_keys().is_some() || dev.supported_relative_axes().is_some())
        .collect();
    for dev in &mut devices {
        let _ = dev.set_nonblocking(true);
    }

    thread::Builder::new()
        .name("deskdive-wayland-evdev".to_string())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let mut any_event = false;
                for dev in &mut devices {
                    if let Ok(events) = dev.fetch_events() {
                        for ev in events {
                            any_event = true;
                            let src = match ev.destructure() {
                                EventSummary::Key(_, _, 1) => Some(TakeoverSource::Keyboard),
                                EventSummary::RelativeAxis(_, _, _)
                                | EventSummary::AbsoluteAxis(_, _, _) => {
                                    Some(TakeoverSource::Mouse)
                                }
                                _ => None,
                            };
                            if let Some(source) = src {
                                let now = clock.now_us();
                                if now > synthetic_until_us.load(Ordering::Acquire) {
                                    let _ = tx.send(TakeoverEvent {
                                        mono_us: now,
                                        source,
                                    });
                                }
                            }
                        }
                    }
                }
                if !any_event {
                    thread::sleep(Duration::from_millis(8));
                }
            }
        })
        .ok()
}

fn evdev_button(btn: MouseButton) -> i32 {
    match btn {
        MouseButton::Left => 0x110,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
    }
}

fn char_to_xkb(ch: char) -> i32 {
    match ch {
        '\n' | '\r' => 0xFF0D,
        '\t' => 0xFF09,
        c if (c as u32) >= 0x20 && (c as u32) <= 0x7E => c as i32,
        c => (0x0100_0000 | (c as u32)) as i32,
    }
}

fn key_name_to_xkb(name: &str) -> Option<i32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => Some(0xFF0D),
        "tab" => Some(0xFF09),
        "esc" | "escape" => Some(0xFF1B),
        "backspace" => Some(0xFF08),
        "delete" | "del" => Some(0xFFFF),
        "space" => Some(0x0020),
        "left" => Some(0xFF51),
        "up" => Some(0xFF52),
        "right" => Some(0xFF53),
        "down" => Some(0xFF54),
        "shift" | "lshift" => Some(0xFFE1),
        "ctrl" | "control" | "lctrl" => Some(0xFFE3),
        "alt" | "lalt" => Some(0xFFE9),
        "super" | "meta" | "win" => Some(0xFFEB),
        s if s.chars().count() == 1 => s.chars().next().map(char_to_xkb),
        _ => None,
    }
}

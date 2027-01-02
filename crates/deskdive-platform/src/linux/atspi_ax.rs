//! Linux AT-SPI2 D-Bus accessibility semantics (`atspi 0.30.0`), bounded by
//! `SemanticsRequest.timeout_ms` and `max_candidates` so stalled providers return
//! partial results cleanly without blocking the hotpath (`P4`).

use atspi::proxy::accessible::AccessibleProxy;
use atspi::proxy::bus::BusProxy;
use atspi::proxy::component::ComponentProxy;
use atspi::{CoordType, State, zbus};
use deskdive_core::{
    ActiveWindowInfo, PixelRect, SemanticsNode, SemanticsOutcome, SemanticsRequest, SessionClock,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct WalkState {
    nodes: Vec<SemanticsNode>,
    next_id: u64,
    partial: bool,
}

impl WalkState {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            next_id: 1,
            partial: false,
        }
    }
}

pub fn query_semantics(
    req: &SemanticsRequest,
    foreground: Option<ActiveWindowInfo>,
    expected_pid: Option<u32>,
    clock: &SessionClock,
) -> SemanticsOutcome {
    let sampled_mono_us = clock.now_us();
    let timeout = Duration::from_millis(req.timeout_ms.clamp(50, 5_000));
    let max_candidates = req.max_candidates.clamp(1, 128);
    let task_ref = req.task_reference.clone();
    let fg_for_worker = foreground.clone();
    let shared = Arc::new(Mutex::new(WalkState::new()));
    let shared_worker = Arc::clone(&shared);

    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let spawn_res = std::thread::Builder::new()
        .name("deskdive-atspi-query".to_string())
        .spawn(move || {
            let outcome = run_atspi_blocking(
                task_ref.as_deref(),
                fg_for_worker,
                expected_pid,
                max_candidates,
                timeout,
                sampled_mono_us,
                &shared_worker,
            );
            let _ = tx.send(outcome);
        });

    if let Err(err) = spawn_res {
        return SemanticsOutcome {
            sampled_mono_us,
            active_window: foreground,
            nodes: Vec::new(),
            partial: true,
            error: Some(format!("failed to spawn AT-SPI query worker: {err}")),
        };
    }

    match rx.recv_timeout(timeout + Duration::from_millis(50)) {
        Ok(outcome) => outcome,
        Err(_) => {
            let nodes = shared
                .lock()
                .map(|mut st| std::mem::take(&mut st.nodes))
                .unwrap_or_default();
            SemanticsOutcome {
                sampled_mono_us,
                active_window: foreground,
                nodes,
                partial: true,
                error: Some("AT-SPI semantics query timed out".to_string()),
            }
        }
    }
}

fn run_atspi_blocking(
    task_reference: Option<&str>,
    foreground: Option<ActiveWindowInfo>,
    expected_pid: Option<u32>,
    max_candidates: usize,
    timeout: Duration,
    sampled_mono_us: u64,
    shared: &Arc<Mutex<WalkState>>,
) -> SemanticsOutcome {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return SemanticsOutcome {
            sampled_mono_us,
            active_window: foreground,
            nodes: Vec::new(),
            partial: true,
            error: Some("failed to build AT-SPI tokio runtime".to_string()),
        };
    };

    let deadline = Instant::now() + timeout;
    let fg_fallback = foreground.clone();
    let query_res = rt.block_on(async {
        tokio::time::timeout(timeout, async {
            let bus = open_a11y_bus(deadline).await?;
            let root = match call_budget(deadline, 200) {
                Some(b) => tokio::time::timeout(
                    b,
                    AccessibleProxy::builder(&bus)
                        .destination("org.a11y.atspi.Registry")
                        .map_err(|e| e.to_string())?
                        .cache_properties(zbus::proxy::CacheProperties::No)
                        .build(),
                )
                .await
                .map_err(|_| "AT-SPI registry root timed out".to_string())?
                .map_err(|e| e.to_string())?,
                None => return Err("AT-SPI traversal exceeded timeout_ms".to_string()),
            };
            let apps = match call_budget(deadline, 200) {
                Some(b) => tokio::time::timeout(b, root.get_children())
                    .await
                    .map_err(|_| "AT-SPI root children timed out".to_string())?
                    .map_err(|e| e.to_string())?,
                None => return Err("AT-SPI traversal exceeded timeout_ms".to_string()),
            };

            let active_window: Option<ActiveWindowInfo> = foreground;
            let filter_lower = task_reference.map(|s| s.to_ascii_lowercase());
            let dbus = match call_budget(deadline, 120) {
                Some(b) => tokio::time::timeout(b, zbus::fdo::DBusProxy::new(&bus))
                    .await
                    .ok()
                    .and_then(Result::ok),
                None => None,
            };

            let mut join_set = tokio::task::JoinSet::new();
            for app_ref in apps {
                let Some(app_name) = app_ref.name_as_str() else {
                    continue;
                };
                let dest = app_name.to_string();
                let path = app_ref.path_as_str().to_string();
                let app_bus = bus.clone();
                let app_budget = call_budget(deadline, 150).unwrap_or(Duration::from_millis(1));
                join_set.spawn(async move {
                    let builder = AccessibleProxy::builder(&app_bus)
                        .destination(dest)
                        .and_then(|b| b.path(path))
                        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
                        .ok()?;
                    let proxy = tokio::time::timeout(app_budget, builder.build())
                        .await
                        .ok()?
                        .ok()?;
                    tokio::time::timeout(app_budget, proxy.get_children())
                        .await
                        .ok()?
                        .ok()
                });
            }

            let mut active_target: Option<(String, String)> = None;
            while active_target.is_none() && !walk_done(shared, deadline, max_candidates) {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    mark_partial(shared);
                    break;
                };
                match tokio::time::timeout(rem, join_set.join_next()).await {
                    Ok(Some(Ok(Some(windows)))) => {
                        for win_ref in windows.into_iter().take(6) {
                            if walk_done(shared, deadline, max_candidates) {
                                mark_partial(shared);
                                break;
                            }
                            let Some(win_name) = win_ref.name_as_str() else {
                                continue;
                            };
                            let Some(b) = call_budget(deadline, 120) else {
                                mark_partial(shared);
                                break;
                            };
                            let Ok(builder) = AccessibleProxy::builder(&bus)
                                .destination(win_name.to_string())
                                .and_then(|bd| bd.path(win_ref.path_as_str().to_string()))
                                .map(|bd| bd.cache_properties(zbus::proxy::CacheProperties::No))
                            else {
                                continue;
                            };
                            let Ok(Ok(win_proxy)) = tokio::time::timeout(b, builder.build()).await
                            else {
                                continue;
                            };
                            let Some(sb) = call_budget(deadline, 120) else {
                                mark_partial(shared);
                                break;
                            };
                            if tokio::time::timeout(sb, win_proxy.get_state())
                                .await
                                .is_ok_and(|r| r.is_ok_and(|st| st.contains(State::Active)))
                                && matches_foreground_window(
                                    dbus.as_ref(),
                                    win_name,
                                    &win_proxy,
                                    active_window.as_ref(),
                                    expected_pid,
                                    deadline,
                                )
                                .await
                            {
                                active_target =
                                    Some((win_name.to_string(), win_ref.path_as_str().to_string()));
                                break;
                            }
                        }
                    }
                    Ok(Some(Ok(None))) | Ok(Some(Err(_))) => {
                        mark_partial(shared);
                    }
                    Ok(None) => break,
                    Err(_) => {
                        mark_partial(shared);
                        break;
                    }
                }
            }
            if let Some((win_name, win_path)) = active_target {
                collect_children(
                    &bus,
                    &win_name,
                    &win_path,
                    filter_lower.as_deref(),
                    max_candidates,
                    deadline,
                    0,
                    shared,
                )
                .await;
            } else {
                // Never attribute background application nodes to the foreground window.
                mark_partial(shared);
            }
            if !join_set.is_empty() {
                mark_partial(shared);
            }

            let (nodes, partial) = shared
                .lock()
                .map(|mut st| (std::mem::take(&mut st.nodes), st.partial))
                .unwrap_or_default();
            Ok::<SemanticsOutcome, String>(SemanticsOutcome {
                sampled_mono_us,
                active_window,
                nodes,
                partial,
                error: None,
            })
        })
        .await
    });

    match query_res {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(reason)) => {
            let nodes = shared
                .lock()
                .map(|mut st| std::mem::take(&mut st.nodes))
                .unwrap_or_default();
            let error = if nodes.is_empty() { Some(reason) } else { None };
            SemanticsOutcome {
                sampled_mono_us,
                active_window: fg_fallback,
                nodes,
                partial: true,
                error,
            }
        }
        Err(_) => {
            let nodes = shared
                .lock()
                .map(|mut st| std::mem::take(&mut st.nodes))
                .unwrap_or_default();
            let error = if nodes.is_empty() {
                Some("AT-SPI traversal exceeded timeout_ms".to_string())
            } else {
                None
            };
            SemanticsOutcome {
                sampled_mono_us,
                active_window: fg_fallback,
                nodes,
                partial: true,
                error,
            }
        }
    }
}

async fn open_a11y_bus(deadline: Instant) -> Result<zbus::Connection, String> {
    let b1 = call_budget(deadline, 200)
        .ok_or_else(|| "AT-SPI traversal exceeded timeout_ms".to_string())?;
    let session_bus = tokio::time::timeout(b1, zbus::Connection::session())
        .await
        .map_err(|_| "AT-SPI session bus connection timed out".to_string())?
        .map_err(|e| e.to_string())?;

    let b2 = call_budget(deadline, 200)
        .ok_or_else(|| "AT-SPI traversal exceeded timeout_ms".to_string())?;
    let bus_proxy = tokio::time::timeout(b2, BusProxy::new(&session_bus))
        .await
        .map_err(|_| "AT-SPI bus proxy timed out".to_string())?
        .map_err(|e| e.to_string())?;

    let b3 = call_budget(deadline, 200)
        .ok_or_else(|| "AT-SPI traversal exceeded timeout_ms".to_string())?;
    let addr_str = tokio::time::timeout(b3, bus_proxy.get_address())
        .await
        .map_err(|_| "AT-SPI GetAddress timed out".to_string())?
        .map_err(|e| e.to_string())?;

    let addr: zbus::Address = addr_str.parse().map_err(|e| format!("{e}"))?;
    let b4 = call_budget(deadline, 200)
        .ok_or_else(|| "AT-SPI traversal exceeded timeout_ms".to_string())?;
    let builder = zbus::connection::Builder::address(addr).map_err(|e| e.to_string())?;
    tokio::time::timeout(b4, builder.build())
        .await
        .map_err(|_| "AT-SPI bus handshake timed out".to_string())?
        .map_err(|e| e.to_string())
}

fn call_budget(deadline: Instant, cap_ms: u64) -> Option<Duration> {
    let rem = deadline.checked_duration_since(Instant::now())?;
    if rem.is_zero() {
        return None;
    }
    Some(rem.min(Duration::from_millis(cap_ms)))
}

fn walk_done(shared: &Arc<Mutex<WalkState>>, deadline: Instant, max_candidates: usize) -> bool {
    if Instant::now() >= deadline {
        return true;
    }
    shared
        .lock()
        .is_ok_and(|st| st.nodes.len() >= max_candidates)
}

fn mark_partial(shared: &Arc<Mutex<WalkState>>) {
    if let Ok(mut st) = shared.lock() {
        st.partial = true;
    }
}

async fn matches_foreground_window(
    dbus: Option<&zbus::fdo::DBusProxy<'_>>,
    win_name: &str,
    win_proxy: &AccessibleProxy<'_>,
    foreground: Option<&ActiveWindowInfo>,
    expected_pid: Option<u32>,
    deadline: Instant,
) -> bool {
    let Some(fg) = foreground else {
        return false;
    };
    if let Some(pid) = expected_pid {
        let Some(dbus) = dbus else {
            return false;
        };
        let Ok(bus_name) = zbus::names::BusName::try_from(win_name) else {
            return false;
        };
        let Some(b) = call_budget(deadline, 120) else {
            return false;
        };
        return tokio::time::timeout(b, dbus.get_connection_unix_process_id(bus_name))
            .await
            .is_ok_and(|r| r.is_ok_and(|actual| actual == pid));
    }
    let Some(b) = call_budget(deadline, 120) else {
        return false;
    };
    let Ok(Ok(name)) = tokio::time::timeout(b, win_proxy.name()).await else {
        return false;
    };
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    fg.title
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case(name))
        || fg
            .app_id
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case(name))
}

#[allow(clippy::too_many_arguments)]
fn collect_children<'a>(
    bus: &'a zbus::Connection,
    dest: &'a str,
    path: &'a str,
    filter_lower: Option<&'a str>,
    max_candidates: usize,
    deadline: Instant,
    depth: usize,
    shared: &'a Arc<Mutex<WalkState>>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'a>> {
    Box::pin(async move {
        if depth > 4 || walk_done(shared, deadline, max_candidates) {
            if walk_done(shared, deadline, max_candidates) {
                mark_partial(shared);
            }
            return;
        }
        let Ok(builder) = AccessibleProxy::builder(bus)
            .destination(dest.to_string())
            .and_then(|b| b.path(path.to_string()))
            .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        else {
            return;
        };
        let Some(b) = call_budget(deadline, 120) else {
            mark_partial(shared);
            return;
        };
        let Ok(Ok(proxy)) = tokio::time::timeout(b, builder.build()).await else {
            mark_partial(shared);
            return;
        };
        let name = match call_budget(deadline, 120) {
            Some(b) => match tokio::time::timeout(b, proxy.name()).await {
                Ok(Ok(v)) => v,
                _ => {
                    mark_partial(shared);
                    String::new()
                }
            },
            None => {
                mark_partial(shared);
                return;
            }
        };
        let role = match call_budget(deadline, 120) {
            Some(b) => match tokio::time::timeout(b, proxy.get_role_name()).await {
                Ok(Ok(v)) => v,
                _ => {
                    mark_partial(shared);
                    String::new()
                }
            },
            None => {
                mark_partial(shared);
                return;
            }
        };
        let matches = filter_lower.is_none_or(|f| {
            name.to_ascii_lowercase().contains(f) || role.to_ascii_lowercase().contains(f)
        });
        if matches && (!name.trim().is_empty() || !role.trim().is_empty()) {
            let bounds = ComponentProxy::builder(bus)
                .destination(dest.to_string())
                .and_then(|b| b.path(path.to_string()))
                .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
                .ok();
            let rect = if let Some(cb) = bounds
                && let Some(b) = call_budget(deadline, 120)
                && let Ok(Ok(cp)) = tokio::time::timeout(b, cb.build()).await
                && let Some(b) = call_budget(deadline, 120)
            {
                match tokio::time::timeout(b, cp.get_extents(CoordType::Screen)).await {
                    Ok(Ok((x, y, w, h))) if w > 0 && h > 0 => Some(PixelRect {
                        x,
                        y,
                        width: w as u32,
                        height: h as u32,
                    }),
                    Ok(Ok(_)) => None,
                    _ => {
                        mark_partial(shared);
                        None
                    }
                }
            } else {
                None
            };
            if let Ok(mut st) = shared.lock()
                && st.nodes.len() < max_candidates
            {
                let id = st.next_id;
                st.next_id = st.next_id.saturating_add(1);
                st.nodes.push(SemanticsNode {
                    node_id: id,
                    name,
                    role,
                    bounds: rect,
                });
            }
        }

        let Some(b) = call_budget(deadline, 120) else {
            mark_partial(shared);
            return;
        };
        match tokio::time::timeout(b, proxy.get_children()).await {
            Ok(Ok(children)) => {
                for child in children.into_iter().take(16) {
                    if walk_done(shared, deadline, max_candidates) {
                        mark_partial(shared);
                        break;
                    }
                    let Some(child_name) = child.name_as_str() else {
                        continue;
                    };
                    collect_children(
                        bus,
                        child_name,
                        child.path_as_str(),
                        filter_lower,
                        max_candidates,
                        deadline,
                        depth + 1,
                        shared,
                    )
                    .await;
                }
            }
            _ => {
                mark_partial(shared);
            }
        }
    })
}

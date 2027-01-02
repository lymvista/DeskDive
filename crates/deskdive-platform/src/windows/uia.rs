//! Windows UI Automation (`uiautomation 0.26.0`) on a dedicated MTA worker thread,
//! bounded by `SemanticsRequest.timeout_ms` and `max_candidates` (`P4`).

use deskdive_core::{PixelRect, SemanticsNode, SemanticsOutcome, SemanticsRequest, SessionClock};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use uiautomation::{UIAutomation, UIElement, UITreeWalker};

struct UiaQuery {
    timeout_ms: u64,
    max_candidates: usize,
    task_reference: Option<String>,
    sampled_mono_us: u64,
    reply: mpsc::SyncSender<SemanticsOutcome>,
}

struct UiaThread {
    tx: Option<mpsc::SyncSender<UiaQuery>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for UiaThread {
    fn drop(&mut self) {
        // Close channel so the MTA worker exits and runs CoUninitialize cleanly before ExitProcess.
        let _ = self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct UiaWorker {
    inner: Mutex<Option<UiaThread>>,
}

impl UiaWorker {
    pub fn spawn() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    fn ensure_tx(&self) -> Option<mpsc::SyncSender<UiaQuery>> {
        let mut guard = self.inner.lock().ok()?;
        if guard.is_none() {
            let (tx, rx) = mpsc::sync_channel::<UiaQuery>(8);
            let handle = thread::Builder::new()
                .name("deskdive-win-uia".to_string())
                .spawn(move || {
                    // Dedicated MTA worker thread owns COM UIAutomation instance.
                    let automation = UIAutomation::new().ok();
                    while let Ok(req) = rx.recv() {
                        let outcome = match automation.as_ref() {
                            Some(auto) => run_query(auto, &req),
                            None => SemanticsOutcome {
                                sampled_mono_us: req.sampled_mono_us,
                                active_window: None,
                                nodes: Vec::new(),
                                partial: true,
                                error: Some("UIAutomation COM initialization failed".to_string()),
                            },
                        };
                        let _ = req.reply.send(outcome);
                    }
                })
                .ok()?;
            *guard = Some(UiaThread {
                tx: Some(tx),
                handle: Some(handle),
            });
        }
        guard.as_ref()?.tx.clone()
    }

    pub fn query(&self, req: &SemanticsRequest, clock: &SessionClock) -> SemanticsOutcome {
        let sampled_mono_us = clock.now_us();
        let timeout_ms = req.timeout_ms.clamp(50, 5_000);
        let Some(tx) = self.ensure_tx() else {
            return SemanticsOutcome {
                sampled_mono_us,
                active_window: None,
                nodes: Vec::new(),
                partial: true,
                error: Some("UIAutomation worker unavailable".to_string()),
            };
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let msg = UiaQuery {
            timeout_ms,
            max_candidates: req.max_candidates.clamp(1, 128),
            task_reference: req.task_reference.clone(),
            sampled_mono_us,
            reply: reply_tx,
        };
        if tx.try_send(msg).is_err() {
            return SemanticsOutcome {
                sampled_mono_us,
                active_window: None,
                nodes: Vec::new(),
                partial: true,
                error: Some("UIAutomation worker queue busy".to_string()),
            };
        }
        match reply_rx.recv_timeout(Duration::from_millis(timeout_ms.saturating_add(50))) {
            Ok(outcome) => outcome,
            Err(_) => SemanticsOutcome {
                sampled_mono_us,
                active_window: None,
                nodes: Vec::new(),
                partial: true,
                error: Some("UIAutomation traversal exceeded timeout_ms".to_string()),
            },
        }
    }
}

fn run_query(auto: &UIAutomation, req: &UiaQuery) -> SemanticsOutcome {
    let deadline = Instant::now() + Duration::from_millis(req.timeout_ms);
    let filter_lower = req.task_reference.as_deref().map(str::to_ascii_lowercase);
    let mut nodes = Vec::new();
    let mut next_id = 1u64;
    let mut partial = false;

    let Some((fg_hwnd, fg_pid, mut active_window)) =
        crate::windows::win32_ffi::foreground_window_identity()
    else {
        return SemanticsOutcome {
            sampled_mono_us: req.sampled_mono_us,
            active_window: None,
            nodes,
            partial: true,
            error: None,
        };
    };

    // Never fall back to the desktop root element (which crosses privacy boundaries).
    let focused_pid_ok = |el: &UIElement| -> bool {
        fg_pid != 0 && el.get_process_id().ok().is_some_and(|p| p == fg_pid)
    };
    match (auto.get_focused_element(), auto.create_tree_walker()) {
        (Ok(root_el), Ok(walker)) if focused_pid_ok(&root_el) => {
            if active_window.title.is_none() {
                active_window.title = root_el.get_name().ok().filter(|t| !t.is_empty());
            }
            walk_tree(
                &walker,
                &root_el,
                filter_lower.as_deref(),
                req.max_candidates,
                deadline,
                0,
                &mut next_id,
                &mut nodes,
                &mut partial,
            );
            // Discard nodes if the foreground HWND changed during traversal.
            let cur = crate::windows::win32_ffi::foreground_window_identity();
            if cur.as_ref().map(|(h, _, _)| *h) != Some(fg_hwnd) {
                nodes.clear();
                partial = true;
                return SemanticsOutcome {
                    sampled_mono_us: req.sampled_mono_us,
                    active_window: cur.map(|(_, _, w)| w),
                    nodes,
                    partial,
                    error: None,
                };
            }
        }
        _ => {
            partial = true;
        }
    }

    SemanticsOutcome {
        sampled_mono_us: req.sampled_mono_us,
        active_window: Some(active_window),
        nodes,
        partial,
        error: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_tree(
    walker: &UITreeWalker,
    element: &UIElement,
    filter_lower: Option<&str>,
    max_candidates: usize,
    deadline: Instant,
    depth: usize,
    next_id: &mut u64,
    out: &mut Vec<SemanticsNode>,
    partial: &mut bool,
) {
    if depth > 4 || Instant::now() >= deadline || out.len() >= max_candidates {
        if Instant::now() >= deadline || out.len() >= max_candidates {
            *partial = true;
        }
        return;
    }

    let name = element.get_name().unwrap_or_default();
    let role = element.get_localized_control_type().unwrap_or_default();
    let matches = filter_lower.is_none_or(|f| {
        name.to_ascii_lowercase().contains(f) || role.to_ascii_lowercase().contains(f)
    });
    if matches && (!name.trim().is_empty() || !role.trim().is_empty()) {
        let bounds = element.get_bounding_rectangle().ok().and_then(|r| {
            let w = r.get_right() - r.get_left();
            let h = r.get_bottom() - r.get_top();
            if w > 0 && h > 0 {
                Some(PixelRect {
                    x: r.get_left(),
                    y: r.get_top(),
                    width: w as u32,
                    height: h as u32,
                })
            } else {
                None
            }
        });
        let id = *next_id;
        *next_id = next_id.saturating_add(1);
        out.push(SemanticsNode {
            node_id: id,
            name,
            role,
            bounds,
        });
    }

    let mut cur = walker.get_first_child(element).ok();
    let mut visited_siblings = 0usize;
    while let Some(child) = cur {
        if Instant::now() >= deadline || out.len() >= max_candidates || visited_siblings >= 16 {
            *partial = true;
            break;
        }
        visited_siblings += 1;
        walk_tree(
            walker,
            &child,
            filter_lower,
            max_candidates,
            deadline,
            depth + 1,
            next_id,
            out,
            partial,
        );
        cur = walker.get_next_sibling(&child).ok();
    }
}

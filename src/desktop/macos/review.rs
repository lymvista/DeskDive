//! The annotated Quartz tap and AppKit can run in either order. Keep only
//! one physical gesture, and never wait on one input thread from the other.
use super::{InputSource, Rect};
use std::time::Duration;
use tokio::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Target {
    pub presentation_id: u64,
    pub button: Rect,
    pub presented_at: Instant,
    pub deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Edge {
    pub timestamp_ns: u64,
    pub source_id: i64,
    pub number: i64,
    pub pressed: bool,
}

impl Edge {
    pub fn physical(self, source: InputSource) -> bool {
        source == InputSource::Physical && self.timestamp_ns != 0 && self.source_id >= 0
    }

    // NSEvent reports seconds as a double. Use its CGEvent's exact
    // nanoseconds for correlation and ordering, never the rounded value.
    pub fn matches_appkit(self, number: i64, seconds: f64) -> bool {
        self.number == number && (seconds * 1e9 - self.timestamp_ns as f64).abs() <= 1.
    }
}

#[derive(Default)]
pub(crate) struct Evidence {
    target: Option<Target>,
    tap: [Option<(Edge, Instant)>; 2],
    view: [Option<(Edge, (i32, i32))>; 2],
    press: Option<Edge>,
}

pub(crate) struct Verified {
    pub presentation_id: u64,
    pub local: (i32, i32),
    pub edge: Edge,
    pub received_at: Instant,
}

impl Evidence {
    pub fn present(&mut self, target: Option<Target>) {
        if self.target != target {
            *self = Self {
                target,
                ..Self::default()
            };
        }
    }

    // Wake AppKit only when it has already received this edge.
    pub fn tap(&mut self, edge: Edge, received_at: Instant) -> bool {
        let Some(target) = self.target else {
            return false;
        };
        if edge.pressed {
            self.tap = [None; 2];
            self.press = None;
        }
        if received_at < target.presented_at || received_at >= target.deadline {
            return false;
        }
        let index = usize::from(!edge.pressed);
        self.tap[index] = Some((edge, received_at));
        self.view[index].is_some_and(|(other, _)| edge == other)
    }

    pub fn appkit(&mut self, edge: Edge, local: (i32, i32), captured_at: Instant) {
        let Some(target) = self.target else { return };
        if edge.pressed {
            self.view = [None; 2];
            self.press = None;
        }
        // A queued pre-settlement down must not become eligible through a
        // delayed AppKit delivery. The HUD rechecks settlement on receipt.
        if target.button.contains(local.0, local.1)
            && captured_at >= target.presented_at
            && (!edge.pressed || captured_at >= target.presented_at + Duration::from_millis(250))
            && captured_at < target.deadline
        {
            self.view[usize::from(!edge.pressed)] = Some((edge, local));
        }
    }

    pub fn take(&mut self) -> Option<Verified> {
        let target = self.target?;
        let index = usize::from(self.press.is_some());
        let (edge, received_at) = self.tap[index]?;
        let (other, local) = self.view[index]?;
        if edge != other {
            return None;
        }
        self.tap[index] = None;
        self.view[index] = None;
        if let Some(down) = self.press.take() {
            // kCGMouseEventNumber is shared by the corresponding down and up.
            if down.number != edge.number
                || down.source_id != edge.source_id
                || down.timestamp_ns >= edge.timestamp_ns
            {
                return None;
            }
        } else {
            self.press = Some(edge);
        }
        Some(Verified {
            presentation_id: target.presentation_id,
            local,
            edge,
            received_at,
        })
    }
}

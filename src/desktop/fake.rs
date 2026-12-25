//! In-memory display with the same actuation and observation rules as native displays.

use futures::stream;
use std::sync::Mutex;
use tokio::sync::broadcast;

use super::driver::{Action, Held};
use super::*;

#[derive(Clone)]
pub struct FakeDesktop {
    core: Arc<DesktopCore>,
    state: Arc<Mutex<State>>,
    events: broadcast::Sender<InputEvent>,
}

struct State {
    monitors: Vec<MonitorInfo>,
    desktop: Rect,
    frame: RgbaImage,
    active_window: Option<WindowInfo>,
    windows: Option<Vec<FocusCandidate>>,
    pointer: (i32, i32),
    buttons: [bool; 2],
    recorded: Vec<Primitive>,
    #[cfg(test)]
    text_units: std::collections::VecDeque<TextUnit>,
}

#[cfg(test)]
enum TextUnit {
    Complete,
    Drift,
    ShortWrite,
}

impl Default for FakeDesktop {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDesktop {
    pub fn new() -> Self {
        Self::with_monitors(vec![MonitorInfo {
            id: "primary".into(),
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            scale_factor: 1.0,
            primary: true,
            work_area: None,
        }])
        .unwrap()
    }

    pub fn with_monitors(monitors: Vec<MonitorInfo>) -> Result<Self, DesktopError> {
        let desktop = CoordinateMapper::new(monitors.clone())?.bounds(None)?;
        Ok(Self {
            core: Arc::default(),
            state: Arc::new(Mutex::new(State {
                monitors,
                desktop,
                frame: RgbaImage::new(desktop.width, desktop.height),
                // Clear entry evidence must identify the captured foreground.
                active_window: Some(WindowInfo {
                    id: "fake".into(),
                    title: String::new(),
                    app: Some("Fake".into()),
                    editable: None,
                    bounds: None,
                }),
                windows: None,
                pointer: (desktop.x, desktop.y),
                buttons: [false; 2],
                recorded: Vec::new(),
                #[cfg(test)]
                text_units: Default::default(),
            })),
            events: broadcast::channel(256).0,
        })
    }

    pub fn set_monitors(&self, monitors: Vec<MonitorInfo>) -> Result<(), DesktopError> {
        let desktop = CoordinateMapper::new(monitors.clone())?.bounds(None)?;
        let mut state = self.state.lock().unwrap();
        state.monitors = monitors;
        state.desktop = desktop;
        state.frame = RgbaImage::new(desktop.width, desktop.height);
        Ok(())
    }

    pub fn set_frame(&self, frame: RgbaImage) -> Result<(), DesktopError> {
        let mut state = self.state.lock().unwrap();
        if frame.dimensions() != (state.desktop.width, state.desktop.height) {
            return Err(DesktopError::InvalidInput(format!(
                "frame {:?}",
                frame.dimensions()
            )));
        }
        state.frame = frame;
        Ok(())
    }

    pub fn set_active_window(&self, window: Option<WindowInfo>) {
        self.state.lock().unwrap().active_window = window;
    }

    pub fn set_windows(&self, windows: Option<Vec<FocusCandidate>>) {
        self.state.lock().unwrap().windows = windows;
    }

    /// All actionable slots, including those whose pixels have been evicted.
    pub fn observation_metadata(&self) -> Vec<ObservationMeta> {
        self.core.metadata()
    }

    /// Only observations whose original raster remains resident.
    pub fn observations(&self) -> Vec<Observation> {
        self.core.observations()
    }

    pub fn recorded(&self) -> Vec<Primitive> {
        self.state.lock().unwrap().recorded.clone()
    }

    pub fn held_buttons(&self) -> Vec<MouseButton> {
        self.core
            .held()
            .into_iter()
            .filter_map(|item| match item {
                Held::Button(button) => Some(button),
                _ => None,
            })
            .collect()
    }

    pub fn held_keys(&self) -> Vec<String> {
        self.core
            .held()
            .into_iter()
            .filter_map(|item| match item {
                Held::Key(key) => Some(key),
                _ => None,
            })
            .collect()
    }

    pub fn inject_physical(&self, kind: InputKind) {
        match kind {
            InputKind::Scroll { delta } => self.core.wheel(delta),
            InputKind::Motion { dx, dy } => {
                let mut state = self.state.lock().unwrap();
                state.pointer.0 += dx.round() as i32;
                state.pointer.1 += dy.round() as i32;
            }
            _ => {}
        }
        self.inject(InputSource::Physical, kind);
    }

    pub fn inject_synthetic(&self, kind: InputKind) {
        self.inject(InputSource::Synthetic, kind);
    }

    pub fn inject(&self, source: InputSource, kind: InputKind) {
        let _ = self.events.send(InputEvent {
            server_time_ms: None,
            source,
            kind,
            at: Instant::now(),
        });
    }
}

impl Driver for FakeDesktop {
    fn supports_bounded_hold(&self) -> bool {
        true
    }
    fn core(&self) -> &DesktopCore {
        &self.core
    }

    fn monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError> {
        Ok(self.state.lock().unwrap().monitors.clone())
    }

    fn capture(&self, bounds: Rect) -> Result<RgbaImage, DesktopError> {
        let s = self.state.lock().unwrap();
        if bounds == s.desktop {
            return Ok(s.frame.clone());
        }
        let x = bounds.x.abs_diff(s.desktop.x);
        let y = bounds.y.abs_diff(s.desktop.y);
        if !s.monitors.iter().any(|m| m.bounds == bounds) {
            return Err(DesktopError::Backend("capture geometry".into()));
        }
        Ok(image::imageops::crop_imm(&s.frame, x, y, bounds.width, bounds.height).to_image())
    }

    fn preflight_target<'a>(&'a self, target: &'a TargetBinding) -> BoxFuture<'a, CheckResult> {
        Box::pin(async move {
            let state = self.state.lock().unwrap();
            let original = &target.evidence;
            let Some(expected) = &original.foreground else {
                return CheckResult::Unavailable;
            };
            let Some(window) = &state.active_window else {
                return CheckResult::Changed;
            };
            if expected.id != window.id
                || expected.app != window.app
                || original.geometry.map(|g| g.outer_bounds) != window.bounds
            {
                return CheckResult::Changed;
            }
            if original.geometry.is_none() || (target.anchor.is_some() && original.hit.is_none()) {
                return CheckResult::Matched;
            }
            let sample = target.anchor.map(|anchor| viewport::ResolvedPoint {
                anchor,
                region: None,
            });
            target.check(
                crate::surface::SurfaceKind::Native,
                None,
                original,
                sample.as_ref(),
            )
        })
    }

    fn probe_app_exclusion(&self, _: Rect, apps: &[String]) -> AppCoverage {
        let state = self.state.lock().unwrap();
        let Some(visible) = &state.windows else {
            return AppCoverage::Uncertain;
        };
        if visible.iter().any(|w| w.excluded(apps))
            || state
                .active_window
                .as_ref()
                .is_some_and(|w| semantic::app_excluded(apps, || w.app.as_deref()))
        {
            AppCoverage::Excluded
        } else {
            AppCoverage::Covered
        }
    }

    fn active_window(
        &self,
        _: &[String],
    ) -> Result<Option<(WindowInfo, WindowIdentity)>, DesktopError> {
        Ok(self.state.lock().unwrap().active_window.clone().map(|w| {
            let identity = WindowIdentity::from(&w);
            (w, identity)
        }))
    }

    fn hit_test(&self, point: (i32, i32), _: &WindowIdentity) -> Option<WindowIdentity> {
        self.state
            .lock()
            .unwrap()
            .active_window
            .as_ref()
            .filter(|w| w.bounds.is_some_and(|b| b.contains(point.0, point.1)))
            .map(WindowIdentity::from)
    }

    fn pointer(&self) -> Result<Option<(i32, i32, bool, bool)>, DesktopError> {
        let s = self.state.lock().unwrap();
        Ok(Some((s.pointer.0, s.pointer.1, s.buttons[0], s.buttons[1])))
    }

    fn move_to(&self, x: i32, y: i32) -> Result<(), DesktopError> {
        let (old_x, old_y) = std::mem::replace(&mut self.state.lock().unwrap().pointer, (x, y));
        self.inject_synthetic(InputKind::Motion {
            dx: f64::from(x) - f64::from(old_x),
            dy: f64::from(y) - f64::from(old_y),
        });
        Ok(())
    }

    fn button(&self, button: MouseButton, pressed: bool) -> Result<(), DesktopError> {
        match button {
            MouseButton::Left => self.state.lock().unwrap().buttons[0] = pressed,
            MouseButton::Right => self.state.lock().unwrap().buttons[1] = pressed,
            MouseButton::Middle => {}
        }
        self.inject_synthetic(InputKind::Button {
            button,
            pressed,
            on_overlay: false,
        });
        Ok(())
    }

    fn wheel(&self, delta: i32) -> Result<(), DesktopError> {
        self.inject_synthetic(InputKind::Scroll { delta });
        Ok(())
    }

    fn key(&self, key: &str, pressed: bool) -> Result<(), DesktopError> {
        self.inject_synthetic(InputKind::Key {
            key: key.into(),
            pressed,
        });
        Ok(())
    }

    async fn type_text(&self, text: &str, edge: &Action<'_, Self>) -> Result<(), DesktopError> {
        let direct = edge
            .target()
            .is_none()
            .then(|| edge.text_window())
            .transpose()?;
        for ch in text.chars() {
            edge.check()?;
            #[cfg(test)]
            let unit = self.state.lock().unwrap().text_units.pop_front();
            #[cfg(test)]
            if matches!(unit, Some(TextUnit::Drift)) {
                self.set_active_window(None);
            }
            edge.preflight().await?;
            if let Some(expected) = &direct
                && self
                    .active_window(&[])?
                    .is_none_or(|(_, live)| &live != expected)
            {
                return Err(DesktopError::Preflight(
                    crate::control::RefusalCode::StaleTarget,
                ));
            }
            let key = ch.to_string();
            edge.dispatched();
            #[cfg(test)]
            if matches!(unit, Some(TextUnit::ShortWrite)) {
                return Err(DesktopError::Backend("Short text write".into()));
            }
            self.key(&key, true)?;
            self.key(&key, false)?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    async fn text_entry_evidence(&self) -> Result<TextEntryEvidence, DesktopError> {
        let window = self.active_window(&[])?.map(|(_, identity)| identity);
        Ok(TextEntryEvidence::Clear.sampled_in(window))
    }

    fn input_events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        Box::pin(stream::unfold(
            self.events.subscribe(),
            |mut rx| async move {
                match rx.recv().await {
                    Ok(event) => Some((Ok(event), rx)),
                    Err(broadcast::error::RecvError::Closed) => None,
                    Err(e) => Some((Err(DesktopError::Backend(e.to_string())), rx)),
                }
            },
        ))
    }

    fn caps(&self) -> Capabilities {
        Capabilities {
            capture: true,
            capture_exclusion: true,
            input_injection: true,
            physical_input_monitoring: true,
            keyboard_confirmation: false,
            intervention: Some(crate::desktop::InterventionCapability {
                source: crate::desktop::InterventionSource::Fake,
                relinquishment_bound: std::time::Duration::from_millis(50),
            }),
        }
    }

    fn record(&self, primitive: Primitive) {
        self.state.lock().unwrap().recorded.push(primitive);
    }

    async fn list_windows(&self) -> Result<Option<Vec<FocusCandidate>>, DesktopError> {
        Ok(self.state.lock().unwrap().windows.clone())
    }

    async fn focus_window_by_id(&self, id: &str) -> Result<bool, DesktopError> {
        let mut state = self.state.lock().unwrap();
        let Some(windows) = &state.windows else {
            return Ok(false);
        };
        let Some(chosen) = windows.iter().find(|w| w.id.eq_ignore_ascii_case(id)) else {
            return Err(DesktopError::Backend(format!(
                "focus_window failed: unknown window {id}"
            )));
        };
        let bounds = state.desktop;
        state.active_window = Some(WindowInfo {
            id: chosen.id.clone(),
            title: chosen.title.clone(),
            app: chosen.class.clone().or_else(|| chosen.app.clone()),
            editable: None,
            bounds: Some(bounds),
        });
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{HeldGroup, RefusalCode};
    use futures::StreamExt;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    fn pin(d: &FakeDesktop, frame: &Observation) -> TargetBinding {
        let binding = d.binding().reference;
        TargetBinding {
            observation: ObservationRef {
                surface_id: binding.surface_id,
                observation_id: frame.observation_id.try_into().unwrap(),
            },
            evidence: SurfaceEvidence {
                binding,
                topology_revision: 1,
                layout_revision: 1,
                source_revision: d.source_revision(frame.observation_id),
                foreground: d.window_identity(frame),
                geometry: d.window_geometry(frame.observation_id),
                hit: None,
            },
            anchor: None,
        }
    }

    #[tokio::test]
    async fn drift_stops_before_the_next_down_and_preserves_the_prefix() {
        use TextUnit::*;
        for (units, prefix, drift) in [
            (vec![Drift], false, true),
            (vec![Complete, Drift], true, true),
            (vec![ShortWrite], false, false),
            (vec![Complete, ShortWrite], true, false),
        ] {
            let d = FakeDesktop::new();
            let frame = d.observe(Default::default()).await.unwrap();
            let sent = Arc::new(AtomicBool::new(false));
            let mut events = d.events();
            d.state.lock().unwrap().text_units = units.into();
            let error = <dyn DesktopBackend>::with_target(
                pin(&d, &frame),
                Instant::now() + Duration::from_secs(1),
                sent.clone(),
                d.apply(
                    frame.observation_id,
                    Primitive::Text("😀bc".into()),
                    Default::default(),
                ),
            )
            .await
            .unwrap_err();
            if drift {
                assert!(matches!(
                    error,
                    DesktopError::Preflight(RefusalCode::StaleTarget)
                ));
            } else {
                assert!(matches!(error, DesktopError::Backend(_)));
            }
            assert_eq!(sent.load(Ordering::Relaxed), prefix || !drift);
            if prefix {
                for down in [true, false] {
                    assert!(matches!(events.next().await.unwrap().unwrap().kind,
                        InputKind::Key { key, pressed } if key == "😀" && pressed == down));
                }
            }
            assert!(futures::poll!(events.next()).is_pending());
            assert!(d.recorded().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_between_units_leaves_a_complete_pair() {
        let d = FakeDesktop::new();
        let frame = d.observe(Default::default()).await.unwrap();
        let sent = Arc::new(AtomicBool::new(false));
        let mut events = d.events();
        let mut typing = Box::pin(<dyn DesktopBackend>::with_target(
            pin(&d, &frame),
            Instant::now() + Duration::from_millis(1),
            sent.clone(),
            d.apply(
                frame.observation_id,
                Primitive::Text("ab".into()),
                Default::default(),
            ),
        ));
        assert!(futures::poll!(&mut typing).is_pending());
        assert!(sent.load(Ordering::Relaxed));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(matches!(typing.await, Err(DesktopError::Cancelled)));
        for down in [true, false] {
            assert!(matches!(events.next().await.unwrap().unwrap().kind,
                InputKind::Key { key, pressed } if key == "a" && pressed == down));
        }
        assert!(futures::poll!(events.next()).is_pending());
    }

    #[tokio::test]
    async fn refused_button_hold_leaves_the_pointer_in_place() {
        let d = FakeDesktop::new();
        let frame = d.observe(Default::default()).await.unwrap();
        let mut target = pin(&d, &frame);
        target.anchor = Some((50, 60));
        let group = HeldGroup::Button {
            button: MouseButton::Left,
            anchor: NormPoint::from_pixel(frame.bounds, 50, 60).unwrap(),
        };
        d.set_active_window(None);
        assert!(matches!(
            d.press_group(group, target, Default::default()).await,
            Err(DesktopError::Preflight(RefusalCode::StaleTarget))
        ));
        assert_eq!(d.pointer().unwrap(), Some((0, 0, false, false)));
    }
}

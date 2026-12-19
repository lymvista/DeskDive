//! One in-flight operation. Only the owner polls this future, so cancellation
//! never leaves a detached task able to inject input into a later generation.
use std::future::Future;
use tokio_util::sync::CancellationToken;

use crate::{
    desktop::Primitive,
    models::{Check, Ctx, Decider, Motor, MotorGoal, OsPredicate, Verify, motor::telemetry},
};

use super::owner::session::Location;
use super::*;

pub(super) struct Work {
    pub ctx: Ctx,
    pub pacing: ActionPacing,
    pub desktop: Arc<dyn DesktopBackend>,
    pub verify: Arc<dyn Verify>,
    pub motor: Arc<dyn Motor>,
    pub decider: Arc<dyn Decider>,
    pub decider_calls_saved: u64,
    pub continuous: bool,
    pub marker: Option<OverlayShape>,
    pub location: Option<Location>,
    pub overlay: Arc<dyn Overlay>,
    pub capture_request: CaptureRequest,
    /// Client captures return to their own slot and never become Brain feedback.
    pub client_frame: bool,
    pub last: Option<Observation>,
}

// A sequence of inconclusive tool results must not drive an unbounded
// re-plan / re-apply loop, even if the model varies its proposed coordinates.
#[derive(Default)]
pub(super) struct VerifyBudget {
    misses: u8,
}

impl VerifyBudget {
    pub fn exhausted(&mut self, result: &Result<ResultMsg, ControlError>) -> bool {
        match result {
            Ok(ResultMsg::Verified(Evidence {
                verdict: Verdict::Confirmed { .. },
                ..
            })) => self.misses = 0,
            Ok(ResultMsg::Verified(_) | ResultMsg::AppliedUnverified { .. }) => self.misses += 1,
            _ => return false,
        }
        self.misses >= 3
    }
}

impl Work {
    // A short advisory call may expire independently of the enclosing action.
    pub(super) async fn decide<T>(
        &self,
        start: impl FnOnce(&dyn Decider, Ctx) -> crate::models::decider::Decision<T>,
    ) -> Result<T, ModelError> {
        let deadline = self
            .ctx
            .deadline
            .min(Instant::now() + Duration::from_millis(2500));
        let token = self.ctx.cancellation_token.child_token();
        let _cancel = token.clone().drop_guard();
        let ctx = Ctx {
            deadline,
            cancellation_token: token,
            ..self.ctx.clone()
        };
        tokio::select! {
            biased;
            _ = self.ctx.cancellation_token.cancelled() => Err(ModelError::Cancelled),
            _ = tokio::time::sleep_until(deadline) => Err(ModelError::DeadlineExceeded),
            result = start(self.decider.as_ref(), ctx) => result,
        }
    }

    pub async fn wait<T, E: Into<ControlError>>(
        &self,
        future: impl Future<Output = Result<T, E>>,
    ) -> Result<T, ControlError> {
        tokio::select! {
            biased;
            _ = self.ctx.cancellation_token.cancelled() => Err(ModelError::Cancelled.into()),
            _ = tokio::time::sleep_until(self.ctx.deadline) => {
                self.ctx.cancellation_token.cancel();
                Err(ModelError::DeadlineExceeded.into())
            }
            result = future => result.map_err(Into::into),
        }
    }

    pub(super) async fn capture_raw(
        &self,
        request: CaptureRequest,
        stop: Option<&CancellationToken>,
    ) -> Result<Observation, ControlError> {
        if stop.is_some_and(CancellationToken::is_cancelled)
            || self.ctx.cancellation_token.is_cancelled()
        {
            return Err(ModelError::Cancelled.into());
        }
        if Instant::now() >= self.ctx.deadline {
            self.ctx.cancellation_token.cancel();
            return Err(ModelError::DeadlineExceeded.into());
        }
        let observe = async {
            self.wait(self.overlay.hide_for_capture()).await?;
            self.wait(self.desktop.observe(request)).await
        };
        let result = match stop {
            Some(local) => tokio::select! {
                biased;
                _ = local.cancelled() => Err(ModelError::Cancelled.into()),
                frame = observe => frame,
            },
            None => observe.await,
        };
        // Local playback completion must drain restoration without cancelling the command.
        let restored = self.overlay.restore_after_capture().await;
        match result {
            Ok(observation) => {
                restored?;
                Ok(observation)
            }
            Err(ControlError::Model(ModelError::Cancelled))
                if stop.is_some_and(CancellationToken::is_cancelled)
                    && !self.ctx.cancellation_token.is_cancelled() =>
            {
                restored?;
                Err(ModelError::Cancelled.into())
            }
            Err(err) => Err(err),
        }
    }

    pub async fn release_all(&self) -> Result<(), ControlError> {
        let started = Instant::now();
        let result = self.desktop.release_all_inputs().await;
        telemetry::record_release(started.elapsed());
        Ok(result?)
    }

    pub async fn capture(&mut self, request: CaptureRequest) -> Result<Observation, ControlError> {
        let observation = self.capture_scoped(request.clone()).await?;
        // Keep the caller's request: an automatic scope must not pin later turns
        // to the monitor that happened to be active for this one.
        self.capture_request = request;
        self.last = Some(observation.clone());
        Ok(observation)
    }

    async fn capture_scoped(&self, request: CaptureRequest) -> Result<Observation, ControlError> {
        let observation = self.capture_raw(request.clone(), None).await?;
        let Some(scoped) = scoped_request(&observation, &request) else {
            return Ok(observation);
        };
        self.capture_raw(scoped, None).await
    }

    pub async fn before(&mut self) -> Result<Observation, ControlError> {
        match &self.last {
            Some(value) => Ok(value.clone()),
            None => self.capture(self.capture_request.clone()).await,
        }
    }

    // A failed refresh after an input cannot leave its original frame current.
    pub async fn after(&mut self, receipt: Receipt) -> Result<Observation, ResultMsg> {
        self.last = None;
        self.capture(self.capture_request.clone())
            .await
            .map_err(|err| ResultMsg::AppliedUnverified {
                receipt,
                reason: format!("Action executed. Capture failed: {err}"),
            })
    }

    pub(super) async fn apply_now(
        &self,
        id: u64,
        primitive: Primitive,
    ) -> Result<Receipt, ControlError> {
        if self.ctx.cancellation_token.is_cancelled() {
            return Err(DesktopError::Cancelled.into());
        }
        if self
            .ctx
            .execution_mode
            .is_stricter_than(ExecutionMode::StepConfirm)
        {
            return Err(ControlError::InvalidRequest(
                "Desktop input disabled".into(),
            ));
        }
        self.wait(self.desktop.apply_paced(
            id,
            primitive,
            self.pacing,
            self.ctx.cancellation_token.clone(),
        ))
        .await
    }

    pub(super) fn record_pointer(
        &mut self,
        frame: &Observation,
        from: Option<NormPoint>,
        to: NormPoint,
    ) -> Result<(), DesktopError> {
        self.location = Some(Location::new(
            frame,
            from.map(|point| point.to_pixel(frame.bounds)).transpose()?,
            to.to_pixel(frame.bounds)?,
        )?);
        Ok(())
    }

    pub async fn apply(
        &mut self,
        frame: &Observation,
        primitive: Primitive,
    ) -> Result<Receipt, ControlError> {
        match primitive {
            Primitive::Move { point }
            | Primitive::Click { point, .. }
            | Primitive::Scroll { target: point, .. } => self.record_pointer(frame, None, point)?,
            Primitive::Drag { from, to, .. } => self.record_pointer(frame, Some(from), to)?,
            _ => {}
        }
        // Even a backend returning immediately must give pending takeover events
        // a chance to preempt the next primitive in a burst.
        tokio::task::yield_now().await;
        self.apply_now(frame.observation_id, primitive).await
    }

    pub(super) async fn resolve(
        &self,
        update: &Update,
        frame: &Observation,
        source: Rect,
    ) -> Result<ResolvedAction, ControlError> {
        let step = match update {
            Update::Ready(Action::Move { target }) => {
                ResolvedStep::Move(self.locate(frame, source, target).await?)
            }
            Update::Ready(Action::Click {
                target,
                button,
                count,
            }) => ResolvedStep::Click {
                target: self.locate(frame, source, target).await?,
                button: *button,
                count: *count,
            },
            Update::Ready(Action::Scroll { target, delta }) => ResolvedStep::Scroll {
                target: self.locate(frame, source, target).await?,
                delta: *delta,
            },
            Update::Ready(Action::Drag { from, to }) => ResolvedStep::Drag {
                from: self.locate(frame, source, from).await?,
                to: self.locate(frame, source, to).await?,
            },
            Update::Ready(Action::Key { chord }) => ResolvedStep::Key {
                chord: chord.clone(),
            },
            Update::Ready(Action::Text(text)) => ResolvedStep::Text(text.clone()),
            Update::SemanticAction { intent, target, .. } => {
                match intent.to_ascii_lowercase().as_str() {
                    "open_url" => ResolvedStep::OpenUrl(target.clone()),
                    "launch_app" => ResolvedStep::LaunchApp(target.clone()),
                    "focus_window" => ResolvedStep::FocusWindow(target.clone()),
                    "clipboard_paste" if target.is_empty() => ResolvedStep::Key {
                        chord: self.desktop.paste_chord(),
                    },
                    "clipboard_paste" => ResolvedStep::Text(target.clone()),
                    name if name == "click" || gate::destructive(name) => ResolvedStep::Click {
                        target: self
                            .locate(frame, source, &Target::Query(target.clone()))
                            .await?,
                        button: MouseButton::Left,
                        count: 1,
                    },
                    _ => {
                        return Err(ControlError::InvalidRequest(
                            "Unsupported semantic action".into(),
                        ));
                    }
                }
            }
            Update::Block(_) => {
                return Err(ControlError::InvalidRequest(
                    "Action block resolution pending scheduler integration".into(),
                ));
            }
            _ => {
                return Err(ControlError::InvalidRequest(
                    "Unsupported desktop action".into(),
                ));
            }
        };
        Ok(ResolvedAction {
            observation_id: frame.observation_id,
            bounds: frame.bounds,
            step,
        })
    }

    async fn drive_fresh(
        &mut self,
        before: &mut Observation,
        goal: MotorGoal,
        pin: Option<&ResolvedAction>,
    ) -> Result<Result<(Receipt, Option<Rect>), String>, ControlError> {
        if self.continuous
            && motion::needs_continuous_samples(&goal)
            && before.captured_at.elapsed() >= motion::FRAME_PERIOD
        {
            let fresh = self.capture(self.capture_request.clone()).await?;
            if pin.is_some()
                && let Gate::Block(reason) = gate::recheck(before, &fresh)
            {
                return Ok(Err(reason));
            }
            *before = fresh;
        }
        if let Some(pin) = pin {
            let point = |(x, y)| NormPoint::from_pixel(before.bounds, x, y);
            let primitive = match pin.step {
                ResolvedStep::Move(target) => Primitive::Move {
                    point: point(target.point)?,
                },
                ResolvedStep::Click {
                    target,
                    button,
                    count,
                } => Primitive::Click {
                    point: point(target.point)?,
                    button,
                    count,
                },
                ResolvedStep::Scroll { target, delta } => Primitive::Scroll {
                    target: point(target.point)?,
                    delta,
                },
                ResolvedStep::Drag { from, to } => Primitive::Drag {
                    from: point(from.point)?,
                    to: point(to.point)?,
                    button: MouseButton::Left,
                },
                _ => return Ok(Err("Missing reviewed coordinates".into())),
            };
            let roi = match pin.step {
                ResolvedStep::Click { target, .. } | ResolvedStep::Scroll { target, .. } => {
                    motion::target_roi(before.bounds, target, None)
                }
                ResolvedStep::Drag { from, to } => {
                    motion::target_roi(before.bounds, from, Some(to))
                }
                _ => None,
            };
            let receipt = self.apply(before, primitive).await?;
            return Ok(Ok((receipt, roi)));
        }
        self.drive(before, goal).await.map(Ok)
    }

    pub async fn execute(
        &mut self,
        update: Update,
        instant: bool,
        pin: Option<&ResolvedAction>,
    ) -> Result<ResultMsg, ControlError> {
        telemetry::scope_motion(self.execute_inner(update, instant, pin)).await
    }

    async fn execute_inner(
        &mut self,
        update: Update,
        instant: bool,
        pin: Option<&ResolvedAction>,
    ) -> Result<ResultMsg, ControlError> {
        if self.ctx.cancellation_token.is_cancelled() {
            return Err(ModelError::Cancelled.into());
        }
        if let Update::Ready(Action::Wait(delay)) = update {
            let started_at = Instant::now();
            let until = started_at
                .checked_add(delay)
                .ok_or_else(|| ControlError::InvalidRequest("Invalid wait".into()))?;
            self.wait(async {
                tokio::time::sleep_until(until).await;
                Ok::<_, ModelError>(())
            })
            .await?;
            let observation_id = self
                .last
                .as_ref()
                .map(|o| o.observation_id)
                .unwrap_or_default();
            return Ok(executed(
                Receipt {
                    observation_id,
                    started_at,
                    completed_at: Instant::now(),
                },
                None,
            ));
        }
        if matches!(update, Update::Ready(Action::Inspect { target: None })) {
            let started_at = Instant::now();
            let observation_id = self
                .capture(self.capture_request.clone())
                .await?
                .observation_id;
            return Ok(executed(
                Receipt {
                    observation_id,
                    started_at,
                    completed_at: Instant::now(),
                },
                None,
            ));
        }
        if gate::acts_on_desktop(&update) {
            let permitted = if pin.is_some() {
                ExecutionMode::StepConfirm
            } else {
                ExecutionMode::Standard
            };
            if self.ctx.execution_mode.is_stricter_than(permitted) {
                return Ok(ResultMsg::Failed(
                    "Desktop input not authorized in this mode".into(),
                ));
            }
        }
        let mut before = if instant && matches!(update, Update::Ready(Action::Key { .. })) {
            let fresh = if pin.is_some() {
                self.before().await?
            } else {
                self.capture(self.capture_request.clone()).await?
            };
            if !instant::is_browser(fresh.active_window.as_ref()) {
                return Ok(ResultMsg::Failed(
                    "Focused window is no longer a browser".into(),
                ));
            }
            fresh
        } else {
            self.before().await?
        };
        let id = before.observation_id;
        let started_at = Instant::now();
        let mut predicate = None;
        let mut grounded = false;
        let mut effect = String::new();
        let (receipt, target_roi) = match update {
            Update::SemanticAction {
                intent,
                target,
                expected_effect,
            } => {
                effect = expected_effect;
                match intent.to_ascii_lowercase().as_str() {
                    "clipboard_paste" => {
                        let primitive = if target.is_empty() {
                            Primitive::Key {
                                chord: self.desktop.paste_chord(),
                            }
                        } else {
                            Primitive::Text(target)
                        };
                        (self.apply(&before, primitive).await?, None)
                    }
                    "focus_window" if native::focused(&before, &target) => {
                        return Ok(ResultMsg::Verified(Evidence {
                            observation_id: id,
                            verdict: Verdict::Confirmed {
                                reason: "Window already focused".into(),
                            },
                            elapsed: started_at.elapsed(),
                        }));
                    }
                    name @ ("open_url" | "launch_app" | "focus_window") => {
                        self.wait(native::launch(name, &target)).await?;
                        if name == "focus_window" {
                            predicate = Some(OsPredicate::WindowTitleContains(target));
                        }
                        let receipt = Receipt {
                            observation_id: id,
                            started_at,
                            completed_at: Instant::now(),
                        };
                        (receipt, None)
                    }
                    name if name == "click" || gate::destructive(name) => {
                        let query = if target.trim().is_empty() {
                            intent
                        } else {
                            target
                        };
                        let goal = motion::goal(Action::Click {
                            target: Target::Query(query),
                            button: MouseButton::Left,
                            count: 1,
                        })?;
                        grounded = true;
                        match self.drive_fresh(&mut before, goal, pin).await? {
                            Ok(result) => result,
                            Err(reason) => return Ok(ResultMsg::Failed(reason)),
                        }
                    }
                    _ => return Ok(ResultMsg::Failed("Unsupported semantic action".into())),
                }
            }
            Update::Ready(Action::Key { chord }) => {
                (self.apply(&before, Primitive::Key { chord }).await?, None)
            }
            Update::Ready(Action::Text(text)) => {
                (self.apply(&before, Primitive::Text(text)).await?, None)
            }
            Update::Ready(Action::Scroll {
                target: Target::Point(target),
                delta,
            }) if instant && pin.is_none() => (
                self.apply(&before, Primitive::Scroll { target, delta })
                    .await?,
                None,
            ),
            Update::Ready(action) => {
                effect = match &action {
                    Action::Click { .. } => "The requested target was clicked.",
                    Action::Drag { .. } => "The item moved to its destination.",
                    Action::Scroll { .. } => "The target scrolled.",
                    _ => "",
                }
                .into();
                grounded = true;
                match self
                    .drive_fresh(&mut before, motion::goal(action)?, pin)
                    .await?
                {
                    Ok(result) => result,
                    Err(reason) => return Ok(ResultMsg::Failed(reason)),
                }
            }
            Update::Block(_) => {
                return Ok(ResultMsg::Failed(
                    "Action block execution pending scheduler integration".into(),
                ));
            }
            _ => return Ok(ResultMsg::Failed("Unsupported action".into())),
        };
        if instant || effect.is_empty() {
            let grounding =
                grounded.then(|| receipt.started_at.saturating_duration_since(started_at));
            return Ok(executed(receipt, grounding));
        }
        let after = match self.after(receipt).await {
            Ok(frame) => frame,
            Err(failure) => return Ok(failure),
        };
        let observation_id = after.observation_id;
        let check = Check {
            target_roi,
            before,
            after,
            expected_effect: effect,
            predicate,
            stop_condition: None,
        };
        let verdict = if let Some(OsPredicate::WindowTitleContains(target)) = &check.predicate
            && native::focused(&check.after, target)
        {
            Verdict::Confirmed {
                reason: "Window focused".into(),
            }
        } else {
            match self.wait(self.verify.assess(self.ctx.clone(), check)).await {
                Ok(verdict) => verdict,
                Err(error) => {
                    return Ok(ResultMsg::AppliedUnverified {
                        receipt,
                        reason: format!("Action executed. Verification failed: {error}"),
                    });
                }
            }
        };
        Ok(ResultMsg::Verified(Evidence {
            observation_id,
            verdict,
            elapsed: started_at.elapsed(),
        }))
    }
}

pub(super) fn executed(receipt: Receipt, grounding: Option<Duration>) -> ResultMsg {
    ResultMsg::Executed {
        timings: Timings {
            queued: Duration::ZERO,
            grounding,
            execution: receipt.completed_at.duration_since(receipt.started_at),
        },
        receipt,
    }
}

/// Longest edge handed to the planner and the motor. Both downscale further on
/// their own, so this only has to keep a single window legible.
const CAPTURE_LIMIT: (u32, u32) = (1280, 720);

/// Scope an unscoped capture to the display the user is working on.
///
/// A virtual-desktop frame squeezes each window's controls down to a few
/// pixels, which the planner and the motor cannot ground. Scope only when there
/// is more than one monitor, keep an explicit monitor request, and preserve an
/// explicit size. The caller's request stays untouched so later turns can pick
/// a different active monitor.
fn scoped_request(observation: &Observation, request: &CaptureRequest) -> Option<CaptureRequest> {
    if request.monitor_id.is_some() || observation.monitors.len() <= 1 {
        return None;
    }
    let focus = observation
        .active_window
        .as_ref()
        .and_then(|window| window.bounds)
        .and_then(|rect| {
            let x = rect.x + (rect.width / 2) as i32;
            let y = rect.y + (rect.height / 2) as i32;
            observation
                .monitors
                .iter()
                .find(|monitor| monitor.bounds.contains(x, y))
        })
        .or_else(|| observation.monitors.iter().find(|monitor| monitor.primary))
        .or_else(|| observation.monitors.first())?;
    Some(CaptureRequest {
        monitor_id: Some(focus.id.clone()),
        max_size: request.max_size.or(Some(CAPTURE_LIMIT)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{MonitorInfo, WindowInfo};
    use image::RgbaImage;

    fn monitor(id: &str, x: i32, width: u32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            id: id.into(),
            bounds: Rect {
                x,
                y: 0,
                width,
                height: 1080,
            },
            scale_factor: 1.0,
            primary,
        }
    }

    fn window(x: i32, y: i32, width: u32, height: u32) -> WindowInfo {
        WindowInfo {
            id: "window".into(),
            title: "window".into(),
            app: None,
            bounds: Some(Rect {
                x,
                y,
                width,
                height,
            }),
        }
    }

    fn observation(monitors: Vec<MonitorInfo>, active_window: Option<WindowInfo>) -> Observation {
        Observation {
            observation_id: 1,
            captured_at: Instant::now(),
            bounds: Rect {
                x: -1920,
                y: 0,
                width: 3840,
                height: 1080,
            },
            frame: Arc::new(RgbaImage::new(1, 1)),
            monitors,
            active_window,
            pointer: None,
        }
    }

    #[test]
    fn single_monitor_is_left_unscoped() {
        let observation = observation(vec![monitor("only", 0, 1920, true)], None);
        assert_eq!(
            scoped_request(&observation, &CaptureRequest::default()),
            None
        );
    }

    #[test]
    fn active_window_scopes_to_its_monitor() {
        let observation = observation(
            vec![
                monitor("left", 0, 1920, true),
                monitor("right", 1920, 1920, false),
            ],
            Some(window(2100, 100, 400, 300)),
        );
        assert_eq!(
            scoped_request(&observation, &CaptureRequest::default()),
            Some(CaptureRequest {
                monitor_id: Some("right".into()),
                max_size: Some(CAPTURE_LIMIT),
            })
        );
    }

    #[test]
    fn negative_origin_active_window_scopes_to_its_monitor() {
        let observation = observation(
            vec![
                monitor("left", -1920, 1920, false),
                monitor("primary", 0, 1920, true),
            ],
            Some(window(-1800, 100, 400, 300)),
        );
        assert_eq!(
            scoped_request(&observation, &CaptureRequest::default())
                .and_then(|request| request.monitor_id),
            Some("left".into())
        );
    }

    #[test]
    fn no_active_window_falls_back_to_primary() {
        let observation = observation(
            vec![
                monitor("right", 1920, 1920, false),
                monitor("primary", 0, 1920, true),
            ],
            None,
        );
        assert_eq!(
            scoped_request(&observation, &CaptureRequest::default())
                .and_then(|request| request.monitor_id),
            Some("primary".into())
        );
    }

    #[test]
    fn explicit_monitor_is_not_rescoped() {
        let observation = observation(
            vec![
                monitor("left", 0, 1920, true),
                monitor("right", 1920, 1920, false),
            ],
            Some(window(2100, 100, 400, 300)),
        );
        let request = CaptureRequest {
            monitor_id: Some("left".into()),
            max_size: None,
        };
        assert_eq!(scoped_request(&observation, &request), None);
    }

    #[test]
    fn explicit_size_is_preserved() {
        let observation = observation(
            vec![
                monitor("left", 0, 1920, true),
                monitor("right", 1920, 1920, false),
            ],
            Some(window(2100, 100, 400, 300)),
        );
        let request = CaptureRequest {
            monitor_id: None,
            max_size: Some((800, 600)),
        };
        assert_eq!(
            scoped_request(&observation, &request).and_then(|request| request.max_size),
            Some((800, 600))
        );
    }
}

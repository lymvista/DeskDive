use deskdive_core::{
    CaptureOutcome, CaptureRequest, DesktopInput, DesktopPerception, InputOutcome, Observation,
    Owner, OwnerCommand, OwnerEvent, PixelRect, SemanticAction, SemanticsOutcome, SemanticsRequest,
    intersect_roi,
};
use std::sync::Arc;

/// Imported sessions have no live ports, even when a display is available.
#[derive(Clone)]
pub enum Desktop {
    Live {
        input: Arc<dyn DesktopInput>,
        perception: Arc<dyn DesktopPerception>,
    },
    Imported(Arc<Observation>),
}

impl Desktop {
    pub fn execute_semantic(&self, action: &SemanticAction) -> InputOutcome {
        match self {
            Self::Live { input, .. } => input.execute_semantic(action),
            Self::Imported(_) if !action.valid_target() => InputOutcome::Rejected {
                reason: "invalid semantic action target".into(),
            },
            Self::Imported(_) => InputOutcome::Uncertain {
                reason: "imported fixture cannot execute or verify native semantic action".into(),
            },
        }
    }

    pub fn input(&self) -> Option<&Arc<dyn DesktopInput>> {
        match self {
            Self::Live { input, .. } => Some(input),
            Self::Imported(_) => None,
        }
    }
}

impl DesktopPerception for Desktop {
    fn capture(&self, req: CaptureRequest) -> CaptureOutcome {
        match self {
            Self::Live { perception, .. } => perception.capture(req),
            Self::Imported(original) => {
                let mut obs = (**original).clone();
                if let Some(monitor) = req.monitor_id {
                    obs.transform.monitor_id = monitor;
                }
                if let Some(roi) = req.roi {
                    let bounds = PixelRect {
                        x: obs.transform.virtual_x,
                        y: obs.transform.virtual_y,
                        width: obs.transform.width,
                        height: obs.transform.height,
                    };
                    let Some(clipped) = intersect_roi(bounds, roi) else {
                        return CaptureOutcome::Failed {
                            reason: "requested ROI lies outside observation bounds".into(),
                        };
                    };
                    if clipped != bounds || obs.roi.is_some_and(|original| original != clipped) {
                        obs.encoded = None;
                    }
                    obs.roi = Some(clipped);
                }
                if !req.include_image {
                    obs.encoded = None;
                }
                CaptureOutcome::Ok(obs)
            }
        }
    }

    fn semantics(&self, req: SemanticsRequest) -> SemanticsOutcome {
        match self {
            Self::Live { perception, .. } => perception.semantics(req),
            Self::Imported(obs) => SemanticsOutcome {
                sampled_mono_us: obs.acquired.mono_us,
                active_window: obs.active_window.clone(),
                nodes: Vec::new(),
                partial: true,
                error: None,
            },
        }
    }

    fn release_resources(&self) {
        if let Self::Live { perception, .. } = self {
            perception.release_resources();
        }
    }
}

/// Acquire outside the Owner lock. The Owner needs the original title to classify
/// private windows, while callers may only receive the masked projection.
pub fn capture_for_owner(
    owner: &mut Owner,
    mut outcome: CaptureOutcome,
) -> (CaptureOutcome, Vec<OwnerCommand>) {
    let event = match &mut outcome {
        CaptureOutcome::Ok(obs) => {
            if let Some(prev) = owner.timeline.latest_observation() {
                obs.id = obs.id.max(prev.id.saturating_add(1));
            }
            let observation = obs.clone();
            owner.boundaries.mask_observation(obs);
            OwnerEvent::ObservationArrived {
                observation,
                target_invalidated: false,
            }
        }
        CaptureOutcome::Failed { reason } => OwnerEvent::CaptureFailed {
            reason: reason.clone(),
        },
        CaptureOutcome::Unchanged { .. } => OwnerEvent::CaptureFailed {
            reason: "no fresh frame".into(),
        },
    };
    (outcome, owner.handle(event))
}

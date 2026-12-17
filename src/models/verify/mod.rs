//! Verification only submits visual evidence when the selected policy requires it.

use std::sync::Arc;

use futures::future::BoxFuture;
use xxhash_rust::xxh3::Xxh3;

use super::{
    Check, Ctx, ModelError, OsPredicate, ProfileConfig, Verdict, Verify,
    motor::{cancellable, vision},
};
use crate::desktop::{NormPoint, Observation, Rect};

mod visual;
use visual::{Policy, Visual};

/// Use `os_then_vlx` to ask SystemOne only when local evidence is inconclusive.
/// The `systemone` profile sends every check to the worker.
pub fn build(
    profile: &ProfileConfig,
    api_key: Option<&str>,
) -> Result<Arc<dyn Verify>, ModelError> {
    policy(profile, api_key, None)
}

/// When no typed predicate is supplied, test for a change inside this
/// rectangle in virtual desktop pixels. Unrelated pixel changes are ignored.
pub fn build_with_roi(
    profile: &ProfileConfig,
    api_key: Option<&str>,
    roi: Rect,
) -> Result<Arc<dyn Verify>, ModelError> {
    policy(profile, api_key, Some(roi))
}

fn policy(
    profile: &ProfileConfig,
    api_key: Option<&str>,
    roi: Option<Rect>,
) -> Result<Arc<dyn Verify>, ModelError> {
    match profile.adapter.as_str() {
        "os" => Ok(Arc::new(Os(roi))),
        "systemone" | "os_then_vlx" => {
            let endpoint = profile.endpoint_url()?;
            Ok(Arc::new(Visual {
                http: vision::Http::new(endpoint, "systemone", profile.model.clone(), api_key)?,
                policy: if profile.adapter == "os_then_vlx" {
                    Policy::OsThenVlx
                } else {
                    Policy::SystemOne
                },
                roi,
            }))
        }
        "cloud-verify" => Ok(Arc::new(Visual {
            http: vision::Http::chat(profile, api_key)?,
            policy: Policy::Cloud,
            roi,
        })),
        other => Err(ModelError::Config(format!(
            "Unknown verifier adapter: {other}"
        ))),
    }
}

pub(crate) struct Os(pub Option<Rect>);

impl Verify for Os {
    fn assess(&self, ctx: Ctx, check: Check) -> BoxFuture<'static, Result<Verdict, ModelError>> {
        let roi = self.0;
        Box::pin(async move { cancellable(&ctx, async { Ok(evaluate(&check, roi)) }).await })
    }
}

fn verdict(matches: bool, yes: &str, no: &str) -> Verdict {
    if matches {
        Verdict::Confirmed { reason: yes.into() }
    } else {
        Verdict::Contradicted { reason: no.into() }
    }
}

fn unknown() -> Verdict {
    Verdict::Uncertain {
        reason: "Insufficient local evidence".into(),
    }
}

fn evaluate(check: &Check, roi: Option<Rect>) -> Verdict {
    match &check.predicate {
        Some(OsPredicate::WindowTitleContains(needle)) => {
            let Some(window) = &check.after.active_window else {
                return unknown();
            };
            if window.title.is_empty() || needle.trim().is_empty() {
                return unknown();
            }
            verdict(
                window.title.to_lowercase().contains(&needle.to_lowercase()),
                "Window title matches",
                "Window title does not match",
            )
        }
        Some(OsPredicate::FocusChanged) => {
            let (Some(before), Some(after)) =
                (&check.before.active_window, &check.after.active_window)
            else {
                return unknown();
            };
            let window =
                (!before.id.is_empty() && !after.id.is_empty()).then(|| before.id != after.id);
            let app = before
                .app
                .as_ref()
                .zip(after.app.as_ref())
                .map(|(a, b)| a != b);
            if window.is_none() && app.is_none() {
                return unknown();
            }
            verdict(
                window == Some(true) || app == Some(true),
                "Focus changed",
                "Focus did not change",
            )
        }
        Some(OsPredicate::ClipboardMatches {
            expected_digest,
            actual_digest,
        }) => verdict(
            expected_digest == actual_digest,
            "Clipboard matches",
            "Clipboard does not match",
        ),
        // An explicitly configured region keeps its exact comparison. A
        // derived click region is only a local gate: a meaningful change
        // confirms, anything else stays uncertain for visual verification.
        None => match roi {
            Some(roi) => pixel_change(check, roi),
            None => check
                .roi
                .map_or_else(unknown, |roi| local_pixel_change(check, roi)),
        },
    }
}

/// Half-width, in virtual desktop pixels, of the region derived around a
/// pointer target when no predicate or configured region applies.
const CLICK_ROI_HALF: i32 = 64;
/// Per-channel differences at or below this are treated as flicker or
/// subtle animation rather than a UI transition.
const CHANNEL_TOLERANCE: u8 = 16;

/// Derive a small region around a normalized pointer target, clamped to the
/// captured bounds so it always lies inside the observation.
pub fn click_roi(bounds: Rect, point: NormPoint) -> Option<Rect> {
    if bounds.width == 0 || bounds.height == 0 || !point.x.is_finite() || !point.y.is_finite() {
        return None;
    }
    // Clamp into range first so to_pixel accepts the point, then reuse its
    // rounding so the region centers on exactly the pixel geometry.rs
    // would click, including on negative multi-monitor origins.
    let clamped = NormPoint {
        x: point.x.clamp(0.0, 1.0),
        y: point.y.clamp(0.0, 1.0),
    };
    let (center_x, center_y) = clamped.to_pixel(bounds).ok()?;
    let axis = |origin: i32, size: u32, center: i32| {
        let width = (CLICK_ROI_HALF * 2).min(size as i32) as u32;
        let start = (center - CLICK_ROI_HALF).clamp(origin, origin + size as i32 - width as i32);
        (start, width)
    };
    let (x, width) = axis(bounds.x, bounds.width, center_x);
    let (y, height) = axis(bounds.y, bounds.height, center_y);
    Some(Rect {
        x,
        y,
        width,
        height,
    })
}

/// Flicker-tolerant change gate for a derived click region. A blinking
/// cursor or a subtle animation changes few pixels (or changes them only
/// slightly) and must not confirm the effect on its own, so confirmation
/// needs more than 1% of the region's pixels to change meaningfully.
/// Anything less is uncertain, never contradicted: the effect may have
/// happened outside the region, and visual verification should decide.
fn local_pixel_change(check: &Check, roi: Rect) -> Verdict {
    let (before, after) = (&check.before, &check.after);
    if before.bounds != after.bounds || before.frame.dimensions() != after.frame.dimensions() {
        return unknown();
    }
    let Some((x, y, w, h)) = vision::frame_roi(before, roi) else {
        return unknown();
    };
    let stride = before.frame.width() as usize * 4;
    let mut changed = 0u64;
    for row in y..y + h {
        let offset = row as usize * stride + x as usize * 4;
        let before_row = &before.frame.as_raw()[offset..offset + w as usize * 4];
        let after_row = &after.frame.as_raw()[offset..offset + w as usize * 4];
        for (b, a) in before_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after_row.as_chunks::<4>().0)
        {
            if b[..3]
                .iter()
                .zip(&a[..3])
                .any(|(b, a)| b.abs_diff(*a) > CHANNEL_TOLERANCE)
            {
                changed += 1;
            }
        }
    }
    let total = u64::from(w) * u64::from(h);
    if changed * 100 > total {
        Verdict::Confirmed {
            reason: "Click region changed".into(),
        }
    } else {
        unknown()
    }
}

fn pixel_change(check: &Check, roi: Rect) -> Verdict {
    let (before, after) = (&check.before, &check.after);
    if before.bounds != after.bounds || before.frame.dimensions() != after.frame.dimensions() {
        return unknown();
    }
    let Some((x, y, w, h)) = vision::frame_roi(before, roi) else {
        return unknown();
    };
    let digest = |obs: &Observation| {
        let mut hash = Xxh3::new();
        let stride = obs.frame.width() as usize * 4;
        for row in y..y + h {
            let offset = row as usize * stride + x as usize * 4;
            hash.update(&obs.frame.as_raw()[offset..offset + w as usize * 4]);
        }
        hash.digest()
    };
    verdict(
        digest(before) != digest(after),
        "Region changed",
        "Region did not change",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_modes_build_offline_and_a_cloud_verifier_needs_a_destination() {
        for adapter in ["os", "os_then_vlx", "systemone"] {
            let profile = toml::from_str(&format!("adapter='{adapter}'")).unwrap();
            assert!(build(&profile, None).is_ok());
        }
        let profile = toml::from_str("adapter='cloud-verify'").unwrap();
        assert!(matches!(build(&profile, None), Err(ModelError::Config(_))));
    }
}

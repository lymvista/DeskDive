//! The shared JSON grammar for model proposals and MCP desktop actions.

use deskdive_core::{
    Action, ActionSequence, CoordinateSpace, ForegroundPin, HoldInputs, MAX_BLOCK_STEPS,
    MAX_WORKFLOW_CHECKPOINTS, MAX_WORKFLOW_STEPS, MouseButton, NormalizedPoint, NormalizedRect,
    ObservationRef, OverlayShape, OwnerReject, PixelRect, PostActionMode, SemanticAction,
    StepTiming, Target, ViewportTransform, WORKFLOW_DEADLINE_SECS,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub(super) enum WireDecodeError {
    #[error("missing required field `{0}`")]
    Missing(&'static str),
    #[error("coordinate out of bounds: {0}")]
    Bounds(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Rejected(#[from] OwnerReject),
}

type WireResult<T> = Result<T, WireDecodeError>;

fn invalid(message: impl Into<String>) -> WireDecodeError {
    WireDecodeError::Invalid(message.into())
}

pub(super) fn checked_object<'a>(
    value: &'a Value,
    allowed: &[&str],
) -> WireResult<&'a Map<String, Value>> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid("expected an object"))?;
    if let Some(key) = obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(format!("unknown parameter `{key}`")));
    }
    Ok(obj)
}

fn variant<'a>(value: &'a Value, name: &str) -> WireResult<(&'a str, &'a Value)> {
    value
        .as_object()
        .filter(|obj| obj.len() == 1)
        .and_then(|obj| obj.iter().next())
        .map(|(key, body)| (key.as_str(), body))
        .ok_or_else(|| invalid(format!("{name} must have exactly one key")))
}

fn field<'a>(value: &'a Value, key: &'static str) -> WireResult<&'a Value> {
    value.get(key).ok_or(WireDecodeError::Missing(key))
}

fn optional<'a, T: Deserialize<'a>>(value: &'a Value, key: &str) -> WireResult<Option<T>> {
    Ok(value.get(key).map(T::deserialize).transpose()?)
}

pub(super) fn decode_pixel_rect(value: &Value) -> WireResult<PixelRect> {
    checked_object(value, &["x", "y", "width", "height"])?;
    let rect = PixelRect::deserialize(value)?;
    if rect.width == 0 || rect.height == 0 {
        return Err(invalid("rect.width and rect.height must be >= 1"));
    }
    Ok(rect)
}

pub(super) fn decode_coordinates(value: Option<&Value>) -> WireResult<CoordinateSpace> {
    let Some(value) = value else {
        return Ok(CoordinateSpace::SourceNormalized);
    };
    if value == "source_normalized" {
        return Ok(CoordinateSpace::SourceNormalized);
    }
    if let ("view_normalized", id) = variant(value, "coordinates")?
        && let Some(view_id) = id.as_u64().or_else(|| id.as_str()?.parse().ok())
    {
        return Ok(CoordinateSpace::ViewNormalized { view_id });
    }
    Err(invalid("invalid coordinates value"))
}

/// Unit interpretation for raw coordinates before canonicalization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoordinateUnit {
    #[default]
    Auto,
    UnitNormalized,
    ThousandNormalized,
    Pixels,
    LogicalPoints,
}

fn viewport(vt: &ViewportTransform, (width, height): (u32, u32)) -> PixelRect {
    PixelRect {
        x: vt.virtual_x,
        y: vt.virtual_y,
        width,
        height,
    }
}

fn from_pixels(frame: PixelRect, x: f64, y: f64) -> NormalizedPoint {
    NormalizedPoint {
        x: (x - f64::from(frame.x)) / f64::from(frame.width.max(1)),
        y: (y - f64::from(frame.y)) / f64::from(frame.height.max(1)),
    }
}

fn to_pixels(frame: PixelRect, point: NormalizedPoint) -> (f64, f64) {
    (
        f64::from(frame.x) + point.x * f64::from(frame.width),
        f64::from(frame.y) + point.y * f64::from(frame.height),
    )
}

/// Converts a canonical `0.0..=1.0` full-source point into virtual-desktop pixels.
pub fn to_virtual_pixels(view: &ObservationRef, point: NormalizedPoint) -> (f64, f64) {
    let vt = &view.transform;
    to_pixels(viewport(vt, (vt.width, vt.height)), point)
}

fn checked_point(point: NormalizedPoint) -> WireResult<NormalizedPoint> {
    let NormalizedPoint { x, y } = point;
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return Err(WireDecodeError::Bounds(format!(
            "({x}, {y}) outside 0.0..=1.0"
        )));
    }
    Ok(point)
}

pub(super) fn normalize_point(
    view: &ObservationRef,
    space: CoordinateSpace,
    unit: CoordinateUnit,
    x: f64,
    y: f64,
) -> WireResult<NormalizedPoint> {
    if !x.is_finite() || !y.is_finite() {
        return Err(WireDecodeError::Bounds("non-finite coordinate".into()));
    }
    let vt = &view.transform;
    let source = viewport(vt, (vt.width, vt.height));
    let roi = match space {
        CoordinateSpace::SourceNormalized => None,
        CoordinateSpace::ViewNormalized { .. } => view.roi.map(|roi| PixelRect {
            width: roi.width.max(1),
            height: roi.height.max(1),
            ..roi
        }),
    };
    let local = PixelRect {
        x: 0,
        y: 0,
        ..roi.unwrap_or(source)
    };
    let point = checked_point(match unit {
        CoordinateUnit::UnitNormalized => NormalizedPoint { x, y },
        CoordinateUnit::Auto if x <= 1.0 && y <= 1.0 => NormalizedPoint { x, y },
        CoordinateUnit::ThousandNormalized | CoordinateUnit::Auto => NormalizedPoint {
            x: x / 1000.0,
            y: y / 1000.0,
        },
        CoordinateUnit::Pixels if space == CoordinateSpace::SourceNormalized => {
            from_pixels(source, x, y)
        }
        CoordinateUnit::Pixels => from_pixels(local, x, y),
        CoordinateUnit::LogicalPoints => {
            let scale = if vt.scale_factor.is_finite() && vt.scale_factor > 0.0 {
                vt.scale_factor
            } else {
                1.0
            };
            from_pixels(local, x * scale, y * scale)
        }
    })?;
    let Some(roi) = roi else { return Ok(point) };
    // Match P5 `roiPoint` with exact shortest-decimal rationals (no 18-digit truncation or float fallback).
    let unit_to_ratio = |v: f64| -> (i128, i128) {
        if v < 1e-10 {
            return (0, 1);
        }
        if v >= 1.0 {
            return (1, 1);
        }
        let s = v.to_string();
        if let Some(frac) = s.strip_prefix("0.")
            && let (Ok(num), Some(den)) =
                (frac.parse::<i128>(), 10_i128.checked_pow(frac.len() as u32))
        {
            return (num, den);
        }
        (0, 1)
    };
    let norm = |p: i32, origin: i32, extent: u32| -> f64 {
        let ext = extent.max(1) as f64;
        ((i64::from(p) - i64::from(origin)) as f64 + 0.5) / ext
    };
    let (nx, dx) = unit_to_ratio(point.x);
    let (ny, dy) = unit_to_ratio(point.y);
    let px = deskdive_core::project_point_axis(roi.x, roi.width, nx, dx)
        .ok_or_else(|| WireDecodeError::Bounds("ROI x projection overflow".into()))?;
    let py = deskdive_core::project_point_axis(roi.y, roi.height, ny, dy)
        .ok_or_else(|| WireDecodeError::Bounds("ROI y projection overflow".into()))?;
    checked_point(NormalizedPoint {
        x: norm(px, source.x, source.width),
        y: norm(py, source.y, source.height),
    })
}

pub(super) fn node_bounds_to_point_and_rect(
    bounds: Option<PixelRect>,
    vt: &ViewportTransform,
) -> WireResult<(NormalizedPoint, NormalizedRect)> {
    let bounds = bounds
        .filter(|b| b.width > 0 && b.height > 0)
        .ok_or_else(|| {
            invalid("node_bounds_unavailable: selected node has no clickable bounding box")
        })?;
    // Accessibility bounds are virtual logical pixels. Clip once, then use the
    // same visible rectangle for the click and for boundary checks.
    let frame = viewport(vt, vt.logical_size());
    let (x, y) = (f64::from(bounds.x), f64::from(bounds.y));
    let start = from_pixels(frame, x, y);
    let end = from_pixels(
        frame,
        x + f64::from(bounds.width),
        y + f64::from(bounds.height),
    );
    let x = start.x.max(0.0);
    let y = start.y.max(0.0);
    let width = end.x.min(1.0) - x;
    let height = end.y.min(1.0) - y;
    if width <= 0.0 || height <= 0.0 {
        return Err(invalid(
            "node_outside_viewport: selected node bounds do not intersect active display",
        ));
    }
    Ok((
        NormalizedPoint {
            x: x + width * 0.5,
            y: y + height * 0.5,
        },
        NormalizedRect {
            x,
            y,
            width,
            height,
        },
    ))
}

fn decode_point(
    view: &ObservationRef,
    space: CoordinateSpace,
    value: &Value,
) -> WireResult<NormalizedPoint> {
    let (x, y) = match value.as_array().map(Vec::as_slice) {
        Some([x, y]) => (x, y),
        _ => (field(value, "x")?, field(value, "y")?),
    };
    normalize_point(
        view,
        space,
        CoordinateUnit::Auto,
        f64::deserialize(x)?,
        f64::deserialize(y)?,
    )
}

pub(super) fn decode_button(button: Option<&str>) -> WireResult<MouseButton> {
    match button {
        None | Some("left") => Ok(MouseButton::Left),
        Some("right") => Ok(MouseButton::Right),
        Some("middle") => Ok(MouseButton::Middle),
        Some(other) => Err(invalid(format!("invalid mouse button `{other}`"))),
    }
}

pub(super) fn decode_overlay_shape(
    view: &ObservationRef,
    value: &Value,
) -> WireResult<OverlayShape> {
    let (key, body) = variant(value, "shape")?;
    let point = |name| {
        let p = field(body, name)?;
        checked_object(p, &["x", "y"])?;
        decode_point(view, CoordinateSpace::SourceNormalized, p)
    };
    Ok(match key {
        "circle" => {
            checked_object(body, &["center", "radius_px"])?;
            let radius_px = body
                .get("radius_px")
                .and_then(Value::as_f64)
                .filter(|&r| r > 0.0)
                .ok_or_else(|| invalid("circle requires radius_px > 0"))?;
            OverlayShape::Circle {
                center: point("center")?,
                radius_px,
            }
        }
        "box" => {
            checked_object(body, &["bounds"])?;
            OverlayShape::Box {
                bounds: decode_pixel_rect(field(body, "bounds")?)?,
            }
        }
        "normalized_rect" => {
            checked_object(body, &["top_left", "bottom_right"])?;
            OverlayShape::NormalizedRect {
                top_left: point("top_left")?,
                bottom_right: point("bottom_right")?,
            }
        }
        "arrow" => {
            checked_object(body, &["from", "to"])?;
            OverlayShape::Arrow {
                from: point("from")?,
                to: point("to")?,
            }
        }
        "label" => {
            checked_object(body, &["at", "text"])?;
            let text = body
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("label requires non-empty text"))?;
            OverlayShape::Label {
                at: point("at")?,
                text: text.to_owned(),
            }
        }
        other => return Err(invalid(format!("unknown overlay shape `{other}`"))),
    })
}

pub(super) enum ParsedActPayload {
    Action(Action),
    Sequence(ActionSequence),
    Semantic(SemanticAction),
}

pub(super) fn decode_options(args: &Value) -> WireResult<(PostActionMode, bool)> {
    let post = match optional(args, "post_action")? {
        None | Some("automatic") => PostActionMode::Automatic,
        Some("client_managed") => PostActionMode::ClientManaged,
        _ => {
            return Err(invalid(
                "post_action must be `automatic` or `client_managed`",
            ));
        }
    };
    Ok((post, optional(args, "return_observation")?.unwrap_or(false)))
}

pub(super) fn decode_payload(
    view: &ObservationRef,
    space: CoordinateSpace,
    args: &Value,
) -> WireResult<ParsedActPayload> {
    let decoder = ActionDecoder { view, space };
    match (args.get("action"), args.get("update"), args.get("workflow")) {
        (Some(action), None, None) => decoder.decode_action(action).map(ParsedActPayload::Action),
        (None, Some(update), None) => decoder.decode_update(update),
        (None, None, Some(wf)) => decoder.decode_workflow(wf).map(ParsedActPayload::Sequence),
        _ => Err(invalid(
            "Expected exactly one of `action`, `update`, or `workflow`",
        )),
    }
}

struct ActionDecoder<'a> {
    view: &'a ObservationRef,
    space: CoordinateSpace,
}

fn action_variant(value: &Value) -> WireResult<(&str, &Value)> {
    match optional(value, "kind")? {
        Some(kind) => Ok((kind, value)),
        None => variant(value, "action"),
    }
}

fn key_list(body: &Value, key: &'static str) -> WireResult<Vec<String>> {
    let values = Vec::<String>::deserialize(field(body, key)?)?;
    if values.is_empty() || values.iter().any(|s| s.trim().is_empty()) {
        return Err(invalid(format!("`{key}` must contain nonempty strings")));
    }
    Ok(values)
}

fn wait_duration(body: &Value) -> WireResult<Duration> {
    let ms = if let Some(v) = body.get("ms").or_else(|| body.get("duration_ms")) {
        u64::deserialize(v)?
    } else {
        let secs = optional::<u64>(body, "secs")?.unwrap_or(0);
        let nanos = optional::<u64>(body, "nanos")?.unwrap_or(0);
        secs.saturating_mul(1000).saturating_add(nanos / 1_000_000)
    };
    Ok(Duration::from_millis(ms))
}

impl ActionDecoder<'_> {
    fn decode_target(&self, value: &Value) -> WireResult<Target> {
        if let Some(point) = value.get("point") {
            return Ok(Target::Point(decode_point(self.view, self.space, point)?));
        }
        if let Some(query) = value.as_str().or(optional(value, "query")?) {
            return Ok(Target::Query(query.to_owned()));
        }
        if let Some(node) = value
            .as_u64()
            .or(optional(value, "node")?)
            .or(optional(value, "node_id")?)
        {
            return Ok(Target::Node(node));
        }
        Ok(Target::Point(decode_point(self.view, self.space, value)?))
    }

    fn decode_hold(&self, inputs: &Value) -> WireResult<HoldInputs> {
        let (kind, body) = variant(inputs, "hold.inputs")?;
        Ok(match kind {
            "keys" => HoldInputs::Keys {
                keys: key_list(body, "keys")?,
                modifier: optional(body, "modifier")?,
            },
            "button" => HoldInputs::Button {
                button: decode_button(optional(body, "button")?)?,
                anchor: decode_point(self.view, self.space, field(body, "anchor")?)?,
            },
            _ => return Err(invalid("invalid hold inputs")),
        })
    }

    fn decode_action(&self, value: &Value) -> WireResult<Action> {
        let (kind, body) = action_variant(value)?;
        match kind {
            "circle" | "box" | "normalized_rect" | "arrow" | "label" => Ok(Action::Annotate {
                shapes: vec![decode_overlay_shape(self.view, value)?],
            }),
            _ => self.decode_input(kind, body),
        }
    }

    fn decode_input(&self, kind: &str, body: &Value) -> WireResult<Action> {
        let target = || self.decode_target(body.get("target").unwrap_or(body));
        Ok(match kind {
            "move" => Action::Move { target: target()? },
            "click" => Action::Click {
                target: target()?,
                button: decode_button(optional(body, "button")?)?,
                count: optional(body, "count")?.unwrap_or(1),
            },
            "drag" => Action::Drag {
                from: self.decode_target(field(body, "from")?)?,
                to: self.decode_target(field(body, "to")?)?,
            },
            "scroll" => Action::Scroll {
                target: target()?,
                delta: i32::deserialize(field(body, "delta")?)?,
            },
            "text" | "type_text" => {
                if body.get("x").is_some()
                    || body.get("y").is_some()
                    || body.get("target").is_some()
                {
                    return Err(invalid(
                        "text does not accept coordinates or target; click the input field first, then call text",
                    ));
                }
                Action::Text {
                    value: body
                        .as_str()
                        .or(optional(body, "text")?)
                        .or(optional(body, "value")?)
                        .ok_or(WireDecodeError::Missing("text"))?
                        .to_owned(),
                }
            }
            "key" | "press_key" => Action::Key {
                chord: key_list(body, "chord")?,
            },
            "hold" => Action::Hold {
                inputs: self.decode_hold(field(body, "inputs")?)?,
                duration_ms: u64::deserialize(field(body, "duration_ms")?)?,
            },
            "release" => Action::Release,
            "release_all" => Action::ReleaseAll,
            "wait" => Action::Wait {
                duration: wait_duration(body)?,
            },
            "inspect" => Action::Inspect {
                target: body
                    .get("target")
                    .map(|t| self.decode_target(t))
                    .transpose()?,
            },
            other => return Err(invalid(format!("unsupported action `{other}`"))),
        })
    }

    fn decode_update(&self, value: &Value) -> WireResult<ParsedActPayload> {
        let (key, body) = variant(value, "update")?;
        match key {
            "ready" => self.decode_action(body).map(ParsedActPayload::Action),
            "semantic_action" => {
                checked_object(body, &["intent", "target", "expected_effect"])?;
                let semantic = SemanticAction::deserialize(body)?;
                semantic.validate()?;
                Ok(ParsedActPayload::Semantic(semantic))
            }
            "block" => {
                let (steps, timing) = if body.is_array() {
                    (body, None)
                } else {
                    checked_object(body, &["steps", "timing"])?;
                    let steps = field(body, "steps")?;
                    let entries = bounded_array(field(body, "timing")?, MAX_BLOCK_STEPS, "timing")?;
                    let timing = entries
                        .iter()
                        .map(decode_timing)
                        .collect::<WireResult<_>>()?;
                    (steps, Some(timing))
                };
                let seq = self.decode_sequence(steps, timing, None)?;
                Ok(ParsedActPayload::Sequence(seq))
            }
            _ => Err(invalid("invalid update payload")),
        }
    }

    fn decode_workflow(&self, value: &Value) -> WireResult<ActionSequence> {
        checked_object(value, &["steps", "checkpoints"])?;
        let checkpoints = match value.get("checkpoints") {
            Some(v) => {
                bounded_array(v, MAX_WORKFLOW_CHECKPOINTS, "checkpoints")?;
                Vec::<u8>::deserialize(v)?
            }
            None => Vec::new(),
        };
        self.decode_sequence(field(value, "steps")?, None, Some(checkpoints))
    }

    fn decode_sequence(
        &self,
        values: &Value,
        timing: Option<Vec<StepTiming>>,
        checkpoints: Option<Vec<u8>>,
    ) -> WireResult<ActionSequence> {
        // Even a workflow with no checkpoints must pin the foreground window.
        let foreground_pin = checkpoints.is_some();
        let limit = if foreground_pin {
            MAX_WORKFLOW_STEPS
        } else {
            MAX_BLOCK_STEPS
        };
        let steps = bounded_array(values, limit, "steps")?
            .iter()
            .map(|v| self.decode_elementary_step(v))
            .collect::<WireResult<_>>()?;
        let seq = ActionSequence {
            steps,
            timing,
            checkpoints: checkpoints.unwrap_or_default(),
            foreground_pin,
            deadline: Duration::from_secs(WORKFLOW_DEADLINE_SECS),
        };
        seq.validate(ForegroundPin::Supported)?;
        Ok(seq)
    }

    fn decode_elementary_step(&self, value: &Value) -> WireResult<Action> {
        let (kind, body) = action_variant(value)?;
        match kind {
            "move" | "click" | "scroll" | "type_text" | "press_key" | "wait" => {
                self.decode_input(kind, body)
            }
            // Duplex re-encodes ordinary actions with the short inline names.
            "key" | "text" if value.get("kind").is_some() => self.decode_input(kind, body),
            _ => Err(invalid(format!("unsupported elementary step `{kind}`"))),
        }
    }
}

fn bounded_array<'a>(value: &'a Value, limit: usize, name: &str) -> WireResult<&'a [Value]> {
    value
        .as_array()
        .filter(|arr| arr.len() <= limit)
        .map(Vec::as_slice)
        .ok_or_else(|| {
            invalid(format!(
                "{name} must be an array of at most {limit} entries"
            ))
        })
}

fn decode_timing(value: &Value) -> WireResult<StepTiming> {
    checked_object(value, &["offset_ms", "expiry_ms"])?;
    Ok(StepTiming {
        offset_ms: optional(value, "offset_ms")?.unwrap_or(0),
        expiry_ms: u64::deserialize(field(value, "expiry_ms")?)?,
    })
}

use cache::{CachedGrounding, GroundingCache, GroundingCacheKey};
use image::{RgbaImage, imageops};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use super::{
    Ctx, ModelError, MotorEvent, NormPoint, Observation, Rect, center, valid_point, vision,
};
use crate::models::GroundingCandidate;

pub mod cache;

pub(super) struct Client {
    pub http: vision::Http,
    pub cache: Mutex<GroundingCache>,
}

const MAX_EDGE: u32 = 1280;
type Location = (NormPoint, Option<Rect>);

#[derive(Clone, Copy)]
enum Space {
    Normalized,
    Pixel,
    Norm1000,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedQuery {
    query: String,
    roi: Rect,
}

pub(super) async fn locate(
    ctx: &Ctx,
    client: &Client,
    obs: &Observation,
    query: &str,
) -> Result<Option<MotorEvent>, ModelError> {
    let scoped = query
        .trim_start()
        .starts_with('{')
        .then(|| serde_json::from_str::<ScopedQuery>(query))
        .transpose()
        .map_err(|_| ModelError::Config("Invalid scoped query".into()))?;
    if let Some(q) = scoped {
        return locate_in(ctx, client, obs, &q.query, q.roi).await;
    }
    // A small control is easier to find in the active window than on the whole
    // desktop. Menus, the taskbar and other windows need the full frame.
    if let Some(window) = window_roi(obs)
        && let Some(event) = locate_in(ctx, client, obs, query, window).await?
    {
        return Ok(Some(event));
    }
    locate_in(ctx, client, obs, query, obs.bounds).await
}

/// The visible part of the active window, when cropping to it removes anything.
fn window_roi(obs: &Observation) -> Option<Rect> {
    const MIN_EDGE: i64 = 64;
    let window = obs.active_window.as_ref()?.bounds?;
    let clip = |a: i32, a_len: u32, b: i32, b_len: u32| {
        let start = a.max(b);
        let end = (i64::from(a) + i64::from(a_len)).min(i64::from(b) + i64::from(b_len));
        let length = end - i64::from(start);
        (length >= MIN_EDGE).then_some((start, length as u32))
    };
    let (x, width) = clip(window.x, window.width, obs.bounds.x, obs.bounds.width)?;
    let (y, height) = clip(window.y, window.height, obs.bounds.y, obs.bounds.height)?;
    let roi = Rect {
        x,
        y,
        width,
        height,
    };
    (roi != obs.bounds).then_some(roi)
}

async fn locate_in(
    ctx: &Ctx,
    client: &Client,
    obs: &Observation,
    query: &str,
    roi: Rect,
) -> Result<Option<MotorEvent>, ModelError> {
    let (x, y, w, h) = crate::frame::frame_roi(obs, roi)
        .ok_or_else(|| ModelError::Config("Invalid grounding region".into()))?;
    if query.trim().is_empty() {
        return Err(ModelError::Config("Empty grounding query".into()));
    }
    let viewport = if (w, h) == obs.frame.dimensions() {
        obs.frame.clone()
    } else {
        Arc::new(imageops::crop_imm(&*obs.frame, x, y, w, h).to_image())
    };
    let query = query.trim();
    // Include raster shape: equal byte sequences can represent different images.
    let key = GroundingCacheKey::new(viewport.as_raw(), &format!("{w}x{h}:{query}"), roi);
    let cached = client.cache.lock().unwrap().lookup(&key, viewport.as_raw());
    // Keep cached points ROI-relative, including when the enclosing capture moves.
    let absolute = |mut point: NormPoint| {
        if roi != obs.bounds {
            point.x = (f64::from(roi.x) - f64::from(obs.bounds.x)
                + point.x * f64::from(roi.width - 1))
                / f64::from((obs.bounds.width - 1).max(1));
            point.y = (f64::from(roi.y) - f64::from(obs.bounds.y)
                + point.y * f64::from(roi.height - 1))
                / f64::from((obs.bounds.height - 1).max(1));
        }
        point
    };
    let observation_id = obs.observation_id;
    let CachedGrounding { point, bounds } = if let Some(hit) = cached {
        hit
    } else {
        let (reply, size) = request(ctx, &client.http, viewport.clone(), query).await?;
        let default_space = reply
            .get("space")
            .filter(|v| !v.is_null())
            .or_else(|| reply.get("coordinate_space").filter(|v| !v.is_null()));
        let options = match reply.get("candidates") {
            Some(options) => Some(options.as_array().ok_or_else(invalid)?.as_slice()),
            None => None,
        };
        // A sole candidate is an ordinary target, so it is cached like one.
        let (answer, space) = match options {
            Some([]) => return Ok(None),
            Some([only]) => (only, default_space),
            _ => (&reply, None),
        };
        if let Some(options @ [_, _, ..]) = options {
            if options.len() > 64 {
                return Err(invalid());
            }
            let mut candidates = Vec::with_capacity(options.len());
            for candidate in options {
                let label = candidate["label"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(invalid)?;
                let (point, bounds) =
                    parse(candidate, size, roi, default_space)?.ok_or_else(invalid)?;
                candidates.push(GroundingCandidate {
                    label: label.into(),
                    point: absolute(point),
                    bounds,
                });
            }
            return Ok(Some(MotorEvent::Candidates {
                observation_id,
                candidates,
            }));
        }
        let Some((point, bounds)) = parse(answer, size, roi, space)? else {
            return Ok(None);
        };
        let value = CachedGrounding { point, bounds };
        client
            .cache
            .lock()
            .unwrap()
            .insert(key, viewport.as_raw(), value);
        value
    };
    Ok(Some(MotorEvent::Target {
        observation_id,
        point: absolute(point),
        bounds,
    }))
}

async fn request(
    ctx: &Ctx,
    client: &vision::Http,
    frame: Arc<RgbaImage>,
    query: &str,
) -> Result<(Value, (u32, u32)), ModelError> {
    let (url, size) = tokio::task::spawn_blocking(move || {
        let frame = &*frame;
        let edge = frame.width().max(frame.height());
        let resized;
        let image = if edge > MAX_EDGE {
            let scale = |n| (f64::from(n) * f64::from(MAX_EDGE) / f64::from(edge)).round() as u32;
            resized = imageops::resize(
                frame,
                scale(frame.width()).max(1),
                scale(frame.height()).max(1),
                imageops::FilterType::Triangle,
            );
            &resized
        } else {
            frame
        };
        vision::png_url(image).map(|url| (url, image.dimensions()))
    })
    .await
    .map_err(|_| ModelError::Unavailable("Image encoder stopped".into()))??;
    let prompt = format!(
        "Localize the UI element {query:?}: the clickable control that best matches it.\n\
         Choose a button, key, tab, link, icon or input field. \
         Prefer a control whose whole label equals the request over a longer label that merely contains it. \
         If no label equals it, choose the control whose symbol, icon or abbreviation has that meaning. \
         A typed character can stand for a symbol: \"x\" or \"*\" means the multiplication key ×, \
         even in \"x button\"; \"/\" means ÷ and \"-\" means −. \
         Do not choose static text, or results and values shown in a display. \
         Do not choose the window title bar buttons (minimize, maximize, close) unless the request names them.\n\
         Return only JSON with a candidates array and \"space\":\"norm1000\". \
         Each candidate has a label, which is the text or symbol you see on that control, not the request, \
         and x and y: the centre of the control as integers 0-1000 \
         relative to this image, from top left to bottom right.\n\
         Normally return exactly one candidate. Return several only when identical controls match equally well \
         and the request does not say which one; then list every one of them, and make each label distinct \
         by adding its panel, row or position, for example \"OK, Save panel, left\". \
         If the request names a panel, row or position, return only that control. \
         Return an empty array when no matching control is visible."
    );
    ctx.check_budget()?;
    let result = client
        .structured_as(prompt, vec![url], candidates_format())
        .await?;
    Ok((result, size))
}

fn candidates_format() -> Value {
    let axis = json!({"type":"integer","minimum":0,"maximum":1000});
    json!({"type":"json_schema","json_schema":{"name":"candidates","strict":true,"schema":{
        "type":"object",
        "properties":{
            "space":{"type":"string","enum":["norm1000"]},
            "candidates":{"type":"array","maxItems":8,"items":{
                "type":"object",
                "properties":{"label":{"type":"string","maxLength":80},"x":axis,"y":axis},
                "required":["label","x","y"],
                "additionalProperties":false
            }}
        },
        "required":["space","candidates"],
        "additionalProperties":false
    }}})
}

fn invalid() -> ModelError {
    ModelError::Protocol("Invalid grounding coordinates".into())
}

fn parse(
    reply: &Value,
    size: (u32, u32),
    screen: Rect,
    default_space: Option<&Value>,
) -> Result<Option<Location>, ModelError> {
    if reply.get("found") == Some(&Value::Bool(false)) {
        return Ok(None);
    }
    let point = reply
        .get("point")
        .or_else(|| (reply.is_array() || reply.get("x").is_some()).then_some(reply))
        .filter(|v| !v.is_null())
        .map(|p| {
            if p.is_object() {
                Ok([
                    p["x"].as_f64().ok_or_else(invalid)?,
                    p["y"].as_f64().ok_or_else(invalid)?,
                ])
            } else {
                serde_json::from_value::<[f64; 2]>(p.clone()).map_err(|_| invalid())
            }
        })
        .transpose()?;
    let raw_bounds = reply
        .get("bounds")
        .or_else(|| reply.get("bbox"))
        .filter(|v| !v.is_null());
    let bounds = raw_bounds
        .map(|v| {
            if v.is_object() {
                Ok([
                    v["x"].as_f64().ok_or_else(invalid)?,
                    v["y"].as_f64().ok_or_else(invalid)?,
                    v["width"].as_f64().ok_or_else(invalid)?,
                    v["height"].as_f64().ok_or_else(invalid)?,
                ])
            } else {
                serde_json::from_value::<[f64; 4]>(v.clone()).map_err(|_| invalid())
            }
        })
        .transpose()?;
    let space = match reply
        .get("space")
        .filter(|v| !v.is_null())
        .or_else(|| reply.get("coordinate_space").filter(|v| !v.is_null()))
        .or(default_space)
    {
        Some(Value::String(s)) => match s.as_str() {
            "pixel" | "pixels" => Space::Pixel,
            "normalized" => Space::Normalized,
            "norm1000" | "thousand" | "0-1000" => Space::Norm1000,
            _ => return Err(invalid()),
        },
        None => match reply.get("normalized") {
            Some(Value::Bool(true)) => Space::Normalized,
            Some(Value::Bool(false)) => Space::Pixel,
            None if point
                .iter()
                .flatten()
                .chain(bounds.iter().flatten())
                .any(|&n| n > 1.) =>
            {
                Space::Pixel
            }
            None => Space::Normalized,
            _ => return Err(invalid()),
        },
        _ => return Err(invalid()),
    };
    let normalize = |x: f64, y: f64| {
        let point = match space {
            Space::Pixel => {
                if size.0 == 0 || size.1 == 0 {
                    return Err(invalid());
                }
                if x > f64::from(size.0 - 1) || y > f64::from(size.1 - 1) {
                    return Err(invalid());
                }
                NormPoint {
                    x: x / f64::from((size.0 - 1).max(1)),
                    y: y / f64::from((size.1 - 1).max(1)),
                }
            }
            Space::Norm1000 => {
                if ![x, y]
                    .into_iter()
                    .all(|n| n.is_finite() && (0.0..=1000.0).contains(&n))
                {
                    return Err(invalid());
                }
                NormPoint {
                    x: x / 1000.,
                    y: y / 1000.,
                }
            }
            Space::Normalized => NormPoint { x, y },
        };
        valid_point(point).then_some(point).ok_or_else(invalid)
    };
    let rect = bounds
        .map(|[x0, y0, mut x1, mut y1]| {
            if raw_bounds.is_some_and(Value::is_object) {
                // A pixel Rect uses a count, while corner coordinates are inclusive.
                let adjustment = if matches!(space, Space::Pixel) {
                    1.
                } else {
                    0.
                };
                if x1 <= 0. || y1 <= 0. {
                    return Err(invalid());
                }
                x1 += x0 - adjustment;
                y1 += y0 - adjustment;
            }
            if x0 > x1 || y0 > y1 {
                return Err(invalid());
            }
            let a = normalize(x0, y0)?;
            let b = normalize(x1, y1)?;
            let axis = |start: f64, end: f64, origin: i32, length: u32| {
                if length == 0 {
                    return Err(invalid());
                }
                let scale = f64::from(length - 1);
                let start = (start * scale).round() as u32;
                let end = (end * scale).round() as u32;
                Ok((
                    origin.checked_add_unsigned(start).ok_or_else(invalid)?,
                    end - start + 1,
                ))
            };
            let (x, width) = axis(a.x, b.x, screen.x, screen.width)?;
            let (y, height) = axis(a.y, b.y, screen.y, screen.height)?;
            Ok(Rect {
                x,
                y,
                width,
                height,
            })
        })
        .transpose()?;
    let point = match point {
        Some([x, y]) => normalize(x, y)?,
        None => center(rect.ok_or_else(invalid)?, screen)?,
    };
    Ok(Some((point, rect)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn parse_rejects_zero_raster_and_screen_dimensions_without_panicking() {
        let screen = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        };
        assert!(matches!(
            parse(
                &json!({"x": 0, "y": 0, "space": "pixel"}),
                (0, 100),
                screen,
                None
            ),
            Err(ModelError::Protocol(_))
        ));
        assert!(matches!(
            parse(
                &json!({"x": 0.5, "y": 0.5, "bounds": [0.1, 0.1, 0.5, 0.5], "space": "normalized"}),
                (100, 100),
                Rect { width: 0, ..screen },
                None,
            ),
            Err(ModelError::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn locate_candidates_inherits_top_level_coordinate_space() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&chunk[..n]);
                if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&req[..pos]);
                    let content_len = headers
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if req.len() >= pos + 4 + content_len {
                        break;
                    }
                }
            }
            let body = json!({
                "coordinate_space": "norm1000",
                "candidates": [
                    {"label": "Save", "x": 500, "y": 800},
                    {"label": "Save as", "x": 0, "y": 0}
                ]
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });

        let profile = crate::config::ProviderConfig {
            kind: "openai-grounding".into(),
            endpoint: Some(format!("http://{addr}/ground")),
            model: Some("grounder".into()),
            ..Default::default()
        }
        .profile();
        let client = Client {
            http: vision::Http::chat(&profile, None).unwrap(),
            cache: Mutex::new(GroundingCache::default()),
        };
        let bounds = Rect {
            x: 0,
            y: 0,
            width: 20,
            height: 10,
        };
        let obs = Observation {
            observation_id: 7,
            captured_at: tokio::time::Instant::now(),
            bounds,
            frame: Arc::new(RgbaImage::new(20, 10)),
            monitors: vec![],
            active_window: None,
            pointer: None,
        };
        let ctx = Ctx {
            budget: None,
            execution_mode: Default::default(),
            command_origin: None,
            memory: Default::default(),
            session_id: "grounding".into(),
            generation_id: 1,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(5),
            cancellation_token: Default::default(),
        };

        let event = locate(&ctx, &client, &obs, "Save").await.unwrap().unwrap();
        match event {
            MotorEvent::Candidates {
                observation_id,
                candidates,
            } => {
                assert_eq!(observation_id, 7);
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0].label, "Save");
                assert_eq!(candidates[0].point, NormPoint { x: 0.5, y: 0.8 });
            }
            other => panic!("expected candidates, got {other:?}"),
        }
    }
}

//! Shared `tiny-skia` guidance overlay rasterizer and compile-time RGBA tray icon.
//! Eliminates runtime PNG decoding (`image`, `zune-png` forbidden).

use deskdive_core::OverlayShape;
use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

pub const TRAY_ICON_WIDTH: u32 = 32;
pub const TRAY_ICON_HEIGHT: u32 = 32;

/// Generates the 32x32 DeskDive RGBA tray icon at runtime from `tiny-skia` vector primitives
/// (zero runtime PNG decoding, ~4 KB RGBA buffer).
pub fn compile_time_tray_icon_rgba() -> Vec<u8> {
    let mut pixmap = match Pixmap::new(TRAY_ICON_WIDTH, TRAY_ICON_HEIGHT) {
        Some(p) => p,
        None => return vec![0; (TRAY_ICON_WIDTH * TRAY_ICON_HEIGHT * 4) as usize],
    };

    // Outer rounded badge
    let mut bg = Paint::default();
    bg.set_color(Color::from_rgba8(15, 23, 42, 255));
    bg.anti_alias = true;
    let mut pb = PathBuilder::new();
    pb.push_circle(16.0, 16.0, 14.5);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &bg, FillRule::Winding, Transform::identity(), None);
    }

    // Inner cyan ring
    let mut ring = Paint::default();
    ring.set_color(Color::from_rgba8(56, 189, 248, 255));
    ring.anti_alias = true;
    let mut stroke = Stroke {
        width: 2.5,
        ..Stroke::default()
    };
    stroke.line_cap = LineCap::Round;
    let mut pb = PathBuilder::new();
    pb.push_circle(16.0, 16.0, 10.5);
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, &ring, &stroke, Transform::identity(), None);
    }

    // Center focus dot
    let mut dot = Paint::default();
    dot.set_color(Color::from_rgba8(125, 211, 252, 255));
    dot.anti_alias = true;
    let mut pb = PathBuilder::new();
    pb.push_circle(16.0, 16.0, 4.0);
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &dot, FillRule::Winding, Transform::identity(), None);
    }

    pixmap.take()
}

/// Rasterizes `OverlayShape` items onto a transparent RGBA `Pixmap` sized `(width, height)`.
pub fn rasterize_overlay_shapes(
    width: u32,
    height: u32,
    shapes: &[OverlayShape],
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;
    let w = width as f32;
    let h = height as f32;

    let mut stroke_paint = Paint::default();
    stroke_paint.set_color(Color::from_rgba8(56, 189, 248, 235));
    stroke_paint.anti_alias = true;

    let mut fill_paint = Paint::default();
    fill_paint.set_color(Color::from_rgba8(14, 165, 233, 56));
    fill_paint.anti_alias = true;

    let mut badge_paint = Paint::default();
    badge_paint.set_color(Color::from_rgba8(15, 23, 42, 220));
    badge_paint.anti_alias = true;

    let mut stroke = Stroke {
        width: 3.0,
        ..Stroke::default()
    };
    stroke.line_cap = LineCap::Round;

    for shape in shapes {
        match shape {
            OverlayShape::Circle { center, radius_px } => {
                let cx = (center.x as f32) * w;
                let cy = (center.y as f32) * h;
                let r = (*radius_px as f32).max(4.0);
                let mut pb = PathBuilder::new();
                pb.push_circle(cx, cy, r);
                if let Some(path) = pb.finish() {
                    pixmap.fill_path(
                        &path,
                        &fill_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::Box { bounds } => {
                if let Some(rect) = Rect::from_xywh(
                    bounds.x as f32,
                    bounds.y as f32,
                    bounds.width.max(1) as f32,
                    bounds.height.max(1) as f32,
                ) {
                    let path = PathBuilder::from_rect(rect);
                    pixmap.fill_path(
                        &path,
                        &fill_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::NormalizedRect {
                top_left,
                bottom_right,
            } => {
                let x0 = (top_left.x as f32) * w;
                let y0 = (top_left.y as f32) * h;
                let rw = ((bottom_right.x - top_left.x) as f32 * w).abs().max(2.0);
                let rh = ((bottom_right.y - top_left.y) as f32 * h).abs().max(2.0);
                if let Some(rect) = Rect::from_xywh(x0, y0, rw, rh) {
                    let path = PathBuilder::from_rect(rect);
                    pixmap.fill_path(
                        &path,
                        &fill_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::Arrow { from, to } => {
                let x0 = (from.x as f32) * w;
                let y0 = (from.y as f32) * h;
                let x1 = (to.x as f32) * w;
                let y1 = (to.y as f32) * h;
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = (dx * dx + dy * dy).sqrt().max(1.0);
                let ux = dx / len;
                let uy = dy / len;
                let head = 12.0f32;
                let px = -uy;
                let py = ux;

                let mut pb = PathBuilder::new();
                pb.move_to(x0, y0);
                pb.line_to(x1, y1);
                pb.move_to(
                    x1 - ux * head + px * (head * 0.5),
                    y1 - uy * head + py * (head * 0.5),
                );
                pb.line_to(x1, y1);
                pb.line_to(
                    x1 - ux * head - px * (head * 0.5),
                    y1 - uy * head - py * (head * 0.5),
                );
                if let Some(path) = pb.finish() {
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
            OverlayShape::Label { at, text } => {
                let lx = (at.x as f32) * w;
                let ly = (at.y as f32) * h;
                let badge_w = ((text.chars().count() as f32) * 8.0 + 16.0).clamp(40.0, 320.0);
                if let Some(rect) = Rect::from_xywh(lx, ly, badge_w, 24.0) {
                    let path = PathBuilder::from_rect(rect);
                    pixmap.fill_path(
                        &path,
                        &badge_paint,
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                    pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
                }
            }
        }
    }

    Some(pixmap)
}

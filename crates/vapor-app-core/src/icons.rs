// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Draws an app's canvas into a picture for the old terminal.

use tiny_skia::{Color, FillRule, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};
use vapor_proto::DrawCmd;

/// Parses `#RRGGBB` or `#RRGGBBAA` hex color into `[r, g, b, a]`.
fn parse_hex_rgba(hex: &str) -> [u8; 4] {
    let raw = hex.trim().trim_start_matches('#');
    let byte_at = |off: usize| -> u8 {
        raw.get(off..off + 2)
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .unwrap_or(0xe8)
    };
    match raw.len() {
        6 => [byte_at(0), byte_at(2), byte_at(4), 255],
        8 => [byte_at(0), byte_at(2), byte_at(4), byte_at(6)],
        _ => [0xe8, 0x5d, 0x2a, 255],
    }
}

/// Rasterize in logical canvas coordinates directly into a bounded target.
pub fn render_canvas_preview(
    width: u32,
    height: u32,
    w: u32,
    h: u32,
    commands: &[DrawCmd],
) -> Option<Pixmap> {
    if !(1..=1024).contains(&width)
        || !(1..=1024).contains(&height)
        || !(1..=1024).contains(&w)
        || !(1..=1024).contains(&h)
        || commands.len() > 2048
    {
        return None;
    }
    let transform = Transform::from_scale(w as f32 / width as f32, h as f32 / height as f32);
    let mut pixmap = Pixmap::new(w, h)?;

    for cmd in commands {
        match cmd {
            DrawCmd::Clear { color_hex } => {
                let [r, g, b, a] = parse_hex_rgba(color_hex);
                pixmap.fill(Color::from_rgba8(r, g, b, a));
            }
            DrawCmd::FillRect {
                x,
                y,
                w,
                h,
                radius,
                color_hex,
            } => {
                if let Some(path) = rounded_rect_path(*x, *y, *w, *h, *radius) {
                    let [r, g, b, a] = parse_hex_rgba(color_hex);
                    let mut paint = Paint {
                        anti_alias: true,
                        ..Paint::default()
                    };
                    paint.set_color_rgba8(r, g, b, a);
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
            DrawCmd::StrokeRect {
                x,
                y,
                w,
                h,
                radius,
                width,
                color_hex,
            } => {
                if let Some(path) = rounded_rect_path(*x, *y, *w, *h, *radius) {
                    let [r, g, b, a] = parse_hex_rgba(color_hex);
                    let mut paint = Paint {
                        anti_alias: true,
                        ..Paint::default()
                    };
                    paint.set_color_rgba8(r, g, b, a);
                    let stroke = Stroke {
                        width: width.max(0.5),
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &paint, &stroke, transform, None);
                }
            }
            DrawCmd::Circle {
                cx,
                cy,
                r,
                color_hex,
            } => {
                if let Some(path) = circle_path(*cx, *cy, *r) {
                    let [cr, cg, cb, ca] = parse_hex_rgba(color_hex);
                    let mut paint = Paint {
                        anti_alias: true,
                        ..Paint::default()
                    };
                    paint.set_color_rgba8(cr, cg, cb, ca);
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
            DrawCmd::Line {
                x1,
                y1,
                x2,
                y2,
                width,
                color_hex,
            } => {
                let mut pb = PathBuilder::new();
                pb.move_to(*x1, *y1);
                pb.line_to(*x2, *y2);
                if let Some(path) = pb.finish() {
                    let [r, g, b, a] = parse_hex_rgba(color_hex);
                    let mut paint = Paint {
                        anti_alias: true,
                        ..Paint::default()
                    };
                    paint.set_color_rgba8(r, g, b, a);
                    let stroke = Stroke {
                        width: width.max(0.5),
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &paint, &stroke, transform, None);
                }
            }
        }
    }

    Some(pixmap)
}

fn circle_path(cx: f32, cy: f32, r: f32) -> Option<Path> {
    if r <= 0.0 {
        return None;
    }
    rounded_rect_path(cx - r, cy - r, r * 2.0, r * 2.0, r)
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    if r > 0.0 {
        pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    }
    pb.line_to(x + w, y + h - r);
    if r > 0.0 {
        pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    }
    pb.line_to(x + r, y + h);
    if r > 0.0 {
        pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    }
    pb.line_to(x, y + r);
    if r > 0.0 {
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    }
    pb.close();
    pb.finish()
}

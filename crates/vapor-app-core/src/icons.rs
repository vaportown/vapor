// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Deterministic block avatars for sessions and missions and `Canvas2D`
//! `tiny-skia` rasterizer shared across `Vapor.app`, `VaporIOS`, `vapor-tui`, and `vapord`.

use sha2::{Digest, Sha256};
use tiny_skia::{Color, FillRule, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};
use vapor_proto::DrawCmd;
use vapor_store::hex_encode;

/// `OpenMonoNerd` / Nerd Font geometric fallback glyphs paired with procedural session icons.
pub const SESSION_FALLBACK_GLYPHS: &[&str] = &[
    "\u{f06a9}", // Bonsai / sprout glyph
    "\u{f01a8}", // Diamond / prism
    "\u{f04c5}", // Hexagon node
    "\u{f029a}", // Terminal spark
    "\u{f0318}", // Layers
    "\u{f048b}", // Orbit
];

/// Generated procedural PNG icon + metadata for `facets["session-art"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProceduralIcon {
    pub accent_hex: String,
    pub png_bytes: Vec<u8>,
    pub fallback_glyph: String,
    pub sha256: String,
}

/// Parses `#RRGGBB` or `#RRGGBBAA` hex color into `[r, g, b, a]`.
#[must_use]
pub fn parse_hex_rgba(hex: &str) -> [u8; 4] {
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

/// Identity namespaces have separate hash inputs and distinct top rows, even in monochrome.
#[derive(Clone, Copy)]
pub enum AvatarKind {
    Session,
    Mission,
}

const AVATAR_PALETTE: [&str; 8] = [
    "#71D4CB", "#F8A86A", "#B5A2FF", "#F689A4", "#91D382", "#8EBEFF", "#E8CF6C", "#DA9DE3",
];

/// The existing plugin and C interfaces render session avatars from an opaque seed.
pub fn generate_procedural_icon_png(
    seed_text: &str,
    accent_override: Option<&str>,
    size_px: u32,
) -> Result<ProceduralIcon, String> {
    generate_identity_icon_png(AvatarKind::Session, seed_text, accent_override, size_px)
}

/// Draws the same five-by-five mark as the native clients, without consulting
/// the title, the project, a model, or any persisted image.
pub fn generate_identity_icon_png(
    kind: AvatarKind,
    id: &str,
    accent_override: Option<&str>,
    size_px: u32,
) -> Result<ProceduralIcon, String> {
    let (namespace, top) = match kind {
        AvatarKind::Session => ("session", 1),
        AvatarKind::Mission => ("mission", 4),
    };
    let digest = Sha256::digest(format!("vapor.avatar.v1/{namespace}/{id}").as_bytes());
    let accent_hex = accent_override
        .filter(|s| s.starts_with('#') && (s.len() == 7 || s.len() == 9))
        .unwrap_or(AVATAR_PALETTE[usize::from(digest[0]) % AVATAR_PALETTE.len()])
        .to_owned();
    let fallback_glyph =
        SESSION_FALLBACK_GLYPHS[usize::from(digest[5]) % SESSION_FALLBACK_GLYPHS.len()].to_owned();
    let [r, g, b, _] = parse_hex_rgba(&accent_hex);
    let dim = size_px.clamp(16, 512);
    // All cells are opaque and their edges fall on integer pixels.
    let width = dim as usize;
    let mut pixels = vec![[0x18, 0x20, 0x2b, 255]; width * width];
    let paint = [r, g, b, 255];
    let edge = |cell: usize| (cell * width + 3) / 7;
    for y in 0..5 {
        let bits = match y {
            0 => top,
            _ => match digest[y] & 7 {
                0 => 2,
                row => row,
            },
        };
        for x in 0..5 {
            if bits & (1 << x.min(4 - x)) != 0 {
                let columns = edge(x + 1)..edge(x + 2);
                for line in edge(y + 1)..edge(y + 2) {
                    let row = line * width;
                    pixels[row + columns.start..row + columns.end].fill(paint);
                }
            }
        }
    }
    let mut png_bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut png_bytes, dim, dim);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(pixels.as_flattened()))
        .map_err(|e| format!("failed encoding procedural icon PNG: {e}"))?;
    let sha256 = hex_encode(&Sha256::digest(&png_bytes));
    Ok(ProceduralIcon {
        sha256,
        png_bytes,
        accent_hex,
        fallback_glyph,
    })
}

/// Rasterizes a declarative `ViewNode::Canvas2D` command list onto a `tiny_skia::Pixmap`.
pub fn render_canvas2d_pixmap(width: u32, height: u32, commands: &[DrawCmd]) -> Option<Pixmap> {
    let w = width.clamp(1, 1024);
    let h = height.clamp(1, 1024);
    render_canvas_preview(w, h, w, h, commands)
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

#[cfg(test)]
mod avatar_tests {
    use super::*;

    #[test]
    fn opaque_cells_preserve_the_png_hash_used_by_session_art() {
        // Captured with the rectangle renderer. A decoded pixel match alone
        // would miss a change in the keys used to look up persisted images.
        for (kind, size, expected) in [
            (
                AvatarKind::Session,
                0,
                "a885aa0cb81850401ecd296fa82cd61531e14fd89cec839dbf848e43cb1f98b4",
            ),
            (
                AvatarKind::Mission,
                17,
                "f1c0edb0adec8e5232e69830ba316c8e04fac3c1f4832c3e0cc06526e32534d2",
            ),
            (
                AvatarKind::Session,
                128,
                "5e6fe585dfdff76060133af02befc0a4d25887a9b75e61dfbab253e079e44819",
            ),
            (
                AvatarKind::Mission,
                u32::MAX,
                "ea0c523c925b4d8e4e4586ed5cf47a264b879f02b6e5023a1e5a62f9abdb3f29",
            ),
        ] {
            let icon = generate_identity_icon_png(kind, "example-42", None, size).unwrap();
            assert_eq!(hex_encode(&Sha256::digest(&icon.png_bytes)), expected);
            assert_eq!(icon.sha256, expected);
        }
    }

    #[test]
    fn session_and_mission_match_the_native_reference_tiles() {
        for (kind, rows) in [
            (
                AvatarKind::Session,
                ["10001", "01110", "10001", "01010", "01110"],
            ),
            (
                AvatarKind::Mission,
                ["00100", "01110", "01010", "01110", "00100"],
            ),
        ] {
            let icon = generate_identity_icon_png(kind, "example-42", None, 70).unwrap();
            assert_eq!(icon.accent_hex, "#DA9DE3");
            let png = Pixmap::decode_png(&icon.png_bytes).unwrap();
            for (y, row) in rows.iter().enumerate() {
                for (x, cell) in row.bytes().enumerate() {
                    let color = png.pixel(15 + 10 * x as u32, 15 + 10 * y as u32).unwrap();
                    let expected = if cell == b'1' {
                        [0xda, 0x9d, 0xe3]
                    } else {
                        [0x18, 0x20, 0x2b]
                    };
                    assert_eq!([color.red(), color.green(), color.blue()], expected);
                }
            }
        }
    }
}

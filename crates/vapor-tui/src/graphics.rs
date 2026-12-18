// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Hybrid terminal graphics: `tiny-skia` 2D vector rendering, Kitty Graphics
//! Protocol PNG chunking, DEC 2026 synchronized output, and OSC 8 hyperlinks.

use base64::Engine;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, Path, PathBuilder, Pixmap, Point,
    SpreadMode, Stroke, Transform,
};

/// DEC Mode 2026: begin synchronized output (prevents tearing/flicker).
pub const SYNC_BEGIN: &str = "\x1b[?2026h";

/// DEC Mode 2026: end synchronized output.
pub const SYNC_END: &str = "\x1b[?2026l";

/// Maximum base64 payload bytes per Kitty Graphics Protocol chunk.
const KITTY_CHUNK_SIZE: usize = 4096;

/// Active rendering backend mode for graphical widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsMode {
    /// Emit `tiny-skia` PNG overlays via the Kitty Graphics Protocol (Rex / Ghostty / Kitty / WezTerm).
    KittyGraphics,
    /// Pure Unicode + 24-bit truecolor fallback for standard terminals.
    UnicodeTruecolor,
}

impl GraphicsMode {
    /// Short badge label for the TUI header.
    pub fn badge(self) -> &'static str {
        match self {
            Self::KittyGraphics => "KITTY-GFX",
            Self::UnicodeTruecolor => "UNICODE",
        }
    }
}

/// Detects whether Kitty Graphics Protocol should be enabled using process environment variables.
pub fn detect_graphics_mode(override_graphics: Option<bool>) -> GraphicsMode {
    detect_terminal(override_graphics).graphics
}

pub(crate) fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

pub(crate) struct TerminalFeatures {
    pub graphics: GraphicsMode,
    pub links: bool,
    pub no_color: bool,
    pub program: String,
}

pub(crate) fn detect_terminal(override_graphics: Option<bool>) -> TerminalFeatures {
    terminal_from(override_graphics, |key| {
        std::env::var_os(key).map(|value| value.to_string_lossy().into_owned())
    })
}

/// Detects [`GraphicsMode`] using a custom environment lookup function.
pub fn detect_graphics_mode_from(
    override_graphics: Option<bool>,
    get_env: impl Fn(&str) -> Option<String>,
) -> GraphicsMode {
    terminal_from(override_graphics, get_env).graphics
}

fn terminal_from(
    override_graphics: Option<bool>,
    get_env: impl Fn(&str) -> Option<String>,
) -> TerminalFeatures {
    let term = get_env("TERM").unwrap_or_default().to_ascii_lowercase();
    let program = get_env("TERM_PROGRAM").unwrap_or_default();
    let name = program.to_ascii_lowercase();
    let no_color = get_env("NO_COLOR").is_some_and(|v| !v.is_empty());
    let kitty = override_graphics.unwrap_or_else(|| {
        let is_set = |key: &str| get_env(key).is_some_and(|v| !v.trim().is_empty());
        // An outer terminal's markers can survive inside a multiplexer.
        if is_set("TMUX")
            || is_set("STY")
            || term == "dumb"
            || term.starts_with("screen")
            || term.starts_with("tmux")
        {
            return false;
        }
        matches!(term.as_str(), "xterm-kitty" | "xterm-ghostty")
            || is_set("REX_SESSION")
            || is_set("REX_SERVER")
            || is_set("REX_BLOCK")
            || is_set("KITTY_WINDOW_ID")
            || matches!(name.as_str(), "ghostty" | "wezterm" | "kitty" | "rex")
    });
    let graphics = if kitty && (!no_color || override_graphics == Some(true)) {
        GraphicsMode::KittyGraphics
    } else {
        GraphicsMode::UnicodeTruecolor
    };
    // A receiver can still open OSC 8 links when NO_COLOR suppresses images.
    let links = term != "dumb"
        && (kitty
            || matches!(
                name.as_str(),
                "iterm.app" | "wezterm" | "ghostty" | "vscode" | "rex"
            )
            || term.contains("kitty"));
    TerminalFeatures {
        graphics,
        links,
        no_color,
        program,
    }
}

/// Smoothly interpolates an RGB color for a usage percentage in basis points (`0..=10_000`):
/// emerald (`#9ece6a`) -> amber (`#e0af68`) -> coral (`#f7768e`).
pub fn usage_gradient_rgb(used_bps: u16) -> [u8; 3] {
    const EMERALD: [f32; 3] = [158.0, 206.0, 106.0];
    const AMBER: [f32; 3] = [224.0, 175.0, 104.0];
    const CORAL: [f32; 3] = [247.0, 118.0, 142.0];

    let clamped = f32::from(used_bps.min(10_000)) / 10_000.0;
    let (a, b, t) = if clamped <= 0.65 {
        (EMERALD, AMBER, clamped / 0.65)
    } else {
        (AMBER, CORAL, (clamped - 0.65) / 0.35)
    };

    let lerp = |x: f32, y: f32| (x + (y - x) * t).round().clamp(0.0, 255.0) as u8;
    [lerp(a[0], b[0]), lerp(a[1], b[1]), lerp(a[2], b[2])]
}

/// Builds an anti-aliased rounded rectangle path.
fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
    // Cubic Bezier approximation constant for a 90-degree circular arc.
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

/// Renders an anti-aliased dark-glass rounded pill capacity gauge onto a `tiny_skia::Pixmap`.
///
/// The fill shows available capacity. A full gauge is green.
pub fn render_capacity_gauge_pixmap(
    width: u32,
    height: u32,
    available_bps: u16,
    label_accent: [u8; 3],
) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }

    let mut pixmap = Pixmap::new(width, height)?;
    let w = width as f32;
    let h = height as f32;
    let pad = 1.0_f32.min(h * 0.15);
    let track_w = (w - pad * 2.0).max(1.0);
    let track_h = (h - pad * 2.0).max(1.0);
    let radius = track_h * 0.5;

    // 1. Dark-glass pill track background.
    if let Some(track_path) = rounded_rect_path(pad, pad, track_w, track_h, radius) {
        let mut track_paint = Paint::default();
        track_paint.set_color_rgba8(22, 25, 37, 235);
        track_paint.anti_alias = true;
        pixmap.fill_path(
            &track_path,
            &track_paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );

        // Subtle accent border around track.
        let mut border_paint = Paint::default();
        border_paint.set_color_rgba8(label_accent[0], label_accent[1], label_accent[2], 72);
        border_paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &track_path,
            &border_paint,
            &stroke,
            Transform::identity(),
            None,
        );
    }

    // 2. Smooth color-interpolated fill bar.
    let clamped_bps = available_bps.min(10_000);
    if clamped_bps > 0 {
        let inner_pad = (pad + 1.5).min(h * 0.25);
        let inner_w = (w - inner_pad * 2.0).max(1.0);
        let inner_h = (h - inner_pad * 2.0).max(1.0);
        let fill_w = (inner_w * (f32::from(clamped_bps) / 10_000.0))
            .max(inner_h.min(inner_w))
            .min(inner_w);
        let fill_radius = inner_h * 0.5;

        let pressure = 10_000 - clamped_bps;
        let end_rgb = usage_gradient_rgb(pressure);
        let start_rgb = usage_gradient_rgb(pressure / 3);

        if let Some(fill_path) =
            rounded_rect_path(inner_pad, inner_pad, fill_w, inner_h, fill_radius)
        {
            let mut fill_paint = Paint {
                anti_alias: true,
                ..Paint::default()
            };
            if let Some(shader) = LinearGradient::new(
                Point::from_xy(inner_pad, inner_pad),
                Point::from_xy(inner_pad + fill_w, inner_pad),
                vec![
                    GradientStop::new(
                        0.0,
                        Color::from_rgba8(start_rgb[0], start_rgb[1], start_rgb[2], 245),
                    ),
                    GradientStop::new(
                        1.0,
                        Color::from_rgba8(end_rgb[0], end_rgb[1], end_rgb[2], 255),
                    ),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                fill_paint.shader = shader;
            } else {
                fill_paint.set_color_rgba8(end_rgb[0], end_rgb[1], end_rgb[2], 255);
            }
            pixmap.fill_path(
                &fill_path,
                &fill_paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );

            // 3. Subtle top glass specular highlight.
            let hi_h = (inner_h * 0.42).max(1.0);
            if let Some(hi_path) = rounded_rect_path(inner_pad, inner_pad, fill_w, hi_h, hi_h * 0.5)
            {
                let mut hi_paint = Paint::default();
                hi_paint.set_color_rgba8(255, 255, 255, 42);
                hi_paint.anti_alias = true;
                pixmap.fill_path(
                    &hi_path,
                    &hi_paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
    }

    Some(pixmap)
}

/// Renders an anti-aliased multi-account capacity bar chart + sparkline onto a `tiny_skia::Pixmap`.
pub fn render_pool_sparkline_pixmap(
    width: u32,
    height: u32,
    samples_bps: &[u16],
) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }

    let mut pixmap = Pixmap::new(width, height)?;
    let w = width as f32;
    let h = height as f32;

    // Dark-glass container.
    if let Some(bg_path) = rounded_rect_path(0.5, 0.5, (w - 1.0).max(1.0), (h - 1.0).max(1.0), 4.0)
    {
        let mut bg_paint = Paint::default();
        bg_paint.set_color_rgba8(18, 21, 31, 240);
        bg_paint.anti_alias = true;
        pixmap.fill_path(
            &bg_path,
            &bg_paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );

        let mut border_paint = Paint::default();
        border_paint.set_color_rgba8(42, 48, 69, 180);
        border_paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &bg_path,
            &border_paint,
            &stroke,
            Transform::identity(),
            None,
        );
    }

    if samples_bps.is_empty() {
        return Some(pixmap);
    }

    let pad_x = 4.0_f32.min(w * 0.1);
    let pad_y = 3.0_f32.min(h * 0.15);
    let plot_w = (w - pad_x * 2.0).max(1.0);
    let plot_h = (h - pad_y * 2.0).max(1.0);

    // Subtle 80% warning guide line.
    let guide_y = pad_y + plot_h * 0.2;
    let mut guide_pb = PathBuilder::new();
    guide_pb.move_to(pad_x, guide_y);
    guide_pb.line_to(pad_x + plot_w, guide_y);
    if let Some(guide_path) = guide_pb.finish() {
        let mut guide_paint = Paint::default();
        guide_paint.set_color_rgba8(224, 175, 104, 48);
        guide_paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &guide_path,
            &guide_paint,
            &stroke,
            Transform::identity(),
            None,
        );
    }

    let count = samples_bps.len() as f32;
    let gap = 2.0_f32.min(plot_w / (count * 3.0));
    let bar_w = ((plot_w - gap * (count - 1.0).max(0.0)) / count).max(1.0);

    let mut line_pb = PathBuilder::new();

    for (idx, &sample) in samples_bps.iter().enumerate() {
        let frac = f32::from(sample.min(10_000)) / 10_000.0;
        let bar_h = (plot_h * frac).max(2.0).min(plot_h);
        let x = pad_x + (idx as f32) * (bar_w + gap);
        let y = pad_y + (plot_h - bar_h);
        let rgb = usage_gradient_rgb(sample);

        if let Some(bar_path) = rounded_rect_path(x, y, bar_w, bar_h, (bar_w * 0.3).min(3.0)) {
            let mut bar_paint = Paint::default();
            bar_paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 220);
            bar_paint.anti_alias = true;
            pixmap.fill_path(
                &bar_path,
                &bar_paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }

        let cx = x + bar_w * 0.5;
        if idx == 0 {
            line_pb.move_to(cx, y);
        } else {
            line_pb.line_to(cx, y);
        }
    }

    if samples_bps.len() >= 2
        && let Some(line_path) = line_pb.finish()
    {
        let mut line_paint = Paint::default();
        line_paint.set_color_rgba8(122, 162, 247, 210);
        line_paint.anti_alias = true;
        let stroke = Stroke {
            width: 1.4,
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &line_path,
            &line_paint,
            &stroke,
            Transform::identity(),
            None,
        );
    }

    Some(pixmap)
}

/// Base64 bytes from a bounded, locally rendered pixmap. Never splice an
/// untrusted escape sequence or opaque service response into the terminal.
#[derive(Clone, PartialEq, Eq)]
pub struct KittyImage {
    id: u32,
    data: std::sync::Arc<str>,
}

impl std::fmt::Debug for KittyImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KittyImage")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl KittyImage {
    fn slot_id(slot: u8) -> u32 {
        0x4000_0000 | ((std::process::id() & 0x003f_ffff) << 8) | u32::from(slot)
    }

    pub(crate) fn at_slot(mut self, slot: u8) -> Self {
        self.id = Self::slot_id(slot);
        self
    }

    /// Reserve disjoint slots for the gauge, canvas, six provider marks,
    /// attachment, file, the bounded session icon cache and Browser (255).
    pub(crate) fn new(slot: u8, pixmap: &Pixmap) -> Option<Self> {
        Self::encode(Self::slot_id(slot), pixmap).ok()
    }

    fn encode(id: u32, pixmap: &Pixmap) -> Result<Self, String> {
        let bytes = pixmap
            .encode_png()
            .map_err(|err| format!("failed to encode pixmap to PNG: {err}"))?;
        Ok(Self {
            id,
            data: base64::engine::general_purpose::STANDARD
                .encode(bytes)
                .into(),
        })
    }

    fn transmit(&self, out: &mut String, cols: u16, rows: u16, crop: Option<tiny_skia::IntRect>) {
        use std::fmt::Write;
        let mut parts = self.data.as_bytes().chunks(KITTY_CHUNK_SIZE);
        let _ = write!(
            out,
            "\x1b_Ga=T,f=100,i={},c={cols},r={rows},C=1,q=2,",
            self.id
        );
        image_region(out, crop);
        while let Some(part) = parts.next() {
            let _ = write!(
                out,
                "m={};{}\x1b\\",
                u8::from(parts.len() > 0),
                std::str::from_utf8(part).expect("base64 is ASCII")
            );
            if parts.len() > 0 {
                out.push_str("\x1b_G");
            }
        }
    }
}

/// Encode a PNG in at most 4,096 base64 bytes per command. Suppress cursor
/// movement and terminal replies so output never becomes editor input.
pub fn encode_kitty_png(
    image_id: u32,
    pixmap: &Pixmap,
    cols: u16,
    rows: u16,
) -> Result<String, String> {
    let image = KittyImage::encode(image_id, pixmap)?;
    let mut out = String::new();
    image.transmit(&mut out, cols, rows, None);
    Ok(out)
}

fn image_region(out: &mut String, crop: Option<tiny_skia::IntRect>) {
    use std::fmt::Write;
    if let Some(r) = crop {
        let _ = write!(
            out,
            "x={},y={},w={},h={},",
            r.x(),
            r.y(),
            r.width(),
            r.height()
        );
    }
}

#[derive(PartialEq)]
struct Placement {
    rect: ratatui::layout::Rect,
    crop: Option<tiny_skia::IntRect>,
}

/// Keep only the placements Vapor owns on the current alternate screen.
/// Position-only changes reuse the transmitted pixels. Empty frames never
/// send graphical commands to a plain terminal, including on panic or exit.
#[derive(Default)]
pub(crate) struct Overlay {
    viewport: ratatui::layout::Rect,
    images: std::collections::BTreeMap<u32, (KittyImage, Vec<Placement>)>,
}

impl Overlay {
    pub(crate) fn for_viewport(viewport: ratatui::layout::Rect) -> Self {
        Self {
            viewport,
            ..Self::default()
        }
    }

    pub(crate) fn place(&mut self, image: &KittyImage, rect: ratatui::layout::Rect) {
        self.place_region(image, rect, None)
    }

    pub(crate) fn place_region(
        &mut self,
        image: &KittyImage,
        rect: ratatui::layout::Rect,
        crop: Option<tiny_skia::IntRect>,
    ) {
        if !rect.is_empty() {
            self.images
                .entry(image.id)
                .or_insert_with(|| (image.clone(), vec![]))
                .1
                .push(Placement { rect, crop });
        }
    }

    pub(crate) fn changes(&self, previous: &Self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        // Ratatui clears the screen on autoresize. Kitty can lose the image
        // data as well as placements, including ones that haven't moved.
        // Compare drawn areas because a resize can precede its input event.
        let intact = self.viewport == previous.viewport;
        for (&id, old) in &previous.images {
            let next = self.images.get(&id).filter(|_| intact);
            if next != Some(old) {
                // Lowercase removes placements. Uppercase also frees image data.
                let which = if next.is_some_and(|(img, _)| img == &old.0) {
                    'i'
                } else {
                    'I'
                };
                let _ = write!(out, "\x1b_Ga=d,d={which},i={id},q=2\x1b\\");
            }
        }
        for (&id, current) in &self.images {
            let old = previous.images.get(&id).filter(|_| intact);
            if old == Some(current) {
                continue;
            }
            let (image, rects) = current;
            let mut sent = old.is_some_and(|(prev, _)| prev == image);
            for &Placement { rect, crop } in rects {
                let _ = write!(out, "\x1b[s\x1b[{};{}H", rect.y + 1, rect.x + 1);
                if sent {
                    let _ = write!(
                        out,
                        "\x1b_Ga=p,i={id},c={},r={},C=1,",
                        rect.width, rect.height
                    );
                    image_region(&mut out, crop);
                    out.push_str("q=2;\x1b\\");
                } else {
                    image.transmit(&mut out, rect.width, rect.height, crop);
                    sent = true;
                }
                out.push_str("\x1b[u");
            }
        }
        out
    }
}

/// Returns the Kitty Graphics Protocol command to delete all placed images quietly.
pub fn encode_kitty_delete_all() -> &'static str {
    "\x1b_Ga=d,d=A,q=2\x1b\\"
}

/// Strips C0/C1 control characters (including ESC, BEL, NUL, CR, LF, ST, OSC)
/// so untrusted URLs or labels cannot inject or terminate terminal escape sequences.
fn sanitize_osc8_field(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// Encodes an OSC 8 clickable terminal hyperlink, stripping raw control characters
/// from `url` and `label` so they cannot inject or break out of the escape sequence.
pub fn encode_osc8_link(url: &str, label: &str) -> String {
    let safe_url = sanitize_osc8_field(url);
    let safe_label = sanitize_osc8_field(label);
    format!("\x1b]8;;{safe_url}\x1b\\{safe_label}\x1b]8;;\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn monochrome_keeps_confirmed_links_on_supported_receivers() {
        let detect = |term: &str, key: &str, value: &str, flag, mono| {
            terminal_from(flag, |k| match k {
                "TERM" => Some(term.into()),
                "NO_COLOR" if mono => Some("1".into()),
                _ if k == key => Some(value.into()),
                _ => None,
            })
        };
        for (term, key, value) in [
            ("xterm-ghostty", "", ""),
            ("xterm-256color", "TERM_PROGRAM", "Kitty"),
            ("xterm-256color", "REX_SESSION", "fixture"),
            ("xterm-256color", "KITTY_WINDOW_ID", "5"),
        ] {
            let normal = detect(term, key, value, None, false);
            let mono = detect(term, key, value, None, true);
            assert!(normal.links && mono.links, "{term} {key}");
            assert_eq!(normal.graphics, GraphicsMode::KittyGraphics);
            assert_eq!(mono.graphics, GraphicsMode::UnicodeTruecolor);
        }
        for mono in [false, true] {
            for term in ["tmux-256color", "screen", "dumb"] {
                assert!(!detect(term, "REX_SESSION", "fixture", None, mono).links);
            }
            for mux in ["TMUX", "STY"] {
                assert!(!detect("xterm-ghostty", mux, "1", None, mono).links);
            }
            assert!(!detect("dumb", "", "", Some(true), mono).links);
            assert!(detect("xterm", "", "", Some(true), mono).links);
            assert!(!detect("xterm-ghostty", "", "", Some(false), mono).links);
            assert!(detect("xterm", "TERM_PROGRAM", "iTerm.app", Some(false), mono).links);
        }
    }

    #[test]
    fn resize_retransmits_even_stationary_marks_once_after_the_screen_clear() {
        use crate::{TuiState, provider_marks::Mark, ui::kitty_overlay};
        let mut state = TuiState::new(
            Default::default(),
            GraphicsMode::KittyGraphics,
            "Rex",
            "Local",
        );
        for y in [5, 7] {
            state.frame.borrow_mut().provider_marks.push(Mark {
                x: 2,
                y,
                provider: vapor_proto::ProviderKind::Claude,
                selected: false,
            });
        }
        let mut previous = Overlay::default();
        for (width, height) in [(96, 21), (108, 21), (108, 24), (96, 21)] {
            let area = Rect::new(0, 0, width, height);
            let frame = kitty_overlay(&state, area);
            let commands = frame.changes(&previous);
            assert_eq!(commands.matches("a=T,").count(), 1, "{area:?}");
            assert_eq!(commands.matches("a=p,").count(), 1);
            assert!(!commands.contains("d=A"));
            assert!(kitty_overlay(&state, area).changes(&frame).is_empty());
            previous = frame;
        }
        state.graphics_mode = GraphicsMode::UnicodeTruecolor;
        let plain = kitty_overlay(&state, Rect::new(0, 0, 96, 21));
        assert_eq!(plain.changes(&previous).matches("d=I,").count(), 1);
        let resized = kitty_overlay(&state, Rect::new(0, 0, 108, 21));
        assert!(resized.changes(&plain).is_empty());
    }

    #[test]
    fn panning_reuses_uploaded_pixels_and_exit_releases_the_image() {
        use ratatui::layout::Rect;
        let image = KittyImage::new(255, &Pixmap::new(24, 12).unwrap()).unwrap();
        let pan = |x| {
            let mut next = Overlay::default();
            next.place_region(
                &image,
                Rect::new(3, 2, 6, 3),
                tiny_skia::IntRect::from_xywh(x, 3, 12, 6),
            );
            next
        };
        let a = pan(0);
        let b = pan(12);
        let first = a.changes(&Overlay::default());
        assert!(first.contains("a=T,") && first.contains("x=0,y=3,w=12,h=6,"));
        let moved = b.changes(&a);
        assert!(moved.contains("a=p,") && moved.contains("x=12,y=3,w=12,h=6,"));
        assert!(!moved.contains("a=T,"));
        assert!(b.changes(&b).is_empty());
        assert!(Overlay::default().changes(&b).contains("a=d,d=I,"));
    }

    #[test]
    fn overlay_transfers_once_and_cleans_only_our_placements() {
        let empty = Overlay::default();
        assert!(empty.changes(&empty).is_empty());
        let image = KittyImage::new(3, &Pixmap::new(1, 1).unwrap()).unwrap();
        let id = image.id;
        let mut initial = Overlay::default();
        initial.place(&image, Rect::new(0, 0, 2, 1));
        initial.place(&image, Rect::new(2, 5, 2, 1));
        let start = initial.changes(&empty);
        assert_eq!(start.matches("a=T,").count(), 1);
        assert_eq!(start.matches("a=p,").count(), 1);
        assert_eq!(start.matches("C=1,q=2").count(), 2);
        assert!(initial.changes(&initial).is_empty());
        let mut moved = Overlay::default();
        moved.place(&image, Rect::new(0, 8, 2, 1));
        let update = moved.changes(&initial);
        assert!(update.contains(&format!("a=d,d=i,i={id},")));
        assert!(update.contains("\x1b[9;1H\x1b_Ga=p,"));
        assert!(!update.contains("a=T,"));
        assert_eq!(
            empty.changes(&moved),
            format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
        );
    }
}

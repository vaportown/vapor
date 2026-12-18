// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Terminal rendering of approved vector surfaces. Keep one bounded raster between frames.
use crate::{
    GraphicsMode, TuiState,
    graphics::{KittyImage, Overlay},
};
use ratatui::{Frame, layout::Rect, style::Color};
use std::sync::Arc;
use tiny_skia::Pixmap;
use vapor_proto::ViewNode;

pub(crate) fn find(node: &ViewNode) -> Option<&ViewNode> {
    match node {
        ViewNode::Canvas2D { .. } => Some(node),
        ViewNode::Stack { children, .. } => children.iter().find_map(find),
        ViewNode::IconTile {
            child: Some(child), ..
        } => find(child),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct Raster {
    pixels: Arc<Pixmap>,
    node: ViewNode,
    rows: u16,
    kitty: Option<KittyImage>,
    columns: u16,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CanvasCache {
    raster: Option<Raster>,
    placement: Option<Rect>,
}

impl CanvasCache {
    pub(crate) fn clear_placement(&mut self) {
        self.placement = None;
    }

    pub(crate) fn overlay(&self, out: &mut Overlay) {
        if let Some(region) = self.placement
            && let Some(image) = self.raster.as_ref().and_then(|r| r.kitty.as_ref())
        {
            out.place(image, region);
        }
    }
}

pub(crate) fn draw(frame: &mut Frame, state: &TuiState, area: Rect, node: &ViewNode) -> bool {
    let Some(
        node @ ViewNode::Canvas2D {
            width,
            height,
            commands,
        },
    ) = find(node)
    else {
        return false;
    };
    if area.is_empty()
        || !(1..=1024).contains(width)
        || !(1..=1024).contains(height)
        || commands.len() > 2048
    {
        return false;
    }
    let target = fit(area, *width, *height);
    let (columns, rows) = (target.width, target.height);
    let mut cache = state.canvas.borrow_mut();
    if cache
        .raster
        .as_ref()
        .is_none_or(|r| r.node != *node || r.columns != columns || r.rows != rows)
    {
        let Some(pixels) = vapor_app_core::icons::render_canvas_preview(
            *width,
            *height,
            u32::from(columns) * 6,
            u32::from(rows) * 12,
            commands,
        ) else {
            return false;
        };
        cache.raster = Some(Raster {
            node: node.clone(),
            columns,
            rows,
            pixels: Arc::new(pixels),
            kitty: None,
        });
    }
    let Some(raster) = cache.raster.as_mut() else {
        return false;
    };
    if state.graphics_mode == GraphicsMode::KittyGraphics && raster.kitty.is_none() {
        raster.kitty = KittyImage::new(2, &raster.pixels);
    }
    draw_pixels(frame, target, &raster.pixels, state.no_color);
    cache.placement = Some(target);
    true
}

/// Keep the same aspect ratio in cells approximately twice as tall as
/// they are wide. Leave room for the caption on either rendering backend.
pub(crate) fn fit(area: Rect, width: u32, height: u32) -> Rect {
    if area.is_empty() || width == 0 || height == 0 {
        return Rect::default();
    }
    let max_rows = u32::from(area.height.min(12));
    let cols = (max_rows * 2 * width / height).clamp(1, u32::from(area.width.min(48)));
    let rows = (cols * height).div_ceil(2 * width).clamp(1, max_rows);
    Rect::new(area.x, area.y, cols as u16, rows as u16)
}

// Map only pixels to shade glyphs. A block in a title, code sample, or draft
// is text and must survive the final styling pass unchanged.
fn shade(upper: [u8; 3], lower: [u8; 3]) -> &'static str {
    let luma =
        |[r, g, b]: [u8; 3]| (54 * u16::from(r) + 183 * u16::from(g) + 19 * u16::from(b)) >> 8;
    let (a, b) = (luma(upper), luma(lower));
    if a.abs_diff(b) >= 64 {
        return if a > b { "▀" } else { "▄" };
    }
    match (a + b) / 2 {
        0..32 => " ",
        32..96 => "░",
        96..160 => "▒",
        160..224 => "▓",
        _ => "█",
    }
}

/// Keep a cell preview even on Kitty. Multiplexers and remote sessions can
/// silently ignore a graphics command.
pub(crate) fn draw_pixels(frame: &mut Frame, area: Rect, pixels: &Pixmap, no_color: bool) {
    draw_region(frame, area, pixels, None, no_color);
}

/// Sample a source rectangle in place. A pan must not allocate another raster.
pub(crate) fn draw_region(
    frame: &mut Frame,
    area: Rect,
    pixels: &Pixmap,
    crop: Option<tiny_skia::IntRect>,
    no_color: bool,
) {
    if area.is_empty() {
        return;
    }
    let Some(whole) = tiny_skia::IntRect::from_xywh(0, 0, pixels.width(), pixels.height()) else {
        return;
    };
    let Some(region) = crop.unwrap_or(whole).intersect(&whole) else {
        return;
    };
    let bg = vapor_proto::surface::PANEL.rgb;
    let rgb = |x: u16, y: u16| {
        let px = region.x() as u32
            + (u32::from(x) * 2 + 1) * region.width() / (2 * u32::from(area.width));
        let py = region.y() as u32
            + (u32::from(y) * 2 + 1) * region.height() / (4 * u32::from(area.height));
        let p = pixels.pixel(px, py).expect("point inside raster");
        let a = 255 - u16::from(p.alpha());
        let blend = |v: u8, b: u8| v.saturating_add(((u16::from(b) * a + 127) / 255) as u8);
        [
            blend(p.red(), bg[0]),
            blend(p.green(), bg[1]),
            blend(p.blue(), bg[2]),
        ]
    };
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &mut frame.buffer_mut()[(area.x + x, area.y + y)];
            let upper = rgb(x, 2 * y);
            let lower = rgb(x, 2 * y + 1);
            if no_color {
                cell.reset();
                cell.set_symbol(shade(upper, lower));
            } else {
                let color = |[r, g, b]: [u8; 3]| Color::Rgb(r, g, b);
                cell.set_symbol("▀")
                    .set_fg(color(upper))
                    .set_bg(color(lower));
            }
        }
    }
}

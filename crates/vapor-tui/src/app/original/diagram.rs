// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read one verified, local diagram. The source is inert terminal text. Only
//! geometry we construct here can reach the graphics protocol.
use super::{Document, Frame, KittyImage, Rect, Style, TuiState, color, surface};
use crate::{GraphicsMode, document::source_text};
use ratatui::text::Line;
use tiny_skia::{Paint, PathBuilder, Pixmap, Stroke, Transform};

pub struct Diagram {
    pub(super) body: Document,
    flow: Option<Flow>,
}

impl Diagram {
    pub(super) fn decode(kind: &str, data: &[u8]) -> Option<Self> {
        let source = std::str::from_utf8(data).ok()?;
        if source.trim().is_empty() || data.len() > vapor_proto::chapters::MAX_ORIGINAL_BYTES {
            return None;
        }
        let mut flow = None;
        let heading = match kind {
            "text/vnd.mermaid" => {
                flow = Flow::parse(source);
                "Mermaid source"
            }
            "application/vnd.vapor.diagram+json" => {
                if let Some(body) = Document::attached_sketch(source) {
                    return Some(Self { body, flow });
                }
                "Diagram source"
            }
            "image/svg+xml" => "SVG source",
            _ => return None,
        };
        let mut body = Document::default();
        body.push(heading, Style::new().fg(color(surface::MUTED)));
        body.push("\n", Style::default());
        body.push(&source_text(source), Style::default());
        Some(Self { body, flow })
    }

    pub(super) fn overlay(&self) -> Option<&KittyImage> {
        self.flow.as_ref()?.pixels.as_ref()
    }

    pub(super) fn draw(&self, state: &TuiState, frame: &mut Frame, mut area: Rect) -> Rect {
        if let Some(flow) = &self.flow
            && area.height >= 5
            && area.width >= flow.width
        {
            let chart = Rect::new(area.x, area.y, flow.width, 3);
            let native = state.graphics_mode == GraphicsMode::KittyGraphics
                && !state.no_color
                && flow.pixels.is_some();
            if native {
                state.frame.borrow_mut().attachment = Some(chart);
            }
            let rows = if native { &flow.labels } else { &flow.outline };
            for (i, row) in rows.iter().enumerate() {
                frame.render_widget(
                    Line::styled(row.as_str(), Style::new().fg(color(surface::ACCENT))),
                    Rect::new(area.x, area.y + i as u16, area.width, 1),
                );
            }
            area.y += 3;
            area.height -= 3;
        }
        area
    }
}

// A single left-to-right chain has an unambiguous layout. Do not interpret
// directives, markup, duplicate node IDs, branches or arbitrary Mermaid code.
struct Flow {
    width: u16,
    outline: [String; 3],
    labels: [String; 3],
    pixels: Option<KittyImage>,
}

impl Flow {
    fn parse(source: &str) -> Option<Self> {
        if source.len() > 512 {
            return None;
        }
        let source = source.trim();
        let (header, edges) = source.split_once(['\n', ';'])?;
        if !matches!(header.trim(), "graph LR" | "flowchart LR") {
            return None;
        }
        let mut nodes = Vec::new();
        let mut ids = Vec::new();
        let mut width = 0;
        for node in edges.trim().trim_end_matches(';').split("-->") {
            let node = node.trim();
            let (id, label) = if let Some((id, text)) = node.split_once('[') {
                (id, text.strip_suffix(']')?)
            } else {
                (node, node)
            };
            if id.is_empty()
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || ids.contains(&id)
                || label.trim().is_empty()
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
            {
                return None;
            }
            width += label.len() + 4 + if nodes.is_empty() { 0 } else { 3 };
            if width > 96 || nodes.len() >= 8 {
                return None;
            }
            ids.push(id);
            nodes.push(label);
        }
        if nodes.len() < 2 {
            return None;
        }
        let mut outline = [String::new(), String::new(), String::new()];
        let mut labels = String::new();
        let mut path = PathBuilder::new();
        // Each border occupies its own cell. Leave the label cells transparent
        // so the terminal renders text in the person's chosen font.
        for label in nodes {
            if !labels.is_empty() {
                let x = labels.len() as f32 * 10.0;
                path.move_to(x, 30.0);
                path.line_to(x + 28.0, 30.0);
                path.move_to(x + 20.0, 23.0);
                path.line_to(x + 28.0, 30.0);
                path.line_to(x + 20.0, 37.0);
                labels.push_str("   ");
                outline[0].push_str("   ");
                outline[1].push_str("──→");
                outline[2].push_str("   ");
            }
            let x = labels.len() as f32 * 10.0;
            let right = x + (label.len() + 4) as f32 * 10.0;
            path.move_to(x + 12.0, 10.0);
            path.line_to(right - 12.0, 10.0);
            path.quad_to(right - 5.0, 10.0, right - 5.0, 17.0);
            path.line_to(right - 5.0, 43.0);
            path.quad_to(right - 5.0, 50.0, right - 12.0, 50.0);
            path.line_to(x + 12.0, 50.0);
            path.quad_to(x + 5.0, 50.0, x + 5.0, 43.0);
            path.line_to(x + 5.0, 17.0);
            path.quad_to(x + 5.0, 10.0, x + 12.0, 10.0);
            path.close();
            let line = "─".repeat(label.len() + 2);
            outline[0].push_str(&format!("╭{line}╮"));
            outline[1].push_str(&format!("│ {label} │"));
            outline[2].push_str(&format!("╰{line}╯"));
            labels.push_str(&format!("  {label}  "));
        }
        let mut canvas = Pixmap::new(width as u32 * 10, 60)?;
        let mut paint = Paint::default();
        let [r, g, b] = surface::ACCENT.rgb;
        paint.set_color_rgba8(r, g, b, 255);
        canvas.stroke_path(
            &path.finish()?,
            &paint,
            &Stroke {
                width: 2.0,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
        Some(Self {
            width: width as u16,
            outline,
            labels: [String::new(), labels, String::new()],
            pixels: KittyImage::new(9, &canvas),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unambiguous_chain_reaches_the_pixel_renderer() {
        let flow = Flow::parse("flowchart LR;A[Review] --> B[Save] --> C[Done]").unwrap();
        assert!(flow.pixels.is_some());
        assert_eq!(flow.outline[1], "│ Review │──→│ Save │──→│ Done │");
        assert_eq!(flow.labels[1].len(), usize::from(flow.width));
        for source in [
            "graph LR\nA-->B\nB-->C",
            "graph LR\nA-->B-->A",
            "graph LR\nA-->B\nclick A callback",
            "graph LR\nA-->B[<b>message</b>]",
            "graph LR\nA-->B\n\u{1b}01",
            "flowchart LR\nX-->\u{202e}Hidden",
            "graph LR\nA-->B-->C-->D-->E-->F-->G-->H-->I",
        ] {
            let diagram = Diagram::decode("text/vnd.mermaid", source.as_bytes()).unwrap();
            assert!(diagram.overlay().is_none());
            assert!(!diagram.body.text().contains(['\u{1b}', '\u{202e}']));
        }
    }

    #[test]
    fn fallback_is_inert_text_and_bounded_before_layout() {
        let source = "<svg><text>[ignored](https://example.invalid)</text></svg>";
        let svg = Diagram::decode("image/svg+xml", source.as_bytes()).unwrap();
        assert!(svg.body.text().ends_with(source));
        assert!(svg.overlay().is_none());
        assert!(Diagram::decode("text/vnd.mermaid", &[0xff]).is_none());
        assert!(Diagram::decode("text/vnd.mermaid", b"\n\t").is_none());
        assert!(Diagram::decode("image/svg+xml", &vec![b'a'; 65537]).is_none());
    }
}

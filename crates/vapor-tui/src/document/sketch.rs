// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An inert, fixed-cell projection of vapor-diagrams sketches. Never run an
//! external renderer or interpret embedded markup. The reader owns the source.
use super::*;
use serde::Deserialize;

const WIDTH: usize = 72;
const HEIGHT: usize = 26;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sketch {
    layout: String,
    id: String,
    aria_label: String,
    width: f64,
    height: f64,
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(flatten)]
    shape: Shape,
    copies: Option<u8>,
    #[serde(rename = "cue")]
    _cue: Option<String>,
    size: Option<f64>,
    align: Option<String>,
    dashed: Option<bool>,
    font: Option<String>,
    color: Option<String>,
}

impl Item {
    fn valid(&self, height: f64) -> bool {
        if !matches!(self.font.as_deref(), None | Some("draw" | "mono"))
            || !matches!(
                self.color.as_deref(),
                None | Some("ink" | "purple" | "orange" | "blue")
            )
            || !matches!(
                self.align.as_deref(),
                None | Some("start" | "middle" | "end")
            )
            || !(4.0..=256.0).contains(&self.size.unwrap_or(36.0))
            || !(1..=32).contains(&self.copies.unwrap_or(1))
        {
            return false;
        }
        let extra = f64::from(self.copies.unwrap_or(1) - 1);
        match self.shape {
            Shape::Box {
                x, y, height: h, ..
            }
            | Shape::Pill {
                x, y, height: h, ..
            } => self.align.is_none() && x >= 19.0 * extra && y + h + 16.0 * extra <= height,
            Shape::Label { .. } => extra == 0.0,
            Shape::Arrow { .. } | Shape::Frame { .. } => extra == 0.0 && self.align.is_none(),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Shape {
    Frame {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    Box {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        text: String,
    },
    Pill {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        text: String,
    },
    Label {
        x: f64,
        y: f64,
        text: String,
    },
    Arrow {
        points: Vec<[f64; 2]>,
        head: Option<String>,
    },
}

fn readable(s: &str, limit: usize) -> bool {
    !s.trim().is_empty()
        && s.len() <= limit
        && source_text(s) == s
        && crate::forum_panel::clean(s, true) == s
        && !s.contains('\t')
}

impl Sketch {
    // A terminal cell is roughly twice as tall as it is wide. Preserve
    // wide layouts without spending half a terminal on an empty border.
    fn rows(&self) -> usize {
        ((WIDTH as f64 * 0.5 * self.height / self.width).round() as usize).clamp(10, HEIGHT)
    }

    fn position(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        if !(0.0..=self.width).contains(&x) || !(0.0..=self.height).contains(&y) {
            return None;
        }
        Some((
            (x / self.width * (WIDTH - 1) as f64).round() as usize,
            (y / self.height * (self.rows() - 1) as f64).round() as usize,
        ))
    }

    fn valid(&self) -> bool {
        self.layout == "sketch"
            && readable(&self.id, 128)
            && readable(&self.aria_label, 1024)
            && (32.0..=8192.0).contains(&self.width)
            && (32.0..=8192.0).contains(&self.height)
            && (0.25..=8.0).contains(&(self.width / self.height))
            && (1..=128).contains(&self.items.len())
            && self
                .items
                .iter()
                .map(|item| usize::from(item.copies.unwrap_or(1)))
                .sum::<usize>()
                <= 256
            && self.items.iter().all(|item| item.valid(self.height))
            && self
                .items
                .iter()
                .map(|item| &item.shape)
                .all(|shape| match shape {
                    Shape::Arrow { points, head } => {
                        (2..=4).contains(&points.len())
                            && matches!(head.as_deref(), None | Some("arrow" | "none"))
                            && points.iter().all(|p| self.position(p[0], p[1]).is_some())
                    }
                    Shape::Label { x, y, text } => {
                        self.position(*x, *y).is_some() && readable(text, 512)
                    }
                    Shape::Frame {
                        x,
                        y,
                        width,
                        height,
                    }
                    | Shape::Box {
                        x,
                        y,
                        width,
                        height,
                        ..
                    }
                    | Shape::Pill {
                        x,
                        y,
                        width,
                        height,
                        ..
                    } => {
                        *width >= 1.0
                            && *height >= 1.0
                            && self.position(*x, *y).is_some()
                            && self.position(x + width, y + height).is_some()
                            && match shape {
                                Shape::Box { text, .. } | Shape::Pill { text, .. } => {
                                    readable(text, 512)
                                }
                                _ => true,
                            }
                    }
                })
    }

    /// Sample lines and quadratic or cubic curves in document coordinates.
    /// The stroke is under the labels, which stay legible in monochrome.
    fn grid(&self) -> Option<String> {
        let mut rows = [[' '; WIDTH]; HEIGHT];
        let mut heads = Vec::new();
        for item in &self.items {
            let shape = &item.shape;
            let Shape::Arrow { points, head } = shape else {
                continue;
            };
            let mut prior = self.position(points[0][0], points[0][1])?;
            let mut tip = '→';
            for step in 1..=144 {
                let t = f64::from(step) / 144.0;
                let mut p = [[0.0; 2]; 4];
                p[..points.len()].copy_from_slice(points);
                for level in (1..points.len()).rev() {
                    for i in 0..level {
                        let next = p[i + 1];
                        for (v, end) in p[i].iter_mut().zip(next) {
                            *v += t * (end - *v);
                        }
                    }
                }
                let (x, y) = self.position(p[0][0], p[0][1])?;
                if (x, y) == prior {
                    continue;
                }
                let horizontal = prior.0 != x;
                tip = if horizontal {
                    if x > prior.0 { '→' } else { '←' }
                } else if y > prior.1 {
                    '↓'
                } else {
                    '↑'
                };
                rows[y][x] = if item.dashed == Some(true) {
                    '·'
                } else if horizontal && prior.1 == y {
                    '─'
                } else if horizontal {
                    '·'
                } else {
                    '│'
                };
                prior = (x, y);
            }
            if head.as_deref() != Some("none") {
                heads.push((prior, tip));
            }
        }
        for item in &self.items {
            let shape = &item.shape;
            let (x, y, text, limit) = match shape {
                Shape::Arrow { .. } => continue,
                Shape::Label { x, y, text } => (*x, *y, text, WIDTH),
                Shape::Frame {
                    x,
                    y,
                    width,
                    height,
                }
                | Shape::Box {
                    x,
                    y,
                    width,
                    height,
                    ..
                }
                | Shape::Pill {
                    x,
                    y,
                    width,
                    height,
                    ..
                } => {
                    let (l, t) = self.position(*x, *y)?;
                    let (r, b) = self.position(x + width, y + height)?;
                    if r < l + 3 || b < t + 2 {
                        return None;
                    }
                    let corners = if matches!(shape, Shape::Box { .. }) {
                        ['┌', '┐', '└', '┘']
                    } else {
                        ['╭', '╮', '╰', '╯']
                    };
                    for j in [t, b] {
                        rows[j][l + 1..r].fill('─');
                    }
                    [rows[t][l], rows[t][r], rows[b][l], rows[b][r]] = corners;
                    if let Some(copies) = item.copies.filter(|n| *n > 1) {
                        let badge = format!("×{copies}");
                        if badge.chars().count() >= r - l {
                            return None;
                        }
                        for (cell, c) in rows[t][l + 1..r].iter_mut().zip(badge.chars()) {
                            *cell = c;
                        }
                    }
                    for row in &mut rows[t + 1..b] {
                        row[l] = '│';
                        row[r] = '│';
                    }
                    match shape {
                        Shape::Box { text, .. } | Shape::Pill { text, .. }
                            if text.lines().count() < b - t =>
                        {
                            (x + width / 2.0, y + height / 2.0, text, r - l - 1)
                        }
                        Shape::Frame { .. } => continue,
                        _ => return None,
                    }
                }
            };
            let (cx, cy) = self.position(x, y)?;
            let above = text.lines().count() / 2;
            for (i, line) in text.lines().enumerate() {
                let len = line.chars().count();
                if len > limit
                    || !line
                        .chars()
                        .all(|c| unicode_width::UnicodeWidthChar::width(c) == Some(1))
                {
                    return None;
                }
                let start = cx.checked_sub(match item.align.as_deref() {
                    Some("start") => 0,
                    Some("end") => len,
                    _ => len / 2,
                })?;
                let row = rows.get_mut(cy.checked_sub(above)? + i)?;
                let span = row.get_mut(start..start + len)?;
                if span.iter().any(|c| !c.is_whitespace()) {
                    return None;
                }
                for (cell, c) in span.iter_mut().zip(line.chars()) {
                    *cell = c;
                }
            }
        }
        for ((x, y), tip) in heads {
            if !matches!(rows[y][x], ' ' | '─' | '│' | '·') {
                return None;
            }
            rows[y][x] = tip;
        }
        let text = rows
            .iter()
            .map(|row| row.iter().collect::<String>().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n");
        Some(text.trim_matches('\n').to_owned())
    }
}

impl Document {
    /// Standalone attachments use the same bounded sketch profile as Forum.
    /// Do not wrap arbitrary source in a Markdown fence.
    pub(crate) fn attached_sketch(source: &str) -> Option<Self> {
        if source.len() > 32_768 {
            return None;
        }
        let sketch: Sketch = serde_json::from_str(source).ok()?;
        if !sketch.valid() {
            return None;
        }
        let mut compact = Self::default();
        compact.push("Drawing · ", Style::default().fg(color(surface::MUTED)));
        compact.push(&sketch.aria_label, Style::default());
        let grid = sketch.grid().filter(|grid| !grid.is_empty())?;
        let mut wide = Self::default();
        wide.push(&grid, Style::default().fg(color(surface::ACCENT)));
        wide.push("\n", Style::default());
        wide.push(compact.text(), Style::default());
        wide.narrow = Some((WIDTH, Box::new(compact)));
        Some(wide)
    }
}

// spec[impl forum.page.diagrams]
pub(super) fn draw(
    doc: &mut Document,
    block: &MarkdownBlock,
    source: &str,
    compact: bool,
    allowance: &mut usize,
) -> Option<usize> {
    if block.kind != MarkdownKind::Code || block.info != "vapor-sketch" || block.quote_depth != 0 {
        return None;
    }
    let raw = source.get(block.start as usize..block.end as usize)?;
    if raw.len() > 33_000 {
        return None;
    }
    let fence = raw.trim().strip_prefix("```vapor-sketch")?;
    if !fence.starts_with(['\n', '\r']) || !fence.ends_with("\n```") {
        return None;
    }
    let body = block
        .runs
        .iter()
        .map(|r| r.text.as_str())
        .collect::<String>();
    if body.len() > 32_768 {
        return None;
    }
    let sketch: Sketch = serde_json::from_str(&body).ok()?;
    if !sketch.valid() {
        return None;
    }
    let grid = if compact {
        None
    } else {
        sketch
            .grid()
            .filter(|v| v.len() <= *allowance && !v.is_empty())
    };
    let width = if let Some(grid) = grid {
        *allowance -= grid.len();
        doc.push(&grid, Style::default().fg(color(surface::ACCENT)));
        doc.push("\n", Style::default());
        WIDTH
    } else {
        0
    };
    doc.push("Drawing · ", Style::default().fg(color(surface::MUTED)));
    doc.push(&sketch.aria_label, Style::default());
    Some(width)
}

#[cfg(test)]
mod tests {
    use super::*;
    const DRAFT: &str = r#"```vapor-sketch
{"layout":"sketch","id":"meeting","width":740,"height":218,"ariaLabel":"Review the draft before saving it to a session.",
"items":[{"kind":"box","x":44,"y":54,"width":214,"height":90,"copies":2,"text":"Draft"},
{"kind":"arrow","points":[[284,99],[430,99]]},
{"kind":"label","x":356,"y":58,"size":26,"text":"Review"},
{"kind":"pill","x":462,"y":54,"width":245,"height":90,"color":"purple","text":"Notes"}]}
```"#;

    #[test]
    fn standalone_diagrams_use_the_same_validated_geometry_and_description() {
        let source = DRAFT
            .strip_prefix("```vapor-sketch\n")
            .unwrap()
            .strip_suffix("\n```")
            .unwrap();
        let doc = Document::attached_sketch(source).unwrap();
        assert!(doc.for_width(80).text().contains("→"));
        assert!(doc.for_width(30).text().contains("Review the draft"));
        assert!(!doc.for_width(30).text().contains("╭"));
        assert!(Document::attached_sketch(&source.replace("Draft", "Draft\\u001b")).is_none());
    }

    #[test]
    fn inline_drawing_retains_its_relationship_on_resize() {
        let body = format!("Équipe Notes\n\n{DRAFT}\n\nKeep the note.");
        let doc = Document::read(&body);
        let wide = doc.for_width(80).text();
        assert!(
            wide.contains("Draft")
                && wide.contains("→")
                && wide.contains("╭")
                && wide.contains("×2"),
            "{wide}"
        );
        assert!(wide.lines().count() <= 12, "{wide}");
        let narrow = doc.for_width(35).text();
        assert!(!narrow.contains("╭"), "{narrow}");
        for view in [wide, narrow] {
            assert!(view.contains("Drawing · Review the draft") && view.contains("Keep the note."));
            assert!(!view.contains("items"));
        }
        assert!(source_text(&body).contains("```vapor-sketch"));
    }

    #[test]
    fn border_connections_retain_arrowheads() {
        let doc = Document::read(&DRAFT.replace("430,99", "462,99"));
        assert!(doc.text().contains('→'), "{}", doc.text());
    }
    #[test]
    fn broken_drawings_stay_as_literal_code() {
        for raw in [
            DRAFT.trim_end_matches('`').to_owned(),
            DRAFT.replace("pill", "script"),
            DRAFT.replace(r#""kind":"arrow""#, r#""kind":"arrow","text":"ignored""#),
            DRAFT.replace("copies\":2", "copies\":1000"),
            DRAFT.replace("Review the draft", "Hello\\u200bthere"),
            DRAFT.replace("Review the draft", "A\\u001b[2J"),
            DRAFT.replace("430,99", "9999,2"),
            DRAFT.replace("284,99", "284"),
            DRAFT.replace("vapor-sketch", "json"),
        ] {
            let doc = Document::read(&raw);
            assert!(doc.text().contains("items"), "{}", doc.text());
            assert!(!doc.text().contains('\u{1b}'));
        }
    }
}

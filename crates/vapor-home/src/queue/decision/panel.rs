// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.show-all] The controls and dimensions stay in the text layer.

use super::*;

impl Decisions {
    pub(in crate::queue) fn head(&self) -> Option<Head> {
        let ((id, seen), panel) = self.panel.as_ref()?;
        let name = match panel {
            Panel::Question => "Request info",
            _ => "Before and after",
        };
        let back = format!("decision back {id} {seen}");
        Some(
            Head {
                name,
                ..Head::of(Which::Queue)
            }
            .tap(back),
        )
    }

    pub(in crate::queue) fn foot(&self) -> Option<Foot> {
        let ((id, seen), panel) = self.panel.as_ref()?;
        let dim = |text| Token::new(Tone::Dim, text);
        let keys = match panel {
            Panel::Question if self.editing() => vec![
                dim("↵ send question")
                    .or(1, "↵ send")
                    .tap(format!("decision send {id} {seen}")),
            ],
            Panel::Images { view, .. } => {
                let mut keys = vec![dim("← before · → after").or(1, "←→ inspect").or(3, "")];
                if *view != View::Both {
                    keys.push(dim("↵ both").tap(format!("decision both {id} {seen}")));
                }
                keys
            }
            _ => Vec::new(),
        };
        let back = dim("Esc back")
            .or(4, "Esc")
            .tap(format!("decision back {id} {seen}"));
        Some(Foot {
            left: keys,
            right: vec![back],
        })
    }

    pub(in crate::queue) fn lines(&self, home: &Home, cx: &Cx) -> Option<Vec<Line>> {
        let (revision, panel) = self.panel.as_ref()?;
        let need = self.current(home)?;
        let mut lines = open_title(need, home, cx, 1);
        let mut request = request_rows(need, cx.width.into());
        let text = matches!(panel, Panel::Text | Panel::Failed) || !cx.pictures;
        if text && !matches!(panel, Panel::Question) {
            request.extend(details(need, cx.width.into(), Tone::Dim));
        } else {
            // Preserve the recommendation and consequence when they fit.
            // The original, scrollable question is one Esc away.
            let (reserve, keep) = match panel {
                Panel::Question => (10, 2),
                // The title and controls take two rows. Leave each stacked
                // image its caption and six rows before adding more prose.
                _ if cx.narrow() => (2 + 2 * (1 + 6), 8),
                _ => (10, 6),
            };
            let rows = usize::from(cx.rows).saturating_sub(reserve).clamp(1, keep);
            if request.len() > rows {
                // The revision follows the agent's description, which can be long.
                let revision = self
                    .comparing()
                    .and_then(|_| request.pop())
                    .filter(|line| line.text().starts_with("Revision "));
                request.truncate(rows - usize::from(revision.is_some()));
                if let Some(line) = request.last_mut() {
                    line.left.push(Piece::new(Tone::Dim, "…"));
                }
                request.extend(revision);
            }
        }
        let back = button(need, "Back", "back", false).or(1, "Back");
        let message = match panel {
            Panel::Question => {
                lines.append(&mut request);
                let draft = self.drafts.get(revision)?;
                if draft.sent {
                    "Sending your question…"
                } else {
                    lines.extend(Line::flow(
                        "",
                        Tone::Dim,
                        "Ask the agent. The decision stays open.",
                        cx.width.into(),
                    ));
                    let mut field = draft
                        .field
                        .lines("", "What do you need to know?", &editor(cx));
                    for line in &mut field {
                        let pieces = line.left.iter_mut().filter_map(|p| match p {
                            Piece::Text { tap, .. } => tap.as_mut(),
                            _ => None,
                        });
                        for tap in line.tap.iter_mut().chain(pieces) {
                            tap.0 = target_for(need, &tap.0);
                        }
                    }
                    lines.extend(field);
                    let send = button(need, "Send question", "send", true).or(1, "Send");
                    lines.push(fit::line(vec![send], vec![back.clone()], cx.width));
                    ""
                }
            }
            Panel::Images { pair, view } if cx.pictures => {
                lines.append(&mut request);
                let choices = [
                    ("Before", "before", View::Before),
                    ("Both", "both", View::Both),
                    ("After", "after", View::After),
                ]
                .map(|(label, action, mode)| {
                    button(need, label, action, *view == mode)
                        .or(1, label)
                        .or(2, "")
                });
                lines.push(fit::line(choices.into(), vec![back.clone()], cx.width));
                comparison(&mut lines, need, pair, *view, cx);
                ""
            }
            Panel::Failed => "Couldn’t display both images. Go back to read the decision.",
            _ if text => "Open Home in Rex with graphics enabled to compare the images.",
            _ => "Loading images…",
        };
        if !message.is_empty() {
            lines.push(fit::line(vec![back], Vec::new(), cx.width));
            lines.extend(Line::flow("", Tone::Dim, message, cx.width.into()));
            lines.append(&mut request);
        }
        let kind = if matches!(panel, Panel::Question) {
            "info"
        } else {
            "compare"
        };
        let name = format!("{} {kind}", key(need));
        for (i, line) in lines.iter_mut().enumerate() {
            line.key.clone_from(&name);
            if i == 0 {
                line.marked = cx.focused && !self.editing();
                line.tap = Some(Tap(target_for(need, "back")));
            } else {
                line.indent = INDENT;
            }
            // Enter can only send from this revision's follow-up field.
            if line.asks {
                line.tap = None;
            }
        }
        Some(lines)
    }
}

fn button(need: &Need, label: &str, action: &str, selected: bool) -> Token {
    let tone = if selected { Tone::On } else { Tone::Title };
    Token::new(tone, format!(" {label} "))
        .tap(target_for(need, action))
        .gap(" ")
}

fn comparison(lines: &mut Vec<Line>, need: &Need, pair: &[Preview; 2], view: View, cx: &Cx) {
    let both = view == View::Both;
    let side_by_side = both && !cx.narrow();
    let width = if side_by_side {
        (cx.width - 2) / 2
    } else {
        cx.width
    };
    let panels = if both && !side_by_side { 2 } else { 1 };
    let space = usize::from(cx.rows).saturating_sub(lines.len());
    // Leave the captions near landscape images on tall screens. The painter
    // makes the exact fit with the terminal's measured cell size.
    let (w, h) = match view {
        View::Before => pair[0].size(),
        View::After => pair[1].size(),
        View::Both => {
            let ((w, h), (other_w, other_h)) = (pair[0].size(), pair[1].size());
            (w.max(other_w), h.max(other_h))
        }
    };
    let (cw, ch) = crate::pictures::CELL;
    let pixels = u64::from(width) * u64::from(cw) * u64::from(h);
    let wanted = pixels.div_ceil(u64::from(w) * u64::from(ch)).clamp(1, 128) as usize;
    let rows = (space / panels).saturating_sub(1).clamp(1, wanted);
    let [before, after] = [("Before", "before"), ("After", "after")];
    let column = |preview: &Preview, (name, action): (&str, &str)| {
        let (w, h) = preview.size();
        let tap = target_for(need, action);
        let size = format!("  {w}×{h}");
        let size = if name.width() + size.width() <= usize::from(width) {
            size
        } else {
            String::new()
        };
        let label = vec![
            Piece::tap(Tone::Title, name, &tap),
            Piece::new(Tone::Dim, size),
        ];
        let image = Piece::Preview {
            preview: if both {
                preview.paired((width, rows as u16))
            } else {
                preview.clone()
            },
            cells: width,
            tap: Tap(if both { tap } else { target_for(need, "both") }),
        };
        std::iter::once(label).chain(std::iter::repeat_n(vec![image], rows))
    };
    let left = column(&pair[0], before);
    let right = column(&pair[1], after);
    let line = |pieces| Line::new("", pieces);
    match view {
        View::Before => lines.extend(left.map(line)),
        View::After => lines.extend(right.map(line)),
        View::Both if side_by_side => {
            for (mut a, b) in left.zip(right) {
                let gap = usize::from(width) + 2 - a.iter().map(Piece::width).sum::<usize>();
                a.push(Piece::new(Tone::Dim, " ".repeat(gap)));
                a.extend(b);
                lines.push(line(a));
            }
        }
        View::Both => lines.extend(left.chain(right).map(line)),
    }
}

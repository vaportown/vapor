// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Styles for the words of a session. A link keeps its destination in the text.
//! Nothing in a message can create a button or send terminal instructions.
//! Match is the bold face in ordinary rows, including on monochrome terminals.

use super::document::Rows;
use super::*;
use crate::view::{CellWidth, Ground};

/// Wrap the visible text once so a change of style never breaks a word.
#[derive(Default)]
struct Paragraph {
    text: String,
    ends: Vec<(usize, Tone)>,
}

impl Paragraph {
    fn push(&mut self, text: &str, tone: Tone) {
        if !text.is_empty() {
            self.text.push_str(text);
            self.ends.push((self.text.len(), tone));
        }
    }

    fn inline(&mut self, mut rest: &str, base: Tone) {
        let mut start = 0;
        while let Some(at) = rest[start..].find(['`', '*', '[']) {
            let pos = start + at;
            let head = &rest[..pos];
            let tail = &rest[pos..];
            start = pos + 1;
            if let Some(after) = tail.strip_prefix('[') {
                // Stop at the next bracket even on a line of incomplete links.
                if !head.ends_with(char::is_alphanumeric)
                    && let Some(end) = after.find(['[', ']'])
                    && let Some(address) = after[end..].strip_prefix("](")
                    && let Some(stop) = address.find([')', '[', ' ', '\t'])
                    && address.as_bytes()[stop] == b')'
                {
                    self.push(head, base);
                    self.push(&after[..end], Tone::Match);
                    self.push(" ", base);
                    self.push(&address[..stop], Tone::Changed);
                    rest = &address[stop + 1..];
                    start = 0;
                }
                continue;
            }
            let (mark, tone) = if tail.starts_with('`') {
                ("`", Tone::Changed)
            } else {
                // Keep path globs, multiplication, and unmatched markers literal.
                if head.ends_with(['/', '*']) || head.ends_with(char::is_alphanumeric) {
                    continue;
                }
                if tail.starts_with("**") {
                    start += 1;
                    ("**", Tone::Match)
                } else {
                    ("*", Tone::Match)
                }
            };
            let after = &tail[mark.len()..];
            if after.starts_with(char::is_whitespace) {
                continue;
            }
            if let Some((value, next)) = after.split_once(mark)
                && !value.is_empty()
                && !value.ends_with(char::is_whitespace)
            {
                self.push(head, base);
                self.push(value, tone);
                rest = next;
                start = 0;
            }
        }
        self.push(rest, base);
    }

    fn rows(self, out: &mut Rows, width: usize, marker: &str, code: bool) {
        let indent = marker.width().min(width.saturating_sub(2));
        let mut spans = self.ends.into_iter().peekable();
        let mut cursor = 0;
        for (i, text) in wrap(&self.text, width - indent, 0).into_iter().enumerate() {
            if i == 0 && indent > 0 {
                out.span(Tone::Dim, marker);
            }
            // wrap drops the space at a word break.
            cursor += self.text[cursor..].find(&text).unwrap_or_default();
            let end = cursor + text.len();
            while cursor < end {
                let Some(&(limit, tone)) = spans.peek() else {
                    break;
                };
                if limit <= cursor {
                    spans.next();
                    continue;
                }
                let next = limit.min(end);
                out.span(tone, &self.text[cursor..next]);
                cursor = next;
            }
            out.finish(
                if i == 0 { 0 } else { indent as u16 },
                if code { Ground::Soft } else { Ground::None },
            );
        }
    }
}

/// Block markers only count at the start of a line. Indentation and Markdown
/// punctuation inside a code block belong to the code.
pub(super) fn render(out: &mut Rows, text: &str, width: usize) {
    let mut fence = None;
    for line in text.lines() {
        let expanded = line.replace('\t', "    ");
        let body = expanded.trim_start();
        let space = &expanded[..expanded.len() - body.len()];
        let mut paragraph = Paragraph::default();
        if let Some(mark) = fence {
            if body
                .strip_prefix(mark)
                .is_some_and(|end| end.trim().is_empty())
            {
                fence = None;
                continue;
            }
            paragraph.push(&expanded, Tone::Text);
            paragraph.rows(out, width, "", true);
            continue;
        }
        if let Some(mark) = ["```", "~~~"]
            .into_iter()
            .find(|mark| body.starts_with(mark))
        {
            fence = Some(mark);
            let language = body[mark.len()..].trim();
            if !language.is_empty() {
                paragraph.push(language, Tone::Dim);
                paragraph.rows(out, width, "", true);
            }
            continue;
        }
        let heading = body.trim_start_matches('#');
        let number = body.trim_start_matches(|c: char| c.is_ascii_digit());
        let mut marker = String::new();
        let mut tone = Tone::Text;
        let value = if (1..=6).contains(&(body.len() - heading.len())) && heading.starts_with(' ') {
            tone = Tone::Match;
            heading.trim_start()
        } else if space.len() + 4 <= width
            && (body.starts_with("- ") || body.starts_with("* ") || body.starts_with("+ "))
        {
            marker = format!("{space}• ");
            &body[2..]
        } else if body.starts_with("> ") && space.len() + 4 <= width {
            marker = format!("{space}│ ");
            tone = Tone::Quiet;
            &body[2..]
        } else if number.len() < body.len()
            && number.starts_with(". ")
            && expanded.len() - number.len() + 4 <= width
        {
            marker = expanded[..expanded.len() - number.len() + 2].to_owned();
            &number[2..]
        } else {
            &expanded
        };
        paragraph.inline(value, tone);
        paragraph.rows(out, width, &marker, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.open]
    #[test]
    fn prose_wraps_with_styles_and_code_keeps_its_punctuation() {
        let mut rows = Rows::default();
        render(
            &mut rows,
            "## Changes\n- **Two workers** held `lock`.\n> [test](a.rs)\n```rust\n  **v = 2;\n```\n**unfinished\nsrc/**/*.rs",
            14,
        );
        let rows: Vec<_> = (0..rows.len()).map(|i| rows.line(i)).collect();
        assert_eq!(
            rows.iter().map(Line::text).collect::<Vec<_>>(),
            [
                "Changes",
                "• Two workers",
                "held lock.",
                "│ test a.rs",
                "rust",
                "  **v = 2;",
                "**unfinished",
                "src/**/*.rs"
            ]
        );
        for piece in [&rows[0].left[0], &rows[1].left[1]] {
            let Piece::Text { tone, .. } = piece else {
                panic!()
            };
            assert!(crate::theme::Theme::default().look(*tone).bold, "{piece:?}");
        }
        assert_eq!(rows[2].indent, 2);
        assert_eq!(rows[2].left[1], Piece::new(Tone::Changed, "lock"));
        assert_eq!(rows[5].ground, Ground::Soft);
    }

    proptest::proptest! {
        // [sessions.open] [screen.widths]
        #[test]
        fn arbitrary_markup_fits(text in "[界🦀a **#`~+_>0.()\\[\\]\\t\\n\\u{301}]{0,200}", width in 8usize..80) {
            let mut rows = Rows::default();
            render(&mut rows, &text, width);
            for row in (0..rows.len()).map(|i| rows.line(i)) {
                proptest::prop_assert!(usize::from(row.indent) + row.left.iter().map(Piece::width).sum::<usize>() <= width);
                proptest::prop_assert!(row.tap.is_none());
            }
        }
    }
}

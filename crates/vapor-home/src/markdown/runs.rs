// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Wrap the complete sentence once. A style boundary is neither a word
//! boundary nor a place to start a new line in the clipboard.

use super::*;
use crate::view::{Join, flow, letters};

#[derive(Debug)]
struct Span {
    end: usize,
    mark: Inline,
    web: Option<WebLink>,
}

#[derive(Default, Debug)]
pub(super) struct Runs {
    pub text: String,
    spans: Vec<Span>,
}

/// [missions.stop] Show a local file beside its label without adding an open action.
/// Keep escapes in a URI, and never present a remote host as a local path.
fn local_file(url: &str) -> Option<&str> {
    let address = url.split(['?', '#']).next()?;
    let path = address.strip_prefix("file://")?;
    if !path.starts_with('/') || path.starts_with("//") || Safe::new(path).as_str() != path {
        return None;
    }
    Some(if path.contains('%') { address } else { path })
}

impl Runs {
    pub fn has_link(&self) -> bool {
        self.spans.iter().any(|span| span.web.is_some())
    }

    pub fn push(&mut self, text: &str, mark: Inline, web: Option<&WebLink>) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        let end = self.text.len();
        if let Some(last) = self.spans.last_mut()
            && last.mark == mark
            && last.web.as_ref() == web
        {
            last.end = end;
        } else {
            self.spans.push(Span {
                end,
                mark,
                web: web.cloned(),
            });
        }
    }

    /// Preserve emphasis and code in a named link. For an autolink, replace only
    /// its caption. Local paths stay readable without becoming browser actions.
    pub fn link(&mut self, label: Self, url: &str, mark: Inline) {
        let Some(link) = WebLink::parse(url) else {
            if label.text.is_empty() {
                self.push(Safe::new(url).as_str(), mark, None);
            } else {
                let caption = label.text.trim();
                let path = local_file(url).filter(|p| *p != caption && url != caption);
                self.append(label);
                if let Some(path) = path {
                    self.push(" (", mark, None);
                    self.push(path, Inline { code: true, ..mark }, None);
                    self.push(")", mark, None);
                }
            }
            return;
        };
        self.web(label, link, mark);
    }

    pub fn web(&mut self, mut label: Self, link: WebLink, mark: Inline) {
        let pull = link.pull();
        let caption = label.text.trim();
        let linked = Inline { link: true, ..mark };
        if caption.is_empty() || caption == link.as_str() {
            if let Some(pr) = pull {
                let short = crate::doing::pull_label(Some(&pr.repo), pr.number);
                self.push(
                    &short,
                    Inline {
                        pull: true,
                        ..linked
                    },
                    Some(&link),
                );
            } else {
                self.push(&link.short(), linked, Some(&link));
            }
            return;
        }
        let number = pull.map(|pr| format!("#{}", pr.number));
        let numbered = number.as_ref().is_some_and(|n| {
            caption.strip_prefix("PR ") == Some(&n[1..])
                || caption.match_indices(n).any(|(at, _)| {
                    !caption[at + n.len()..].starts_with(|c: char| c.is_ascii_digit())
                })
        });
        for span in &mut label.spans {
            span.mark.link = true;
            span.mark.pull = numbered;
            span.web = Some(link.clone());
        }
        self.append(label);
        if let Some(number) = number.filter(|_| !numbered) {
            self.push(" ", mark, None);
            self.push(
                &number,
                Inline {
                    pull: true,
                    ..linked
                },
                Some(&link),
            );
        }
    }

    fn append(&mut self, other: Self) {
        let offset = self.text.len();
        self.text.push_str(&other.text);
        self.spans.extend(other.spans.into_iter().map(|mut s| {
            s.end += offset;
            s
        }));
    }

    /// The host's flow routine records which spaces it omits at wraps. Use the
    /// same rows for navigation, hit testing, selection, and terminal output.
    pub fn wrap(&self, tone: Tone, width: usize, hang: usize) -> Vec<Line> {
        let hang = hang.min(width.saturating_sub(2));
        let mut offset = 0;
        let mut span = 0;
        let mut rows = Vec::new();
        for (row, join) in flow(&self.text, width, hang) {
            let mut pieces = Vec::new();
            let indent = if join == Join::Line { 0 } else { hang };
            let words = &row[indent..];
            if indent > 0 {
                pieces.push(Piece::new(tone, &row[..indent]));
            }
            if join == Join::Space {
                offset += self.text[offset..].find(words).unwrap_or(0);
            }
            let mut at = 0;
            while at < words.len() {
                while self.spans[span].end <= offset + at {
                    span += 1;
                }
                let part = &self.spans[span];
                let mut end = (part.end - offset).min(words.len());
                // A combining mark or a joiner can straddle a style change.
                if words.as_bytes().get(end).is_some_and(|b| !b.is_ascii()) {
                    let mut boundary = at;
                    for (letter, _) in letters(&words[at..]) {
                        boundary += letter.len();
                        if boundary >= end {
                            break;
                        }
                    }
                    end = boundary;
                }
                let ink = if part.mark == Inline::default() {
                    tone
                } else {
                    Tone::Markdown(part.mark)
                };
                pieces.push(Piece::Text {
                    tone: ink,
                    text: words[at..end].to_owned(),
                    tap: part.web.as_ref().map(WebLink::tap),
                });
                at = end;
            }
            offset += words.len();
            rows.push(Line::new("", pieces).joined(join));
        }
        rows
    }
}

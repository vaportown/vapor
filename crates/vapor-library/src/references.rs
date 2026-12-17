// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! References in a permitted result. Finding a URL here neither authorizes
//! capture nor starts a request to the site that owns it.

use pulldown_cmark::{Event, Parser, Tag, TagEnd};

#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    Saved { id: String, page: usize },
    Public(String),
}

#[derive(Clone)]
pub struct Chip {
    pub target: Target,
    pub label: String,
}

fn destination(text: &str) -> Option<(Target, String)> {
    if let Some(value) = text.strip_prefix("vapor://library/") {
        let (key, page) = match value.split_once("#page-") {
            None => (value, 0),
            Some((id, n)) if n.bytes().all(|b| b.is_ascii_digit()) => {
                let n = n.parse::<usize>().ok()?;
                if !(1..=1024).contains(&n) {
                    return None;
                }
                (id, n - 1)
            }
            _ => return None,
        };
        if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let label = if page == 0 {
            "Links".to_owned()
        } else {
            format!("Links · p{}", page + 1)
        };
        return Some((
            Target::Saved {
                id: key.to_owned(),
                page,
            },
            label,
        ));
    }
    if !text.starts_with("https://") && !text.starts_with("http://") {
        return None;
    }
    let address = crate::capture::eligible(text)?;
    let url = address.canonical_url();
    Some((Target::Public(url.to_string()), url.domain()?.to_owned()))
}

fn add(chips: &mut Vec<Chip>, text: &str, title: &str) {
    let Some((target, source)) = destination(text) else {
        return;
    };
    if chips.iter().any(|other| other.target == target) {
        return;
    }
    let title = title.trim();
    let label = if title.is_empty() || title == text {
        source
    } else {
        format!("{source} · {title}")
    };
    chips.push(Chip { target, label });
}

// spec[impl library.reader.chip]
pub fn readings(markdown: &str) -> Vec<Chip> {
    let mut chips = Vec::new();
    if markdown.len() > 1024 * 1024 {
        return chips;
    }
    let mut link = None;
    let mut title = String::new();
    let mut hidden = 0usize;
    for event in Parser::new(markdown) {
        if chips.len() == 16 {
            break;
        }
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Image { .. } | Tag::HtmlBlock) => hidden += 1,
            Event::End(TagEnd::CodeBlock | TagEnd::Image | TagEnd::HtmlBlock) => {
                hidden = hidden.saturating_sub(1)
            }
            _ if hidden != 0 => {}
            Event::Start(Tag::Link { dest_url, .. }) => {
                link = Some(dest_url);
                title.clear();
            }
            Event::End(TagEnd::Link) => {
                if let Some(url) = link.take() {
                    add(&mut chips, &url, &title);
                }
            }
            Event::Text(text) if link.is_some() => {
                if title.len() < 256 {
                    title.extend(text.chars().take(64));
                }
            }
            Event::Text(text) => {
                for word in text.split_whitespace() {
                    let address = word
                        .trim_start_matches(['(', '"', '\''])
                        .trim_end_matches([',', '.', ')', ';', '!', '"', '\'']);
                    add(&mut chips, address, "");
                    if chips.len() == 16 {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    chips
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec[verify library.reader.chip]
    #[test]
    fn chips_skip_code_private_urls_images_and_malformed_references() {
        let input = "https://localhost/ [admin](https://user@example.org/) `https://example.org/code`\n\n![skip](https://example.org/img) [not a reading](vapor://library/nope)\n\n```\nhttps://example.org/log\n```";
        assert!(readings(input).is_empty());
        let links =
            readings("[Guide](https://example.org/g?utm_source=reader) https://example.org/g");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].label, "example.org · Guide");
        assert_eq!(
            readings(
                &(0..32)
                    .map(|i| format!("https://example.org/{i} "))
                    .collect::<String>()
            )
            .len(),
            16
        );
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A short, local extract of a saved document. Keep every selected sentence
//! intact, in source order, and label the result as a quotation. This path has
//! no network, model, session history or file access.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::collections::{BTreeMap, BTreeSet};

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() <= 64 && w.chars().count() >= 4)
        .take(36)
        .map(str::to_lowercase)
        .collect()
}

// Ignore syntax, destinations, code, tables, and captions. A paragraph with
// excluded inline material is skipped in full rather than splicing its words.
fn paragraphs(page: &str) -> impl Iterator<Item = String> + '_ {
    let mut current = None::<String>;
    Parser::new_ext(
        page,
        Options::ENABLE_TABLES | Options::ENABLE_MATH | Options::ENABLE_STRIKETHROUGH,
    )
    .filter_map(move |event| {
        match event {
            Event::Start(Tag::Paragraph) => current = Some(String::new()),
            Event::End(TagEnd::Paragraph) => return current.take(),
            Event::Start(Tag::Strong | Tag::Emphasis | Tag::Link { .. }) | Event::End(_) => {}
            Event::Text(text) => {
                if let Some(p) = &mut current {
                    p.push_str(&text)
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(p) = &mut current {
                    p.push(' ')
                }
            }
            _ => current = None,
        }
        None
    })
}

fn sentences(text: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    text.char_indices().filter_map(move |(i, c)| {
        let end = i + c.len_utf8();
        if matches!(c, '。' | '！' | '？')
            || matches!(c, '.' | '!' | '?')
                && (end == text.len() || text[end..].starts_with(char::is_whitespace))
        {
            let s = text[start..end].trim();
            start = end;
            return Some(s);
        }
        None
    })
}

/// Select up to two complete sentences. Prefer terms from the title and
/// recurring topics, penalize repetition, and keep ties in reading order.
/// spec[impl library.reader.summary]
pub fn summary(title: &str, markdown: &str) -> String {
    if markdown.len() > 1024 * 1024 || title.len() > 512 {
        return String::new();
    }
    let topic = words(title);
    let mut candidates = Vec::new();
    let mut occurrences = BTreeMap::<String, usize>::new();
    'pages: for page in markdown.split('\x0c').take(1024) {
        for p in paragraphs(page) {
            for sentence in sentences(&p) {
                if sentence.len() > 600
                    || !(24..=180).contains(&sentence.chars().count())
                    || sentence.contains("://")
                    || sentence.contains(['\u{061c}', '\u{200e}', '\u{200f}'])
                    || sentence
                        .chars()
                        .any(|c| matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                {
                    continue;
                }
                let text = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
                let terms = words(&text);
                for term in &terms {
                    *occurrences.entry(term.clone()).or_default() += 1;
                }
                candidates.push((text, terms));
                if candidates.len() == 256 {
                    break 'pages;
                }
            }
        }
    }
    let mut selected = Vec::new();
    let mut used = BTreeSet::new();
    for _ in 0..2 {
        let mut best = None;
        for (i, (_, terms)) in candidates.iter().enumerate() {
            if terms.is_subset(&used) {
                continue;
            }
            let novel = terms
                .iter()
                .filter(|w| !used.contains(*w) || topic.contains(*w));
            let score = novel
                .map(|term| usize::from(topic.contains(term)) * 8 + occurrences[term].min(5))
                .sum::<usize>()
                * 100
                / (terms.len() + 4);
            if score > best.map_or(0, |(prev, _)| prev) {
                best = Some((score, i));
            }
        }
        let Some((_, i)) = best else { break };
        selected.push(i);
        used.extend(candidates[i].1.iter().cloned());
    }
    if selected.is_empty() {
        return String::new();
    }
    selected.sort_unstable();
    format!(
        "Excerpt · {}",
        selected
            .iter()
            .map(|&i| candidates[i].0.as_str())
            .collect::<Vec<_>>()
            .join(" … ")
    )
}

#[test]
fn prefers_the_named_topic_and_keeps_source_order() {
    let md = "The original schedule appeared in print.\n\n**Starlight** reached the observatory after 3.5 years.\x0cStarlight showed an unexpected shift in the spectrum.";
    assert_eq!(
        summary("Starlight", md),
        "Excerpt · Starlight reached the observatory after 3.5 years. … Starlight showed an unexpected shift in the spectrum."
    );
}
#[test]
fn excludes_non_prose_and_repeated_phrases() {
    let once = "La marea bajará esta tarde en la costa.";
    let md = format!(
        "# Heading in a document is deliberately long.\n\n~~~\nOnly the article should be visible.\n~~~\n\n{once}\n\n{once}"
    );
    assert_eq!(summary("La marea", &md), format!("Excerpt · {once}"));
    assert_eq!(summary("No source", ""), "");
    assert_eq!(
        summary(
            "Title",
            "A line with `code` should be skipped.\n\nhttps://example.org/much-longer-link."
        ),
        ""
    );
}

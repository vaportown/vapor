// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session or Mission can suggest a private app. Only the person can
//! install it. The tab carries neither a definition ID nor any private items.
use crate::portable_app::{AppField, AppLayout};

pub const PREFIX: &str = "draft-v1.";

pub fn installation_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Design<'a> {
    pub nonce: &'a str,
    pub layout: AppLayout,
    pub fields: Vec<AppField>,
}

impl<'a> Design<'a> {
    /// Keep the visible name exact across Rust and Swift. Count Unicode
    /// scalars, reject directional controls, and never trim or normalize.
    pub fn parse(title: &str, target: &'a str) -> Option<Self> {
        if target.len() > 256
            || title.is_empty()
            || title.len() > 256
            || title.chars().count() > 64
            || title.trim() != title
            || title.chars().any(|c| {
                c.is_control()
                    || matches!(c,
                       '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
                       | '\u{2066}'..='\u{2069}' | '\u{feff}')
            })
        {
            return None;
        }
        let (nonce, rest) = target.strip_prefix(PREFIX)?.split_once('.')?;
        if !installation_id(nonce) {
            return None;
        }
        let (layout, names) = rest.split_once('.')?;
        let (layout, group) = match layout {
            "list" => (AppLayout::List, None),
            "cards" => (AppLayout::Cards, None),
            "date" => (AppLayout::Date, Some(AppField::Date)),
            "tag" => (AppLayout::Tag, Some(AppField::Tag)),
            "author" => (AppLayout::Author, Some(AppField::Author)),
            _ => return None,
        };
        // Consuming this iterator rejects both repeats and reordered fields.
        let mut available = [
            ("note", AppField::Note),
            ("url", AppField::Url),
            ("date", AppField::Date),
            ("tag", AppField::Tag),
            ("author", AppField::Author),
        ]
        .into_iter();
        let fields = names
            .split('-')
            .map(|name| {
                available
                    .find(|(key, _)| *key == name)
                    .map(|(_, field)| field)
            })
            .collect::<Option<Vec<_>>>()?;
        if group.is_some_and(|key| !fields.contains(&key)) {
            return None;
        }
        Some(Self {
            nonce,
            layout,
            fields,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: &str = "draft-v1.0123456789abcdef0123456789abcdef.";

    #[test]
    fn proposals_use_only_the_canonical_layout_and_fields() {
        for layout in ["list", "cards", "date", "tag", "author"] {
            let target = format!("{TARGET}{layout}.note-url-date-tag-author");
            let design = Design::parse("Books", &target).unwrap();
            assert_eq!(design.fields.len(), 5);
        }
        for invalid in [
            "date.note",
            "tag.url",
            "author.tag",
            "run.url",
            "cards.title",
            "list.note-note",
            "list.tag-url",
            "list.",
            "cards.-tag",
            "cards.tag-",
            "cards.note.url",
            "cards.note.URL",
            "cards.https://example.org",
            "list.Tag",
        ] {
            assert!(Design::parse("Books", &format!("{TARGET}{invalid}")).is_none());
        }
        let target = format!("{TARGET}cards.url");
        for invalid in [
            target.replace("9a", "9A"),
            target.replace("012", "12"),
            target.replace("v1.", "v2."),
            target.replace('0', "G"),
        ] {
            assert!(Design::parse("Books", &invalid).is_none());
        }
    }

    #[test]
    fn proposal_titles_have_a_shared_scalar_limit() {
        let target = format!("{TARGET}cards.url");
        assert!(Design::parse(&"📖".repeat(64), &target).is_some());
        assert!(Design::parse(&"A".repeat(65), &target).is_none());
        for title in [
            "",
            " Books",
            "Books\u{3000}",
            "x\nx",
            "x\u{85}x",
            "x\u{202e}x",
            "x\u{200b}x",
            "x\u{2069}x",
            "x\u{061c}x",
            "x\u{200f}x",
            "x\u{feff}x",
        ] {
            assert!(Design::parse(title, &target).is_none());
        }
    }
}

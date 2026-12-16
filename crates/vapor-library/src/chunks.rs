// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One page at a time. A search hit can be opened at the matching passage.

use pulldown_cmark::{Event, Options, Parser, Tag};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Chunk {
    pub title: String,
    pub page: Option<u32>,
    pub headings: Vec<String>,
    pub body: String,
}

impl Chunk {
    // spec[impl library.search.heading-path]
    pub fn index_text(&self) -> String {
        let mut text = self.title.clone();
        for field in self.headings.iter().chain([&self.body]) {
            text.push('\n');
            text.push_str(field);
        }
        text
    }
}

/// Only top-level blocks participate in the article outline. Keep original
/// source offsets for tables, equations, lists, and code, including their fences.
// spec[impl library.search.chunks-structured]
pub fn page(title: &str, page: Option<u32>, markdown: &str) -> Result<Vec<Chunk>, &'static str> {
    let mut remaining = 8 * 1024 * 1024_usize;
    if markdown.len() > remaining {
        return Err("limit");
    }
    let options = Options::ENABLE_TABLES | Options::ENABLE_MATH | Options::ENABLE_STRIKETHROUGH;
    let mut blocks = Vec::new();
    let mut headings = Vec::<(u8, String)>::new();
    let mut depth = 0;
    let mut heading = None::<(u8, String)>;
    let mut start = 0;
    for (event, span) in Parser::new_ext(markdown, options).into_offset_iter() {
        if depth == 0 {
            start = span.start;
            if let Event::Start(Tag::Heading { level, .. }) = &event {
                heading = Some((*level as u8, String::new()));
            }
        }
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::Text(s) | Event::Code(s) | Event::InlineMath(s) => {
                if let Some((_, text)) = &mut heading {
                    text.push_str(&s)
                }
            }
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        if let Some((level, text)) = heading.take() {
            headings.retain(|(n, _)| *n < level);
            headings.push((level, text));
            continue;
        }
        let body = markdown[start..span.end].trim();
        if !body.is_empty() {
            if blocks.len() >= 4096 {
                return Err("limit");
            }
            // A long shared heading is repeated for every indexed paragraph.
            for field in headings
                .iter()
                .map(|(_, s)| s.as_str())
                .chain([title, body])
            {
                remaining = remaining.checked_sub(field.len() + 1).ok_or("limit")?;
            }
            blocks.push(Chunk {
                title: title.to_owned(),
                page,
                headings: headings.iter().map(|(_, h)| h.clone()).collect(),
                body: body.to_owned(),
            });
        }
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    // spec[verify library.search.chunks-structured]
    // spec[verify library.search.heading-path]
    fn whole_blocks_with_page_and_ancestors() {
        let code = "```rust\n# sample\n\nfn main() {}\n```";
        let table = "|a|b|\n|-|-|\n|1|2|";
        let math = "$$\nA + B\n= C\n$$";
        let md = format!(
            "# Motion\n\n### **Units** of measure\n\nA result.\n\n{code}\n\n{table}\n\n{math}\n\n## Next\n\nEnd."
        );
        let found = page("Physics", Some(7), &md).unwrap();
        assert_eq!(
            found.iter().map(|c| c.body.as_str()).collect::<Vec<_>>(),
            ["A result.", code, table, math, "End."]
        );
        for hit in &found[..4] {
            assert_eq!(hit.page, Some(7));
            assert_eq!(hit.headings, ["Motion", "Units of measure"]);
            assert!(
                hit.index_text()
                    .starts_with("Physics\nMotion\nUnits of measure\n")
            );
        }
        assert_eq!(found.last().unwrap().headings, ["Motion", "Next"]);
        assert!(
            page("Physics", Some(8), "Next page").unwrap()[0]
                .headings
                .is_empty()
        );
    }
    #[test]
    fn list_and_quote_cannot_change_article_outline() {
        let found = page(
            "Book",
            None,
            "Chapter\n=======\n\n> ## Aside\n> text\n\n- one\n- two\n\nHere.",
        )
        .unwrap();
        assert_eq!(found.len(), 3);
        assert!(
            found
                .iter()
                .all(|h| h.headings == ["Chapter"] && h.page.is_none())
        );
        assert_eq!(found[1].body, "- one\n- two");
    }

    #[test]
    fn reject_index_amplification_before_copying_the_outline() {
        let text = format!("# {}\n\n{}", "a".repeat(32768), "b\n\n".repeat(1024));
        assert_eq!(page("Book", None, &text), Err("limit"));
        assert_eq!(page("Book", None, &"a\n\n".repeat(4097)), Err("limit"));
    }
}

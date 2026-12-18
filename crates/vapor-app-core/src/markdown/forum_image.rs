// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A description supplied by a Forum author. This is not an access grant.
//! Keep the reference inert until the person approves this exact preview.

use super::{MarkdownBlock, MarkdownKind};
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ForumImage {
    pub file: String,
    pub sha256: String,
    pub mime: String,
    pub bytes: u64,
    pub alt: String,
}

impl ForumImage {
    pub fn valid(&self) -> bool {
        self.mime == "image/png"
            && (1..=4 * 1024 * 1024).contains(&self.bytes)
            && self.file.strip_prefix("f_").is_some_and(|f| {
                f.len() == 26
                    && f.bytes()
                        .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
            })
            && self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.alt == self.alt.trim()
            && vapor_proto::selection_effects::identity_text(&self.alt, 256)
    }

    /// Only a complete, standalone fence in the original post may offer a preview.
    /// Do not use rendered runs here. They may contain text from a nested block.
    // spec[impl forum.page.rich]
    pub fn from_block(source: &str, block: &MarkdownBlock) -> Option<Self> {
        if block.kind != MarkdownKind::Code
            || block.info != "vapor-image"
            || block.indent != 0
            || block.quote_depth != 0
            || !block.marker.is_empty()
        {
            return None;
        }
        let start = usize::try_from(block.start).ok()?;
        let end = usize::try_from(block.end).ok()?;
        let raw = source.get(start..end)?;
        if start != 0 && source.as_bytes()[start - 1] != b'\n' {
            return None;
        }
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        let json = raw
            .strip_prefix("```vapor-image\n")?
            .strip_suffix("\n```")?;
        if json.len() > 2048 || json.contains(['\r', '\n']) {
            return None;
        }
        let image: Self = serde_json::from_str(json).ok()?;
        image.valid().then_some(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::markdown_document;

    const IMAGE: &str = r#"```vapor-image
{"file":"f_g2qcmbzc248wrna0vt0x58xjnn","sha256":"cc4a48b076ba0975fefccf6f824c712201767eb6051fa38a7bf4f0b794ac0b93","mime":"image/png","bytes":69,"alt":"A red square marks the quiet cove."}
```"#;

    fn parse(source: &str) -> Option<ForumImage> {
        markdown_document(source)
            .iter()
            .find_map(|b| ForumImage::from_block(source, b))
    }

    // spec[verify forum.page.rich]
    #[test]
    fn only_a_complete_standalone_description_can_be_reviewed() {
        let post = format!(
            "# Harbor\n\n**Low tide**\n\n{IMAGE}\n\n[Guide](vapor://library/0123456789abcdef0123456789abcdef#page-2)"
        );
        let image = parse(&post).unwrap();
        assert_eq!(image.bytes, 69);
        assert_eq!(image.alt, "A red square marks the quiet cove.");
        assert_eq!(parse(IMAGE), Some(image));
        for source in [
            IMAGE.trim_end_matches('`').to_string(),
            format!(" {IMAGE}"),
            format!("> {}", IMAGE.replace('\n', "\n> ")),
            format!("- {}", IMAGE.replace('\n', "\n  ")),
            format!("````txt\n{IMAGE}\n````"),
            IMAGE.replace("vapor-image", "vapor-image "),
            IMAGE.replace('\n', "\r\n"),
            IMAGE.replace("69,", "69,\n"),
            IMAGE.replace("69,", "69,\"path\":\"/tmp/file\","),
            IMAGE.replace("69,", "69,\"bytes\":69,"),
            IMAGE.replace("69,", &format!("69,{}", " ".repeat(2048))),
            IMAGE.replace("f_g2q", "f_g2o"),
            IMAGE.replace("cc4a", "cc4A"),
            IMAGE.replace("image/png", "image/svg+xml"),
        ] {
            assert!(parse(&source).is_none(), "{source:?}");
        }
    }

    #[test]
    fn size_is_a_bounded_integer_and_the_label_cannot_spoof_controls() {
        for bytes in ["0", "-1", "069", "69.0", "69e0", "4194305", "\"69\""] {
            assert!(parse(&IMAGE.replace("69,", &format!("{bytes},"))).is_none());
        }
        assert!(parse(&IMAGE.replace("69,", "4194304,")).is_some());
        let alt = "A red square marks the quiet cove.";
        for bad in [
            "",
            " ",
            " x",
            "x ",
            "x\\n",
            "x\\u0000",
            "x\\u202e",
            "x\\u2067",
            "x\\ufeff",
            "x\\u00ad",
            &"é".repeat(129),
        ] {
            assert!(parse(&IMAGE.replace(alt, bad)).is_none());
        }
        assert!(parse(&IMAGE.replace(alt, &"é".repeat(128))).is_some());
    }
}

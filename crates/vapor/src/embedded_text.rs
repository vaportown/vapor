// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Text the CLI decompresses only on request.

use crate::completions::Shell;

fn decode(bytes: &[u8], size: usize) -> Result<String, String> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size)
        .ok()
        .filter(|text| text.len() == size)
        .and_then(|text| String::from_utf8(text).ok())
        .ok_or_else(|| "Cannot read an embedded Vapor resource. Reinstall Vapor.".into())
}

macro_rules! generated_text {
    ($name:literal) => {
        decode(
            include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".z")),
            include!(concat!(env!("OUT_DIR"), "/", $name, ".len")),
        )
    };
}

pub(crate) fn help() -> Result<String, String> {
    generated_text!("help")
}

pub(crate) fn completion(shell: Shell) -> Result<String, String> {
    match shell {
        Shell::Bash => generated_text!("bash"),
        Shell::Zsh => generated_text!("zsh"),
        Shell::Fish => generated_text!("fish"),
    }
}

pub(crate) fn guide() -> Result<String, String> {
    const SIZE: usize =
        include_bytes!("guide.md").len() + 1 + include_bytes!("guide-supervision.md").len();
    decode(include_bytes!(concat!(env!("OUT_DIR"), "/guide.z")), SIZE)
}

pub(crate) fn importer() -> Result<String, String> {
    const SIZE: usize = include_bytes!("../../../scripts/backfill-prompt-history.py").len();
    decode(include_bytes!(concat!(env!("OUT_DIR"), "/import.z")), SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_completions_match_the_generator_byte_for_byte() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            assert_eq!(
                completion(shell).unwrap(),
                crate::completions::generate(shell)
            );
        }
    }

    #[test]
    fn embedded_text_matches_both_sources_byte_for_byte() {
        assert_eq!(
            guide().unwrap(),
            concat!(
                include_str!("guide.md"),
                "\n",
                include_str!("guide-supervision.md")
            )
        );
        assert_eq!(
            importer().unwrap(),
            include_str!("../../../scripts/backfill-prompt-history.py")
        );
    }

    // spec[verify field.agent.instructed+2]
    #[test]
    fn guide_uses_session_authorship_and_a_separate_mission_panel() {
        use vapor_proto::panel::{App, Kind, Panel, Publication, Subject, Tab};

        let guide = guide().unwrap();
        let mut inline = guide.split('`');
        let subject: Subject = inline
            .find_map(|s| serde_json::from_str(s).ok())
            .expect("Mission subject");
        assert_eq!(subject.kind, Kind::Mission);
        let mut panel = Panel::initial(subject);
        panel.tabs = guide
            .split('`')
            .filter_map(|s| serde_json::from_str::<Tab>(s).ok())
            .collect();
        let [forum, proposal, links] = panel.tabs.as_slice() else {
            panic!("expected one Forum tab, app proposal and Link tab");
        };
        assert_eq!(forum.app, App::Forum);
        assert_eq!(forum.target.as_deref(), Some("THREAD_ID"));
        assert_eq!(proposal.app, App::Custom);
        assert!(
            vapor_proto::panel::design::Design::parse(
                &proposal.title,
                proposal.target.as_deref().unwrap()
            )
            .is_some()
        );
        assert_eq!(links.app, App::Links);
        assert_eq!(links.target.as_deref(), Some("ITEM_ID"));
        panel.focus = Some(links.id.clone());
        assert!(panel.valid() && panel.tabs.iter().all(|tab| tab.pinned));

        let sketch = guide
            .split("```vapor-sketch\n")
            .nth(1)
            .unwrap()
            .split("\n```")
            .next()
            .unwrap();
        let drawing: serde_json::Value = serde_json::from_str(sketch).unwrap();
        assert!(drawing["ariaLabel"].as_str().is_some_and(|s| !s.is_empty()));
        let article = guide
            .lines()
            .find(|line| line.trim().starts_with("{\"subject\":"))
            .unwrap();
        let link: serde_json::Value = serde_json::from_str(article).unwrap();
        let mut post = Publication {
            subject: serde_json::from_value(link["subject"].clone()).unwrap(),
            project: "garden".into(),
            request_id: "a".repeat(32),
            title: Some("Plan".into()),
            thread_id: None,
            body_md: format!("```vapor-sketch\n{sketch}\n```"),
        };
        assert!(post.valid());
        post.subject = panel.subject;
        assert!(!post.valid(), "a Mission pin cannot authorize publication");
    }

    #[test]
    fn reject_truncation_invalid_utf8_and_either_size_mismatch() {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/import.z"));
        let size = include_bytes!("../../../scripts/backfill-prompt-history.py").len();
        assert!(decode(&bytes[..bytes.len() - 1], size).is_err());
        assert!(decode(bytes, size + 1).is_err());
        assert!(decode(bytes, size - 1).is_err());
        let bad_text = miniz_oxide::deflate::compress_to_vec_zlib(&[0xff], 1);
        assert!(decode(&bad_text, 1).is_err());
    }
}

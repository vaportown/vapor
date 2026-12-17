// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The read-only Forum profile of the shared ViewNode wire format.
use serde::Deserialize;

const FENCE: &str = "```vapor-view-v1\n";
pub(super) const MAX_POST_BYTES: usize = 8192;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Panel {
    KeyValueCard {
        title: String,
        rows: Vec<(String, String)>,
    },
    Stack {
        axis: String,
        #[serde(default)]
        gap_pt: f64,
        children: Vec<Panel>,
    },
}

pub(super) fn safe(c: char) -> bool {
    !c.is_control()
        && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
}

pub(super) fn clean(text: &str, multiline: bool) -> String {
    let allowed = |c| safe(c) || (multiline && c == '\n');
    if text.chars().all(allowed) {
        return text.to_owned();
    }
    text.chars()
        .map(|c| if allowed(c) { c } else { ' ' })
        .collect()
}

fn label(text: &str, bytes: usize) -> bool {
    text.len() <= bytes && !text.trim().is_empty() && text.chars().all(safe)
}

impl Panel {
    fn lines(
        self,
        depth: u8,
        nodes: &mut u8,
        rows_left: &mut usize,
        out: &mut Vec<String>,
    ) -> Option<()> {
        if depth > 3 {
            return None;
        }
        *nodes = nodes.checked_sub(1)?;
        match self {
            Self::KeyValueCard { title, rows } => {
                if !label(&title, 96) || !(1..=8).contains(&rows.len()) {
                    return None;
                }
                *rows_left = rows_left.checked_sub(rows.len())?;
                out.push(title);
                for (name, value) in rows {
                    if !label(&name, 64) || !label(&value, 256) {
                        return None;
                    }
                    out.push(format!("{name}: {value}"));
                }
            }
            Self::Stack {
                axis,
                gap_pt,
                children,
            } => {
                if axis != "vertical"
                    || !(0.0..=16.0).contains(&gap_pt)
                    || gap_pt.fract() != 0.0
                    || !(1..=4).contains(&children.len())
                {
                    return None;
                }
                for (i, child) in children.into_iter().enumerate() {
                    if i > 0 && gap_pt >= 8.0 {
                        out.push(String::new());
                    }
                    child.lines(depth + 1, nodes, rows_left, out)?;
                }
            }
        }
        Some(())
    }
}

pub(super) fn read(post: &str) -> Option<String> {
    if post.len() > MAX_POST_BYTES || !post.starts_with("```vapor-view-v1") {
        return None;
    }
    let normalized = post.replace("\r\n", "\n");
    let json = normalized
        .strip_suffix('\n')
        .unwrap_or(&normalized)
        .strip_prefix(FENCE)?
        .strip_suffix("\n```")?;
    let node: Panel = serde_json::from_str(json).ok()?;
    let mut lines = Vec::new();
    node.lines(0, &mut 8, &mut 24, &mut lines)?;
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const CARD: &str = r#"{"kind":"key_value_card","title":"Build","rows":[["Target","iPhone"],["Result","Passed"]]}"#;

    fn post(json: &str) -> String {
        format!("{FENCE}{json}\n```")
    }
    fn stack(json: &str) -> String {
        format!(r#"{{"kind":"stack","axis":"vertical","children":[{json}]}}"#)
    }

    #[test]
    fn matches_the_native_card_and_retains_plain_text_for_unadmitted_input() {
        let wrapped = post(&stack(CARD)).replace('\n', "\r\n") + "\r\n";
        assert_eq!(
            read(&wrapped).as_deref(),
            Some("Build\nTarget: iPhone\nResult: Passed")
        );
        for json in [
            CARD.replace("\"title\":", r#""title":"Hidden","t\u0069tle":"#),
            CARD.replace("Build", "B\u{202e}uild"),
            CARD.replace("]]}", "]],}"),
            CARD.replace("\"rows\"", r#""effect":"dispatch","rows""#),
            stack(&format!(
                r#"{CARD},{{"kind":"action_button","id":"run","label":"Run"}}"#
            )),
            stack(&stack(&stack(&stack(CARD)))),
        ] {
            assert!(read(&post(&json)).is_none(), "{json}")
        }
        assert!(read(&post(CARD.repeat(128).as_str())).is_none());
        let eight = r#"{"kind":"key_value_card","title":"Readings","rows":[["a","1"],["b","2"],["c","3"],["d","4"],["e","5"],["f","6"],["g","7"],["h","8"]]}"#;
        assert!(read(&post(&stack(&[eight; 3].join(",")))).is_some());
        assert!(read(&post(&stack(&[eight; 4].join(",")))).is_none());
    }

    proptest! {
        #[test]
        fn terminal_card_text_never_contains_terminal_commands_or_direction_overrides(value in ".{0,300}") {
            let json = serde_json::json!({"kind":"key_value_card","title":"Card","rows":[["Value",value]]});
            let parsed = read(&post(&json.to_string()));
            prop_assert_eq!(parsed.is_some(), label(&value, 256));
            if let Some(text) = parsed { prop_assert!(text.chars().all(|c| c == '\n' || safe(c))); }
        }
    }
}

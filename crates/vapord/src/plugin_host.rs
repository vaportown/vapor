// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The request types of `vapor-plugin-host`, which the old terminal still runs. The daemon
//! runs no plugins and starts no helper.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use vapor_proto::ViewNode;
use vapor_store::RegisteredPluginRecord;

#[derive(Serialize, Deserialize)]
pub struct RenderRequest {
    pub action: RenderAction,
    pub plugins: Vec<RegisteredPluginRecord>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderAction {
    SessionSlots {
        slots: Vec<String>,
        rows: Vec<(String, Value)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reuse: Option<SessionHints>,
    },
    Page {
        page: String,
        state: Value,
    },
    WorkspacePage {
        id: String,
        owner: Option<String>,
        forum: Option<Box<vapor_proto::ForumSnapshot>>,
    },
    Icon {
        seed: String,
        #[serde(default)]
        size_px: Option<u32>,
        #[serde(default)]
        accent_hex: Option<String>,
    },
    Slots {
        slot: String,
        rows: Vec<(Value, ViewNode)>,
    },
    WorkspacePages,
    Name {
        context: Value,
        #[serde(default)]
        established: bool,
    },
}
#[derive(Serialize, Deserialize)]
pub struct SessionHints {
    /// Opaque to the daemon. A replaced helper must confirm this version.
    pub renderer: String,
    /// Positions in this request after missing tasks have been removed.
    pub unchanged: Vec<usize>,
}

#[derive(Serialize, Deserialize)]
pub enum WorkspacePageLookup {
    Missing,
    OwnerChanged,
    Found(ViewNode),
}

/// How the helper starts each line about a `name_task` plugin it could not run.
pub const NAME_FAILURE_PREFIX: &str = "name_task plugin ";

/// The helper's line about a `name_task` plugin stopped by `cause`. The plugin id is the
/// one part a plugin chooses, so it goes through [`log_safe`]: a line break in an id
/// cannot start a second line.
pub fn name_failure_line(plugin: &str, cause: &str) -> String {
    format!(
        "{NAME_FAILURE_PREFIX}{} stopped by {cause}",
        log_safe(plugin)
    )
}

/// `text` for one log line: at most 128 characters kept, and every control character,
/// Unicode format character (bidirectional embeddings, overrides and isolates, zero-width
/// characters), and separator other than the ASCII space escaped (`\n`, `\u{202e}`), so
/// none can split the line or change how it reads. Letters and marks in any script are
/// kept as written.
pub fn log_safe(text: &str) -> String {
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if i == 128 {
            out.push_str("...");
            break;
        }
        if c != ' ' && (c.is_control() || is_format_or_separator(c)) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// The Unicode format characters (general category Cf) and the separators (Zs, Zl, Zp).
fn is_format_or_separator(c: char) -> bool {
    matches!(
        c,
        '\u{a0}'
            | '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{1680}'
            | '\u{180e}'
            | '\u{2000}'..='\u{200f}'
            | '\u{2028}'..='\u{202f}'
            | '\u{205f}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{3000}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// The daemon's warnings for the helper's lines about `name_task` plugins it could not
/// run: the plugin and the limit that stopped it.
pub fn name_failures(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter(|line| line.starts_with(NAME_FAILURE_PREFIX))
        .map(|line| format!("vapord: warning: {line}"))
        .collect()
}

#[cfg(test)]
mod log_tests {
    use super::*;

    // A plugin id cannot start a second log line or make one unbounded.
    #[test]
    fn a_plugin_id_is_escaped_and_cut_in_a_warning() {
        let line = name_failure_line(
            "demo/x\nname_task plugin forged stopped by the memory cap",
            "a script error",
        );
        assert_eq!(name_failures(&line).len(), 1, "{line}");
        assert!(line.starts_with("name_task plugin demo/x\\nname_task plugin forged"));
        let flipped = name_failure_line("demo/\u{202e}gnimaner\u{200b}", "the memory cap");
        assert!(
            flipped.starts_with("name_task plugin demo/\\u{202e}gnimaner\\u{200b} stopped"),
            "{flipped}"
        );
        let spaced = name_failure_line("a\u{2066}b\u{2029}c\u{a0}d\u{85}e", "the memory cap");
        assert!(
            spaced.starts_with("name_task plugin a\\u{2066}b\\u{2029}c\\u{a0}d\\u{85}e stopped"),
            "{spaced}"
        );
        // Letters and marks in any script read as written.
        let named = name_failure_line("local/日本語-café-नमस्ते", "the memory cap");
        assert!(
            named.starts_with("name_task plugin local/日本語-café-नमस्ते stopped"),
            "{named}"
        );
        let long = name_failure_line(&"a".repeat(1000), "the memory cap");
        assert!(long.contains(&format!("{}... stopped by the memory cap", "a".repeat(128))));
        assert!(long.len() < 200);
    }
}

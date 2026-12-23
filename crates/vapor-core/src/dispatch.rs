// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a new session's first prompt may hold, and what Vapor knows of Rex's layout.

/// The editor and writing body limit, measured after UTF-8 decoding.
pub const MAX_WRITING_BYTES: usize = 1 << 20;

/// On Linux with 4 KiB pages, a single exec argument including its terminating
/// NUL fits in 32 pages. Antigravity uses the longest initial-prompt prefix.
pub const MAX_DIRECT_PROMPT_BYTES: usize = 128 * 1024 - "--prompt-interactive=".len() - 1;

/// Current harness adapters carry the initial prompt in one argument.
pub fn check_direct_prompt(prompt: &str) -> Result<(), String> {
    if prompt.len() > MAX_DIRECT_PROMPT_BYTES {
        return Err(format!(
            "The prompt is {} bytes. The current direct launch supports up to {MAX_DIRECT_PROMPT_BYTES} bytes.",
            prompt.len()
        ));
    }
    if prompt.as_bytes().contains(&0) {
        return Err("A direct launch cannot carry a null byte in the prompt.".into());
    }
    Ok(())
}

/// Extracts an optional leading `@project` token from `prompt`, returning `(project, remainder)`.
pub fn extract_at_project(prompt: &str) -> (Option<&str>, &str) {
    let trimmed = prompt.trim();
    let Some(rest) = trimmed.strip_prefix('@') else {
        return (None, trimmed);
    };
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(rest.len());
    let candidate = rest[..end].trim_end_matches('.');
    if candidate.is_empty() {
        return (None, trimmed);
    }
    let remainder = rest[end..].trim_start_matches(|c: char| c.is_whitespace() || c == ':');
    (Some(candidate), remainder)
}

/// A tab, which Rex calls a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexWindowInfo {
    pub id: String,
    pub label: Option<String>,
    pub block_ids: Vec<String>,
}

/// A group of tabs, which Rex calls a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexSessionInfo {
    pub id: String,
    pub label: String,
    pub cwd: Option<String>,
    pub windows: Vec<RexWindowInfo>,
}

/// Where a session that Rex lost opens again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutePlacement {
    NewSession,
    NewWindow { session_id: String },
}

/// The tab that a session gets back after Rex lost it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePlan {
    pub project: String,
    pub cwd: String,
    pub session_label: String,
    pub window_label: String,
    pub pane_label: String,
    pub placement: RoutePlacement,
}

/// What the old screen asks before it jumps to a pane. It goes with that screen.
pub mod panel {
    /// Only this host's own snapshot says that a jump reaches an exact pane.
    pub const SNAPSHOT_KEY: &str = "rex-panel";

    /// Whether `id` has the form of a pane's ID, and isn't a name.
    pub fn valid_block(id: &str) -> bool {
        id.strip_prefix("block:").is_some_and(|tail| {
            !tail.is_empty()
                && tail.len() <= 64
                && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_names_its_project_only_at_the_start() {
        for (prompt, project, rest) in [
            ("@vapor fix the lint errors", Some("vapor"), "fix the lint errors"),
            ("  @vapor: fix lint", Some("vapor"), "fix lint"),
            ("@vapor. fix lint", Some("vapor"), "fix lint"),
            ("@vapor-mac_2   ", Some("vapor-mac_2"), ""),
            ("fix lint in @vapor", None, "fix lint in @vapor"),
            ("@ fix lint", None, "@ fix lint"),
            ("@... fix lint", None, "@... fix lint"),
        ] {
            assert_eq!(extract_at_project(prompt), (project, rest), "{prompt:?}");
        }
    }

    #[test]
    fn a_first_prompt_fits_in_one_argument() {
        assert!(check_direct_prompt(&"x".repeat(MAX_DIRECT_PROMPT_BYTES)).is_ok());
        assert!(check_direct_prompt(&"x".repeat(MAX_DIRECT_PROMPT_BYTES + 1)).is_err());
        assert!(check_direct_prompt("fix\0lint").is_err());
    }

    #[test]
    fn only_a_panes_id_counts_as_one() {
        assert!(panel::valid_block("block:01a25af8-0000-7000-8000-000000000000"));
        for id in ["", "block:", "block:a b", "block:a?b", "session:1", "Vapor"] {
            assert!(!panel::valid_block(id), "{id:?}");
        }
        assert!(!panel::valid_block(&format!("block:{}", "a".repeat(65))));
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a Codex conversation runs with. Codex writes the settings at the start of each
//! turn. A turn on the reserve model says nothing about the person's settings.

use crate::claude_running::Running;
use serde_json::Value;

/// Takes one line of a rollout into account.
pub fn note(running: &mut Running, line: &str) {
    if !line.contains("\"turn_context\"") {
        return;
    }
    let Ok(row) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if row["type"] != "turn_context" || row["payload"]["model"] == "gpt-reserve" {
        return;
    }
    // Both end up on a command line.
    if let Some(model) = row["payload"]["model"]
        .as_str()
        .filter(|id| crate::trail::model_id(id))
    {
        running.model = Some(model.to_owned());
    }
    if let Some(effort) = row["payload"]["effort"]
        .as_str()
        .filter(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))
    {
        running.effort = Some(effort.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_turn_says_what_the_conversation_runs_with() {
        let mut running = Running::default();
        for line in [
            r#"{"type":"turn_context","payload":{"model":"old","effort":"low"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-6-sol","effort":"xhigh"}}"#,
            r#"{"type":"event_msg","payload":{"model":"other","x":"turn_context"}}"#,
            r#"{"type":"turn_context","payload":{"model":"--bad","effort":"a b"}}"#,
        ] {
            note(&mut running, line);
        }
        assert_eq!(running.model.as_deref(), Some("gpt-6-sol"));
        assert_eq!(running.effort.as_deref(), Some("xhigh"));
    }

    /// Codex 0.179 goes on with its reserve model by itself while an allowance is used up,
    /// and comes back to the chosen model later.
    #[test]
    fn a_turn_on_the_reserve_model_is_nobodys_choice() {
        let mut running = Running::default();
        let reserve =
            r#"{"type":"turn_context","payload":{"model":"gpt-reserve","effort":"medium"}}"#;
        note(&mut running, reserve);
        assert!(running.model.is_none() && running.effort.is_none());
        note(
            &mut running,
            r#"{"type":"turn_context","payload":{"model":"gpt-6.3-astra","effort":"ultra"}}"#,
        );
        note(&mut running, reserve);
        assert_eq!(running.model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(running.effort.as_deref(), Some("ultra"));
    }
}

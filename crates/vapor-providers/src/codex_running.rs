// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Codex records settings at the start of each turn and when /model changes them.
//! The latest choice for this conversation survives temporary use of the reserve model.

use crate::claude_running::Running;
use crate::mode::Mode;
use serde_json::Value;
use std::cell::RefCell;

thread_local! {
    static THREAD: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The shared line callback takes only the settings and the line. Scope the ID
/// to this synchronous read, including reads that start after the rollout header.
pub fn with_thread<T>(id: &str, read: impl FnOnce() -> T) -> T {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            THREAD.set(self.0.take());
        }
    }
    let _restore = Restore(THREAD.replace(Some(id.to_owned())));
    read()
}

/// Takes one line of a rollout into account.
pub fn note(running: &mut Running, line: &str) {
    if !line.contains("\"turn_context\"") && !line.contains("\"thread_settings_applied\"") {
        return;
    }
    let Ok(row) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let payload = &row["payload"];
    let (settings, effort) = match row["type"].as_str() {
        Some("turn_context") => (payload, payload["effort"].as_str()),
        Some("event_msg") if payload["type"] == "thread_settings_applied" => {
            // Copied rows still name the original thread.
            if let Some(id) = payload.get("thread_id")
                && !THREAD.with_borrow(|own| own.as_deref().is_some_and(|own| id == own))
            {
                return;
            }
            let settings = &payload["thread_settings"];
            // A missing level leaves the choice to Codex, even over a saved launch option.
            let effort = match &settings["reasoning_effort"] {
                Value::Null => Some("auto"),
                value => value.as_str(),
            };
            (settings, effort)
        }
        _ => return,
    };
    running.mode = Mode::codex(settings).or(running.mode);
    // Both end up on a command line.
    let Some(model) = settings["model"]
        .as_str()
        .filter(|id| *id != "gpt-reserve" && crate::trail::model_id(id))
    else {
        return;
    };
    running.model = Some(model.to_owned());
    // Plan mode has a level of its own, and Codex writes it down as soon as that mode is on.
    let plans = settings["collaboration_mode"]["mode"] == "plan";
    if let Some(effort) = effort.filter(|word| !plans && crate::claude_running::effort_word(word)) {
        running.effort = Some(effort.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_does_not_leave_its_thread_id_for_the_next_one() {
        let row = r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"one","thread_settings":{"model":"sol"}}}"#;
        let mut running = Running::default();
        with_thread("one", || {
            with_thread("two", || note(&mut running, row));
            assert_eq!(running, Running::default());
            note(&mut running, row);
        });
        assert_eq!(running.model.as_deref(), Some("sol"));
        assert_eq!(running.effort.as_deref(), Some("auto"));
        let mut other = Running::default();
        note(&mut other, row);
        assert_eq!(other, Running::default());
    }

    // [sessions.options]
    #[test]
    fn only_settings_for_this_thread_replace_the_last_turn() {
        let mut running = Running::default();
        for line in [
            r#"{"type":"turn_context","payload":{"model":"old","effort":"low"}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"own","thread_settings":{"model":"new","reasoning_effort":"max"}}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-reserve","effort":"medium"}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-reserve"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"other","thread_settings":{"model":"copied","reasoning_effort":"high"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"--bad"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":42,"thread_settings":{"model":"invalid"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":"#,
        ] {
            with_thread("own", || note(&mut running, line));
        }
        assert_eq!(running.model.as_deref(), Some("new"));
        assert_eq!(running.effort.as_deref(), Some("max"));
    }

    #[test]
    fn plan_mode_does_not_change_the_level_of_the_session() {
        let row = |mode: &str, effort: &str| {
            let model = "gpt-6.2-sol";
            serde_json::json!({"type": "event_msg", "payload": {
                "type": "thread_settings_applied", "thread_id": "own",
                "thread_settings": {
                    "model": model, "reasoning_effort": effort,
                    "collaboration_mode": {
                        "mode": mode, "settings": {"model": model, "reasoning_effort": effort},
                    },
                },
            }})
            .to_string()
        };
        let mut running = Running::default();
        with_thread("own", || {
            note(&mut running, &row("default", "max"));
            note(&mut running, &row("plan", "medium"));
        });
        assert_eq!(running.effort.as_deref(), Some("max"));
    }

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

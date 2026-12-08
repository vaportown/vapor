//! Vapor's notification records, without I/O: what a record says and the checks it
//! passes, its lifecycle as one state machine, the answer rules, the reminder
//! schedule, and the built-in triggers that deliver records. `vapor-store` keeps the
//! rows and `vapord` serves them under `/v2/notifications`.
//!
//! A notification is one record with a key, a kind, and a lifecycle. While a record
//! is unresolved, its key names no other unresolved record, so a need reported
//! again updates the record it opened.

pub mod machine;
pub mod record;

pub use machine::{Command, Effect, Lifecycle, Refusal, Resolution};
pub use record::{
    Answer, AnswerKind, AnswerPath, BrowserTab, Content, Given, How, Kind, Need, Origin, Purpose,
    QuoteRef, Reason, Refs, Request, RequestAction, State, Urgency,
};

use serde_json::{Value, json};

/// The feature a daemon that serves notification records lists at `GET /v2/meta`.
pub const NOTIFICATIONS_FEATURE: &str = "notifications";

/// The key of the record a session's reported need opens: one per session and need,
/// so the need reported again updates it.
pub fn pause_key(session: &str, need: Need) -> String {
    format!("session/{session}/pause/{}", need.as_str())
}

/// The fixed title of a record Vapor opens from what a session reported. The
/// session's own words go in the body.
pub fn detected_title(need: Need) -> &'static str {
    match need {
        Need::Permission => "A session asks for permission",
        Need::Question => "A session asks a question",
        Need::Auth => "A session needs you to sign in",
        Need::Limit => "A session is out of usage",
        Need::Error => "A session stopped on an error",
        Need::Handoff => "A session needs you in the browser",
        Need::Review => "A session asks for a review",
        Need::Pending => "A session left work for you",
        Need::Followup => "A session left a note",
    }
}

/// The built-in triggers that deliver records, as definitions the trigger store
/// keeps with owner `core`. A person can list, disable, and copy each one. Each
/// fires only on a declared record: a detected or extracted record is listed and
/// counted, and never interrupts by itself.
// spec[impl notification.interrupt.built-in-trigger]
pub fn built_in_triggers() -> Vec<Value> {
    let declared = |kind: &str| json!({"kind": [kind], "origin": ["declared"]});
    vec![
        json!({
            "name": "core.needs-you-here",
            "on": [
                {"id": "opened", "event": "notification.opened",
                 "match": {"data": declared("needs_you")}},
                {"id": "louder", "event": "notification.updated",
                 "match": {"data": {"kind": ["needs_you"], "origin": ["declared"], "urgency_rose": [true]}}}
            ],
            "overlap": "parallel", "parallel": 64,
            "do": [{"deliver": ["present"]}]
        }),
        // spec[impl notification.needs-you.reminds+2]
        json!({
            "name": "core.needs-you-remind",
            "on": [{"id": "reminded", "event": "notification.reminded",
                    "match": {"data": declared("needs_you")}}],
            "overlap": "parallel", "parallel": 64,
            "do": [{"deliver": ["present"]}]
        }),
        json!({
            "name": "core.problem",
            "on": [{"id": "opened", "event": "notification.opened",
                    "match": {"data": declared("problem")}}],
            "overlap": "parallel", "parallel": 64,
            "do": [{"deliver": ["mac"]}]
        }),
        // spec[impl notification.mission.wakes-manager+2]
        json!({
            "name": "core.mission-needs-you",
            "on": [{"id": "opened", "event": "notification.opened",
                    "match": {"data": {"kind": ["needs_you"], "origin": ["declared"],
                                       "mission": [{"exists": true}]}}}],
            "overlap": "parallel", "parallel": 64,
            "do": [{"deliver": ["manager"]}]
        }),
    ]
}

/// The name every built-in trigger starts with. A person's trigger cannot take it.
pub const BUILT_IN_PREFIX: &str = "core.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_need_has_a_title_and_a_key() {
        for need in Need::ALL {
            assert!(!detected_title(*need).is_empty());
            let key = pause_key("7c1e", *need);
            record::check_key(&key).unwrap();
            assert!(key.ends_with(need.as_str()));
        }
    }

    #[test]
    fn built_in_triggers_are_named_as_built_in_and_fire_on_declared_records_only() {
        for definition in built_in_triggers() {
            assert!(
                definition["name"]
                    .as_str()
                    .unwrap()
                    .starts_with(BUILT_IN_PREFIX)
            );
            for source in definition["on"].as_array().unwrap() {
                assert_eq!(source["match"]["data"]["origin"], json!(["declared"]));
            }
        }
    }
}

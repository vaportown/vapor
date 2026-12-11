// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! JSON Schema for the public command arguments and record shapes. The internal
//! journal represents commands as an Intent. Wire arguments use the vocabulary's
//! names and are described independently of that journal representation.

use serde_json::{Value, json};

fn reference(name: &str) -> Value {
    json!({"$ref": format!("#/$defs/{name}")})
}

fn list(items: Value) -> Value {
    json!({"type": "array", "items": items})
}

fn fields(required: &[(&str, Value)], optional: &[(&str, Value)]) -> Value {
    let properties: serde_json::Map<_, _> = required
        .iter()
        .chain(optional)
        .map(|(key, value)| (String::from(*key), value.clone()))
        .collect();
    let required: Vec<_> = required.iter().map(|(key, _)| *key).collect();
    json!({"type": "object", "properties": properties, "required": required})
}

fn nullable(value: Value) -> Value {
    json!({"anyOf": [value, {"type": "null"}]})
}

fn strings(words: &[&str]) -> Value {
    json!({"type":"string","enum":words})
}

fn alternative(key: &str, value: Value) -> Value {
    json!({
        "type": "object",
        "properties": {(key): value},
        "required": [key],
        "additionalProperties": false
    })
}

pub(super) fn definitions() -> Value {
    let text = || json!({"type":"string"});
    let uint = || json!({"type":"integer","minimum":0});
    let boolean = || json!({"type":"boolean"});
    let optional_text = || nullable(text());
    let open = || json!({});
    let object = || json!({"type":"object"});
    let prompt = reference("Prompt");
    let opt_reason = || nullable(reference("FailureReason"));
    let Value::Object(mut defs) = json!({
        "FailureReason": text(),
        "DecisionKind": text(),
        "ChoiceId": text(),
        "Prompt": { "oneOf": [
            alternative("text", text()), alternative("writing", text()),
            alternative("from", json!({"const":"mission"}))
        ] },
        "Child": fields(&[("name", text())], &[
            ("template", text()), ("restart", strings(&["temporary","transient"])),
            ("max_restarts", json!({"type":"integer","minimum":0,"maximum":u32::MAX})), ("window_secs", uint()), ("deadline_secs", uint()), ("stall_secs", uint())
        ]),
        "Permissions": { "oneOf": [
            {"$ref":"#/$defs/StartPermission"}, list(reference("StartPermission"))
        ] },
        "StartPermission": strings(&crate::permissions::Mode::ALL.map(|m| m.word())),
        "SessionStartArgs": fields(&[("prompt", prompt.clone())], &[
            ("project", text()), ("cwd", text()), ("harness", text()), ("model", text()),
            ("effort", text()), ("ultra", strings(&["off","small","medium","large","up","down"])), ("continue", text()),
            ("child", reference("Child")), ("permissions", reference("Permissions"))
        ]),
        "BrowserReadPage": fields(&[("session", text()), ("path", text())], &[]),
        "BrowserReadColumns": fields(&[("id", text()), ("filter", text()), ("amount", text())], &[]),
        "BrowserReadArgs": fields(&[("function", text()), ("profile", text()), ("origin", text()),
            ("pages", list(reference("BrowserReadPage"))), ("columns", reference("BrowserReadColumns")), ("equals", text())], &[]),
        "SessionPromptArgs": fields(&[("session", text()), ("text", text()), ("when", strings(&["turn_end"]))], &[]),
        "SessionStopArgs": fields(&[("session", text()), ("mode", strings(&["turn_end","now"]))], &[("reason", text())]),
        "NotifyArgs": fields(&[("kind", strings(&["report", "problem"])), ("text", text())], &[
            ("need", text()), ("urgency", strings(&["passive","active","time_sensitive"])), ("key", text())
        ]),
        "SessionAnswerArgs": fields(&[("session", text()), ("request", text()), ("choice", text())], &[]),
        "MissionFinishArgs": fields(&[("outcome", strings(&["finished","failed"]))], &[("summary", text())]),
        "MissionStartArgs": fields(&[("definition", text()), ("name", text())], &[
            ("prompt", reference("Prompt")), ("project", text()), ("grants", open()), ("kept", boolean())
        ]),
        "MissionAdoptArgs": fields(&[("child", text()), ("from", text())], &[]),
        "EventEmitArgs": fields(&[("type", text()), ("subject", text()), ("data", object())], &[]),
        "StateSetArgs": fields(&[("path", text())], &[("value", open()), ("remove", boolean())]),
        "DecisionWithdrawArgs": fields(&[("once", text()), ("reason", text())], &[]),
        "TimerSetArgs": fields(&[("key", text())], &[
            ("at", open()), ("after_secs", uint()), ("every_secs", uint()), ("body", open())
        ]),
        "TimerCancelArgs": fields(&[("key", text())], &[]),
        "RecordWriteArgs": fields(&[("record", strings(&["summary","goals","result"]))], &[
            ("value", open()), ("from", strings(&["children"]))
        ]),
        "DefinitionChangeArgs": fields(&[("reason", text()), ("base", uint())], &[
            ("patch", list(object())), ("body", object())
        ]),
        "DecisionChoice": fields(&[("id", text()), ("label", text())], &[
            ("detail", text()), ("safe", boolean()), ("person", boolean())
        ]),
        "DecisionAskArgs": fields(&[
            ("kind", strings(&["question","notice","agent_request"])), ("question", text()),
            ("choices", list(reference("DecisionChoice")))
        ], &[
            ("about", text()), ("deadline_secs", uint()), ("on_deadline", optional_text()),
            ("stages", list(strings(&["rules","program","manager","person"])))
        ]),
        "DecisionAnswerArgs": fields(&[("decision", text()), ("choice", text())], &[("note", text())]),
        "MissionStartRequest": fields(&[("request_id", text())], &[
            ("name", text()), ("definition", text()), ("prompt", prompt), ("project", text()),
            ("kept", json!({"type":"boolean","default":false})), ("start", reference("SessionStartArgs"))
        ]),
        "CommandRequest": fields(&[("request_id", text()), ("command", text()), ("args", object())], &[]),
        "CommandAccepted": fields(&[("mission", text()), ("entry", text()), ("state", strings(&["queued"])), ("request_id", text())], &[]),
        "MissionStartAccepted": fields(&[("mission", text()), ("session", optional_text()), ("request_id", text())], &[]),
        "RouteEffect": fields(&[("key", text()), ("state", text()), ("reason", opt_reason()), ("result", nullable(open()))], &[]),
        "RequestRoute": fields(&[("entry", strings(&["pending","done","dropped"])), ("step", nullable(uint())), ("effect", nullable(reference("RouteEffect")))], &[]),
        "RunStart": fields(&[("state", text()), ("reason", opt_reason())], &[]),
        "RunResult": fields(&[
            ("outcome", json!({"type":"string","examples":["finished","failed","stopped"]})), ("final_answer", optional_text()),
            ("summary", optional_text()), ("start", reference("RunStart")), ("ended_at", nullable(uint()))
        ], &[]),
        "EffectEntry": fields(&[
            ("key", text()), ("command", text()), ("reason", opt_reason()), ("result", nullable(open())),
            ("once", optional_text()), ("settled_at_ms", uint())
        ], &[]),
        "DecisionEntry": fields(&[
            ("decision", text()), ("kind", reference("DecisionKind")), ("choice", nullable(reference("ChoiceId"))), ("stage", text()), ("by", text()),
            ("about_once", optional_text()), ("asked_once", optional_text())
        ], &[]),
        "CheckReported": fields(&[("child", text()), ("verdict", strings(&["done","passed","failed","blocked"])),
            ("note", optional_text()), ("at_ms", uint())], &[])
    }) else {
        return Value::Null;
    };
    defs.insert(
        "TurnSummarizeArgs".into(),
        fields(
            &[
                ("session_id", text()),
                ("exchange_id", text()),
                ("source_revision", text()),
                ("context", strings(&["session_chapter_summaries"])),
                (
                    "vendors",
                    list(strings(&["claude", "codex", "antigravity"])),
                ),
                ("retain", strings(&["local_summaries"])),
                ("max_microfuel", uint()),
            ],
            &[],
        ),
    );
    Value::Object(defs)
}

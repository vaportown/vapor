// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[path = "../generate/render.rs"]
mod render;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use vapor_vocab::*;

#[test]
fn checked_in_vocabulary_is_the_generators_output() {
    assert_eq!(
        include_str!("../src/generated.rs"),
        render::generate().unwrap()
    );
}

fn round_trip<T: DeserializeOwned + Serialize>(value: &Value) {
    let decoded: T = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(&serde_json::to_value(decoded).unwrap(), value);
}

#[test]
fn every_catalogue_example_uses_its_generated_type() {
    let vocabulary: Value = serde_json::from_str(render::VOCABULARY).unwrap();
    for (name, example) in vocabulary["shapes"].as_object().unwrap() {
        match name.as_str() {
            "mission_start_request" => round_trip::<MissionStartRequest>(example),
            "command_request" => {
                round_trip::<CommandRequest>(example);
                round_trip::<cmd::session::Prompt>(&example["args"]);
            }
            "command_accepted" => round_trip::<CommandAccepted>(example),
            "mission_start_accepted" => round_trip::<MissionStartAccepted>(example),
            "request_route" => round_trip::<RequestRoute>(example),
            "run_result" => round_trip::<RunResult>(example),
            "effect_entry" => round_trip::<EffectEntry>(example),
            "decision_entry" => round_trip::<DecisionEntry>(example),
            "check_reported" => round_trip::<CheckReported>(example),
            _ => panic!("example without a generated type: {name}"),
        }
    }
}

#[test]
fn known_and_new_event_types_keep_their_wire_spelling_and_data() {
    let registry: Value = serde_json::from_str(render::REGISTRY).unwrap();
    let mut event = registry["event_example"].clone();
    round_trip::<Event>(&event);
    for word in ["user.build_finished", "future.changed"] {
        event["type"] = json!(word);
        round_trip::<Event>(&event);
        let decoded: Event = serde_json::from_value(event.clone()).unwrap();
        assert_eq!(decoded.r#type, EventType::Unknown(word.into()));
    }
    event["data"] = json!([]);
    assert!(serde_json::from_value::<Event>(event).is_err());
}

#[test]
fn a_builder_describes_the_same_arguments_as_the_wire_example() {
    let args = cmd::session::Prompt::new(
        "session/s1".into(),
        "Continue.".into(),
        SessionPromptArgsWhen::TurnEnd,
    );
    let command = args.command();
    assert_eq!(command.name(), "session.prompt@1");
    let vocabulary: Value = serde_json::from_str(render::VOCABULARY).unwrap();
    let mut expected = vocabulary["shapes"]["command_request"].clone();
    expected.as_object_mut().unwrap().remove("request_id");
    assert_eq!(serde_json::to_value(command).unwrap(), expected);
    assert!(
        serde_json::from_value::<cmd::session::Prompt>(
            json!({"session":42, "text":"hello","when":"turn_end"})
        )
        .is_err()
    );
    // Programs and people can describe an immediate stop; client admission
    // narrows this shared argument to turn_end.
    round_trip::<SessionStopArgs>(&json!({"session":"session/s1","mode":"now"}));
    round_trip::<StateSetArgs>(&json!({"path":"/result", "value":null}));
    round_trip::<StateSetArgs>(&json!({"path":"/result", "remove":true}));
    round_trip::<DefinitionChangeArgs>(&json!({"base":7,"reason":"update a label","patch":[]}));
    round_trip::<TimerCancelArgs>(&json!({"key":"deadline"}));
}

#[test]
fn start_alternatives_and_permission_lists_preserve_their_wire_forms() {
    for value in [
        json!({"prompt":{"text":"review"}, "ultra":"off", "permissions":["reviewed","ask"]}),
        json!({"prompt":{"writing":"writing/w1"}, "ultra":"small", "permissions":"ask"}),
        json!({"prompt":{"from":"mission"}}),
    ] {
        round_trip::<cmd::session::Start>(&value);
    }
    for value in [
        json!({"prompt":{"text":"review","writing":"writing/w1"}}),
        json!({"prompt":{"from":"another"}}),
        json!({"prompt":{"text":"review"},"permissions":"invented"}),
        json!({"prompt":{"text":"review"},"ultra":true}),
    ] {
        assert!(serde_json::from_value::<cmd::session::Start>(value).is_err());
    }
    let request: MissionStartRequest = serde_json::from_value(json!({"request_id":"r"})).unwrap();
    assert!(!request.kept);
}

#[test]
fn an_unknown_reason_or_decision_word_survives_an_older_reader() {
    let vocab: Value = serde_json::from_str(render::VOCABULARY).unwrap();
    let mut body = vocab["shapes"]["effect_entry"].clone();
    body["reason"] = json!("future_reason");
    round_trip::<EffectEntry>(&body);
    let decoded: EffectEntry = serde_json::from_value(body).unwrap();
    assert_eq!(
        decoded.reason,
        Some(FailureReason::Unknown("future_reason".into()))
    );
    let mut decision = vocab["shapes"]["decision_entry"].clone();
    decision["kind"] = json!("future_kind");
    decision["choice"] = json!("custom-choice");
    round_trip::<DecisionEntry>(&decision);
    let decoded: DecisionEntry = serde_json::from_value(decision).unwrap();
    assert_eq!(decoded.kind, DecisionKind::Unknown("future_kind".into()));
    assert_eq!(
        decoded.choice,
        Some(ChoiceId::Unknown("custom-choice".into()))
    );
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Client hooks have a private return channel. Only ordinary, non-secret
//! question tools use it. No tool name or key binding comes from a model.

use crate::VaporClient;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use vapor_notify::question::{ASK, Field, WAIT_SECS};
use vapor_proto::{ProviderKind, below::part_of_form};
use vapor_providers::question_is_public;

struct Form<'a> {
    original: &'a Value,
    fields: Vec<(&'a str, Field)>,
}

fn parse(provider: ProviderKind, request: &Value) -> Option<Form<'_>> {
    let (input, many) = match provider {
        ProviderKind::Claude
            if request["hook_event_name"] == "PreToolUse"
                && request["tool_name"] == "AskUserQuestion" =>
        {
            (&request["tool_input"], "multiSelect")
        }
        ProviderKind::Antigravity
            if request["hookEventName"] == "PreToolUse"
                && request["toolCall"]["name"] == "ask_question" =>
        {
            (&request["toolCall"]["args"], "is_multi_select")
        }
        _ => return None,
    };
    let fields = input.get("questions")?.as_array()?;
    if ![request, &request["toolCall"], input]
        .into_iter()
        .all(question_is_public)
        || input.get("answers").is_some()
        || !(1..=8).contains(&fields.len())
    {
        return None;
    }
    let mut parsed = Form {
        original: input,
        fields: vec![],
    };
    for (i, q) in fields.iter().enumerate() {
        let key = q["question"].as_str()?;
        if !question_is_public(q)
            || key.trim().is_empty()
            || parsed.fields.iter().any(|(name, _)| *name == key)
        {
            return None;
        }
        let many = q.get(many).map_or(Some(false), Value::as_bool)?;
        let mut prompt = if fields.len() == 1 {
            key.to_owned()
        } else {
            // A blank row separates a question from the choices. Keep
            // its original key for the answer that goes back to the tool.
            format!(
                "{}\n{}",
                part_of_form(i + 1, fields.len()),
                key.trim_start()
            )
        };
        let mut labels = Vec::new();
        if let Some(options) = q.get("options") {
            for option in options.as_array()? {
                let label = option.as_str().or_else(|| option["label"].as_str())?;
                if provider == ProviderKind::Claude && many && label.contains(',') {
                    return None;
                }
                labels.push(label.to_owned());
                if let Some(description) = option.get("description") {
                    let description = description.as_str()?;
                    prompt.push_str(&format!("\n\n{label}\n{description}"));
                }
            }
        }
        let field = Field {
            prompt,
            labels,
            many,
        };
        if !field.valid() {
            return None;
        }
        parsed.fields.push((key, field));
    }
    Some(parsed)
}

async fn ask(client: &VaporClient, field: &Field) -> Option<Vec<String>> {
    let bytes = serde_json::to_vec(field).ok()?;
    let (status, bytes) = crate::shared::send(
        client,
        "POST",
        ASK,
        Some(&bytes),
        Duration::from_secs(WAIT_SECS + 5),
    )
    .await
    .ok()?;
    if status != 200 {
        return None;
    }
    let values: Vec<String> = serde_json::from_slice(&bytes).ok()?;
    if values.is_empty()
        || (!field.many && values.len() != 1)
        || (field.many && values.iter().any(|s| !field.labels.contains(s)))
    {
        return None;
    }
    Some(values)
}

fn result(
    provider: ProviderKind,
    form: &Form<'_>,
    answers: BTreeMap<&str, Vec<String>>,
) -> Option<Value> {
    if answers.len() != form.fields.len()
        || !form.fields.iter().all(|(key, _)| answers.contains_key(key))
    {
        return None;
    }
    // Claude accepts one string per question. Antigravity receives JSON in
    // feedback, so keep even a single selection in a multi-select as a list.
    let answers: BTreeMap<_, _> = form
        .fields
        .iter()
        .map(|(key, field)| {
            let values = &answers[key];
            let value = if field.many && provider == ProviderKind::Antigravity {
                json!(values)
            } else {
                Value::String(values.join(", "))
            };
            (*key, value)
        })
        .collect();
    match provider {
        ProviderKind::Claude => {
            let mut updated = form.original.clone();
            updated["answers"] = json!(answers);
            Some(
                json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":updated}}),
            )
        }
        // The CLI has no replacement-result field. Suppress the duplicate
        // question and send the person's response through its tool feedback.
        ProviderKind::Antigravity => Some(
            json!({"decision":"deny","reason":format!("The person answered this question in Vapor. Their answers are {}",json!(answers))}),
        ),
        _ => None,
    }
}

fn review(values: &[String]) -> String {
    let separator = if values.iter().any(|v| v.contains(',')) {
        "\n"
    } else {
        ", "
    };
    values.join(separator)
}

pub(crate) async fn run(provider: ProviderKind, request: &Value) -> Option<Value> {
    if !crate::client::has_session_credential_env() {
        return None;
    }
    let form = parse(provider, request)?;
    let client = VaporClient::local_from_env().ok()?;
    let mut answers = BTreeMap::new();
    for (key, field) in &form.fields {
        answers.insert(*key, ask(&client, field).await?);
    }
    if answers.len() > 1 {
        let mut prompt = String::from("Send these answers together?");
        for (key, _) in &form.fields {
            prompt.push_str(&format!("\n\n{key}\n{}", review(&answers[key])));
        }
        let confirm = Field {
            prompt,
            labels: vec!["Send answers".into(), "Return to client".into()],
            many: false,
        };
        if ask(&client, &confirm).await? != ["Send answers"] {
            return None;
        }
    }
    result(provider, &form, answers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{below::is_part_of_form, home::Need};

    // [queue.person-answers]
    #[test]
    fn a_question_says_whether_another_one_follows() {
        let need = |seen: &str, text: &str| Need {
            seen: seen.into(),
            text: text.into(),
            ..crate::below::tests::question("q", &["Tea", "Coffee"])
        };
        let follows = |questions: Value| {
            let r = json!({"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":questions}});
            let form = parse(ProviderKind::Claude, &r).unwrap();
            let fields = form.fields.iter().map(|(_, field)| &field.prompt);
            fields
                .map(|prompt| is_part_of_form(&need("question-1", prompt)))
                .collect::<Vec<_>>()
        };
        let drink = json!({"question":"Tea or coffee?","options":["Tea","Coffee"]});
        assert_eq!(follows(json!([drink])), [false]);
        assert_eq!(
            follows(json!([drink, {"question":"\nWhich cup?"}])),
            [true, true]
        );
        // An agent can write the same in a question of its own.
        assert!(!is_part_of_form(&need("1", "Question 1 of 2\nTea?")));
    }

    // [queue.unsure]
    #[test]
    fn a_private_call_never_opens_even_its_first_question() {
        let input =
            json!({"questions":[{"question":"Which target?"},{"question":"Which format?"}]});
        let claude = json!({"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":input});
        let agy =
            json!({"hookEventName":"PreToolUse","toolCall":{"name":"ask_question","args":input}});
        for (client, mut call) in [
            (ProviderKind::Claude, claude),
            (ProviderKind::Antigravity, agy.clone()),
        ] {
            assert!(parse(client, &call).is_some());
            call["sensitive"] = json!(true);
            assert!(parse(client, &call).is_none());
        }
        let mut call = agy;
        call["toolCall"]["is_secret"] = json!(true);
        assert!(parse(ProviderKind::Antigravity, &call).is_none());
    }

    #[test]
    fn claude_returns_the_original_fields_and_the_persons_answers_only() {
        let q = json!({"question":"Tea or coffee?","options":[{"label":"Tea","description":"Green"},{"label":"Coffee"}],"multiSelect":false});
        let mut r = json!({"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[q]}});
        let form = parse(ProviderKind::Claude, &r).unwrap();
        assert!(form.fields[0].1.prompt.contains("Green"));
        let got = result(
            ProviderKind::Claude,
            &form,
            BTreeMap::from([("Tea or coffee?", vec!["Tea".into()])]),
        )
        .unwrap();
        let updated = &got["hookSpecificOutput"]["updatedInput"];
        assert_eq!(updated["questions"], json!([q]));
        assert_eq!(updated["answers"]["Tea or coffee?"], "Tea");
        r["tool_input"]["questions"] = json!([q, q]);
        assert!(parse(ProviderKind::Claude, &r).is_none());
        r["tool_input"]["questions"] = json!([{"question":"Hidden?","secret":true}]);
        assert!(parse(ProviderKind::Claude, &r).is_none());
        for tool in ["ExitPlanMode", "Bash", "mcp__x__AskUserQuestion"] {
            r["tool_name"] = json!(tool);
            r["tool_input"]["questions"] = json!([q]);
            assert!(parse(ProviderKind::Claude, &r).is_none());
        }
    }

    // [queue.person-answers]
    #[test]
    fn review_keeps_short_lists_and_separates_labels_that_contain_commas() {
        assert_eq!(review(&["PNG".into(), "SVG".into()]), "PNG, SVG");
        assert_eq!(
            review(&["Paris, France".into(), "Lisbon".into()]),
            "Paris, France\nLisbon"
        );
    }

    // [queue.answer-once]
    #[test]
    fn agy_keeps_commas_inside_each_answer() {
        let input = json!({"hookEventName":"PreToolUse","toolCall":{"name":"ask_question",
            "args":{"questions":[{"question":"Where?","options":["Paris, France","Lisbon"],"is_multi_select":true}]}}});
        let form = parse(ProviderKind::Antigravity, &input).expect("selectable labels");
        assert_eq!(form.fields[0].1.labels, ["Paris, France", "Lisbon"]);
        let got = result(
            ProviderKind::Antigravity,
            &form,
            [("Where?", form.fields[0].1.labels.clone())].into(),
        )
        .unwrap();
        assert!(
            got["reason"]
                .as_str()
                .unwrap()
                .ends_with(r#"{"Where?":["Paris, France","Lisbon"]}"#)
        );
    }

    #[test]
    fn agy_feedback_is_limited_to_a_question_call() {
        let mut r = json!({"hookEventName":"PreToolUse","toolCall":{"name":"ask_question","args":{"questions":[{"question":"Targets?","options":["A","B"],"is_multi_select":true}]}}});
        let p = ProviderKind::Antigravity;
        let form = parse(p, &r).unwrap();
        assert!(form.fields[0].1.many);
        let answer = result(
            p,
            &form,
            BTreeMap::from([("Targets?", vec!["A".into(), "B".into()])]),
        )
        .unwrap();
        assert_eq!(answer["decision"], "deny");
        assert!(answer["reason"].as_str().unwrap().contains(r#"["A","B"]"#));
        r["toolCall"]["name"] = json!("run_command");
        assert!(parse(p, &r).is_none());
    }
}

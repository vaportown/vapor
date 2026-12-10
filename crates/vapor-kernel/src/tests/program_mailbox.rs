// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{AT, NOW, NoScript, last_key, mid, scenarios_act, start_intent, world, writing};
use crate::decisions::{Ask, Asker, Choice, Decision, DecisionKind, Stage};
use crate::effects::{Reason, Restart, Settle};
use crate::step::{Request, prepare};
use crate::{Config, txs};
use serde_json::{Value, json};

/// Serialize what the step actually receives after the real effect and decision
/// transactions. The vocabulary also documents shapes for later executor slices.
#[test]
fn current_program_mailbox_fixture_matches_the_transactions() {
    let config = Config::default();
    let m = mid(1);
    let mut examples = Vec::new();
    for (child, result) in [
        ("done", Settle::Ok(json!({"count": 2}))),
        ("failed", Settle::Failed(Reason::Named("no_harness".into()))),
        ("uncertain", Settle::Unknown(Reason::Unclear)),
    ] {
        let mut t = world(true, &config);
        let mut request = Request::new(start_intent(child, writing("w1"), Restart::Temporary));
        request.notify = true;
        scenarios_act(&mut t, &m, vec![request], &config);
        let key = last_key(&t, &m);
        txs::start(&mut t, &m, key, NOW, &config).unwrap();
        txs::settle(&mut t, &m, key, result, NOW, &config).unwrap();
        let step = prepare(&t, &m, &NoScript, NOW, &config).unwrap();
        examples.push(serde_json::to_value(&step.input().entry).unwrap());
    }
    for (answered, child) in [(true, false), (true, true), (false, false)] {
        let mut t = world(true, &config);
        let ask = Ask {
            kind: DecisionKind::Question,
            about: if child {
                format!("{}#child=worker", m.address())
            } else {
                m.address()
            },
            choices: vec![Choice::new("yes", false, false)],
            stages: vec![Stage::Person],
            deadline: Some(AT),
            on_deadline: None,
        };
        let d = Decision::open(
            "example",
            0,
            m.clone(),
            m.clone(),
            Asker::Mission(m.clone()),
            ask,
            &t.missions[&m].held,
            true,
        );
        let id = d.id.clone();
        t.decisions.insert(id.clone(), d);
        if answered {
            txs::answer_as_person(&mut t, &id, "yes", NOW, &config).unwrap();
        } else {
            txs::deadlines(&mut t, NOW, &config);
        }
        let step = prepare(&t, &m, &NoScript, NOW, &config).unwrap();
        examples.push(serde_json::to_value(&step.input().entry).unwrap());
    }
    let actual = Value::Array(examples);
    let fixture = include_str!("../../tests/fixtures/program-mailbox-1.json");
    let expected: Value = serde_json::from_str(fixture).unwrap();
    assert_eq!(
        expected,
        actual,
        "Current mailbox frames:\n{}",
        serde_json::to_string_pretty(&actual).unwrap()
    );
}

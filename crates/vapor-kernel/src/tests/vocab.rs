// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vocabulary 1: the catalogue against the code, the fixture generated from it, and
//! the rules it adds: who may issue each command, versions, entries not built yet,
//! person-only choices, permission lists that only narrow, and `retry` withheld for
//! an effect with a `once`.

use proptest::prelude::*;
use serde_json::{Value, json};

use super::scenarios::{act, launch, prompt_to, unknown};
use super::{
    Check, NOW, NoScript, Staged, decision, ensure, last_key, mid, rule, run, session,
    start_intent, world, writing,
};
use crate::Config;
use crate::decisions::{
    Answer, AnswerRefused, Asker, Choice, Decision, DecisionKind, DecisionState, Stage,
    check_answer,
};
use crate::effects::{Command, EffectState, Intent, Origin, Reason, Restart, Settle};
use crate::grants::GrantSet;
use crate::ids::{MissionId, OnceKey};
use crate::mailbox::{Accepted, Admission, Arrival, Issuer, Occurrence};
use crate::permissions::{Mode, Permissions, PermissionsRefused};
use crate::step::{Handler, Request, StepInput};
use crate::tables::Tables;
use crate::txs;
use crate::vocabulary::{self, Column, Kind, Status};

type Scenario = fn(&Config) -> Check;

macro_rules! scenarios {
    ($($name:ident),* $(,)?) => {
        pub(crate) const ALL: &[(&str, Scenario)] = &[$((stringify!($name), $name as Scenario)),*];
        mod named {
            $(
                #[test]
                fn $name() {
                    super::$name(&crate::Config::default()).unwrap();
                }
            )*
        }
    };
}

scenarios!(
    a_person_only_choice_is_answered_by_no_other_issuer,
    a_client_issues_nothing_outside_its_column,
    a_client_waits_for_client_grants,
    only_the_person_controls_a_mission,
    kernel_paths_admit_only_the_kernel,
    the_router_sends_no_command,
    the_router_sends_no_control,
    request_keys_belong_to_their_issuer,
    a_root_rule_commands_only_root,
    a_stage_issues_nothing_outside_its_column,
    an_unknown_version_is_refused,
    a_not_built_entry_is_refused,
    permission_lists_only_narrow,
    an_effect_with_a_once_offers_no_retry,
);

/// The vocabulary fixture, as committed.
const FIXTURE: &str = include_str!("../../tests/fixtures/vocabulary-1.json");

fn admission() -> Admission {
    Admission::for_admitting_code()
}

/// Sends a `command` entry with an optional versioned name, and steps the mission.
fn send(
    t: &mut Tables,
    m: &MissionId,
    issuer: Issuer,
    named: Option<&str>,
    intent: &Intent,
    config: &Config,
) -> Accepted {
    let mut body = json!({ "intent": intent });
    if let (Some(named), Some(obj)) = (named, body.as_object_mut()) {
        obj.insert("command".to_owned(), json!(named));
    }
    let request = format!("cmd{}", t.next_seq);
    let accepted = t.accept(
        Arrival {
            issuer,
            body,
            ..super::arrival(m, Occurrence::Command { request })
        },
        config,
    );
    run(t, m, &NoScript, config);
    accepted
}

/// Offers an arrival with any body and occurrence, and steps the mission.
fn offer(
    t: &mut Tables,
    m: &MissionId,
    issuer: Issuer,
    occurrence: Occurrence,
    body: Value,
    config: &Config,
) -> Accepted {
    let accepted = t.accept(
        Arrival {
            issuer,
            body,
            ..super::arrival(m, occurrence)
        },
        config,
    );
    run(t, m, &NoScript, config);
    accepted
}

/// A `command` entry whose body is `body`.
fn command_entry(t: &Tables) -> Occurrence {
    Occurrence::Command {
        request: format!("cmd{}", t.next_seq),
    }
}

fn set(key: &str) -> Intent {
    Intent::StateSet {
        key: key.to_owned(),
        value: json!(true),
    }
}

fn state_has(t: &Tables, m: &MissionId, key: &str) -> bool {
    t.missions.get(m).is_some_and(|r| r.state.contains_key(key))
}

fn a_person_only_choice_is_answered_by_no_other_issuer(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    // The mission holds `decide` for `uncertain_outcome`, so only the choice's own
    // flag stands between a handler and `it_did_not`.
    let key = unknown(
        &mut t,
        &m,
        start_intent("fix", writing("w1"), Restart::Temporary),
        config,
    )?;
    run(&mut t, &m, &NoScript, config);
    let id = decision(&t, &key.address(&m));
    for handler in [
        Handler::Rule("r".to_owned()),
        Handler::Program,
        Handler::Manager,
    ] {
        let id = id.clone();
        let script = Staged(move |input: &StepInput| {
            if input.entry.kind == "message" {
                vec![(
                    handler.clone(),
                    Request::new(Intent::DecisionAnswer {
                        decision: id.clone(),
                        choice: "it_did_not".to_owned(),
                    }),
                )]
            } else {
                Vec::new()
            }
        });
        t.accept(
            super::arrival(
                &m,
                Occurrence::Message {
                    firing: format!("x{}", t.next_seq),
                },
            ),
            config,
        );
        run(&mut t, &m, &script, config);
    }
    let answer = Intent::DecisionAnswer {
        decision: id.clone(),
        choice: "it_did_not".to_owned(),
    };
    send(
        &mut t,
        &m,
        admission().session(session("s9")),
        None,
        &answer,
        config,
    );
    send(&mut t, &m, admission().client("ci"), None, &answer, config);
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Open),
        "no handler, session, or client answers a person-only choice",
    )?;
    // The same refusal holds for any kind, `decide` notwithstanding.
    let mut d = open_decision(DecisionKind::Question, &[("yes", false, true)]);
    d.stage = Stage::Rules;
    ensure(
        check_answer(&d, Stage::Rules, "yes", true, config) == Err(AnswerRefused::PersonOnly),
        "a rule with `decide` cannot take a person-only choice of a question",
    )?;
    txs::answer_as_person(&mut t, &id, "it_did_not", NOW, config).map_err(|e| format!("{e:?}"))?;
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Answered),
        "the person answers it",
    )
}

fn open_decision(kind: DecisionKind, choices: &[(&str, bool, bool)]) -> Decision {
    let ask = crate::decisions::Ask {
        kind,
        about: "about".to_owned(),
        choices: choices
            .iter()
            .map(|(id, safe, person)| Choice::new(id, *safe, *person))
            .collect(),
        stages: vec![Stage::Rules, Stage::Program, Stage::Manager, Stage::Person],
        deadline: None,
        on_deadline: None,
    };
    Decision::open(
        "req",
        0,
        mid(1),
        mid(1),
        Asker::Mission(mid(1)),
        ask,
        &GrantSet::default(),
        true,
    )
}

fn a_client_issues_nothing_outside_its_column(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let client = || admission().client("ci");
    ensure(
        send(&mut t, &m, client(), None, &set("by_client"), config)
            == Accepted::Refused(Reason::Grant),
        "a client's state.set is refused `grant`",
    )?;
    ensure(
        !state_has(&t, &m, "by_client"),
        "nothing a client sent outside its column changed the mission",
    )?;
    // The other columns: the person does not finish (they end), and a session never
    // withdraws a question.
    let finish = Intent::MissionFinish {
        outcome: crate::effects::Outcome::Finished,
    };
    ensure(
        send(&mut t, &m, Issuer::person(), None, &finish, config)
            == Accepted::Refused(Reason::Grant),
        "the person's column has no mission.finish",
    )?;
    let withdraw = Intent::Other {
        command: Command::DecisionWithdraw,
        args: json!({ "once": "a", "reason": "overtaken" }),
        subject: None,
    };
    ensure(
        send(
            &mut t,
            &m,
            admission().session(session("s1")),
            None,
            &withdraw,
            config,
        ) == Accepted::Refused(Reason::Grant),
        "a session's column has no decision.withdraw",
    )?;
    // A global rule of root's is held to the rules column: no definition change.
    let change = Intent::Other {
        command: Command::DefinitionChange,
        args: json!({ "reason": "x" }),
        subject: None,
    };
    let root = MissionId::root();
    ensure(
        send(
            &mut t,
            &root,
            admission().root_rule("g"),
            None,
            &change,
            config,
        ) == Accepted::Refused(Reason::Grant),
        "a root rule's column has no definition.change",
    )
}

fn a_client_waits_for_client_grants(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let start = start_intent("run", writing("w1"), Restart::Temporary);
    let before = t.clone();
    ensure(
        send(&mut t, &m, admission().client("ci"), None, &start, config)
            == Accepted::Refused(Reason::NotBuilt),
        "a client's start, inside its column, is refused `not_built`",
    )?;
    ensure(t == before, "the refusal wrote nothing")
}

fn only_the_person_controls_a_mission(config: &Config) -> Check {
    use crate::mailbox::Control;
    let mut t = world(true, config);
    let m = mid(1);
    let all = [
        Control::Paused,
        Control::Resumed,
        Control::Ending,
        Control::Reopened,
        Control::GrantsChanged,
        Control::DefinitionMoved,
    ];
    for issuer in [admission().client("ci"), admission().session(session("s1"))] {
        for command in all {
            let before = t.clone();
            let occurrence = Occurrence::Control {
                request: format!("ctl{}", t.next_seq),
                command,
            };
            let got = offer(&mut t, &m, issuer.clone(), occurrence, Value::Null, config);
            ensure(
                got == Accepted::Refused(Reason::PersonOnly),
                &format!(
                    "{command:?} from {:?} is refused `person_only`",
                    issuer.kind()
                ),
            )?;
            ensure(t == before, "a refused control entry changes nothing")?;
        }
    }
    let got = offer(
        &mut t,
        &m,
        Issuer::person(),
        Occurrence::Control {
            request: "ctl-person".to_owned(),
            command: Control::Paused,
        },
        Value::Null,
        config,
    );
    ensure(
        matches!(got, Accepted::New(_))
            && t.missions.get(&m).map(|r| r.status) == Some(crate::tables::Status::Paused),
        "the person's pause is admitted and pauses the mission",
    )
}

fn kernel_paths_admit_only_the_kernel(config: &Config) -> Check {
    use crate::mailbox::ChildChange;
    let mut t = world(true, config);
    let m = mid(1);
    let exited = Occurrence::Child {
        name: super::name("fix"),
        change: ChildChange::Exited { generation: 1 },
    };
    for issuer in [
        Issuer::person(),
        admission().session(session("s1")),
        admission().client("ci"),
        admission().root_rule("g"),
    ] {
        let before = t.clone();
        ensure(
            offer(&mut t, &m, issuer, exited.clone(), json!({}), config)
                == Accepted::Refused(Reason::Grant),
            "only the kernel reports a child",
        )?;
        ensure(t == before, "a refused report changes nothing")?;
    }
    let message = |t: &Tables| Occurrence::Message {
        firing: format!("f{}", t.next_seq),
    };
    // A message is a global rule's send: the person, a session, a client, and the
    // router have no cell for it.
    for issuer in [
        Issuer::person(),
        admission().session(session("s1")),
        admission().client("ci"),
        admission().router(),
    ] {
        let occ = message(&t);
        let before = t.clone();
        ensure(
            offer(&mut t, &m, issuer.clone(), occ, json!({}), config)
                == Accepted::Refused(Reason::Grant),
            &format!("{:?} sends no message", issuer.kind()),
        )?;
        ensure(t == before, "a refused message changes nothing")?;
    }
    let occ = Occurrence::Timer {
        key: "t".to_owned(),
        due: 1,
    };
    ensure(
        matches!(
            offer(&mut t, &m, admission().router(), occ, json!({}), config),
            Accepted::New(_)
        ),
        "the router delivers a timer",
    )?;
    let occ = message(&t);
    ensure(
        matches!(
            offer(
                &mut t,
                &m,
                admission().root_rule("g"),
                occ,
                json!({}),
                config
            ),
            Accepted::New(_)
        ),
        "a global rule of root's sends a message",
    )
}

fn the_router_sends_no_command(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    // Commands no grant would cover, and one any mission may always do.
    let commands = [
        Intent::Other {
            command: Command::ManagerAsk,
            args: json!({}),
            subject: None,
        },
        Intent::Other {
            command: Command::MissionSend,
            args: json!({}),
            subject: None,
        },
        Intent::Other {
            command: Command::DefinitionChange,
            args: json!({}),
            subject: None,
        },
        set("by_router"),
    ];
    for intent in commands {
        let occ = command_entry(&t);
        let before = t.clone();
        ensure(
            offer(
                &mut t,
                &m,
                admission().router(),
                occ,
                json!({ "intent": intent }),
                config,
            ) == Accepted::Refused(Reason::Grant),
            "the router's command is refused `grant`",
        )?;
        ensure(t == before, "a refused command changes nothing")?;
    }
    Ok(())
}

fn the_router_sends_no_control(config: &Config) -> Check {
    use crate::mailbox::Control;
    let mut t = world(true, config);
    let m = mid(1);
    for command in [
        Control::Paused,
        Control::Resumed,
        Control::Ending,
        Control::Reopened,
        Control::GrantsChanged,
        Control::DefinitionMoved,
    ] {
        let occurrence = Occurrence::Control {
            request: format!("ctl{}", t.next_seq),
            command,
        };
        let before = t.clone();
        ensure(
            offer(
                &mut t,
                &m,
                admission().router(),
                occurrence,
                Value::Null,
                config,
            ) == Accepted::Refused(Reason::PersonOnly),
            &format!("the router's {command:?} is refused `person_only`"),
        )?;
        ensure(t == before, "a refused control entry changes nothing")?;
    }
    Ok(())
}

fn request_keys_belong_to_their_issuer(config: &Config) -> Check {
    use crate::mailbox::Control;
    let mut t = world(true, config);
    let m = mid(1);
    let shared = || Occurrence::Command {
        request: "shared".to_owned(),
    };
    let body = json!({ "intent": set("by_session") });
    let agent = || admission().session(session("s1"));
    ensure(
        matches!(
            offer(&mut t, &m, agent(), shared(), body.clone(), config),
            Accepted::New(_)
        ),
        "the session's command is admitted",
    )?;
    // The same issuer's retry is a duplicate, and changes nothing.
    let before = t.clone();
    ensure(
        offer(&mut t, &m, agent(), shared(), body, config) == Accepted::Duplicate,
        "the session's retry gets its first answer",
    )?;
    ensure(t == before, "a retry changes nothing")?;
    // Another issuer that is refused learns nothing about the id: it gets its own
    // refusal, not `Duplicate`.
    let before = t.clone();
    ensure(
        offer(
            &mut t,
            &m,
            admission().client("ci"),
            shared(),
            json!({ "intent": set("by_client") }),
            config,
        ) == Accepted::Refused(Reason::Grant),
        "a client's command under the same id is refused for itself",
    )?;
    ensure(t == before, "the refusal changes nothing")?;
    // The person's pause under the same id is a request of its own, and applies.
    let pause = Occurrence::Control {
        request: "shared".to_owned(),
        command: Control::Paused,
    };
    ensure(
        matches!(
            offer(&mut t, &m, Issuer::person(), pause, Value::Null, config),
            Accepted::New(_)
        ) && t.missions.get(&m).map(|r| r.status) == Some(crate::tables::Status::Paused),
        "the person's pause under the session's id is applied",
    )
}

fn a_root_rule_commands_only_root(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let before = t.clone();
    ensure(
        send(
            &mut t,
            &m,
            admission().root_rule("g"),
            None,
            &set("by_rule"),
            config,
        ) == Accepted::Refused(Reason::Grant),
        "a root rule's command into another mission is refused `grant`",
    )?;
    ensure(t == before, "the refusal changes nothing")?;
    // Its control entry is still refused as a control entry: `person_only`.
    let pause = Occurrence::Control {
        request: "pause".to_owned(),
        command: crate::mailbox::Control::Paused,
    };
    ensure(
        offer(
            &mut t,
            &m,
            admission().root_rule("g"),
            pause,
            Value::Null,
            config,
        ) == Accepted::Refused(Reason::PersonOnly),
        "a root rule's control entry into another mission is refused `person_only`",
    )?;
    ensure(t == before, "the control refusal changes nothing")?;
    let root = MissionId::root();
    ensure(
        matches!(
            send(
                &mut t,
                &root,
                admission().root_rule("g"),
                None,
                &set("by_rule"),
                config
            ),
            Accepted::New(_)
        ),
        "a root rule's command into the root mission is admitted",
    )
}

fn a_stage_issues_nothing_outside_its_column(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    // `state.set` needs no grant, so only the manager's column refuses it.
    let script = Staged(|input: &StepInput| {
        if input.entry.kind == "message" {
            vec![(Handler::Manager, Request::new(set("by_manager")))]
        } else {
            Vec::new()
        }
    });
    t.accept(
        super::arrival(
            &m,
            Occurrence::Message {
                firing: "manager".to_owned(),
            },
        ),
        config,
    );
    run(&mut t, &m, &script, config);
    let row = t.effects.get(&(m.clone(), last_key(&t, &m)));
    ensure(
        row.is_some_and(|r| r.state == EffectState::Failed && r.reason == Some(Reason::Grant)),
        "the manager's state.set fails `grant`",
    )?;
    ensure(
        !state_has(&t, &m, "by_manager"),
        "the refused effect changed no state",
    )
}

fn an_unknown_version_is_refused(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    ensure(
        send(
            &mut t,
            &m,
            Issuer::person(),
            Some("state.set@2"),
            &set("v2"),
            config,
        ) == Accepted::Refused(Reason::Version),
        "a major the kernel does not serve is refused `version`",
    )?;
    ensure(!state_has(&t, &m, "v2"), "the refused command did nothing")?;
    for named in ["state.set@1", "state.set"] {
        ensure(
            matches!(
                send(
                    &mut t,
                    &m,
                    Issuer::person(),
                    Some(named),
                    &set(named),
                    config
                ),
                Accepted::New(_)
            ) && state_has(&t, &m, named),
            "vocabulary 1, named or implied, is admitted",
        )?;
    }
    ensure(
        send(
            &mut t,
            &m,
            Issuer::person(),
            Some("state.put@1"),
            &set("x"),
            config,
        ) == Accepted::Refused(Reason::Invalid),
        "an unknown name is `invalid`",
    )?;
    ensure(
        send(
            &mut t,
            &m,
            Issuer::person(),
            Some("timer.set@1"),
            &set("y"),
            config,
        ) == Accepted::Refused(Reason::Invalid),
        "a name that disagrees with the intent is `invalid`",
    )?;
    // Without a parseable intent, an unknown name or no name is still `invalid`.
    for body in [json!({ "command": "nope.nope@9" }), json!({})] {
        let occ = command_entry(&t);
        ensure(
            offer(&mut t, &m, admission().client("ci"), occ, body, config)
                == Accepted::Refused(Reason::Invalid),
            "a command without an intent is `invalid`",
        )?;
    }
    // Every catalogue entry: only its own major, written exactly, is served.
    for entry in vocabulary::catalogue() {
        for bad in ["2", "0", "01", "+1", "", " 1", "1 "] {
            let occ = command_entry(&t);
            let before = t.clone();
            let body = json!({ "command": format!("{}@{bad}", entry.name), "intent": set("v") });
            ensure(
                offer(&mut t, &m, Issuer::person(), occ, body, config)
                    == Accepted::Refused(Reason::Version),
                &format!("{}@{bad} is refused `version`", entry.name),
            )?;
            ensure(t == before, "a refused version changes nothing")?;
        }
        let occ = command_entry(&t);
        let body = json!({ "command": entry.versioned(), "intent": set("v") });
        ensure(
            offer(&mut t, &m, Issuer::person(), occ, body, config)
                != Accepted::Refused(Reason::Version),
            &format!("{} is served", entry.versioned()),
        )?;
    }
    Ok(())
}

fn a_not_built_entry_is_refused(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    // A rule may withdraw its own question by the column, but withdrawal is not
    // built: the row fails `not_built` and nothing is carried out.
    act(
        &mut t,
        &m,
        vec![rule(Intent::Other {
            command: Command::DecisionWithdraw,
            args: json!({ "once": "a", "reason": "overtaken" }),
            subject: None,
        })],
        config,
    );
    let row = t.effects.get(&(m.clone(), last_key(&t, &m)));
    ensure(
        row.is_some_and(|r| r.state == EffectState::Failed && r.reason == Some(Reason::NotBuilt)),
        "a rule's decision.withdraw fails `not_built`",
    )?;
    let occ = command_entry(&t);
    ensure(
        offer(
            &mut t,
            &m,
            admission().session(session("s1")),
            occ,
            json!({ "command": "check.report", "args": { "verdict": "passed" } }),
            config,
        ) == Accepted::Refused(Reason::NotBuilt),
        "a session's check.report is refused `not_built`",
    )?;
    // Every not-built entry is refused for every issuer its column allows, on the
    // paths the kernel admits by: arrivals for entry issuers, planning for stages.
    for entry in vocabulary::catalogue() {
        if !matches!(entry.status, Status::NotBuilt(_)) {
            continue;
        }
        for column in Column::ALL {
            if !entry.issue.cell(column).allows() {
                continue;
            }
            let refused = match issuer_for(column) {
                Some(issuer) => {
                    let occ = command_entry(&t);
                    let body = json!({ "command": entry.name });
                    match offer(&mut t, &m, issuer, occ, body, config) {
                        Accepted::Refused(reason) => Some(reason),
                        _ => None,
                    }
                }
                None => {
                    let command = entry.command.ok_or("a stage issues only effects")?;
                    let handler = stage_handler(column);
                    let script = Staged(move |input: &StepInput| {
                        if input.entry.kind == "message" {
                            vec![(
                                handler.clone(),
                                Request::new(Intent::Other {
                                    command,
                                    args: json!({}),
                                    subject: None,
                                }),
                            )]
                        } else {
                            Vec::new()
                        }
                    });
                    t.accept(
                        super::arrival(
                            &m,
                            Occurrence::Message {
                                firing: format!("nb{}", t.next_seq),
                            },
                        ),
                        config,
                    );
                    run(&mut t, &m, &script, config);
                    t.effects
                        .get(&(m.clone(), last_key(&t, &m)))
                        .and_then(|r| r.reason.clone())
                }
            };
            ensure(
                refused == Some(Reason::NotBuilt),
                &format!("{} from {column:?} is refused `not_built`", entry.name),
            )?;
        }
    }
    Ok(())
}

/// An entry issuer for a column, or `None` for a handler stage.
fn issuer_for(column: Column) -> Option<Issuer> {
    match column {
        Column::Person => Some(Issuer::person()),
        Column::Session => Some(admission().session(session("s1"))),
        Column::Client => Some(admission().client("ci")),
        Column::Rules | Column::Program | Column::Manager => None,
    }
}

fn stage_handler(column: Column) -> Handler {
    match column {
        Column::Program => Handler::Program,
        Column::Manager => Handler::Manager,
        _ => Handler::Rule("r".to_owned()),
    }
}

fn stage_origin(column: Column) -> Origin {
    match column {
        Column::Program => Origin::Program,
        Column::Manager => Origin::Manager,
        _ => Origin::Rule("r".to_owned()),
    }
}

fn permission_lists_only_narrow(config: &Config) -> Check {
    use Mode::{Ask, FullAuto, Harness, Reviewed};
    let list = |m: &[Mode]| Permissions::List(m.to_vec());
    for widening in [
        list(&[Ask, Reviewed]),
        list(&[Reviewed, Reviewed]),
        list(&[FullAuto, Ask, Reviewed]),
    ] {
        ensure(
            widening.validate(config) == Err(PermissionsRefused::Widens),
            "a list that widens is refused",
        )?;
    }
    ensure(
        list(&[Harness, Ask]).validate(config) == Err(PermissionsRefused::HarnessInList),
        "harness is never in a list",
    )?;
    ensure(
        list(&[]).validate(config) == Err(PermissionsRefused::Empty),
        "an empty list is refused",
    )?;
    for narrowing in [
        list(&[FullAuto, Reviewed, Ask]),
        list(&[Reviewed, Ask]),
        Permissions::One(Harness),
        Permissions::default(),
    ] {
        ensure(
            narrowing.validate(config).is_ok(),
            "a single mode or a narrowing list is accepted",
        )?;
    }
    // A single mode is clipped like a list: wider than the ceiling yields none.
    ensure(
        Permissions::One(FullAuto).within(Reviewed).is_empty()
            && Permissions::One(Harness).within(FullAuto).is_empty()
            && Permissions::One(Ask).within(Reviewed) == vec![Ask]
            && Permissions::One(Reviewed).within(Reviewed) == vec![Reviewed],
        "a single mode stays within the ceiling",
    )?;
    ensure(
        Permissions::default() == Permissions::One(Ask),
        "no mode named means ask",
    )?;
    let words: Value = serde_json::from_str(r#"["reviewed","ask"]"#).map_err(|e| e.to_string())?;
    let parsed: Permissions = serde_json::from_value(words).map_err(|e| e.to_string())?;
    ensure(
        parsed == list(&[Reviewed, Ask]),
        "a list reads from its words",
    )?;
    ensure(
        serde_json::from_str::<Permissions>(r#""yolo""#).is_err(),
        "any other word is refused",
    )
}

fn an_effect_with_a_once_offers_no_retry(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    act(
        &mut t,
        &m,
        vec![rule(prompt_to(&s, "go on")).once(OnceKey::parse("nudge-1").unwrap())],
        config,
    );
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::settle(
        &mut t,
        &m,
        key,
        Settle::Unknown(Reason::Unclear),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    let d = t
        .decisions
        .get(&decision(&t, &key.address(&m)))
        .cloned()
        .ok_or("no outcome question")?;
    let ids: Vec<&str> = d.choices.iter().map(|c| c.id.as_str()).collect();
    ensure(
        ids == ["it_happened", "it_did_not", "leave_unknown"],
        "an effect with a once offers it_happened, it_did_not, and leave_unknown",
    )
}

#[test]
fn every_effect_command_has_one_entry_that_matches_its_columns() {
    let catalogue = vocabulary::catalogue();
    for command in Command::ALL {
        let entries: Vec<_> = catalogue
            .iter()
            .filter(|e| e.command == Some(command))
            .collect();
        assert_eq!(entries.len(), 1, "{command:?}");
        let e = entries[0];
        assert_eq!(e.name, command.name());
        assert_eq!(Command::from_name(e.name), Some(command));
        assert_eq!(e.class, Some(command.class()), "{command:?}");
        assert_eq!(e.repeat_safe, command.repeat_safe(), "{command:?}");
        assert_eq!(e.major, vocabulary::MAJOR);
        assert_eq!(
            command.own_mission_always(),
            e.grant == "own_mission",
            "{command:?}"
        );
    }
    let mut names: Vec<_> = catalogue.iter().map(|e| e.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), catalogue.len(), "names are unique");
    for e in &catalogue {
        match e.kind {
            Kind::Control => assert!(
                Column::ALL
                    .into_iter()
                    .all(|c| e.issue.cell(c).allows() == (c == Column::Person)),
                "{} is the person's alone",
                e.name
            ),
            Kind::KernelOnly => assert!(
                Column::ALL.into_iter().all(|c| !e.issue.cell(c).allows()),
                "{} is the kernel's alone",
                e.name
            ),
            _ => {}
        }
    }
}

#[test]
fn the_state_lists_cover_the_enums() {
    use crate::effects::EffectState;
    let words = |v: &[&str]| v.iter().map(|w| json!(w)).collect::<Vec<_>>();
    let decision = words(vocabulary::OUTCOME_CLASSES.decision);
    for state in [
        DecisionState::Open,
        DecisionState::Answered,
        DecisionState::Expired,
        DecisionState::Withdrawn,
    ] {
        assert!(decision.contains(&serde_json::to_value(state).unwrap()));
    }
    assert!(decision.contains(&json!("moved_away")));
    let effect = words(vocabulary::OUTCOME_CLASSES.effect);
    for state in [
        EffectState::Planned,
        EffectState::Started,
        EffectState::Ok,
        EffectState::Failed,
        EffectState::Unknown,
    ] {
        assert!(effect.contains(&serde_json::to_value(state).unwrap()));
    }
    assert!(vocabulary::CLIENT_REFUSALS.contains(&"not_built"));
}

#[test]
fn every_reason_word_is_its_serialised_name() {
    for reason in Reason::FIXED {
        assert_eq!(
            serde_json::to_value(&reason).unwrap(),
            json!(reason.word()),
            "{reason:?}"
        );
    }
    for word in [
        "revoked",
        "expired",
        "request_reused",
        "client_origin",
        "not_own",
    ] {
        assert!(Reason::FIXED.iter().any(|r| r.word() == word), "{word}");
    }
}

#[test]
fn a_child_takes_its_template_or_its_name() {
    let mut child = crate::effects::ChildSpec::new(super::name("fix-2"), Restart::Temporary);
    assert_eq!(child.template(), &super::name("fix-2"));
    child.template = Some(super::name("fix"));
    assert_eq!(child.template(), &super::name("fix"));
    assert_eq!(child.name, super::name("fix-2"));
}

#[test]
fn a_kernel_notice_is_the_persons_alone() {
    let ask = crate::decisions::Ask {
        kind: DecisionKind::Notice,
        about: "session/s1".to_owned(),
        choices: vec![Choice::new("acknowledge", true, false)],
        stages: vec![Stage::Rules, Stage::Person],
        deadline: None,
        on_deadline: None,
    };
    // Both askers' missions may decide notices, so only the asker tells them apart.
    let deciding = GrantSet::everything([DecisionKind::Notice].into_iter().collect());
    let by_kernel = Decision::open(
        "n",
        0,
        mid(1),
        mid(1),
        Asker::Kernel,
        ask.clone(),
        &deciding,
        true,
    );
    assert_eq!(by_kernel.stages, vec![Stage::Person]);
    let by_mission = Decision::open(
        "n",
        0,
        mid(1),
        mid(1),
        Asker::Mission(mid(1)),
        ask,
        &deciding,
        true,
    );
    assert_eq!(by_mission.stage, Stage::Rules);
}

/// The fixture is the catalogue, rendered: when they differ, the generated file is
/// written under the system's temporary folder and the test names it.
// spec[verify vocabulary.one-schema]
#[test]
fn the_vocabulary_fixture_is_generated_from_the_code() {
    let mut rendered = serde_json::to_string_pretty(&vocabulary::fixture()).unwrap();
    rendered.push('\n');
    assert_eq!(
        rendered,
        serde_json::to_string_pretty(&vocabulary::fixture()).unwrap() + "\n",
        "the renderer is deterministic"
    );
    if rendered != FIXTURE {
        let dir = std::env::temp_dir().join("vapor-kernel-fixtures");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vocabulary-1.json");
        std::fs::write(&path, &rendered).unwrap();
        panic!(
            "tests/fixtures/vocabulary-1.json differs from the catalogue; the generated file is at {} (copy it over the fixture if the change is meant)",
            path.display()
        );
    }
    // Parsed back, it is the catalogue: the same value, and every command in it
    // resolves to its entry under its versioned name.
    let parsed: Value = serde_json::from_str(FIXTURE).unwrap();
    assert_eq!(parsed, vocabulary::fixture());
    assert_eq!(parsed["vocabulary"], json!(vocabulary::MAJOR));
    let config = Config::default();
    let commands = parsed["commands"].as_array().unwrap();
    assert_eq!(commands.len(), vocabulary::catalogue().len());
    for (json, entry) in commands.iter().zip(vocabulary::catalogue()) {
        let versioned = json["versioned"].as_str().unwrap();
        assert_eq!(vocabulary::resolve(versioned, &config).unwrap(), entry);
        assert_eq!(
            json,
            &serde_json::to_value(&entry)
                .unwrap()
                .as_object()
                .map(|o| {
                    let mut o = o.clone();
                    o.insert("versioned".to_owned(), json!(versioned));
                    Value::Object(o)
                })
                .unwrap()
        );
    }
    // The person-only flags it records are the ones the kernel asks with.
    let uncertain =
        crate::decisions::Ask::uncertain_outcome(String::new(), false, false, 0, &config);
    let kinds = vocabulary::decision_kinds();
    let recorded = kinds
        .iter()
        .find(|k| k.kind == DecisionKind::UncertainOutcome)
        .unwrap();
    for choice in &uncertain.choices {
        let spec = recorded.choices.iter().find(|c| c.id == choice.id).unwrap();
        assert_eq!(
            (spec.safe, spec.person),
            (choice.safe, choice.person),
            "{}",
            choice.id
        );
    }
}

fn mode() -> impl Strategy<Value = Mode> {
    prop::sample::select(Mode::ALL.to_vec())
}

proptest! {
    /// A list the check accepts strictly narrows and holds no `harness`; clipping
    /// it to a ceiling keeps its order and never yields a mode above the ceiling.
    #[test]
    fn accepted_lists_narrow_and_clip_within(
        modes in prop::collection::vec(mode(), 0..5),
        ceiling in mode(),
    ) {
        let list = Permissions::List(modes.clone());
        if list.validate(&Config::default()).is_ok() {
            prop_assert!(!modes.is_empty());
            prop_assert!(!modes.contains(&Mode::Harness));
            prop_assert!(modes.windows(2).all(|w| w[1].rank() < w[0].rank()));
            let clipped = list.within(ceiling);
            prop_assert!(clipped.iter().all(|m| m.within(ceiling)));
            prop_assert!(clipped.iter().all(|m| modes.contains(m)));
            prop_assert!(clipped.windows(2).all(|w| w[1].rank() < w[0].rank()));
        }
    }

    /// Whatever the kind, the choice, the stage, and the `decide` grant, a choice
    /// marked `person` is taken only at the person stage.
    #[test]
    fn a_person_choice_is_taken_only_by_the_person(
        kind in prop::sample::select(vec![
            DecisionKind::Question,
            DecisionKind::UncertainOutcome,
            DecisionKind::Limit,
            DecisionKind::Notice,
        ]),
        safe in any::<bool>(),
        person in any::<bool>(),
        stage in prop::sample::select(vec![
            Stage::Rules,
            Stage::Program,
            Stage::Manager,
            Stage::Person,
        ]),
        decide in any::<bool>(),
    ) {
        let mut d = open_decision(kind, &[("c", safe, person)]);
        d.stage = stage;
        let got = check_answer(&d, stage, "c", decide, &Config::default());
        if person && stage != Stage::Person {
            prop_assert_eq!(got.clone(), Err(AnswerRefused::PersonOnly));
        }
        if stage == Stage::Person {
            prop_assert_eq!(got, Ok(Answer { choice: "c".to_owned(), stage }));
        }
    }

    /// Any column and command: the kernel admits only what the column allows, a
    /// client only once client grants exist, and nothing not built.
    #[test]
    fn admission_follows_the_column(
        command in prop::sample::select(Command::ALL.to_vec()),
        column in prop::sample::select(Column::ALL.to_vec()),
    ) {
        let entry = vocabulary::entry(command).unwrap();
        let origin = match column {
            Column::Person => Origin::Person,
            Column::Session => Origin::Session(session("s1")),
            Column::Client => Origin::Client("ci".to_owned()),
            other => stage_origin(other),
        };
        let got = vocabulary::admit_effect(&origin, command, &Config::default());
        let cell = entry.issue.cell(column);
        if !cell.allows() || cell == vocabulary::Allow::RootOnly {
            prop_assert_eq!(got, Err(Reason::Grant));
        } else if column == Column::Client || matches!(entry.status, Status::NotBuilt(_)) {
            prop_assert_eq!(got, Err(Reason::NotBuilt));
        } else {
            prop_assert_eq!(got, Ok(()));
        }
    }
}

#[test]
fn versions_resolve_or_refuse() {
    let config = Config::default();
    assert_eq!(
        vocabulary::resolve("decision.withdraw@1", &config)
            .unwrap()
            .versioned(),
        "decision.withdraw@1"
    );
    assert!(vocabulary::resolve("check.report", &config).is_ok());
    for bad in ["session.start@0", "session.start@2", "session.start@x"] {
        assert_eq!(
            vocabulary::resolve(bad, &config).err(),
            Some(Reason::Version),
            "{bad}"
        );
    }
}

#[test]
fn every_issuer_class_has_a_column() {
    let classes: Vec<_> = Column::ALL.into_iter().map(Column::class).collect();
    for class in [
        vocabulary::IssuerClass::Person,
        vocabulary::IssuerClass::Agent,
        vocabulary::IssuerClass::Client,
        vocabulary::IssuerClass::Program,
    ] {
        assert!(classes.contains(&class), "{class:?}");
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The handlers the simulated missions run: a rule set that reads the step's view
//! (its children, its open Decisions, its revision) and asks for effects. It is a
//! pure function of the step's input, so a step prepared again from the same rows
//! asks for the same effects under the same keys.

use serde_json::{Value, json};
use vapor_kernel::decisions::DecisionKind;
use vapor_kernel::effects::{ChildSpec, Command, Intent, Outcome, PromptRef, Restart, StopMode};
use vapor_kernel::grants::{Grant, GrantSet};
use vapor_kernel::ids::{ChildName, DecisionId, OnceKey};
use vapor_kernel::step::{Handler, HandlerOutput, Handlers, Request, StepInput, Unresolved};
use vapor_kernel::tables::{ChildKind, ChildStatus};

/// The grants every simulated mission asks for: session and mission commands over
/// itself and its children, and the right to answer outcome and question Decisions.
#[must_use]
pub fn mission_grants(fuel: Option<u64>) -> GrantSet {
    let mut g = Grant::families("work", &["session.*", "mission.*", "decision.*", "notify"]);
    g.decide = [DecisionKind::UncertainOutcome, DecisionKind::Question]
        .into_iter()
        .collect();
    g.fuel = fuel;
    GrantSet(vec![g])
}

/// A restart window that stays open across many actions, so a seed reaches its edge.
pub const WINDOW_SECS: u64 = 3_600;
/// Automatic restarts allowed in one window: child `a` has one, the others two, so
/// a seed reaches a full window soon and also one with room left.
pub const MAX_RESTARTS: u32 = 2;

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn stage(pick: u64) -> Handler {
    match pick % 3 {
        0 => Handler::Rule("r".to_owned()),
        1 => Handler::Program,
        _ => Handler::Manager,
    }
}

/// The stage for an effect of `command`: the picked one, or the rules when the
/// catalogue's column does not let the manager issue it.
fn stage_for(pick: u64, command: Command) -> Handler {
    let picked = stage(pick);
    let manager_may =
        vapor_kernel::vocabulary::entry(command).is_some_and(|e| e.issue.manager.allows());
    if picked == Handler::Manager && !manager_may {
        Handler::Rule("r".to_owned())
    } else {
        picked
    }
}

fn text(body: &Value, field: &str) -> String {
    body.get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The simulated rule set.
pub struct Script;

impl Handlers for Script {
    fn handle(&self, input: &StepInput) -> HandlerOutput {
        let entry = &input.entry;
        let view = &input.mission;
        let pick = fnv(&format!("{}/{}", view.id, entry.key));
        let mut effects: Vec<(Handler, Request)> = Vec::new();
        let live = |name: &str| {
            view.children
                .iter()
                .any(|c| c.name.as_str() == name && c.status.live())
        };
        let running = view.children.iter().find(|c| {
            c.kind == ChildKind::Session
                && matches!(c.status, ChildStatus::Running | ChildStatus::Paused)
        });
        let body = &entry.body;
        match entry.kind.as_str() {
            "message" => match text(body, "do").as_str() {
                "start" => {
                    let name = text(body, "name");
                    // Reads the view: a child the view shows live is not started again.
                    if !live(&name)
                        && let Ok(name) = ChildName::parse(&name)
                    {
                        let transient =
                            body.get("transient").and_then(Value::as_bool) == Some(true);
                        let mut spec = ChildSpec::new(
                            name,
                            if transient {
                                Restart::Transient
                            } else {
                                Restart::Temporary
                            },
                        );
                        spec.max_restarts = if spec.name.as_str() == "a" {
                            1
                        } else {
                            MAX_RESTARTS
                        };
                        spec.window_secs = WINDOW_SECS;
                        let mut request = Request::new(Intent::SessionStart {
                            child: spec,
                            prompt: PromptRef::literal(&text(body, "prompt")),
                            continues: None,
                            generation: 1,
                        });
                        if let Some(once) = body.get("once").and_then(Value::as_str)
                            && let Ok(once) = OnceKey::parse(once)
                        {
                            request = request.once(once);
                        }
                        effects.push((stage(pick), request));
                    }
                }
                "prompt" => {
                    if let Some(c) = running {
                        effects.push((
                            stage(pick),
                            Request::new(Intent::SessionPrompt {
                                session: c.child.clone(),
                                prompt: PromptRef::literal(&text(body, "text")),
                            }),
                        ));
                    }
                }
                "stop" => {
                    if let Some(c) = running {
                        let mode = if pick.is_multiple_of(2) {
                            StopMode::TurnEnd
                        } else {
                            StopMode::Now
                        };
                        effects.push((
                            stage_for(pick, Command::SessionStop),
                            Request::new(Intent::SessionStop {
                                session: c.child.clone(),
                                mode,
                            }),
                        ));
                    }
                }
                "spawn" => {
                    if let Ok(name) = ChildName::parse(&text(body, "name")) {
                        let kept = body.get("kept").and_then(Value::as_bool) == Some(true);
                        effects.push((
                            stage_for(pick, Command::MissionStart),
                            Request::new(Intent::MissionStart {
                                name,
                                grants: mission_grants(None),
                                kept,
                            }),
                        ));
                    }
                }
                "finish" => effects.push((
                    stage(pick),
                    Request::new(Intent::MissionFinish {
                        outcome: Outcome::Finished,
                    }),
                )),
                "timer" => effects.push((
                    stage(pick),
                    Request::new(Intent::TimerSet {
                        key: text(body, "key"),
                        due: body.get("due").and_then(Value::as_u64).unwrap_or(0),
                    }),
                )),
                "answer" => {
                    if let Some(id) = view.open_decisions.first() {
                        effects.push((stage(pick), answer(id, &text(body, "choice"))));
                    }
                }
                "ref" => effects.push((
                    stage(pick),
                    Request {
                        intent: Err(Unresolved {
                            command: Command::SessionPrompt,
                            path: "entry.body.missing".to_owned(),
                        }),
                        once: None,
                        notify: false,
                    },
                )),
                _ => {}
            },
            // A rule that answers what it was asked, with any choice: a refused
            // answer passes the Decision on.
            "decision.asked" => {
                if let Some(id) = view.open_decisions.first() {
                    let choices = ["it_happened", "it_did_not", "retry", "leave_unknown", "yes"];
                    let choice = choices
                        .get(usize::try_from(pick % 5).unwrap_or(0))
                        .copied()
                        .unwrap_or("yes");
                    effects.push((stage(pick / 7), answer(id, choice)));
                }
            }
            _ => {}
        }
        // The state records what the step saw, so a step from a stale view writes a
        // state the rows no longer imply.
        let names: Vec<String> = view
            .children
            .iter()
            .map(|c| format!("{}:{:?}", c.name, c.status))
            .collect();
        HandlerOutput {
            state: Some(json!({
                "last": entry.key,
                "seen_revision": view.revision,
                "children": names,
                "open": view.open_decisions.len(),
            })),
            effects,
            note: String::new(),
            handler: "sim".to_owned(),
        }
    }
}

fn answer(id: &DecisionId, choice: &str) -> Request {
    Request::new(Intent::DecisionAnswer {
        decision: id.clone(),
        choice: choice.to_owned(),
    })
}

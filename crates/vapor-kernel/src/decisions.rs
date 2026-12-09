//! The Decision, as far as the step needs it: asking, the conditional answer, passing
//! a stage, the deadline, and withdrawal when the asking mission ends.

use serde::{Deserialize, Serialize};

use crate::grants::GrantSet;
use crate::ids::{DecisionId, MissionId};
use crate::{Config, Rule};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Approval,
    Prompt,
    Question,
    Notice,
    Limit,
    Route,
    UncertainOutcome,
    Supervision,
    SelfChange,
    Grant,
    Move,
    Handoff,
    AgentRequest,
    DefinitionFork,
}

impl DecisionKind {
    /// Kinds that only the person answers: every other stage is skipped.
    #[must_use]
    pub fn person_only(self) -> bool {
        matches!(
            self,
            Self::Supervision
                | Self::SelfChange
                | Self::Grant
                | Self::Move
                | Self::Handoff
                | Self::AgentRequest
                | Self::DefinitionFork
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Rules,
    Program,
    Manager,
    Person,
    /// The deadline's default answer.
    Deadline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    /// Choosing it can do no harm the person did not already accept.
    pub safe: bool,
    /// Only the person stage may choose it.
    pub person: bool,
}

impl Choice {
    #[must_use]
    pub fn new(id: &str, safe: bool, person: bool) -> Self {
        Self {
            id: id.to_owned(),
            safe,
            person,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionState {
    Open,
    Answered,
    Expired,
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Asker {
    Mission(MissionId),
    /// `core/kernel`, asking on behalf of the mission it concerns.
    Kernel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub choice: String,
    pub stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: DecisionId,
    /// The mission whose handlers answer it (root for kernel supervision).
    pub mission: MissionId,
    /// The mission it concerns, which hears the answer and whose end withdraws it.
    pub concerns: MissionId,
    pub asked_by: Asker,
    pub kind: DecisionKind,
    /// What it is about, e.g. `mission/<id>#fx=1:3.0` or `session/<id>`.
    pub about: String,
    pub choices: Vec<Choice>,
    pub stages: Vec<Stage>,
    pub stage: Stage,
    pub state: DecisionState,
    pub answer: Option<Answer>,
    pub deadline: Option<u64>,
    pub on_deadline: Option<String>,
}

/// What a Decision asks, before it is a record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub kind: DecisionKind,
    pub about: String,
    pub choices: Vec<Choice>,
    pub stages: Vec<Stage>,
    pub deadline: Option<u64>,
    pub on_deadline: Option<String>,
}

impl Ask {
    /// The `uncertain_outcome` Decision for an effect whose result is unknown. For a
    /// command that is not repeat-safe, `it_did_not` and `retry` are the person's.
    #[must_use]
    pub fn uncertain_outcome(about: String, repeat_safe: bool, now: u64, config: &Config) -> Self {
        let person = !repeat_safe && config.on(Rule::PersonSaysItDidNot);
        Self {
            kind: DecisionKind::UncertainOutcome,
            about,
            choices: vec![
                Choice::new("it_happened", false, false),
                Choice::new("it_did_not", false, person),
                Choice::new("retry", false, person),
                Choice::new("leave_unknown", true, false),
            ],
            stages: vec![Stage::Rules, Stage::Program, Stage::Manager, Stage::Person],
            deadline: Some(now.saturating_add(7 * 24 * 3600)),
            on_deadline: Some("leave_unknown".to_owned()),
        }
    }

    /// A `supervision` Decision, which only the person answers.
    #[must_use]
    pub fn supervision(about: String, choices: &[(&str, bool)], default: &str, now: u64) -> Self {
        Self {
            kind: DecisionKind::Supervision,
            about,
            choices: choices
                .iter()
                .map(|(id, safe)| Choice::new(id, *safe, true))
                .collect(),
            stages: vec![Stage::Person],
            deadline: Some(now.saturating_add(24 * 3600)),
            on_deadline: Some(default.to_owned()),
        }
    }
}

impl Decision {
    /// A new open Decision at its first stage that the answering mission may enter.
    #[must_use]
    pub fn open(
        id: DecisionId,
        mission: MissionId,
        concerns: MissionId,
        asked_by: Asker,
        ask: Ask,
        grants: &GrantSet,
    ) -> Self {
        let stages: Vec<Stage> = if ask.kind.person_only() {
            vec![Stage::Person]
        } else {
            ask.stages.clone()
        };
        let stage = stages
            .iter()
            .copied()
            .find(|s| *s == Stage::Person || grants.decides(ask.kind))
            .unwrap_or(Stage::Person);
        Self {
            id,
            mission,
            concerns,
            asked_by,
            kind: ask.kind,
            about: ask.about,
            choices: ask.choices,
            stages,
            stage,
            state: DecisionState::Open,
            answer: None,
            deadline: ask.deadline,
            on_deadline: ask.on_deadline,
        }
    }

    /// Whether ending `mission` withdraws this Decision.
    #[must_use]
    pub fn withdrawn_by_end_of(&self, mission: &MissionId) -> bool {
        self.state == DecisionState::Open
            && (&self.mission == mission
                || &self.concerns == mission
                || self.asked_by == Asker::Mission(mission.clone()))
    }
}

/// Why an answer changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerRefused {
    /// Already answered, expired, or withdrawn.
    NotOpen(DecisionState),
    /// The Decision is at another stage.
    Stage,
    NotOffered,
    PersonOnly,
    /// The answering mission holds no `decide` grant for this kind.
    NoDecideGrant,
}

/// The conditional answer: it applies only while the Decision is open and at the
/// answering stage, with a choice that is offered and allowed for that stage.
/// `answering` is the grant set of the answering mission for a non-person stage.
pub fn check_answer(
    decision: &Decision,
    stage: Stage,
    choice: &str,
    answering: Option<&GrantSet>,
    config: &Config,
) -> Result<Answer, AnswerRefused> {
    if config.on(Rule::ConditionalAnswer) {
        if decision.state != DecisionState::Open {
            return Err(AnswerRefused::NotOpen(decision.state));
        }
        if stage != Stage::Deadline && decision.stage != stage {
            return Err(AnswerRefused::Stage);
        }
    }
    let offered = decision
        .choices
        .iter()
        .find(|c| c.id == choice)
        .ok_or(AnswerRefused::NotOffered)?;
    match stage {
        Stage::Person => {}
        Stage::Deadline => {
            if !offered.safe {
                return Err(AnswerRefused::NotOffered);
            }
        }
        Stage::Rules | Stage::Program | Stage::Manager => {
            if offered.person || decision.kind.person_only() {
                return Err(AnswerRefused::PersonOnly);
            }
            if config.on(Rule::DecideGrant) && !answering.is_some_and(|g| g.decides(decision.kind))
            {
                return Err(AnswerRefused::NoDecideGrant);
            }
        }
    }
    Ok(Answer {
        choice: choice.to_owned(),
        stage,
    })
}

/// A stage passes (no answer, an error, a timeout, an invalid choice): the Decision
/// moves to the next stage in its list, never backward.
pub fn pass(decision: &mut Decision) {
    if decision.state != DecisionState::Open {
        return;
    }
    let next = decision
        .stages
        .iter()
        .copied()
        .find(|s| *s > decision.stage)
        .unwrap_or(Stage::Person);
    decision.stage = next;
}

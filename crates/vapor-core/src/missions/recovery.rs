// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A decision is a record of a particular question. Nothing reads it as a grant.
//! The mission log remains the full record across edits and older decisions.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub key: String,
    pub brief: u64,
    pub folder: String,
    pub question: String,
    pub choices: Vec<String>,
    /// Don't assign an earlier answer to a later question with the same key.
    pub after: u64,
    pub reply: Option<Reply>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub seq: u64,
    pub text: String,
    pub dismissed: bool,
}

pub(super) fn reserved(key: &str) -> bool {
    [FAILING, GROUP, limit::LIMIT, limit::COUNT, stop::STOP_LIMIT].contains(&key)
        || key.starts_with(SESSION_FAILURE)
}

impl Decision {
    fn new(mission: &MissionRecord, key: &str, question: &str, choices: &[String]) -> Self {
        Self {
            key: key.to_owned(),
            brief: mission.brief_revision,
            folder: mission.folder.clone(),
            question: redact_secrets(question),
            choices: choices
                .iter()
                .map(|choice| redact_secrets(choice))
                .collect(),
            after: mission.last_line,
            reply: None,
        }
    }

    /// Import only a matching receipt. A historical answer cannot satisfy a
    /// program-owned question or change any live state beyond this memory.
    pub fn restore(
        mission: &MissionRecord,
        key: &str,
        question: &str,
        choices: &[String],
        answer: &Entry,
    ) -> Option<Self> {
        if reserved(key) {
            return None;
        }
        let mut decision = Self::new(mission, key, question, choices);
        decision.after = 0;
        decision.reply = Some(decision.reply(answer)?);
        Some(decision)
    }

    pub fn applies(&self, mission: &MissionRecord) -> bool {
        self.brief == mission.brief_revision && self.folder == mission.folder
    }

    // [missions.turn] Only the store joins a resolution to the manager question
    // that produced it. Never infer a reply from the text of a log entry.
    fn reply(&self, entry: &Entry) -> Option<Reply> {
        if entry.author != Author::Person
            || entry.kind != EntryKind::Answer
            || entry.session.is_some()
            || entry.seq <= self.after
        {
            return None;
        }
        let key: serde_json::Value = serde_json::from_str(entry.key.as_deref()?).ok()?;
        let (answer, dismissed) = match key.as_array().map(Vec::as_slice) {
            Some([key, choice]) if key.as_str()? == self.key => {
                let choice = choice.as_str()?;
                let text = redact_secrets(choice);
                if !self.choices.contains(&text) {
                    return None;
                }
                (choice, false)
            }
            Some([key, middle, reply]) if key.as_str()? == self.key && middle.is_null() => {
                (reply.as_str()?, false)
            }
            None if key.get("dismissed")?.as_str()? == self.key => (NO_ANSWER, true),
            _ => return None,
        };
        let body = entry.text.strip_suffix(answer)?;
        let body = if dismissed {
            body
        } else {
            body.strip_suffix(ANSWER)?
        };
        let asked = body.strip_suffix("\n\n")?;
        if redact_secrets(asked) != self.question {
            return None;
        }
        Some(Reply {
            seq: entry.seq,
            text: redact_secrets(answer),
            dismissed,
        })
    }
}

impl Work<'_> {
    // [missions.turn]
    pub(super) fn remember_decisions(&mut self) {
        let mission = self.view.mission;
        let manager = &mut self.step.manager;
        for decision in &mut manager.decisions {
            if decision.reply.is_none() {
                decision.reply = self.view.new_entries().find_map(|e| decision.reply(e));
            }
        }
        manager.decisions.retain(|decision| {
            if decision.reply.is_none() && !decision.applies(mission) {
                self.step.withdraw.push(decision.key.clone());
                return false;
            }
            mission.status != Status::Archived || decision.reply.is_some()
        });
    }

    /// Suppress an exact repeat only within the same scope. A changed operation
    /// needs a new question. A reused key replaces only the open question.
    pub(super) fn repeat_question(
        &mut self,
        key: &str,
        question: &str,
        choices: &[String],
    ) -> bool {
        let mission = self.view.mission;
        let decisions = &mut self.step.manager.decisions;
        if let Some(old) = decisions
            .iter()
            .rev()
            .find(|old| old.applies(mission) && old.question == question && old.choices == choices)
        {
            let reason = match &old.reply {
                Some(reply) => format!("See the person's response at log entry {}.", reply.seq),
                None => "The question is open.".into(),
            };
            self.line(
                Author::Vapor,
                EntryKind::Note,
                format!("Skipped a repeat question. {reason}"),
                None,
            );
            return true;
        }
        decisions.retain(|old| old.key != key || old.reply.is_some());
        decisions.push(Decision::new(mission, key, question, choices));
        if decisions.len() > REMEMBERED {
            decisions.remove(0);
        }
        false
    }

    // [missions.recover] Older managers stopped at a question after a failed
    // session. Retire it once, including across restarts in the retry window.
    pub(super) fn retire_failure_questions(&mut self) {
        let manager = &mut self.step.manager;
        for worker in &mut manager.workers {
            if worker.failed >= WORKER_FAILURES && worker.failure.is_none() {
                worker.failure = Some("See the mission log for the last failure.".into());
                self.step
                    .withdraw
                    .push(format!("{SESSION_FAILURE}{}", worker.name));
            }
        }
        let chat = &mut manager.chat;
        if chat.tries >= CHAT_FAILURES && chat.failure.is_none() {
            chat.failure = Some("See the mission log for the last failure.".into());
            self.step.withdraw.push(format!("{SESSION_FAILURE}chat"));
            if chat.opening.is_none() && chat.dealt && self.step.status != Status::Archived {
                self.open_chat();
            }
        }
    }
}

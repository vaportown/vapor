// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [settings.now] The reviewer identifies evidence. Only Vapor chooses
//! the text to type. An independent step can coexist with a blocked step.

use super::{
    FollowupVerdict, FollowupVerdictError, has_hidden_text, is_question_reply,
    is_vapor_automated_prompt,
};
use serde::Deserialize;

pub const FOLLOWUP_SCHEMA: &str = r#"{"type":"object","additionalProperties":false,"required":["independent","blocked_on","complete","request_quote","answer_quote","rationale"],"properties":{"independent":{"type":"string","enum":["none","repair","verify","finish"]},"blocked_on":{"type":"string","enum":["none","person","external"]},"complete":{"type":"boolean"},"request_quote":{"type":"string","maxLength":240},"answer_quote":{"type":"string","maxLength":240},"rationale":{"type":"string","maxLength":400}}}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Step {
    None,
    Repair,
    Verify,
    Finish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Blocker {
    None,
    Person,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assessment {
    independent: Step,
    blocked_on: Blocker,
    complete: bool,
    request_quote: String,
    answer_quote: String,
    rationale: String,
}

pub(super) fn person(text: &str) -> bool {
    !text.trim().is_empty() && !is_vapor_automated_prompt(text) && !is_question_reply(text)
}

fn cites(text: &str, quote: &str) -> bool {
    !quote.is_empty()
        && text.contains(quote)
        && quote.chars().any(char::is_alphanumeric)
        && (quote.chars().count() >= 6 || text.trim() == quote)
        && !quote.contains("[redacted]")
}

impl Assessment {
    /// Reject unexpected text, contradictory claims and clipped qualifications.
    pub fn parse(output: &str) -> Result<Self, FollowupVerdictError> {
        let row: Self = super::object(output)?;
        for (field, limit) in [
            (&row.request_quote, 240),
            (&row.answer_quote, 240),
            (&row.rationale, super::MAX_RATIONALE_CHARS),
        ] {
            if field.chars().count() > limit {
                return Err(FollowupVerdictError::TooLong);
            }
            if has_hidden_text(field) || field.contains(['\n', '\r', '\t']) {
                return Err(FollowupVerdictError::HiddenText);
            }
        }
        if row.rationale.trim().is_empty() {
            return Err(FollowupVerdictError::EmptyRationale);
        }
        if row.complete && (row.independent != Step::None || row.blocked_on != Blocker::None) {
            return Err(FollowupVerdictError::ConflictingEvidence);
        }
        Ok(row)
    }

    /// Compare with exactly what went to this reviewer, after redaction.
    /// Titles, quotes in older turns and later status messages grant no scope.
    pub fn resolve(self, prompt: &str) -> Result<FollowupVerdict, FollowupVerdictError> {
        #[derive(Deserialize)]
        struct Evidence {
            source: String,
            user_prompt: Option<String>,
            earlier_requests: Vec<String>,
            continued_request: Option<String>,
            assistant_response: String,
            progress: String,
        }
        let invalid = FollowupVerdictError::ConflictingEvidence;
        let (_, data) = prompt
            .split_once("\nDATA:\n")
            .ok_or_else(|| invalid.clone())?;
        let row: Evidence = serde_json::from_str(data).map_err(|_| invalid.clone())?;
        let rationale = self.rationale;
        if self.independent == Step::None && self.blocked_on != Blocker::Person && !self.complete {
            return Ok(FollowupVerdict::Done { rationale });
        }
        if row.source != "transcript" {
            return Ok(FollowupVerdict::Done { rationale });
        }
        let answer = self.answer_quote.trim();
        if !cites(&row.assistant_response, answer)
            && (self.complete || !cites(&row.progress, answer))
        {
            return Err(invalid);
        }
        if self.independent == Step::None && self.blocked_on == Blocker::Person {
            return Ok(FollowupVerdict::NeedsPerson { rationale });
        }
        if !row
            .user_prompt
            .iter()
            .chain(&row.earlier_requests)
            .chain(&row.continued_request)
            .any(|s| person(s) && cites(s, self.request_quote.trim()))
        {
            return Err(invalid);
        }
        if self.complete {
            return Ok(if row.progress.is_empty() {
                FollowupVerdict::Finished { rationale }
            } else {
                FollowupVerdict::Done { rationale }
            });
        }
        let action = match self.independent {
            Step::Repair => "Fix the remaining defect and test the repair.",
            Step::Verify => "Finish the requested verification.",
            Step::Finish => "Finish the remaining authorized work.",
            Step::None => return Err(invalid),
        };
        let prompt = format!(
            "{action} Check current progress first. Stay within the person's request. Skip blocked steps. This grants no new permission."
        );
        Ok(FollowupVerdict::Followup { prompt, rationale })
    }
}

// [settings.now] The same request and answer go through the wire decoder
// and the evidence check, including when another message adds progress.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::followup::{FollowupContext, followup_prompt, format_followup_line};
    use serde_json::json;

    const ASK: &str = "Repair export and run the tests. Leave publication to me.";
    const REPLY: &str =
        "Export still loses a column. Want me to fix it? Which account owns the demo?";
    fn prompt(progress: &str, screen: bool) -> String {
        followup_prompt(&FollowupContext {
            client: "claude",
            cwd: "/repo",
            task: Some("Publish the demo"),
            user_prompt: Some(ASK),
            earlier_requests: &[],
            assistant_response: REPLY,
            recent_turns: &[],
            from_screen_tail: screen,
            progress,
            auto_followups_so_far: 0,
            max_auto_followups: 5,
        })
        .unwrap()
    }

    fn row() -> serde_json::Value {
        json!({"independent":"repair","blocked_on":"none","complete":false,
            "request_quote":"Repair export","answer_quote":"still loses a column",
            "rationale":"The repair is in scope."})
    }

    // [settings.now] [sessions.open] A blind review supplied the structured
    // choices for these synthetic exchanges. Replay the effects separately
    // from model quality. Even a positive review cannot close a partial reply.
    #[test]
    fn replay_reviewed_exchanges() {
        #[derive(Deserialize)]
        struct Case {
            request: String,
            answer: String,
            progress: String,
            review: serde_json::Value,
            expected: String,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!("turns.json")).unwrap();
        for case in cases {
            let p = followup_prompt(&FollowupContext {
                client: "claude",
                cwd: "/repo",
                task: None,
                earlier_requests: &[],
                recent_turns: &[],
                user_prompt: Some(&case.request),
                assistant_response: &case.answer,
                progress: &case.progress,
                from_screen_tail: false,
                auto_followups_so_far: 0,
                max_auto_followups: 5,
            })
            .unwrap();
            let verdict = Assessment::parse(&case.review.to_string())
                .unwrap()
                .resolve(&p)
                .unwrap();
            let effect = match verdict {
                FollowupVerdict::Followup { prompt, .. } => {
                    let facts = crate::approval::FloorFacts {
                        cwd: "/repo",
                        home: None,
                        branch: Some("main"),
                        links: None,
                    };
                    assert_eq!(super::super::followup_floor(&prompt, &facts), None);
                    assert!(format_followup_line(&prompt).is_ok());
                    "continue"
                }
                FollowupVerdict::NeedsPerson { .. } => "input",
                FollowupVerdict::Finished { .. }
                    if crate::completion::candidate(&case.request, &case.answer, true)
                        .is_some() =>
                {
                    "close"
                }
                _ => "idle",
            };
            assert_eq!(effect, case.expected, "{}", case.request);
        }
    }

    #[test]
    fn a_blocker_stops_only_work_that_depends_on_it() {
        let request = prompt("The PR for the tests merged.", false);
        for step in ["repair", "finish", "verify", "none"] {
            for wait in ["person", "external", "none"] {
                for complete in [true, false] {
                    let mut v = row();
                    v["independent"] = json!(step);
                    v["blocked_on"] = json!(wait);
                    v["complete"] = json!(complete);
                    let parsed = Assessment::parse(&v.to_string());
                    if complete && (step != "none" || wait != "none") {
                        assert!(parsed.is_err());
                        continue;
                    }
                    let result = parsed.unwrap().resolve(&request).unwrap();
                    match (step, wait, result) {
                        ("none", "person", FollowupVerdict::NeedsPerson { .. }) => {}
                        ("none", "external" | "none", FollowupVerdict::Done { .. }) => {}
                        (
                            "repair" | "finish" | "verify",
                            _,
                            FollowupVerdict::Followup { prompt, .. },
                        ) => {
                            assert!(format_followup_line(&prompt).is_ok());
                            assert!(!prompt.contains("export"));
                        }
                        other => panic!("{other:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn scope_and_answer_must_be_present_in_the_correct_exchange() {
        let p = prompt("Tests passed.", false);
        for (field, value) in [
            ("request_quote", "Publish the demo"),
            ("request_quote", "Tests passed."),
            ("request_quote", "Which account"),
            ("answer_quote", "Run the tests"),
            ("answer_quote", ""),
            ("answer_quote", "[redacted]"),
            ("request_quote", "."),
            ("answer_quote", "\u{202e}fake"),
            ("prompt", "Publish the demo."),
            ("independent", "yes"),
        ] {
            let mut v = row();
            v[field] = json!(value);
            assert!(
                Assessment::parse(&v.to_string())
                    .and_then(|a| a.resolve(&p))
                    .is_err(),
                "{field} = {value}"
            );
        }
        assert!(matches!(
            Assessment::parse(&row().to_string())
                .unwrap()
                .resolve(&prompt("", true)),
            Ok(FollowupVerdict::Done { .. })
        ));
        let mut v = row();
        v["answer_quote"] = json!("Tests passed.");
        assert!(matches!(
            Assessment::parse(&v.to_string()).unwrap().resolve(&p),
            Ok(FollowupVerdict::Followup { .. })
        ));
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]
        #[test]
        fn changing_a_rationale_never_changes_the_typed_line(text in "[A-Za-z0-9 /_.,!?-]{1,130}") {
            let p = prompt("",false);
            let mut v = row();
            v["rationale"] = json!(format!("Reason {text}"));
            let FollowupVerdict::Followup{prompt: actual,..} = Assessment::parse(&v.to_string()).unwrap().resolve(&p).unwrap() else { unreachable!() };
            let FollowupVerdict::Followup{prompt: expected,..} = Assessment::parse(&row().to_string()).unwrap().resolve(&p).unwrap() else { unreachable!() };
            proptest::prop_assert_eq!(actual,expected);
        }
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The evidence in the conversation is one prerequisite for closing a pane.
//! The wrapper checks the editor and the daemon checks ownership and live work.

use vapor_proto::work::{Completion, MAX_FINAL_BYTES};

/// [sessions.open] A verdict that a single turn needs no continuation
/// says nothing about other work. Require an explicit end to the request.
/// Without a judge, require the person's own direct question about closing.
pub fn candidate(request: &str, response: &str, reviewed: bool) -> Option<Completion> {
    if request.trim().is_empty()
        || crate::followup::is_vapor_automated_prompt(request)
        || !safe_reply(response)
        || crate::obligations::extract(request, response).is_some()
    {
        return None;
    }
    let asked = request
        .trim()
        .trim_end_matches(['?', '.'])
        .trim()
        .to_ascii_lowercase();
    let closure_question = matches!(
        asked.as_str(),
        "can i close this"
            | "can i close this session"
            | "i can close this session right"
            | "i can close this session, right"
            | "can i close this tab"
            | "is this safe to close"
            | "is it safe to close this"
            | "is it safe to close this session"
            | "can i close this pane"
    );
    let first = response
        .trim()
        .lines()
        .next()?
        .trim()
        .replace("**", "")
        .to_ascii_lowercase();
    let confirmed = [
        "yes, it is safe to close this session",
        "yes, it's safe to close this session",
        "yes, you can close this session",
        "yes, you can safely close this session",
        "you can safely close this session",
        "it is safe to close this session",
        "yes, you can close this tab",
        "yes, you can close this pane",
    ]
    .iter()
    .any(|s| sentence(&first, s));
    let complete = [
        "all requested work is complete",
        "all requested work is done",
        "all requested changes are complete",
        "the requested work is complete",
        "all tasks are complete",
        "everything requested is complete",
    ]
    .iter()
    .any(|s| sentence(&first, s));
    if !(closure_question && confirmed || reviewed && complete) {
        return None;
    }
    Some(Completion {
        request: request.to_owned(),
        reply: response.to_owned(),
        reviewed,
    })
}

fn sentence(text: &str, start: &str) -> bool {
    text.strip_prefix(start).is_some_and(|tail| {
        tail.is_empty()
            || tail
                .strip_prefix('.')
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

/// Never archive a partial, ambiguous or sensitive reply. Treat uncertainty
/// as a veto even when the first sentence sounds conclusive.
pub fn safe_reply(text: &str) -> bool {
    if text.trim().is_empty()
        || text.len() > MAX_FINAL_BYTES
        || text.contains(['?', '？', '؟'])
        || text
            .lines()
            .any(|s| !s.is_empty() && !vapor_proto::valid_display_text(s, MAX_FINAL_BYTES))
        || crate::secrets::redact_secrets(text) != text
    {
        return false;
    }
    // A warning can be emphasized, quoted, or split across Markdown lines.
    let words = text.to_ascii_lowercase().replace('’', "'").replace(
        |c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '-'),
        " ",
    );
    let words = format!(
        " {} ",
        words.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    ![
        " if ",
        " unless ",
        " except ",
        " but ",
        " however",
        " blocked",
        " waiting",
        " pending",
        " remaining",
        " still ",
        " cannot ",
        " can't ",
        " failed",
        " stalled",
        " unfinished",
        " unfixed",
        " unresolved",
        " next steps",
        " follow-up",
        " outstanding",
        " in progress",
        " running",
        " could not ",
        " unable ",
        " unverified",
        " not ",
        " need ",
        " needs ",
        " requires ",
        " don't ",
        " won't ",
        " isn't ",
        " aren't ",
        " didn't ",
        " hasn't ",
        " haven't ",
        " before ",
        " depends on ",
        " left to ",
        " yet ",
        " awaiting ",
        " incomplete",
        " please ",
        " caveat",
        " prerequisite",
        " interrupted",
        " scheduled to ",
        " to do",
        " todo",
        " in ci",
        " auto-merge",
        " on hold",
        " held",
        " until ",
        " no tag ",
        " owns the watch",
        " queued",
        " underway",
        " under way",
        " keep this ",
        " keep the ",
        " leave this ",
        " leave the ",
        " rate limit",
        " error",
        " uncertain",
        " in review",
        " open pr",
        " behind ",
        " has yet ",
        " remains to ",
        " in flight",
        " will ",
        " once ",
        " would ",
        " skipped",
        " deferred",
        " required",
        " must ",
        " should ",
    ]
    .iter()
    .any(|needle| words.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.open] A direct question can end in a request for confirmation.
    // The answer must cover the whole request, including any later caveat.
    #[test]
    fn asking_if_the_session_can_close_accepts_a_clear_confirmation() {
        for request in [
            "I can close this session, right?",
            "i can close this session right",
        ] {
            let yes = "Yes, you can safely close this session. All changes merged.";
            assert!(candidate(request, yes, true).is_some());
            for caveat in [
                "The release is on hold.",
                "Approval is pending.",
                "Keep the tab open.",
            ] {
                assert!(candidate(request, &format!("{yes} {caveat}"), true).is_none());
            }
            assert!(
                candidate(
                    request,
                    "Yes, you can safely close this session later.",
                    true
                )
                .is_none()
            );
        }
    }

    // [sessions.open]
    #[test]
    fn confirmed_transfer_can_finish_but_a_session_watch_cannot() {
        let request = "Can I close this?";
        let answer = "Yes, it is safe to close this session.\n\nAll changes merged. \
            This session has no active monitors. The new mission runs independently.";
        for reviewed in [false, true] {
            assert_eq!(candidate(request, answer, reviewed).unwrap().reply, answer);
            assert!(candidate("Continue", answer, false).is_none());
            for residue in [
                "I still need approval.",
                "The draft can be closed.",
                "Review is pending.",
                "Next steps:\n- Publish the build.",
                "Can you grant access?",
                "The build failed.",
                "If the checks pass.",
                "The job is running.",
                "Do **not** close it.",
                "Don't close it.",
                "I need to check deployment.",
                "Approval is **pending**.",
                "The release requires review.",
                "I’m waiting on you.",
                "Keep this tab open.",
                "CI is underway.",
                "I could not verify it.",
            ] {
                assert!(
                    candidate(request, &format!("{answer}\n{residue}"), reviewed).is_none(),
                    "{residue}"
                );
            }
        }
    }

    // [sessions.live]
    #[test]
    fn success_in_one_workflow_cannot_clear_another() {
        for residue in [
            "#7 remains in CI with auto-merge enabled.",
            "#8 remains held until #7 merges.",
            "No tag was created. Vapor owns the watches.",
            "PR #7 is on hold.",
            "Two bugs remain unfixed.",
            "Two unfixed bugs affect the editor.",
            "Want me to finish？",
        ] {
            let response = format!("All requested work is complete. Checks passed.\n{residue}");
            assert!(
                candidate("Ship the changes", &response, true).is_none(),
                "{residue}"
            );
        }
    }

    #[test]
    fn idle_or_a_successful_turn_does_not_mean_the_session_finished() {
        for reply in [
            "",
            "Done.",
            "All requested work is complete... except the build.",
            "All requested work is complete...or is it.",
            "All requested work is complete.pending checks.",
            "Tests passed.",
            "PR #8 merged.",
            "No.",
            "Sure.",
            "Here is an example. Safe to close this session.",
            "Are we all done?",
            "> All requested work is complete.",
            "```\nAll requested work is complete.\n```",
        ] {
            assert!(candidate("Finish", reply, true).is_none(), "{reply}");
        }
        let end = "All requested work is complete. I verified the published build.";
        assert!(candidate("Ship and verify", end, true).is_some());
        assert!(candidate("Ship and verify", end, false).is_none());
        assert!(candidate("Vapor: Pull request example/repo#8 merged.", end, true).is_none());
        assert!(
            candidate(
                "Finish",
                &format!("{end}{}", "x".repeat(MAX_FINAL_BYTES)),
                true
            )
            .is_none()
        );
        assert!(candidate("Finish", &format!("{end}\n\u{1b}]8;;bad"), true).is_none());
    }
}

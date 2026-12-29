// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Local, review-only suggestions from a settled answer. No authority follows from prose.

use crate::secrets::redact_secrets;
use vapor_proto::{
    views::valid_text,
    work::{Answer, Followup},
};

pub const MAX_ITEMS: usize = 6;
const MAX_BYTES: usize = 512;

/// Keep untrusted reply text out of the prompt and command paths. Recheck
/// this contract at the local API before publishing to Work.
pub fn valid(answer: &Answer) -> bool {
    let clean = |s: &str| s.trim() == s && valid_text(s, MAX_BYTES) && redact_secrets(s) == s;
    (1..=MAX_ITEMS).contains(&answer.items.len())
        && answer
            .items
            .iter()
            .all(|item| clean(&item.action) && item.wait.as_deref().is_none_or(clean))
}

fn bullet(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() < line.len() {
        rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))
    } else {
        ["- ", "* ", "+ ", "• "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
    }
}

// Keep link labels, not their destinations. Commands in inline code aren't
// instructions to the reader. Preserve short names and identifiers.
fn display(line: &str) -> String {
    let mut prose = String::new();
    for (i, part) in line.split('`').enumerate() {
        if i % 2 == 1 && part.contains(char::is_whitespace) {
            prose.push_str("[command]");
        } else {
            prose.push_str(part);
        }
    }
    let mut rest = prose.as_str();
    let mut clean = String::new();
    while let Some((before, after)) = rest.split_once("](") {
        let Some((_, tail)) = after.split_once(')') else {
            break;
        };
        clean.push_str(before);
        clean.push(']');
        rest = tail;
    }
    clean.push_str(rest);
    clean.replace("**", "").replace("__", "")
}

fn section(s: &str) -> bool {
    matches!(
        s,
        "remaining"
            | "remaining work"
            | "remaining items"
            | "remaining tasks"
            | "next"
            | "open items"
            | "next step"
            | "next steps"
            | "follow-up"
            | "follow-ups"
            | "followups"
            | "follow-up items"
            | "outstanding"
            | "outstanding work"
            | "still to do"
            | "todo"
            | "to do"
            | "what remains"
            | "what's left"
            | "blockers"
    ) || s.ends_with(" and remaining items")
}

fn candidate(text: &str, listed: bool) -> Option<Followup> {
    let unchecked = text.starts_with("[ ] ");
    let text = text.strip_prefix("[ ] ").unwrap_or(text).trim();
    let lower = text.to_ascii_lowercase();
    if text.is_empty()
        || text.ends_with('?')
        || [
            "[x]",
            "no ",
            "nothing ",
            "none",
            "all done",
            "already ",
            "optional",
            "if ",
            "example",
            "do not ",
            "don't ",
            "you could ",
            "you can ",
            "i can ",
            "consider ",
            "vapor:",
            "completed ",
            "finished ",
            "removed ",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
        || [
            " cannot ",
            " can’t ",
            " can't ",
            " not ",
            " if you ",
            " optional",
            " no longer ",
            " was blocked ",
            " were blocked ",
            " was waiting ",
            " have been completed",
            " can skip ",
        ]
        .iter()
        .any(|p| lower.contains(p))
    {
        return None;
    }

    let explicit = [
        "still need",
        "remains to ",
        "remains open",
        "is pending",
        "ready to run ",
        "remains blocked",
        "left to do",
        "needs to be ",
        "can be closed",
        "can be removed",
        "can be deleted",
        "needs approval",
        "needs access",
        "need permission",
        "blocked on ",
        "blocked by ",
        "waiting for ",
        "waiting on ",
        "requires approval",
        "i'll ",
        "i’ll ",
        "i will ",
    ]
    .iter()
    .any(|p| lower.contains(p));
    // A mixed checklist may include already completed steps. Require an
    // action verb, an unchecked box, or an explicit unresolved statement.
    let verb = lower.split_whitespace().next().unwrap_or("");
    const ACTIONS: &str = "add apply approve build change check clean close complete confirm create \
        delete deploy enable finish fix get grant install investigate land merge migrate move obtain \
        open publish push release remove rename replay request rerun resolve restart retry review run \
        send set ship test update validate verify wait write";
    let actionable = listed && ACTIONS.split_ascii_whitespace().any(|word| verb == word);
    if !(explicit || unchecked || actionable) {
        return None;
    }
    let mut action = text;
    let mut wait = None;
    for prefix in ["blocked on ", "blocked by ", "waiting for ", "waiting on "] {
        if lower.starts_with(prefix) {
            wait = Some(text[prefix.len()..].trim());
            break;
        }
    }
    if wait.is_none() {
        let position = [
            " once ",
            " after ",
            " until ",
            " when ",
            " blocked on ",
            " blocked by ",
        ]
        .iter()
        .filter_map(|term| lower.find(term))
        .min();
        if let Some(i) = position {
            action = text[..i].trim();
            wait = Some(text[i..].trim());
        } else if [
            "needs approval",
            "needs access",
            "need permission",
            "requires approval",
        ]
        .iter()
        .any(|term| lower.contains(term))
        {
            wait = Some(text);
        }
    }
    if action.contains("[redacted]") {
        return None;
    }
    let item = Followup {
        action: action.into(),
        wait: wait.map(str::to_owned),
    };
    (valid_text(&item.action, MAX_BYTES)
        && item
            .wait
            .as_deref()
            .is_none_or(|s| valid_text(s, MAX_BYTES)))
    .then_some(item)
}

/// [work.request] Read only the settled answer, never tool output or the
/// person's prompt. An empty request cannot anchor a suggestion. Prefer a
/// missed suggestion to a fragment of a private value or unfinished list.
pub fn extract(request: &str, response: &str) -> Option<Answer> {
    if request.trim().is_empty()
        || crate::followup::is_vapor_automated_prompt(request)
        || response.len() > 1024 * 1024
    {
        return None;
    }
    let mut items = Vec::new();
    let mut fence = None;
    let mut in_list = false;
    // Redact the whole answer before splitting lines. A private identifier
    // inside a condition must not make the action appear unconditional.
    let safe = redact_secrets(response);
    let mut lines = safe.lines().peekable();
    while let Some(raw) = lines.next() {
        let trimmed = raw.trim();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if let Some(marker) = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m)) {
            fence = Some(marker);
            continue;
        }
        if trimmed.is_empty()
            || trimmed.starts_with(['>', '|', '"', '“', '`'])
            || raw.starts_with("    ")
            || raw.starts_with('\t')
            || !valid_text(trimmed, 4096)
        {
            continue;
        }
        let entry = bullet(trimmed);
        let mut line = entry.unwrap_or(trimmed).trim().to_owned();
        // Markdown wraps a bullet with indentation. Never drop the wrapped
        // condition and present a partial action as ready.
        if entry.is_some() {
            while let Some(next) = lines.next_if(|s| {
                s.starts_with("  ")
                    && !s.trim().is_empty()
                    && bullet(s.trim()).is_none()
                    && !s.trim().starts_with(['>', '`', '~', '|'])
            }) {
                if line.len() <= 4096 {
                    line.push(' ');
                    line.push_str(next.trim());
                }
            }
            if !valid_text(&line, 4096) {
                continue;
            }
        }
        let line = display(&line);
        let text = line
            .trim_start_matches('#')
            .strip_prefix(' ')
            .unwrap_or(&line)
            .trim();
        let (label, tail) = text.split_once(':').unwrap_or((text, ""));
        let heading = section(&label.trim().to_ascii_lowercase());
        if heading {
            in_list = true;
        } else if entry.is_none() {
            in_list = false;
        }
        let body = if heading { tail.trim() } else { text };
        if let Some(item) = candidate(body, in_list)
            && !items.contains(&item)
        {
            items.push(item);
            if items.len() == MAX_ITEMS {
                break;
            }
        }
    }
    let answer = Answer { items };
    valid(&answer).then_some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // [work.request]
    #[test]
    fn separates_a_ready_cleanup_from_a_conditional_change_after_a_success() {
        let reply = "Tests passed. PR #21 merged.\n\n**Remaining work**\n\
            1. **Superseded draft** PR #20 can be closed.\n\
            2. **Repository move** is ready to run once both grants are approved.";
        let answer = extract("Finish the migration", reply).unwrap();
        assert_eq!(answer.items.len(), 2);
        assert!(answer.items[0].action.contains("#20"));
        assert_eq!(answer.items[0].wait, None);
        assert_eq!(
            answer.items[1].wait.as_deref(),
            Some("once both grants are approved.")
        );
        assert!(!answer.items[1].action.contains("grants"));
        assert_eq!(
            extract("Finish the migration", "Thanks. PR #21 merged."),
            None
        );
    }

    #[test]
    fn mixed_cleanup_drops_finished_items_and_keeps_the_gate_on_the_second_action() {
        let reply = "### Cleanup and remaining items\n\
        - Removed the scratch directory.\n\
        - Superseded draft [#41](https://example.test/project/pull/41) can be closed.\n\
        - **Project move**: the preparation change merged. Ready to run `example move new-project` \
          and open related changes once the two grants allow the new name.";
        let answer = extract("Finish the cleanup", reply).unwrap();
        assert_eq!(answer.items.len(), 2);
        assert!(answer.items[0].action.contains("#41"));
        assert!(!answer.items[0].action.contains("https"));
        assert!(!answer.items[1].action.contains("example move"));
        assert_eq!(
            answer.items[1].wait.as_deref(),
            Some("once the two grants allow the new name.")
        );
    }

    #[test]
    fn a_private_reference_does_not_hide_the_prerequisite() {
        let reply = "Project move is ready to run `example move` once both grants \
                     (policy A and `project_6LR4vNp834X7TP2tvKJ6514U`) allow the destination.";
        let answer = extract("Finish", reply).unwrap();
        let blocker = answer.items[0].wait.as_deref().unwrap();
        assert!(blocker.starts_with("once both grants"));
        assert!(blocker.contains("allow the destination"));
        assert!(!blocker.contains("6LR4v"));
    }

    #[test]
    fn a_wrapped_list_keeps_the_prerequisite_with_its_action() {
        let reply = "## Next steps\n\
            - Verify the new endpoint\n  once the deployment finishes.\n\
            - [ ] Close the old ticket.\n\
            - [x] Verify the build.\n\
            - [ ] Do not publish.\n\
            - Optional cleanup can be removed.\n\
            - `echo 'this can be removed'`";
        let answer = extract("Finish", reply).unwrap();
        assert_eq!(answer.items.len(), 2);
        assert_eq!(answer.items[0].action, "Verify the new endpoint");
        assert_eq!(
            answer.items[0].wait.as_deref(),
            Some("once the deployment finishes.")
        );
        assert_eq!(answer.items[1].action, "Close the old ticket.");
    }

    #[test]
    fn avoids_automated_requests_and_resolved_steps() {
        let next = "Next steps:\n- Merge the preview.";
        assert_eq!(
            extract("Vapor: Pull request example/library#9 merged.", next),
            None
        );
        assert_eq!(
            extract(
                "Finish",
                "The release was blocked on review, but it shipped."
            ),
            None
        );
        assert_eq!(
            extract("Finish", "Example:\n> The draft can be closed."),
            None
        );
        assert_eq!(
            extract("Finish", "Next steps:\n- \u{202e}Publish the docs."),
            None
        );
    }

    #[test]
    fn detects_explicit_work_outside_a_list_and_deduplicates() {
        let line = "The old preview still needs to be removed.";
        let answer = extract(
            "Clean up",
            &format!("{line}\n{line}\nBlocked on reviewer access."),
        )
        .unwrap();
        assert_eq!(answer.items.len(), 2);
        assert_eq!(answer.items[0].action, line);
        assert_eq!(answer.items[1].wait.as_deref(), Some("reviewer access."));
    }

    #[test]
    fn ignores_examples_suggestions_complete_work_and_untrusted_inputs() {
        let reply = "Next steps:\n> - Delete the database.\n```sh\n- Deploy it\n```\n\
            - [x] Close PR #8\n- All done.\n- Optional: publish a release.\n\
            - No remaining work.\n- If you want, I can push.\n- No follow-up is required.\n\
            - Do not push.\n- Run with password=snow-example-89\n- Run \u{1b}[0ma command.\n\
            - The site cannot be closed.\n- Already merged.\n- The deploy is complete.";
        assert_eq!(extract("test", reply), None);
        assert_eq!(extract(" ", "Next step: publish a release"), None);
        assert_eq!(
            extract(
                "test",
                "No other changes are needed. Everything can be closed out."
            ),
            None
        );
    }

    #[test]
    fn bounds_distinct_items_and_keeps_multibyte_boundaries() {
        let list = (0..50)
            .map(|n| format!("- Publish preview {n} 🐚.\n"))
            .collect::<String>();
        let items = extract("test", &format!("Next steps:\n{list}"))
            .unwrap()
            .items;
        assert_eq!(items.len(), 6);
    }

    proptest! {
        #[test]
        fn always_produces_bounded_display_text(text in ".{0,600}") {
            if let Some(answer) = extract("test", &format!("Next step: {text}")) {
                prop_assert!(!answer.items.is_empty() && answer.items.len() <= 6);
                for item in answer.items {
                    prop_assert!(crate::work::start("test", "Review", &item.action).is_ok());
                }
            }
        }
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Decide which request and answer can survive a switch or a second refusal.

use super::{
    CONTINUE_PROMPT, CompletedTurn, FailureKind, FailureReader, HandoffBundle, PendingHandoff,
    QueuedPrompt, Submission, claude, now_secs, stage, typed_input, unix_ms,
};

/// What is typed into a client that has opened the same conversation. It finds the request
/// there. It only has to hear that the turn was cut off, and which background work ended with
/// the previous client. A session that had finished gets nothing.
pub(super) fn go_on(bundle: &HandoffBundle) -> Option<String> {
    let finished = stage::is_recap_prompt(&bundle.continuation_prompt);
    let start = if finished { "Vapor:" } else { CONTINUE_PROMPT };
    let note = bundle.background_note.as_deref().unwrap_or_default();
    let first = note.split_inclusive(". ").next().unwrap_or_default();
    [note, first]
        .into_iter()
        .filter(|note| !note.is_empty())
        .map(|note| format!("{start} {}", note.trim_end()))
        .find(|line| line.len() <= typed_input::MAX_CANONICAL_TEXT_BYTES)
        .or_else(|| (!finished).then(|| start.to_owned()))
}

/// The messages that waited in the previous client, to be typed one after the other. The
/// person's stay in their words. Typed text counts as the person's, so the words of a job or
/// another agent say that they are not. A handoff file holds those already.
pub(super) fn waiting(
    messages: &[claude::Waiting],
    same_conversation: bool,
) -> impl Iterator<Item = QueuedPrompt> {
    messages
        .iter()
        .enumerate()
        .filter(move |(_, message)| message.typed || same_conversation)
        .map(|(n, message)| QueuedPrompt {
            id: format!("waiting-{n}"),
            text: if message.typed {
                message.text.clone()
            } else {
                format!(
                    "Vapor: this waited in the previous client. The person did not write it. {}",
                    message.text
                )
            },
            has_images: false,
            queued_at_secs: now_secs(),
        })
}

/// A client can refuse the first turn before writing even the user message.
/// Keep the request in the file only. Never invent a transcript row or send
/// the launch arguments to the replacement as a second prompt.
pub(super) fn keep_launch_request(
    bundle: &mut HandoffBundle,
    request: Option<&str>,
    dir: &std::path::Path,
) -> Result<bool, String> {
    let Some(request) = request else {
        return Ok(false);
    };
    if bundle.active_prompt.is_some()
        || bundle.last_final_answer_index.is_some()
        || bundle.recent_turns.iter().any(|turn| turn.role == "user")
    {
        return Ok(false);
    }
    // Keep Antigravity's private log paths out of its public handoff.
    bundle.active_prompt = Some(
        if bundle.source_provider == vapor_proto::ProviderKind::Antigravity
            && vapor_providers::antigravity::contains_private_transcript_path(request)
        {
            vapor_providers::antigravity::sanitize_public_screen_tail(request)
        } else {
            request.to_owned()
        },
    );
    let note = bundle.background_note.get_or_insert_default();
    if !note.is_empty() {
        note.push(' ');
    }
    note.push_str(
        "The first client reached its limit and left the request in active_prompt unanswered. \
                   Check for progress before repeating work.",
    );
    // The adapter already saved its account of the turn. Replace it atomically
    // before starting a client that could be told to read it.
    stage::write_handoff_json(dir, bundle).map_err(|err| {
        let _ = std::fs::remove_file(stage::handoff_json_path(dir, &bundle.handoff_id));
        format!("Could not save the first request in the handoff: {err}")
    })?;
    Ok(true)
}

/// A late replay can have a plausible start and end in the short tail,
/// while the full history places that answer *before* the new request.
/// Check the order as well as the text. Two builds can say the same thing.
fn matches_codex_answer(turn: &CompletedTurn, bundle: &HandoffBundle) -> bool {
    let (Some(request), Some(answer)) = (&turn.user_prompt, bundle.last_final_answer_index) else {
        return false;
    };
    bundle.active_prompt.as_ref() == Some(request)
        && bundle
            .recent_turns
            .get(answer)
            .is_some_and(|t| t.role == "assistant" && t.text == turn.assistant_response)
        && bundle
            .recent_turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, t)| t.role == "user" && !vapor_core::followup::is_question_reply(&t.text))
            .is_some_and(|(i, t)| i < answer && t.text == *request)
}

/// A long tool result can push the request outside the tail read for
/// completion. Use the staged request only for the same, last answer.
pub(super) fn source(
    completed: Option<CompletedTurn>,
    fresh_codex: bool,
    bundle: &HandoffBundle,
) -> Option<CompletedTurn> {
    let mut turn = completed.filter(|turn| !fresh_codex || matches_codex_answer(turn, bundle))?;
    if turn.user_prompt.is_none()
        && let Some(i) = bundle.last_final_answer_index
        && Some(i) == bundle.recent_turns.len().checked_sub(1)
        && bundle.recent_turns[i].role == "assistant"
        && bundle.recent_turns[i].text == turn.assistant_response
    {
        turn.user_prompt.clone_from(&bundle.active_prompt);
    }
    Some(turn)
}

impl PendingHandoff {
    /// A fresh refusal of exactly the handoff can carry its original
    /// action. Ambiguous delivery can only carry the answer for a recap.
    /// Once the transcript shows new work, stage that conversation instead.
    pub(super) fn carry(
        &self,
        reader: &FailureReader,
        tail: Option<&str>,
    ) -> Option<(stage::HandoffAction, Option<CompletedTurn>)> {
        use vapor_providers::interrupted::{HandoffProgress, handoff_progress};
        let original = || Some((self.action, self.completed.clone()));
        if self.submission == Submission::BeforeEnter {
            return original();
        }
        if let Some(tail) = tail {
            let start = unix_ms(reader.started_at);
            let prompt = typed_input::join_lines(&self.bundle.continuation_prompt);
            match handoff_progress(reader.provider, tail, &prompt, start) {
                HandoffProgress::Advanced => return None,
                HandoffProgress::PromptOnly
                    if reader.parse_failure(tail).is_some_and(|failure| {
                        failure.kind != FailureKind::Transient && failure.at_ms > start
                    }) =>
                {
                    return original();
                }
                _ => {}
            }
        }
        Some((stage::HandoffAction::Recap, None))
    }
}

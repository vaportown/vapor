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
pub(super) fn go_on(bundle: &HandoffBundle, action: stage::HandoffAction) -> Option<String> {
    // What Vapor could not read, the client that opened it could.
    let unread = stage::left_unread(bundle);
    let finished = if unread {
        action == stage::HandoffAction::Recap
    } else {
        stage::is_recap_prompt(&bundle.continuation_prompt)
    };
    let start = if finished { "Vapor:" } else { CONTINUE_PROMPT };
    let note = (bundle.background_note.as_deref())
        .filter(|_| !unread)
        .unwrap_or_default();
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
    // A conversation that was opened again can end in an older answer. The request is on
    // record when its words are, or when any request came after the last answer.
    let answered = bundle.last_final_answer_index;
    let mut asked = (bundle.recent_turns.iter().enumerate()).filter(|(_, t)| t.role == "user");
    if asked.any(|(i, turn)| Some(i) > answered || turn.text.trim() == request.trim()) {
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
    /// Work that was cut off goes on in the next client, also when this one refused before it
    /// wrote the handoff down. A recap keeps its answer for the review only when the client
    /// refused exactly this handoff. Once the client did some of the work, stage its own
    /// conversation instead. So does a file (`recorded`) whose turn could not be read: only a
    /// missing file says that nothing was done.
    pub(super) fn carry(
        &self,
        reader: &FailureReader,
        recorded: bool,
        tail: Option<&str>,
    ) -> Option<(stage::HandoffAction, Option<CompletedTurn>)> {
        use vapor_providers::interrupted::{HandoffProgress, handoff_progress};
        let original = || Some((self.action, self.completed.clone()));
        if self.submission == Submission::BeforeEnter {
            return original();
        }
        if self.action == stage::HandoffAction::Resume && recorded && tail.is_none() {
            return None;
        }
        let start = unix_ms(reader.started_at);
        let prompt = typed_input::join_lines(&self.bundle.continuation_prompt);
        let progress = tail.map_or(HandoffProgress::Unknown, |tail| {
            handoff_progress(reader.provider, tail, &prompt, start)
        });
        let refused = || {
            (tail.and_then(|tail| reader.parse_failure(tail))).is_some_and(|failure| {
                failure.kind != FailureKind::Transient && failure.at_ms > start
            })
        };
        match progress {
            HandoffProgress::Advanced => None,
            _ if self.action == stage::HandoffAction::Resume => original(),
            HandoffProgress::PromptOnly if refused() => original(),
            _ => Some((stage::HandoffAction::Recap, None)),
        }
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Follow the active writer and validate completed turns.

use super::{
    CompletedTurnRead, FailureReader, Pace, ProviderKind, PtyEvent, codex, codex_completed_turn,
    read_turn_tail, stage::TranscriptRevision,
};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

impl FailureReader {
    // A negative writer scan normally lasts five seconds. A replacement
    // can open its first log, finish and close it within that interval.
    // Only accelerate discovery for an outstanding submission, and only
    // until the first verified writer. Never reset the clock on a redraw.
    pub(super) fn watch_first_writer(&mut self, submitted: bool, output: Instant, now: Instant) {
        if !submitted || self.provider != ProviderKind::Codex || self.last_verified_codex.is_some()
        {
            self.waiting_for_writer = None;
            return;
        }
        let started = *self.waiting_for_writer.get_or_insert(now);
        // A spinner can confirm delivery before the log opens. Look for
        // the writer even while the screen is busy. Reuse the same single
        // in-flight probe and discard results from superseded frames.
        let current_probe = self
            .probe
            .as_ref()
            .is_some_and(|probe| probe.output == output);
        if current_probe
            || (now.saturating_duration_since(started) < Self::WRITER_WINDOW
                && self.probe_finished.is_none_or(|at| {
                    now.saturating_duration_since(at) >= self.writer_retry_after(now)
                }))
        {
            let _ = self.conversation_for_completed_turn(output);
        }
    }

    const WRITER_WINDOW: Duration = Duration::from_secs(120);

    pub(super) fn writer_retry_after(&self, now: Instant) -> Duration {
        if self.last_verified_codex.is_none()
            && let Some(started) = self.waiting_for_writer
        {
            let elapsed = now.saturating_duration_since(started);
            if elapsed < Duration::from_secs(12) {
                return Duration::from_millis(200);
            }
            if elapsed < Self::WRITER_WINDOW {
                return Duration::from_secs(1);
            }
        }
        Duration::from_secs(5)
    }
}

fn sample_interval(pace: Pace) -> Duration {
    (pace.output_quiet * 5).max(Duration::from_millis(50))
}

/// One low-cost sample per interval, even across rapid redraws. The
/// idle reader may have seen an append before this check, and some
/// clients finish without emitting a single new terminal byte.
#[derive(Default)]
pub(super) struct TranscriptWatch {
    next: Option<Instant>,
    revision: Option<TranscriptRevision>,
    full: Option<TranscriptRevision>,
}

impl TranscriptWatch {
    pub(super) fn changed(
        &mut self,
        reader: &mut FailureReader,
        output: Instant,
        now: Instant,
        pace: Pace,
    ) -> bool {
        if self.next.is_some_and(|due| now < due) {
            return false;
        }
        self.next = Some(now + sample_interval(pace));
        // Use the same verified path as a completed-turn read. The last
        // verified writer may have flushed and closed its file since the
        // idle failure check. A metadata change only schedules a recheck.
        let Some(revision) = reader
            .conversation_for_completed_turn(output)
            .and_then(|path| TranscriptRevision::read(&path).ok())
        else {
            return false;
        };
        let full = if reader.provider == ProviderKind::Antigravity {
            TranscriptRevision::read(&revision.path().with_file_name("transcript_full.jsonl")).ok()
        } else {
            None
        };
        if self.revision.as_ref() == Some(&revision) && self.full == full {
            return false;
        }
        self.revision = Some(revision);
        self.full = full;
        true
    }
}

/// Only one scan at a time. Keep reads of a long rollout off the PTY
/// input loop. Recheck the active file and its current revision on wake,
/// even if the client has not drawn another frame.
#[derive(Default)]
pub(super) struct RolloutValidation {
    checked: codex::RolloutCheck,
    pending: Option<mpsc::Receiver<std::io::Result<codex::RolloutCheck>>>,
}

impl RolloutValidation {
    pub(super) fn completed(
        &mut self,
        path: &Path,
        wake: &mpsc::Sender<PtyEvent>,
    ) -> CompletedTurnRead {
        use std::task::Poll;
        let Ok(window) = read_turn_tail(ProviderKind::Codex, path) else {
            return CompletedTurnRead::NotCompleted;
        };
        if !window.records().ends_with('\n') {
            return CompletedTurnRead::NotCompleted;
        }
        if let Some(scan) = &self.pending {
            match scan.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return CompletedTurnRead::Pending,
                Ok(Ok(checked)) => self.checked = checked,
                _ => {
                    self.pending = None;
                    return CompletedTurnRead::NotCompleted;
                }
            }
            self.pending = None;
        }
        match window.checked(&self.checked) {
            Poll::Ready(tail) => match tail.and_then(codex_completed_turn) {
                Some(turn) => CompletedTurnRead::Found(turn),
                None => CompletedTurnRead::NotCompleted,
            },
            Poll::Pending => {
                let (tx, rx) = mpsc::sync_channel(1);
                let path = path.to_owned();
                let wake = wake.clone();
                let mut checked = std::mem::take(&mut self.checked);
                let scan = std::thread::Builder::new()
                    .name("vapor-turn-history".into())
                    .spawn(move || {
                        let result = checked.refresh(&path).map(|()| checked);
                        if tx.send(result).is_ok() {
                            let _ = wake.send(PtyEvent::Wake);
                        }
                    });
                if scan.is_err() {
                    return CompletedTurnRead::NotCompleted;
                }
                self.pending = Some(rx);
                CompletedTurnRead::Pending
            }
        }
    }
}

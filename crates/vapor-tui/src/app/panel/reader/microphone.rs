// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Route a recorder to the one editor that requested it. A late final
//! transcript cannot become a prompt or belong to a different meeting.

use super::{Edit, Reader, TuiState, clean};
use crate::{
    SpeechEvent,
    voice::{ARMING_WAIT, FINISH_WAIT, PIECE_CAP},
};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Default, Clone)]
pub(super) struct Microphone {
    armed: Option<Instant>,
    listening: Option<Instant>,
    stopping: Option<Instant>,
    preview: String,
    elapsed: Duration,
}

impl Microphone {
    pub(super) fn active(&self) -> bool {
        self.armed.is_some()
    }
    pub(super) fn status(&self) -> String {
        if self.stopping.is_some() {
            return "Finishing segment…".into();
        }
        if let Some(start) = self.listening {
            let s = start.elapsed().as_secs();
            return format!("Recording · {}:{:02} / 2:00 · F2 stop", s / 60, s % 60);
        }
        if self.active() {
            "Starting microphone · F2 stop".into()
        } else {
            "F2 record · up to 2 min per segment".into()
        }
    }
    pub(super) fn preview(&self) -> Option<&str> {
        (!self.preview.is_empty()).then_some(&self.preview)
    }
}

impl Reader {
    pub(super) fn record(&mut self, now: Instant) {
        let Some(Edit::Meeting {
            body,
            frozen: false,
            note,
        }) = &mut self.editing
        else {
            return;
        };
        if note.personal {
            return;
        }
        let mic = &mut self.mic;
        if mic.active() {
            mic.stopping.get_or_insert(now);
        } else {
            self.notice = None;
            *body = true;
            mic.armed = Some(now);
        }
    }

    fn finish_speech(&mut self, now: Instant) {
        let mic = &mut self.mic;
        if let Some(start) = mic.listening.take() {
            mic.elapsed += mic.stopping.unwrap_or(now).saturating_duration_since(start);
        }
        mic.armed = None;
        mic.stopping = None;
        mic.preview.clear();
        if let Some(Edit::Meeting { note, .. }) = &mut self.editing {
            let note = Arc::make_mut(note);
            if note.started_at.is_some() {
                note.duration_secs = Some(mic.elapsed.as_secs())
            }
        }
    }
}

impl TuiState {
    pub(crate) fn recording_note(&self) -> bool {
        self.editing_reader() && self.panel.reader.mic.active()
    }

    /// The helper owns one capped segment. Only an explicit F2 gesture
    /// requests another. Recheck the session and editor before every event.
    pub fn note_capture(&mut self, now: Instant) -> Option<(String, bool)> {
        if !self.recording_note() {
            return None;
        }
        let r = &mut self.panel.reader;
        let mic = &mut r.mic;
        let expired = if let Some(stop) = mic.stopping {
            now.saturating_duration_since(stop) >= FINISH_WAIT
        } else if let Some(start) = mic.listening {
            if now.saturating_duration_since(start) >= PIECE_CAP {
                mic.stopping = Some(now)
            }
            false
        } else {
            now.saturating_duration_since(mic.armed?) >= ARMING_WAIT
        };
        if expired {
            r.finish_speech(now);
            r.notice = Some("Incomplete · recorder timed out · F2 retry");
            return None;
        }
        let Edit::Meeting { note, .. } = r.editing.as_ref()? else {
            return None;
        };
        Some((note.id.clone(), mic.stopping.is_some()))
    }

    pub fn note_speech(&mut self, id: &str, event: SpeechEvent, now: Instant) {
        if !self.recording_note() {
            return;
        }
        let r = &mut self.panel.reader;
        let Some(Edit::Meeting { note, .. }) = &mut r.editing else {
            return;
        };
        if note.id != id {
            return;
        }
        let mic = &mut r.mic;
        match event {
            SpeechEvent::Recording(_) if mic.stopping.is_none() => {
                mic.listening.get_or_insert(now);
                let note = Arc::make_mut(note);
                if note.started_at.is_none() {
                    note.started_at = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_secs())
                }
            }
            SpeechEvent::Recording(_) => {}
            SpeechEvent::Preview(text) => mic.preview = clean(&text, false),
            SpeechEvent::Error(message) => {
                r.finish_speech(now);
                let reason = message.to_ascii_lowercase();
                r.notice = Some(if reason.contains("microphone") {
                    "Incomplete · allow microphone access or paste text"
                } else if reason.contains("model") {
                    "Incomplete · install the speech model or paste"
                } else {
                    "Incomplete · check recorder or paste text"
                });
            }
            SpeechEvent::Final(text) => {
                let cut = mic.listening.is_some_and(|start| {
                    now.saturating_duration_since(start) + Duration::from_secs(2) >= PIECE_CAP
                });
                let interrupted = !cut && mic.stopping.is_none();
                let mut words = clean(&text, true).trim().to_owned();
                if !note.transcript.is_empty() && !words.is_empty() {
                    words.insert(0, '\n')
                }
                r.finish_speech(now);
                r.append(&words);
                if r.notice.is_none() {
                    r.notice = Some(if cut {
                        "Paused at 2:00 · F2 continue"
                    } else if interrupted {
                        "Incomplete · recorder stopped · F2 continue"
                    } else if words.is_empty() {
                        "No speech received · F2 retry"
                    } else {
                        "Paused · F2 continue"
                    });
                }
            }
        }
    }
}

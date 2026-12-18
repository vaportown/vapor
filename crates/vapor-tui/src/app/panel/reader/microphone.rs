// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Route a recorder to the one editor that requested it. A late final
//! transcript cannot become a prompt or belong to a different meeting.

use super::{Edit, Key, Mods, Reader, TuiState, clean, fresh_id};
use crate::{
    SpeechEvent,
    voice::{ARMING_WAIT, FINISH_WAIT, PIECE_CAP},
};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MEETING_CAP: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Clone)]
struct Meeting {
    id: String,
    sequence: u32,
}

#[derive(Default, Clone)]
pub(super) struct Microphone {
    armed: Option<Instant>,
    listening: Option<Instant>,
    stopping: Option<Instant>,
    preview: String,
    elapsed: Duration,
    tick: Option<Instant>,
    meeting: Option<Meeting>,
    pub(super) confirmation: Option<Arc<()>>,
}

impl Microphone {
    pub(super) fn active(&self) -> bool {
        self.armed.is_some()
    }
    pub(super) fn long(&self) -> bool {
        self.meeting.is_some()
    }

    pub(super) fn status(&self) -> String {
        if self.long() {
            if let Some(start) = self.listening {
                let s = self
                    .stopping
                    .or(self.tick)
                    .unwrap_or(start)
                    .saturating_duration_since(start)
                    .as_secs();
                let label = if self.stopping.is_some() {
                    "Finishing"
                } else {
                    "Recording"
                };
                return format!("{label} · {}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
            }
            return if self.stopping.is_some() {
                "Stopping…".into()
            } else {
                "Starting microphone…".into()
            };
        }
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
            "F2 record · 2 min per segment".into()
        }
    }
    pub(super) fn preview(&self) -> Option<&str> {
        (!self.preview.is_empty()).then_some(&self.preview)
    }
}

impl Reader {
    // spec[impl app.notes.transcribe]
    // Starting requires a new confirmation even when resuming the same draft.
    pub(super) fn meeting_key(&mut self, key: Key, mods: Mods) -> bool {
        if self.mic.confirmation.is_some() {
            if key == Key::Esc {
                self.mic.confirmation = None;
            } else if key == Key::Enter && mods.is_empty() {
                self.mic.confirmation = None;
                let Some(id) = fresh_id() else {
                    self.notice = Some("Recorder unavailable");
                    return true;
                };
                self.record(Instant::now());
                if self.mic.active() {
                    self.mic.meeting = Some(Meeting { id, sequence: 0 });
                }
            }
            return true;
        }
        if key != Key::F(3) || !mods.is_empty() {
            return false;
        }
        if self.mic.long() {
            self.record(Instant::now());
        } else if !self.mic.active()
            && matches!(&self.editing, Some(Edit::Meeting { note, frozen: false, .. }) if !note.personal)
        {
            self.notice = None;
            self.mic.confirmation = Some(Arc::new(()));
        }
        true
    }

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
            mic.stopping.get_or_insert(now.max(mic.tick.unwrap_or(now)));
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
        mic.meeting = None;
        mic.tick = None;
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
    pub(crate) fn note_mic_requested(&self) -> bool {
        self.panel.reader.mic.active()
    }

    pub(crate) fn recording_note(&self) -> bool {
        self.panel_focused()
            && self.note_mic_requested()
            && matches!(
                self.panel.reader.editing,
                Some(Edit::Meeting { frozen: false, .. })
            )
    }

    pub(crate) fn long_meeting(&self) -> bool {
        self.panel.reader.mic.long()
    }

    /// A single explicit request owns one helper. Recheck the session and
    /// editor before each read. Losing focus must never restart a recorder.
    pub fn note_capture(&mut self, now: Instant) -> Option<(String, bool)> {
        if !self.recording_note() {
            let r = &mut self.panel.reader;
            if r.mic.active() {
                r.finish_speech(now);
                r.notice = Some("Incomplete · recorder stopped");
            }
            return None;
        }
        let r = &mut self.panel.reader;
        let mic = &mut r.mic;
        mic.tick = Some(now);
        let cap = if mic.long() { MEETING_CAP } else { PIECE_CAP };
        let expired = if let Some(stop) = mic.stopping {
            now.saturating_duration_since(stop) >= FINISH_WAIT
        } else if let Some(start) = mic.listening {
            if now.saturating_duration_since(start) >= cap {
                mic.stopping = Some(now)
            }
            false
        } else {
            now.saturating_duration_since(mic.armed?) >= ARMING_WAIT
        };
        if expired {
            let long = mic.long();
            r.finish_speech(now);
            r.notice = Some(if long {
                "Incomplete · F3 resume"
            } else {
                "Incomplete · recorder timed out · F2 retry"
            });
            return None;
        }
        let Edit::Meeting { note, .. } = r.editing.as_ref()? else {
            return None;
        };
        let id = mic.meeting.as_ref().map_or(&note.id, |m| &m.id);
        Some((id.clone(), mic.stopping.is_some()))
    }

    pub fn note_speech(&mut self, id: &str, event: SpeechEvent, now: Instant) {
        if !self.recording_note() {
            return;
        }
        let r = &mut self.panel.reader;
        let Some(Edit::Meeting { note, .. }) = &mut r.editing else {
            return;
        };
        let mic = &mut r.mic;
        if mic.meeting.as_ref().map_or(&note.id, |m| &m.id) != id {
            return;
        }
        let long = mic.long();
        match event {
            SpeechEvent::Recording(_) if long && mic.listening.is_some() => {
                r.finish_speech(now);
                r.notice = Some("Incomplete · F3 resume");
            }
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
            SpeechEvent::Confirmed { sequence, words } if long => {
                let Some(batch) = &mut mic.meeting else {
                    return;
                };
                if mic.listening.is_none()
                    || batch.sequence.checked_add(1) != Some(sequence)
                    || words.is_empty()
                {
                    r.finish_speech(now);
                    r.notice = Some("Incomplete · F3 resume");
                    return;
                }
                let mut addition = clean(&words, true);
                if batch.sequence == 0 && !note.transcript.is_empty() {
                    addition.insert(0, '\n');
                }
                batch.sequence = sequence;
                mic.preview.clear();
                r.append(&addition);
                if r.notice.is_some() {
                    r.finish_speech(now);
                    r.notice = Some("Incomplete · 1 MiB limit");
                }
            }
            SpeechEvent::Finished(sequence) if long => {
                let complete = mic.listening.is_some()
                    && mic.meeting.as_ref().is_some_and(|m| m.sequence == sequence);
                let capped = mic.listening.is_some_and(|start| {
                    now.saturating_duration_since(start) + Duration::from_secs(2) >= MEETING_CAP
                });
                let requested = mic.stopping.is_some();
                r.finish_speech(now);
                r.notice = Some(if !complete || (!requested && !capped) {
                    "Incomplete · F3 resume"
                } else if sequence == 0 {
                    "No speech · F3 retry"
                } else if capped {
                    "4 hours reached · F3 resume"
                } else {
                    "Finished · F3 resume"
                });
            }
            SpeechEvent::Confirmed { .. } | SpeechEvent::Finished(_) => {}
            SpeechEvent::Final(_) if long => {
                r.finish_speech(now);
                r.notice = Some("Incomplete · F3 resume");
            }
            SpeechEvent::Error(message) => {
                r.finish_speech(now);
                let reason = message.to_ascii_lowercase();
                r.notice = Some(if long && message == crate::voice::OVER_SSH {
                    "Use a local Mac terminal"
                } else if long && message == crate::voice::OLD_APP {
                    "Update Vapor for Mac"
                } else if long
                    && matches!(
                        message.as_str(),
                        crate::voice::NOT_MAC | crate::voice::NO_APP
                    )
                {
                    "Needs Vapor for Mac"
                } else if reason.contains("microphone") {
                    "Incomplete · allow microphone access or paste text"
                } else if reason.contains("model") {
                    "Incomplete · install the speech model or paste"
                } else if long {
                    "Incomplete · F3 resume"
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

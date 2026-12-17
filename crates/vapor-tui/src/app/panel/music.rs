// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A music tab refers to two local Files. Reading the project must never
//! launch a player, export a file, or send a score to the web.

use super::{App, Control, Shared, TuiState, files};
use crate::{forum_panel::clean, ui::color};
use crossterm::event::KeyCode as Key;
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use vapor_proto::surface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Preview,
    Play,
    ExportProject,
    ExportAudio,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub project: String,
    pub audio: String,
    pub action: Action,
}

#[derive(Clone)]
pub struct Track {
    pub request: Request,
    pub title: String,
    pub credits: String,
    pub audio_bytes: Option<u64>,
    pub notice: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct Music {
    track: Option<Track>,
    pending: bool,
}

impl std::fmt::Debug for Music {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Music").finish_non_exhaustive()
    }
}

impl Shared {
    fn pair(&self, action: Action) -> Option<Request> {
        let tab = self.active().filter(|tab| tab.app == App::Music)?;
        let (project, audio) = tab.target.as_deref()?.split_once(':')?;
        if project == audio
            || ![project, audio].into_iter().all(|id| {
                id.len() == 28
                    && id.starts_with("f_")
                    && id[2..].bytes().all(|b| b.is_ascii_alphanumeric())
            })
        {
            return None;
        }
        Some(Request {
            project: project.into(),
            audio: audio.into(),
            action,
        })
    }

    pub(super) fn music_action(&mut self, action: Action) {
        let Some(q) = self.pair(action) else { return };
        if self.music.pending || self.picker.is_some() || self.changing_tabs() {
            return;
        }
        if action != Action::Preview {
            let Some(track) = &self.music.track else {
                return;
            };
            if track.request.project != q.project
                || track.request.audio != q.audio
                || (track.audio_bytes.is_none() && action != Action::ExportProject)
            {
                return;
            }
        }
        self.pending = None;
        self.error = None;
        self.music.pending = true;
        self.next = Some(super::Request::Files(files::Request::Music(q)))
    }

    pub(super) fn music_key(&mut self, key: Key) -> bool {
        let action = match key {
            Key::Enter => Action::Play,
            Key::Char('s') => Action::ExportProject,
            Key::Char('w') => Action::ExportAudio,
            Key::Char('r') => Action::Preview,
            _ => return false,
        };
        self.music_action(action);
        true
    }

    pub(super) fn finish_music(&mut self, q: &Request, answer: Option<super::Answer>) {
        self.music.pending = false;
        self.music.track = match answer {
            Some(super::Answer::Files(files::Answer::Music(track)))
                if track.request == *q && self.pair(q.action).as_ref() == Some(q) =>
            {
                if track.notice.is_some() {
                    self.content_offset.set(usize::MAX);
                }
                Some(track)
            }
            _ => None,
        };
    }

    pub(super) fn draw_music(&self, state: &TuiState, frame: &mut Frame, body: Rect) {
        let muted = Style::new().fg(color(surface::MUTED));
        let accent = Style::new().fg(color(surface::ACCENT));
        let Some(track) = &self.music.track else {
            let hint = if self.music.pending {
                "Opening project…"
            } else if self.pair(Action::Preview).is_none() {
                "Ask your agent to pin a saved take."
            } else {
                state.panel_hint("Take unavailable · r refresh", "Take unavailable")
            };
            self.draw_content(frame, body, vec![Line::styled(hint, muted)]);
            return;
        };
        let detail = track.audio_bytes.map_or_else(
            || {
                state
                    .panel_hint("Audio unavailable · r refresh", "Audio unavailable")
                    .to_string()
            },
            |bytes| {
                format!(
                    "WAV · {:.1} MiB · opens a local copy",
                    bytes as f64 / 1048576.0
                )
            },
        );
        let mut lines = vec![
            Line::styled(format!("♫ {}", clean(&track.title, false)), accent),
            Line::styled(clean(&track.credits, false), muted),
            Line::styled(detail, muted),
        ];
        if let Some(notice) = &track.notice {
            lines.push(Line::styled(clean(notice, false), muted));
        }
        // Keep the actions in place while credits and receipts scroll.
        let content = Rect {
            height: body.height.saturating_sub(1).max(1),
            ..body
        };
        self.draw_content(frame, content, lines);
        if body.height < 2 {
            return;
        }
        let mut row = Rect::new(body.x, body.bottom() - 1, body.width, 1);
        if self.music.pending {
            frame.render_widget(Line::styled("Checking files…", muted), row);
            return;
        }
        for (action, label) in [
            (Action::Play, state.panel_hint("Enter play", "Play")),
            (
                Action::ExportProject,
                state.panel_hint("s Project", "Project"),
            ),
            (Action::ExportAudio, state.panel_hint("w WAV", "WAV")),
        ] {
            if track.audio_bytes.is_none() && action != Action::ExportProject {
                continue;
            }
            row.width = (body.right() - row.x).min(label.len() as u16);
            state.panel_item(frame, row, Control::Music(action), label, false);
            row.x = row.right().saturating_add(1).min(body.right());
        }
    }
}

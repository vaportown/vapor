// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A music tab refers to two local Files. Reading the project must never
//! launch a player, export a file, or send a score to the web.

use super::{App, Control, Shared, TuiState, files};
use crate::{forum_panel::clean, ui::color};
use crossterm::event::KeyCode as Key;
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use std::sync::{Arc, Weak};
use vapor_proto::surface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Preview,
    Play,
    ExportProject,
    ExportAudio,
    ExportLink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub project: String,
    pub audio: String,
    pub project_hash: Option<String>,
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
    visit: Arc<()>,
}

impl Music {
    // Every switch or refresh invalidates old buttons, including A → B → A.
    pub(super) fn shown(&self, painted: &Weak<()>) -> bool {
        painted.ptr_eq(&Arc::downgrade(&self.visit))
    }
}

impl std::fmt::Debug for Music {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Music").finish_non_exhaustive()
    }
}

// spec[impl app.music.project]
impl Shared {
    fn pair(&self, action: Action) -> Option<Request> {
        let tab = self.active().filter(|tab| tab.app == App::Music)?;
        let (project, audio) = tab.target.as_deref()?.split_once(':')?;
        if project == audio
            || ![project, audio].into_iter().all(|id| {
                id.len() == 28
                    && id.starts_with("f_")
                    && id[2..]
                        .bytes()
                        .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
            })
        {
            return None;
        }
        Some(Request {
            project: project.into(),
            audio: audio.into(),
            // The SDK keys a take by the SHA-256 of its exact .vmusic file.
            // Keep supporting tabs pinned by hand with a different id.
            project_hash: tab
                .id
                .strip_prefix("take-")
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_ascii_lowercase),
            action,
        })
    }

    pub(super) fn music_action(&mut self, action: Action) {
        let Some(q) = self.pair(action) else { return };
        if self.music.pending || self.picker.is_some() || self.changing_tabs() {
            return;
        }
        if action == Action::Preview {
            self.music.visit = Arc::new(());
        } else {
            let Some(track) = &self.music.track else {
                return;
            };
            if track.request.project != q.project
                || track.request.audio != q.audio
                || track.request.project_hash != q.project_hash
                || (track.audio_bytes.is_none()
                    && matches!(action, Action::Play | Action::ExportAudio))
            {
                return;
            }
        }
        self.pending = None;
        self.error = None;
        self.music.pending = true;
        self.next = Some(super::Request::Files(files::Request::Music(q)))
    }

    pub(super) fn music_key(&mut self, key: Key, painted: &Weak<()>) -> bool {
        let action = match key {
            Key::Enter => Action::Play,
            Key::Char('s') => Action::ExportProject,
            Key::Char('w') => Action::ExportAudio,
            Key::Char('l') => Action::ExportLink,
            Key::Char('r') => Action::Preview,
            _ => return false,
        };
        if action == Action::Preview || self.music.shown(painted) {
            self.music_action(action);
        }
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
        let mut count = 0;
        let mut current = 0;
        if let Some(panel) = &self.panel {
            for (i, tab) in panel.tabs.iter().enumerate() {
                if tab.app == App::Music {
                    count += 1;
                    if self.selected == i {
                        current = count;
                    }
                }
            }
        }
        let prefix = if count > 1 {
            format!("Take {current}/{count} · ")
        } else {
            String::new()
        };
        let mut lines = vec![
            Line::styled(format!("♫ {prefix}{}", clean(&track.title, false)), accent),
            Line::styled(clean(&track.credits, false), muted),
            Line::styled(detail, muted),
        ];
        if let Some(notice) = &track.notice {
            lines.push(Line::styled(clean(notice, false), muted));
        }
        // Keep the actions in place while credits and receipts scroll.
        let split = body.width < 33 && body.height >= 4 && track.audio_bytes.is_some();
        let action_rows = if split { 2 } else { 1 };
        let mut content = Rect {
            height: body.height.saturating_sub(action_rows).max(1),
            ..body
        };
        // A receipt can fill a narrow panel. Keep its take number visible
        // and leave long titles in the scrollable content.
        if count > 1 && track.notice.is_some() && content.height >= 3 {
            let title = if lines[0].width() <= usize::from(content.width) {
                lines.remove(0)
            } else {
                Line::styled(format!("♫ Take {current}/{count}"), accent)
            };
            frame.render_widget(
                title,
                Rect {
                    height: 1,
                    ..content
                },
            );
            content.y += 1;
            content.height -= 1;
        }
        self.draw_content(frame, content, lines);
        if body.height < 2 {
            return;
        }
        let mut row = Rect::new(body.x, body.bottom() - action_rows, body.width, 1);
        if self.music.pending {
            frame.render_widget(Line::styled("Checking files…", muted), row);
            return;
        }
        state.frame.borrow_mut().music_take = Arc::downgrade(&self.music.visit);
        for (action, shortcut, short, button) in [
            (Action::Play, "Enter play", "Enter", "Play"),
            (Action::ExportProject, "s Project", "s Save", "Project"),
            (Action::ExportAudio, "w WAV", "w WAV", "WAV"),
            (Action::ExportLink, "l Link", "l Link", "Link"),
        ] {
            if split && action == Action::ExportAudio {
                row.y += 1;
                row.x = body.x;
            }
            let width = if body.width < 33 && !split && track.audio_bytes.is_some() {
                short
            } else {
                shortcut
            };
            let label = state.panel_hint(width, button);
            if track.audio_bytes.is_none() && matches!(action, Action::Play | Action::ExportAudio) {
                continue;
            }
            let cells = if split && row.x == body.x {
                10
            } else {
                width.len().max(button.len()) as u16
            };
            row.width = (body.right() - row.x).min(cells);
            state.panel_item(frame, row, Control::Music(action), label, false);
            row.x = row.right().saturating_add(1).min(body.right());
        }
    }
}

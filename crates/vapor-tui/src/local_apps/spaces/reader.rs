// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::super::{item_fields, view::rows_at};
use super::*;
use crate::{TuiState, forum_panel::clean, wrapped::Wrapped};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Text},
};
use vapor_proto::portable_app::{AppDefinition, AppField, AppLayout};

fn row(action: Action, label: impl Into<String>) -> Row {
    Row {
        action,
        label: label.into(),
    }
}

fn post_rows(d: &Detail, app: Option<&AppDefinition>) -> Vec<Row> {
    let layout = app.map_or(AppLayout::List, |v| v.layout);
    let mut posts: Vec<_> = d.items.iter().collect();
    posts.sort_by(|a, b| match layout {
        AppLayout::Tag => a.tag.cmp(&b.tag),
        AppLayout::Date => a.date.cmp(&b.date),
        AppLayout::Author => a.author_label.cmp(&b.author_label),
        _ => std::cmp::Ordering::Equal,
    });
    posts
        .into_iter()
        .map(|p| {
            let mut summary = vec![p.title.as_str()];
            if let Some(app) = app {
                for field in item_fields(app) {
                    let text = match field {
                        AppField::Note => &p.note,
                        AppField::Author => &p.author_label,
                        AppField::Date => &p.date,
                        AppField::Url => &p.url,
                        AppField::Tag => &p.tag,
                    };
                    if !text.is_empty() {
                        if matches!(
                            (layout, field),
                            (AppLayout::Date, AppField::Date)
                                | (AppLayout::Author, AppField::Author)
                                | (AppLayout::Tag, AppField::Tag)
                        ) {
                            summary.insert(0, text);
                        } else {
                            summary.push(text);
                        }
                    }
                }
            } else {
                summary.push(&p.author_label);
            }
            let separator = if layout == AppLayout::Cards {
                "\n"
            } else {
                "  ·  "
            };
            row(Action::Read(p.id.clone()), summary.join(separator))
        })
        .collect()
}

impl Spaces {
    fn view<'a>(&self, library: &'a [LocalApp]) -> Option<&'a AppDefinition> {
        let id = self.views.get(&self.detail.as_ref()?.key())?;
        library.iter().find(|a| &a.id == id).map(|a| &a.view)
    }

    pub(super) fn rows(&self, library: &[LocalApp]) -> Vec<Row> {
        use Action::*;
        let mut rows = vec![];
        let Some(d) = &self.detail else {
            if let Some(index) = &self.index {
                for s in &index.spaces {
                    let suffix = if s.archived { " · Archived" } else { "" };
                    rows.push(row(Open(s.id.clone()), format!("{}{}", s.name, suffix)));
                }
                for (i, invite) in index.invites.iter().enumerate() {
                    rows.push(row(Join(i), format!("Join {}", invite.name)));
                    rows.push(row(
                        Decline(i),
                        format!("Decline invitation to {}", invite.name),
                    ));
                }
                rows.push(row(New, "New space"));
                rows.push(row(Address, "Open post address"));
            }
            return rows;
        };
        match &self.panel {
            Panel::Home => {}
            Panel::Feed => {
                if !d.archived {
                    rows.push(row(Add, "New post"));
                }
                rows.push(row(
                    Go(Panel::Members),
                    format!("Members · {}", d.members.len()),
                ));
                rows.push(row(Go(Panel::Designs), "Apps"));
                if !d.archived && library.iter().any(|a| !a.items.is_empty()) {
                    rows.push(row(Go(Panel::Sources), "Post a copy of a private item"));
                }
                let mut posts = post_rows(d, self.view(library));
                if let Some(stars) = self.favorites.get(&d.key()) {
                    for post in &mut posts {
                        if let Read(id) = &post.action
                            && stars.contains(id)
                        {
                            post.label.insert_str(0, "★ ");
                        }
                    }
                }
                rows.extend(posts);
            }
            Panel::Members => {
                if !d.archived && d.owner() {
                    rows.push(row(Invite, "Invite someone"));
                    for (i, invite) in d.invites.iter().enumerate() {
                        rows.push(row(
                            Revoke(i),
                            format!(
                                "Revoke invitation  {}",
                                invite.code.as_deref().unwrap_or(&invite.id)
                            ),
                        ));
                    }
                    for (i, m) in d.members.iter().enumerate().filter(|(_, m)| m.id != d.me) {
                        let who = format!("{} · {}", m.label, m.id);
                        rows.push(row(Remove(i), format!("Remove {who}")));
                        if d.transfer_to.is_none() {
                            rows.push(row(Transfer(i), format!("Offer ownership to {who}")));
                        }
                    }
                    if d.transfer_to.is_some() {
                        rows.push(row(CancelTransfer, "Cancel ownership offer"));
                    }
                    rows.push(row(Archive, "Archive space"));
                } else {
                    if !d.archived && d.transfer_to.as_ref() == Some(&d.me) {
                        rows.push(row(AcceptTransfer, "Accept ownership"));
                    }
                    rows.push(row(Leave, "Leave space"));
                }
            }
            Panel::Designs => {
                rows.push(row(View(None), "Use the built-in reader"));
                for (i, a) in library.iter().enumerate() {
                    rows.push(row(View(Some(i)), format!("View with {}", a.view.name)));
                }
                if !d.archived && !library.is_empty() {
                    rows.push(row(Go(Panel::Offer), "Share a design"));
                }
                for (i, o) in d.offers.iter().enumerate() {
                    rows.push(row(
                        Install(i),
                        format!("Review design {} from {}", i + 1, o.author_label),
                    ));
                }
                rows.push(row(CopySetup, "Start an empty copy"));
            }
            Panel::Offer | Panel::Sources => {
                for (i, a) in library.iter().enumerate() {
                    if self.panel == Panel::Offer {
                        rows.push(row(Offer(i), &a.view.name));
                    } else if !a.items.is_empty() {
                        rows.push(row(Go(Panel::Items(i)), &a.view.name));
                    }
                }
            }
            Panel::Items(i) => {
                for (j, item) in library[*i].items.iter().enumerate() {
                    rows.push(row(Copy(*i, j), &item.values.title));
                }
            }
            Panel::Post(_) => {
                if let Some(p) = self.post()
                    && !d.archived
                {
                    if p.author == d.me {
                        rows.push(row(Edit, "Edit post"));
                    }
                    if p.author == d.me || d.owner() {
                        rows.push(row(Delete, "Delete post"));
                    }
                }
            }
        }
        rows
    }

    pub(in crate::local_apps) fn header(&self) -> (&str, Vec<(&'static str, Key)>) {
        let scroll = ("PgUp/PgDn Scroll", Key::PageDown);
        if let Some(r) = &self.review {
            let confirm = if r.uncertain { "y Retry" } else { "y Confirm" };
            return (&r.title, vec![(confirm, Key::Char('y')), scroll]);
        }
        let name = self.detail.as_ref().map_or("Spaces", |d| &d.name);
        if let Some(e) = &self.editor {
            let enter = if e.action == Action::Address {
                "Enter Open"
            } else {
                "Enter Review"
            };
            let mut actions = vec![(enter, Key::Enter)];
            if e.form.fields.len() > 1 {
                actions.push(("Tab Next field", Key::Tab));
            }
            return (name, actions);
        }
        let mut keys = vec![];
        if self.index.is_some() {
            keys.extend([("Enter Open", Key::Enter), ("↑↓ Select", Key::Down)]);
        }
        if let (Some(d), Panel::Post(id)) = (&self.detail, &self.panel) {
            let is_favorite = self
                .favorites
                .get(&d.key())
                .is_some_and(|stars| stars.contains(id));
            keys.push((
                if is_favorite {
                    "f Unfavorite"
                } else {
                    "f Favorite for this visit"
                },
                Key::Char('f'),
            ));
        }
        keys.push(("r Refresh", Key::Char('r')));
        if self.last.get() > 0 || matches!(self.panel, Panel::Post(_) | Panel::Members) {
            keys.push(scroll);
        }
        (name, keys)
    }

    // spec[impl shared-space.reader]
    fn info(&self, library: &[LocalApp]) -> Vec<String> {
        if let Some(r) = &self.review {
            return r.lines.clone();
        }
        let Some(d) = &self.detail else {
            return self.index.as_ref().map_or(vec![], |i| {
                vec![
                    format!("Your invitation code  {}", i.code),
                    "Give this code to a friend. You choose whether to join.".into(),
                ]
            });
        };
        match self.panel {
            Panel::Members => d
                .members
                .iter()
                .map(|m| format!("{} · {} · {}", m.label, m.role, m.id))
                .collect(),
            Panel::Post(_) => {
                let Some(p) = self.post() else {
                    return vec![];
                };
                let mut lines = vec![
                    format!(
                        "By {} · {} · revision {}",
                        p.author_label, p.author, p.revision
                    ),
                    format!("vapor://spaces/{}/items/{}", d.id, p.id),
                    String::new(),
                ];
                lines.extend(actions::content(&p.fields()));
                lines
            }
            Panel::Designs => {
                vec!["Your view stays private. Review a shared design to open it in Apps.".into()]
            }
            Panel::Sources | Panel::Items(_) => {
                vec!["Choose a private item to review. Only the copy will be shared.".into()]
            }
            Panel::Offer => vec!["Choose an app to review its signed design.".into()],
            _ => {
                let name = self.view(library).map_or("Reader", |v| &v.name);
                let status = if d.archived { "Archived · " } else { "" };
                vec![format!("{status}{name} · {} posts", d.items.len())]
            }
        }
    }

    pub(in crate::local_apps) fn draw(
        &self,
        frame: &mut Frame,
        state: &TuiState,
        area: Rect,
        library: &[LocalApp],
    ) {
        if self.review.is_none()
            && let Some(editor) = &self.editor
        {
            editor
                .form
                .draw_with_hint(frame, state, area, Some(editor.hint));
            return;
        }
        let rows = if self.review.is_some() {
            vec![]
        } else {
            self.rows(library)
        };
        let lines = self
            .info(library)
            .into_iter()
            .map(|s| clean(&s, true))
            .collect::<Vec<_>>()
            .join("\n");
        let text = Wrapped::new(Text::from(lines), area.width);
        let max = if rows.is_empty() {
            area.height
        } else {
            area.height.saturating_sub(1).min(area.height / 2)
        };
        let height = text.rows.min(usize::from(max)) as u16;
        let [info, list] =
            Layout::vertical([Constraint::Length(height), Constraint::Min(0)]).areas(area);
        self.last.set(text.rows.saturating_sub(usize::from(height)));
        self.info_area.set(info);
        if !info.is_empty() {
            text.draw(frame, info, self.scroll.min(self.last.get()));
        }
        if rows.is_empty() {
            return;
        }
        let cards = self.panel == Panel::Feed
            && self
                .view(library)
                .is_some_and(|a| a.layout == AppLayout::Cards)
            && list.height > 2;
        let height = if cards { 2 } else { 1 };
        self.list_size
            .set((rows.len(), usize::from(list.height / height)));
        rows_at(
            frame,
            state,
            list,
            rows.len(),
            (self.cursor, &self.offset),
            height,
            |i| {
                if cards && matches!(rows[i].action, Action::Read(_)) {
                    clean(&rows[i].label, true)
                        .lines()
                        .map(|s| Line::from(s.to_owned()))
                        .collect()
                } else {
                    vec![Line::from(clean(&rows[i].label, false))]
                }
            },
        );
    }
}

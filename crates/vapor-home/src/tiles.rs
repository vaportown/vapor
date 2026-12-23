// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a session looks like in its tile and in the preview.

use crate::view::{Cx, Line, Piece, Tap, Tone, age, wrap};
use vapor_proto::home::{Chapter, Home, Recent, Session, SessionState};

/// The tile of a session: its title and its age, and under them what it does.
pub fn tile(session: &Session, _recent: Option<&Recent>, home: &Home, cx: &Cx) -> Vec<Line> {
    let need = home.needs.iter().find(|need| {
        session.state == SessionState::NeedsYou && need.session.as_ref() == Some(&session.id)
    });
    let doing = need.map_or(&session.summary, |need| &need.text);
    let mut lines = vec![title(session, cx)];
    lines.extend(under(session, doing, Tone::Dim, cx));
    lines.truncate(usize::from(cx.rows.min(3)));
    lines
}

/// More about a session, for the column beside the list. The newest chapter comes first.
pub fn preview(
    session: &Session,
    _recent: Option<&Recent>,
    chapters: &[&Chapter],
    _home: &Home,
    cx: &Cx,
) -> Vec<Line> {
    let mut lines = vec![title(session, cx)];
    lines.extend(under(session, &session.folder, Tone::Dim, cx));
    for chapter in chapters {
        lines.push(Line::blank());
        lines.extend(under(session, &chapter.title, Tone::Text, cx));
        lines.extend(under(session, &chapter.summary, Tone::Dim, cx));
    }
    lines
}

fn title(session: &Session, cx: &Cx) -> Line {
    let words = Piece::new(Tone::Title, format!(" {}", session.title));
    let mut line = Line::new(&*session.id, vec![Piece::state(session.state), words]);
    line.right = vec![Piece::new(Tone::Dim, age(cx.now, session.updated))];
    line.tap = Some(open(session));
    line
}

/// The rows of a text under the title.
fn under<'a>(
    session: &'a Session,
    text: &str,
    tone: Tone,
    cx: &Cx,
) -> impl Iterator<Item = Line> + use<'a> {
    let rows = wrap(text, usize::from(cx.width).saturating_sub(2), 0);
    let rows = rows.into_iter().filter(|row| !row.is_empty());
    rows.map(move |row| Line {
        indent: 2,
        tap: Some(open(session)),
        ..Line::new(&*session.id, vec![Piece::new(tone, row)])
    })
}

fn open(session: &Session) -> Tap {
    Tap(format!("open {}", session.id))
}

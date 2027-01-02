// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Hints for reading the existing list. No derived label is ever an
//! identifier. Selection and delivery still use the original session.
use super::{Row, Session, presentation, section};

pub(super) fn decorate(rows: &mut [Row], sessions: &[&Session], searching: bool, compact: bool) {
    // Reverse directory order puts the longest common suffix on one
    // side or the other. Sort indices only, preserving Home's ranking.
    let mut indices: Vec<_> = (0..rows.len()).collect();
    let folder = |at: usize| sessions[at].folder.trim_end_matches('/');
    indices.sort_unstable_by(|&a, &b| {
        sessions[a]
            .title
            .cmp(&sessions[b].title)
            .then_with(|| folder(a).bytes().rev().cmp(folder(b).bytes().rev()))
            .then_with(|| sessions[a].id.cmp(&sessions[b].id))
    });
    for group in indices.chunk_by(|&a, &b| sessions[a].title == sessions[b].title) {
        if group.len() < 2 {
            continue;
        }
        let mut cursor = 0usize;
        for same in group.chunk_by(|&a, &b| folder(a) == folder(b)) {
            let left = cursor.checked_sub(1).map(|n| folder(group[n]));
            cursor += same.len();
            let right = group.get(cursor).map(|&i| folder(i));
            let here = folder(same[0]);
            let start = [left, right]
                .into_iter()
                .flatten()
                .map(|other| presentation::path_tail(here, other))
                .min()
                .unwrap_or_else(|| presentation::path_tail(here, ""));
            for (at, &index) in same.iter().enumerate() {
                let s = sessions[index];
                let mut label = if here.is_empty() {
                    s.folder.clone()
                } else {
                    here[start..].to_owned()
                };
                if same.len() > 1 || label.is_empty() {
                    if let Some(branch) = s.branch.as_deref().filter(|b| !b.is_empty()) {
                        label = format!("{branch}  ·  {label}");
                    }
                    // Original and recovered mission chats share the first
                    // few characters. Equal prefixes are adjacent in this order.
                    let collision =
                        |&i: &usize| s.id.chars().take(8).eq(sessions[i].id.chars().take(8));
                    let tied = same.get(at + 1).is_some_and(collision)
                        || at > 0 && collision(&same[at - 1]);
                    let code = if tied {
                        s.id.clone()
                    } else {
                        s.id.chars().take(8).collect()
                    };
                    label = format!("{}  ·  {label}  ·  {code}", s.client.name());
                }
                rows[index].context = Some(label);
            }
        }
    }
    let mut previous = 0;
    for (r, session) in rows.iter_mut().zip(sessions) {
        let current = section(session);
        let facts = u8::from(searching)
            | u8::from(r.context.is_some()) << 1
            | u8::from(r.excerpt.is_some()) << 2
            | u8::from(!compact) << 3;
        r.cues = presentation::row_cues(previous, current, facts);
        previous = current;
    }
}

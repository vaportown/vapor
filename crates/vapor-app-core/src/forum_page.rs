// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Select the Forum posts before crossing the plugin process boundary. The renderer
//! independently checks the complete view, including cursors, after the plugin runs.

use crate::presentation_limits::MAX_BYTES;
use serde_json::{Value, json};
use vapor_proto::{ForumPageCursor, ForumSnapshot, ThreadPostNode, ViewNode};
use vapor_store::VaporStore;

// Keep pathological labels from crowding the body off every page. Source rows stay intact.
fn label(value: &str) -> &str {
    &value[..value.floor_char_boundary(4096)]
}

// Count the escaped content of a JSON string, excluding its quotes. Stop before
// the first scalar that would cross the wire limit, even for control-heavy text.
fn prefix(body: &str, mut left: usize) -> (usize, usize) {
    for (byte, c) in body.char_indices() {
        let width = match c {
            '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            '\0'..='\u{1f}' => 6,
            _ => c.len_utf8(),
        };
        let Some(remainder) = left.checked_sub(width) else {
            return (byte, left);
        };
        left = remainder;
    }
    (body.len(), left)
}

/// A thread starts at the named post, including it. Posts are immutable, so a
/// new reply cannot shift the anchor as it would with a numeric row offset.
// spec[impl forum.view.documents]
pub fn thread_state(
    db: &VaporStore,
    project: &str,
    thread_id: &str,
    start: Option<ForumPageCursor>,
) -> Result<Value, String> {
    let (thread, ids) = db
        .forum_thread_post_ids(
            project,
            thread_id,
            start.as_ref().map(|cursor| cursor.post.as_str()),
        )?
        .ok_or("thread not found")?;
    let mut state = json!({
        "project":project, "focused_thread_id":thread.id,
        "threads":[{"id":thread.id,"title":label(&thread.title),"status":label(&thread.status),
            "created_by":label(&thread.created_by),"project":thread.project,
            "created_at_secs":thread.created_at_secs,"updated_at_secs":thread.updated_at_secs}],
        "start":start,
    });
    // The state header covers the view header. The extra space covers the next
    // cursor (a 128-byte identifier and a decimal byte index) and array brackets.
    let mut left = MAX_BYTES
        .checked_sub(state.to_string().len() + 256)
        .ok_or("Forum thread header too large")?;
    let mut posts = Vec::new();
    for id in ids {
        if !vapor_proto::valid_forum_post_id(&id) {
            return Err("Invalid Forum post ID".into());
        }
        let mut cursor = ForumPageCursor {
            post: id,
            offset: 0,
        };
        if posts.len() == VaporStore::FORUM_PAGE_POSTS {
            state["next"] = json!(cursor);
            break;
        }
        let post = db
            .forum_post_by_id(&cursor.post)?
            .filter(|p| p.thread_id == thread.id && p.project == thread.project)
            .ok_or("post not found")?;
        let offset = if posts.is_empty() {
            start.as_ref().map_or(0, |c| c.offset)
        } else {
            0
        };
        let body = post
            .body
            .get(offset..)
            .filter(|s| offset == 0 || !s.is_empty())
            .ok_or("invalid post offset")?;
        let mut row = json!(ThreadPostNode {
            id: post.id,
            author: label(&post.author).into(),
            body: String::new(),
            created_at_secs: post.created_at_secs,
            badge: None,
        });
        // A comma and at most one more digit if JavaScript rounds a large timestamp.
        let budget = left.checked_sub(row.to_string().len() + 2);
        let (end, remaining) = prefix(body, budget.unwrap_or_default());
        if !posts.is_empty() && (budget.is_none() || end != body.len()) {
            // Move whole posts to the next page, including any embedded cards.
            state["next"] = json!(cursor);
            break;
        }
        if budget.is_none() || (end == 0 && !body.is_empty()) {
            return Err("Forum post header too large".into());
        }
        row["body"] = body[..end].into();
        row["thread_id"] = thread.id.as_str().into();
        posts.push(row);
        left = remaining;
        if end < body.len() {
            cursor.offset = offset + end;
            state["next"] = json!(cursor);
            break;
        }
    }
    state["posts"] = posts.into();
    Ok(state)
}

/// Project lists and their badges need no post bodies. Keep the snapshot API intact.
pub fn index_state(snapshot: &ForumSnapshot) -> Value {
    json!({
        "project":snapshot.project, "threads":snapshot.threads, "tasks":snapshot.tasks,
        "questions":snapshot.questions, "decisions":snapshot.decisions,
        "unanswered_owner_questions":snapshot.unanswered_owner_questions,
        "posts":[], "focused_thread_id":null,
    })
}

/// Bind the cursors before measuring the final node. Personal copies of the
/// Forum plugin can render their own presentation without reimplementing paging.
pub(crate) fn bind_cursors(node: &mut ViewNode, state: &Value) {
    if let ViewNode::ThreadView {
        thread_id,
        start,
        next,
        ..
    } = node
    {
        let cursor = |key: &str| {
            (state["focused_thread_id"].as_str() == Some(thread_id.as_str()))
                .then(|| serde_json::from_value(state[key].clone()).ok())
                .flatten()
        };
        *start = cursor("start");
        *next = cursor("next");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // spec[verify forum.view.documents]
    #[test]
    fn equal_time_replies_continue_beyond_the_snapshot_even_after_an_append() {
        let core = crate::AppCoreStore::new_in_memory("fixture").unwrap();
        let db = core.store();
        let (thread, first) = db
            .forum_post("demo", None, "Review", "A", "Opening", 7)
            .unwrap();
        let mut expected = vec![first.id];
        for _ in 1..=VaporStore::FORUM_PAGE_POSTS {
            let (_, post) = db
                .forum_post("demo", Some(&thread.id), "", "B", "Reply", 7)
                .unwrap();
            expected.push(post.id);
        }
        let (snapshot, page, _) = core.present_forum_page("demo", Some(&thread.id)).unwrap();
        assert_eq!(snapshot.posts.len(), VaporStore::FORUM_PAGE_POSTS);
        let ViewNode::ThreadView {
            posts,
            start: None,
            next: Some(cursor),
            ..
        } = page
        else {
            panic!("expected a continuation")
        };
        let mut seen: Vec<_> = posts.into_iter().map(|p| p.id).collect();
        assert_eq!(cursor.post, expected[seen.len()]);
        assert_eq!(cursor.offset, 0);
        let (_, post) = db
            .forum_post("demo", Some(&thread.id), "", "C", "Final reply", 8)
            .unwrap();
        expected.push(post.id);
        let tail = thread_state(db, "demo", &thread.id, Some(cursor.clone())).unwrap();
        let page = core.evaluate_page("forum", &tail).unwrap();
        let ViewNode::ThreadView {
            posts,
            start,
            next: None,
            ..
        } = page
        else {
            panic!("expected a final page")
        };
        assert_eq!(start, Some(cursor));
        seen.extend(posts.into_iter().map(|p| p.id));
        assert_eq!(seen, expected);

        let (other, post) = db
            .forum_post("demo", None, "Newer", "D", "Outside window", 11)
            .unwrap();
        assert!(!db.forum_snapshot("demo").unwrap().posts.contains(&post));
        let (_, page, _) = core.present_forum_page("demo", Some(&other.id)).unwrap();
        // spec[verify forum.compat.v1-routes]
        assert_eq!(
            json!(page),
            json!({
                "kind":"thread_view", "thread_id":other.id,"title":"Newer","status":"open",
                "posts":[{"id":post.id,"author":"D","body":"Outside window","created_at_secs":11}]
            })
        );
    }

    #[test]
    fn custom_presentations_cannot_select_the_next_post() {
        let mut node = ViewNode::ThreadView {
            thread_id: "shown".into(),
            title: "Review".into(),
            status: "open".into(),
            posts: vec![],
            start: None,
            next: Some(ForumPageCursor {
                post: "other".into(),
                offset: 0,
            }),
        };
        let state = json!({"focused_thread_id":"shown","next":{"post":"trusted","offset":32}});
        bind_cursors(&mut node, &state);
        assert_eq!(json!(node)["next"], state["next"]);
        bind_cursors(
            &mut node,
            &json!({"focused_thread_id":"foreign","next":state["next"]}),
        );
        assert!(json!(node).get("next").is_none());
    }

    proptest! {
        #[test]
        fn escaped_prefix_matches_the_wire_and_does_not_split_a_scalar(
            body in ".{0,200}", capacity in 0usize..512
        ) {
            let (end, left) = prefix(&body, capacity);
            prop_assert!(body.is_char_boundary(end));
            let length = |s: &str| serde_json::to_string(s).unwrap().len()-2;
            prop_assert_eq!(length(&body[..end]) + left, capacity);
            if let Some(c) = body[end..].chars().next() {
                prop_assert!(length(&body[..end+c.len_utf8()]) > capacity);
            }
        }
    }
}

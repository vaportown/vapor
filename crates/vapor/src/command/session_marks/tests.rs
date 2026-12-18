// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crossterm::event::KeyCode::{Char, Down, End, Enter, Up};
use serde_json::{Value, json};
use std::fs;
use vapor_tui::{GraphicsMode, TuiAction};

fn fixture() -> tempfile::TempDir {
    tempfile::tempdir_in(vapor_os::private_file::app_test_parent().unwrap()).unwrap()
}

// Exercise the shipping menu. No test can manufacture a previous mark or
// contact the local host. All persistence uses an isolated temporary folder.
fn select(id: &str, marks: Marks, change: Change) -> (TuiState, Arc<Request>) {
    let mut state = TuiState::new(
        Default::default(),
        GraphicsMode::UnicodeTruecolor,
        "Rex",
        "Local",
    );
    let state_name = if change == Change::Stop {
        "working"
    } else {
        "idle"
    };
    let task = serde_json::from_value(json!({
        "id":id, "host_id":"north", "session_id":"wrapper", "title":"Session subject",
        "state":state_name, "provider":"codex", "project":"Terminal", "pid":412,
        "prompt":"Private prompt", "cwd":"/demo/terminal", "headline":"Private result",
        "created_at_secs":12, "updated_at_secs":20,
        "rex_session":"studio", "rex_window":"view", "rex_block":"left"
    }))
    .unwrap();
    state.handle_key(Char('1'));
    state.update_tasks(vec![task]);
    state.set_session_marks(Some(marks));
    if change == Change::Restore {
        state.handle_key(Char('a'));
    }
    state.handle_key(Char('.'));
    state.handle_key(End);
    match change {
        Change::Stop | Change::Archive => {
            assert_eq!(state.handle_key(Enter), None);
            state.handle_key(Down);
        }
        Change::Pin => {
            state.handle_key(Up);
        }
        Change::Restore => {}
    }
    let Some(TuiAction::SessionMark(request)) = state.handle_key(Enter) else {
        panic!("missing {change:?} request")
    };
    assert_eq!(request.change, change);
    assert!(state.session_mark_current(&request));
    (state, request)
}

#[test]
fn selection_binds_exact_host_wrapper_times_process_and_rex_pane() {
    let (_, request) = select("task-a", Marks::default(), Change::Archive);
    let (path, body) = selection(&request, "north").unwrap();
    assert_eq!(path, "/v1/tasks/task-a/archive");
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "action":"archive", "host_id":"north", "session_id":"wrapper", "pid":412,
            "created_at_secs":12, "updated_at_secs":20,
            "rex_session":"studio", "rex_window":"view", "rex_block":"left"
        })
    );
    assert!(selection(&request, "south").is_none());
    assert!(selection(&request, "").is_none());
    for id in [
        "",
        "../x",
        ".",
        "..",
        "x?owner=me",
        "x%2fy",
        "mission-reserved",
        &"a".repeat(257),
    ] {
        let mut changed = (*request).clone();
        changed.task.id = id.into();
        assert!(selection(&changed, "north").is_none());
    }
    let (_, stop) = select("id", Marks::default(), Change::Stop);
    let (_, body) = selection(&stop, "north").unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["action"],
        "stop"
    );
    let (_, pin) = select("id", Marks::default(), Change::Pin);
    assert!(selection(&pin, "north").is_none());
}

#[test]
fn no_extra_or_ambiguous_data_can_confirm_a_close() {
    assert_eq!(decode(br#"{"outcome":"closed"}"#), Some(Outcome::Closed));
    assert_eq!(decode(br#"{"outcome":"working"}"#), Some(Outcome::Working));
    assert_eq!(
        decode(br#" {"outcome":"stop_requested"} "#),
        Some(Outcome::StopRequested)
    );
    for text in [
        "",
        r#""closed""#,
        r#"["closed"]"#,
        r#"{"outcome":"unknown"}"#,
        r#"{"outcome":"closed","id":"different"}"#,
        r#"{"outcome":"closed"} {}"#,
        r#"{"outcome":"working","outcome":"closed"}"#,
        r#"{"outcome":{"closed":null}}"#,
        &format!(r#"{}{{"outcome":"closed"}}"#, " ".repeat(129)),
    ] {
        assert_eq!(decode(text.as_bytes()), None, "{text}");
    }
}

#[cfg(unix)]
#[test]
fn an_inherited_descriptor_does_not_extend_a_terminal_write() {
    let temp = fixture();
    let dir = temp.path().join("grid");
    let (_, pin) = select("task-alpha", Marks::default(), Change::Pin);
    let guard = locked(&dir).unwrap();
    // A child between fork and exec still refers to the open file.
    let inherited = guard.0.try_clone().unwrap();
    assert!(write(&dir, &pin).is_err());
    drop(guard);
    let pinned = write(&dir, &pin).unwrap();
    assert_eq!(read(&dir).unwrap(), pinned);
    drop(inherited);
}

// spec[verify session.grid.pin] spec[verify session.archive.reversible+2]
#[test]
fn private_marks_survive_restarts_and_do_not_overwrite_another_terminal() {
    let temp = fixture();
    let dir = temp.path().join("grid");
    let path = dir.join(FILE);
    assert_eq!(read(&dir).unwrap(), Marks::default());
    assert!(!dir.exists());
    let (_, pin) = select("task-alpha", Marks::default(), Change::Pin);
    let (_, other) = select("task-beta", Marks::default(), Change::Archive);
    let (_, stop) = select("task-stop", Marks::default(), Change::Stop);
    assert!(write(&dir, &stop).is_err());
    assert!(!path.exists());
    let lock = locked(&dir).unwrap();
    assert!(write(&dir, &pin).is_err());
    assert!(!path.exists());
    drop(lock);
    let pinned = write(&dir, &pin).unwrap();
    assert!(write(&dir, &pin).is_err());
    assert_eq!(read(&dir).unwrap(), pinned);
    let both = write(&dir, &other).unwrap();
    assert_eq!(read(&dir).unwrap(), both);
    let bytes = fs::read_to_string(&path).unwrap();
    for private in [
        "alpha",
        "beta",
        "north",
        "wrapper",
        "Private",
        "Session subject",
        "studio",
    ] {
        assert!(!bytes.contains(private));
    }
    let (archive, restore) = select("task-beta", read(&dir).unwrap(), Change::Restore);
    assert!(archive.showing_archive());
    assert_eq!(archive.sessions.total_matching, 1);
    assert_eq!(write(&dir, &restore).unwrap(), pinned);
    let (grid, unpin) = select("task-alpha", read(&dir).unwrap(), Change::Pin);
    assert_eq!(grid.sessions.sections[0].title, "Pinned");
    assert_eq!(write(&dir, &unpin).unwrap(), Marks::default());
    assert_eq!(read(&dir).unwrap(), Marks::default());
}

#[test]
fn malformed_or_oversize_records_remain_untouched() {
    let temp = fixture();
    let dir = temp.path().join("grid");
    let path = dir.join(FILE);
    let (_, pin) = select("task-alpha", Marks::default(), Change::Pin);
    write(&dir, &pin).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    let entry = &original[1..original.len() - 1];
    for invalid in [
        String::new(),
        "[]".into(),
        format!("{{{entry},{entry}}}"),
        original.replace(&original[2..66], &"A".repeat(64)),
        r#"{"bad":{"pinned":true,"archived":false}}"#.into(),
        original.replace("true", "false"),
        " ".repeat(MAX as usize + 1),
    ] {
        fs::write(&path, &invalid).unwrap();
        assert!(read(&dir).is_err());
        assert!(write(&dir, &pin).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
}

// spec[verify session.archive.stop-before-close] spec[verify session.archive.close-owned-pane]
#[tokio::test]
async fn unconfirmed_or_superseded_actions_never_hide_a_session() {
    let temp = fixture();
    for (action, receipt) in [
        (Change::Stop, Some(Outcome::StopRequested)),
        (Change::Stop, Some(Outcome::Closed)),
        (Change::Archive, None),
        (Change::Archive, Some(Outcome::Working)),
        (Change::Archive, Some(Outcome::StopRequested)),
        (Change::Archive, Some(Outcome::Closed)),
    ] {
        let (mut state, request) = select("live", Marks::default(), action);
        if receipt == Some(Outcome::Closed) {
            let mut other = request.task.clone();
            other.rex_block = Some("new".into());
            state.update_tasks(vec![other]);
        }
        let (tx, rx) = oneshot::channel();
        let mut client = SessionMarks {
            dir: Some(temp.path().join("grid")),
            pending: Some(Pending {
                request: request.clone(),
                rx,
            }),
            ..Default::default()
        };
        assert!(tx.send(Reply::Host(receipt)).is_ok());
        assert!(client.collect(&mut state, true, &Handle::current()));
        assert!(!state.session_mark_current(&request));
        assert!(client.pending.is_none());
        assert_eq!(state.sessions.total_matching, 1);
        assert!(!temp.path().join("grid").exists());
    }
}

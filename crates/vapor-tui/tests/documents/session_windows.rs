// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Same invented sequence as vapor-spec 20404009, fixtures/session-grid/windows.json.
//! Only the event prefix can reach the renderer. Snapshots are the answer key.

use super::*;
use crossterm::event::KeyCode::*;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use vapor_app_core::{InputMode, SessionBucket};
use vapor_proto::TaskState;
use vapor_tui::app::marks::{Change, Marks, Request};

fn feed(events: &[Value], minute: i64) -> Vec<TaskRecord> {
    let mut tasks = BTreeMap::new();
    for e in events
        .iter()
        .take_while(|e| e[0].as_i64().unwrap() <= minute)
    {
        let id = e[1].as_str().unwrap();
        let text = e[3].as_str().unwrap_or_default();
        let time = (100 + e[0].as_i64().unwrap()) as u64 * 60;
        let event = e[2].as_str().unwrap();
        if event == "opened" {
            let mut row = task(id, text, "working");
            row.host_id = Some(vapor_proto::HostId("studio".into()));
            row.session_id = Some(vapor_proto::SessionId(format!("wrapper-{id}")));
            row.created_at_secs = time;
            row.headline.clear();
            row.prompt = text.into();
            tasks.insert(id, row);
        }
        if event == "closed-in-rex" {
            tasks.remove(id).unwrap();
            continue;
        }
        let row = tasks.get_mut(id).unwrap();
        match event {
            "opened" => {}
            "working" => {
                row.attention = None;
                row.state = TaskState::Working;
            }
            "finished" => {
                row.state = TaskState::Idle;
                row.headline = text.into();
            }
            "request" => {
                row.attention = Some(TaskAttention {
                    kind: AttentionKind::Question,
                    message: text.into(),
                    since_secs: time,
                })
            }
            "ended" => row.state = TaskState::Exited,
            // These choices are exercised through the menu, never the feed.
            "archived" | "unarchived" | "close-unconfirmed" => continue,
            other => panic!("unknown event {other}"),
        }
        row.updated_at_secs = time;
    }
    tasks.into_values().collect()
}

fn find(state: &mut TuiState, text: &str, expected: &str) {
    if state.detail_open {
        state.handle_key(Esc);
    }
    if !state.sessions.query.is_empty() {
        state.handle_key(Esc);
    }
    state.handle_key(Char('/'));
    for c in text.chars() {
        state.handle_key(Char(c));
    }
    assert_eq!(
        state.sessions.total_matching, 1,
        "query {}",
        state.sessions.query
    );
    state.handle_key(Enter);
    assert_eq!(state.selected_task().unwrap().id, expected);
}

fn verify(state: &TuiState, answer: &Value) {
    let mut active = Vec::new();
    let mut recent = Vec::new();
    for row in state.sessions.sections.iter().flat_map(|s| &s.rows) {
        let task = &row.task;
        if row.bucket == SessionBucket::Recent {
            recent.push(task.id.as_str());
        } else {
            active.push(task.id.as_str());
        }
        if let Some(question) = answer["questions"].get(&task.id) {
            assert_eq!(task.attention.as_ref().unwrap().message, *question);
        } else {
            assert!(task.attention.is_none());
        }
    }
    active.sort();
    recent.sort();
    let minutes = answer["minute"].as_i64().unwrap();
    assert_eq!(
        answer["active"],
        serde_json::json!(active),
        "minute {minutes}"
    );
    assert_eq!(
        answer["recent"],
        serde_json::json!(recent),
        "minute {minutes}"
    );
    let opened = state.selected_task().unwrap();
    assert_eq!(
        answer["open"],
        serde_json::json!([opened.id, opened.headline])
    );
    let mut archive = state.clone();
    archive.handle_key(Char('a'));
    assert!(archive.showing_archive());
    let ids: Vec<_> = archive
        .sessions
        .sections
        .iter()
        .flat_map(|s| s.rows.iter().map(|r| &r.task.id))
        .collect();
    assert_eq!(answer["archive"], serde_json::json!(ids));
}

fn archive_menu(state: &mut TuiState) {
    state.handle_key(Char('.'));
    state.handle_key(End);
    assert_eq!(state.handle_key(Enter), None);
    assert_eq!(state.editor, InputMode::ContextMenu);
}

fn accept(state: &mut TuiState, expected: Change) -> Arc<Request> {
    state.handle_key(Down);
    let Some(TuiAction::SessionMark(req)) = state.handle_key(Enter) else {
        panic!("missing {expected:?}")
    };
    assert_eq!(req.change, expected);
    assert!(state.session_mark_current(&req));
    req
}

fn save(state: &mut TuiState, marks: &mut Marks, request: &Arc<Request>) {
    assert!(marks.apply(request));
    assert!(marks.valid());
    state.finish_session_mark(request, Some(marks.clone()), "Saved");
}

// spec[verify ui.terminal.parity] spec[verify platform.launch.mvp]
// spec[verify session.grid.pin] spec[verify session.archive.reversible+2]
// spec[verify session.archive.close-owned-pane] spec[verify session.archive.stop-before-close]
#[test]
fn find_session_then_recover_the_invoice_draft_after_resizing_and_an_unconfirmed_close() {
    let sample: Value = serde_json::from_str(include_str!("session-windows.json")).unwrap();
    let events = sample["events"].as_array().unwrap();
    let answers = &sample["snapshots"];
    let mut state = compact_sessions(feed(events, 0));
    let mut marks = Marks::default();
    state.set_session_marks(Some(marks.clone()));
    state.enable_session_input(true);
    state.set_terminal_width(120);
    find(&mut state, "spreadsheet", "csv");
    state.handle_key(Esc);
    verify(&state, &answers[0]);
    state.handle_key(Char('.'));
    state.handle_key(End);
    state.handle_key(Up);
    let Some(TuiAction::SessionMark(pin)) = state.handle_key(Enter) else {
        panic!("missing pin")
    };
    assert_eq!(pin.change, Change::Pin);
    save(&mut state, &mut marks, &pin);
    assert_eq!(state.sessions.sections[0].title, "Pinned");
    assert!(matches!(
        state.handle_key(Char('i')),
        Some(TuiAction::SessionInput(_))
    ));
    let draft = "Use full precision";
    state.paste_reply(draft);
    let screen = checkpoint(&state, 120, "invoice-draft.svg");
    // One title in the list and one above the draft.
    assert_eq!(
        screen.matches("Export invoices as a spreadsheet").count(),
        2,
        "{screen}"
    );
    assert!(
        screen.contains(draft) && screen.contains("euros"),
        "{screen}"
    );
    state.handle_key(Esc);
    state.update_tasks(feed(events, 15));
    find(&mut state, "printing", "pdf");
    state.handle_key(Esc);
    verify(&state, &answers[1]);
    let screen = checkpoint(&state, 120, "invoice-print.svg");
    assert!(
        screen.contains("one page") && screen.contains("Keep the fade?") && !screen.contains(draft),
        "{screen}"
    );

    find(&mut state, "music", "sound");
    state.handle_key(Esc);
    state.set_terminal_width(30);
    archive_menu(&mut state);
    let screen = checkpoint(&state, 30, "invoice-stop.svg");
    assert!(
        screen.contains("Stop") && screen.contains("Cancel"),
        "{screen}"
    );
    assert_eq!(state.handle_key(Enter), None);
    assert_eq!(state.editor, InputMode::Normal);
    assert_eq!(state.selected_task().unwrap().id, "sound");

    state.update_tasks(feed(events, 36));
    find(&mut state, "printing", "pdf");
    archive_menu(&mut state);
    let close = accept(&mut state, Change::Archive);
    state.finish_session_mark(&close, None, "Close not confirmed");
    assert_eq!(state.selected_task().unwrap().id, "pdf");
    find(&mut state, "spreadsheet", "csv");
    state.set_terminal_width(128);
    state.handle_key(Esc);
    state.update_tasks(feed(events, 45));
    verify(&state, &answers[2]);
    state.handle_key(Char('i'));
    let screen = checkpoint(&state, 128, "invoice-yen.svg");
    assert!(
        screen.contains(draft) && screen.contains("yen too") && screen.contains("Recent"),
        "{screen}"
    );
    state.handle_key(Esc);

    state.update_tasks(feed(events, 60));
    find(&mut state, "music", "sound");
    state.handle_key(Esc);
    archive_menu(&mut state);
    let archive = accept(&mut state, Change::Archive);
    save(&mut state, &mut marks, &archive);
    verify(&state, &answers[3]);
    state.handle_key(Char('a'));
    state.set_terminal_width(54);
    state.handle_key(Char('.'));
    let screen = checkpoint(&state, 54, "invoice-archive.svg");
    assert!(
        screen.contains("Unarchive") && !screen.contains("invoices"),
        "{screen}"
    );
    let Some(TuiAction::SessionMark(restore)) = activate_label(&mut state, &screen, "Unarchive")
    else {
        panic!()
    };
    assert_eq!(restore.change, Change::Restore);
    save(&mut state, &mut marks, &restore);
    assert_eq!(state.sessions.total_matching, 0);
    state.handle_key(Esc);
    state.update_tasks(feed(events, 75));
    assert_eq!(state.sessions.sections[0].title, "Pinned");
    state.handle_key(Down);
    verify(&state, &answers[4]);
    state.handle_key(Enter);
    let screen = checkpoint(&state, 54, "invoice-restored.svg");
    assert_eq!(
        screen.matches("Remove a click in the music loop").count(),
        1,
        "{screen}"
    );
    assert!(
        screen.contains("Ended · The loop plays without a click.")
            && !screen.contains("i Reply")
            && !screen.contains(draft),
        "{screen}"
    );
    state.handle_key(Esc);
    state.handle_key(Up);
    state.handle_key(Enter);
    state.handle_key(Char('i'));
    assert!(session_frame(&state).contains(draft));
}

#[test]
fn a_distinct_request_stays_below_the_session_title() {
    let mut item = task("sound", "Remove a click", "idle");
    item.prompt = "Remove a click in the music loop".into();
    item.headline.clear();
    let mut state = compact_sessions(vec![item]);
    state.handle_key(Enter);
    let screen = session_frame(&state);
    assert_eq!(screen.matches("Remove a click").count(), 2, "{screen}");
    assert!(screen.contains("in the music loop"), "{screen}");
}

#[test]
fn stopping_leaves_work_visible_and_confirmation_never_moves_to_a_changed_target() {
    let mut row = host_session("north");
    row.pid = Some(123);
    let mut state = compact_sessions(vec![row.clone()]);
    let mut marks = Marks::default();
    state.set_session_marks(Some(marks.clone()));
    archive_menu(&mut state);
    let stop = accept(&mut state, Change::Stop);
    assert!(!marks.apply(&stop));
    state.finish_session_mark(&stop, None, "Stop requested");
    assert_eq!(state.sessions.total_matching, 1);
    for i in 0..6 {
        let mut changed = row.clone();
        archive_menu(&mut state);
        state.handle_key(Down);
        match i {
            0 => changed.pid = Some(567),
            1 => changed.updated_at_secs += 1,
            2 => changed.rex_block = Some("replacement".into()),
            3 => changed.created_at_secs += 1,
            4 => changed.state = TaskState::Idle,
            _ => changed.host_id = Some(vapor_proto::HostId("south".into())),
        }
        state.update_tasks(vec![changed]);
        assert_eq!(state.editor, InputMode::Normal);
        assert!(!matches!(
            state.handle_key(Enter),
            Some(TuiAction::SessionMark(_))
        ));
        state.handle_key(Esc);
        state.update_tasks(vec![row.clone()]);
    }
    archive_menu(&mut state);
    state.set_session_marks(None);
    assert_eq!(state.editor, InputMode::Normal);
    assert!(!state.showing_archive());
    state.handle_key(Char('a'));
    assert!(!state.showing_archive());
}

#[test]
fn starting_from_a_filtered_archive_only_leaves_it_after_a_successful_send() {
    let mut state = compact_sessions(vec![task("old", "Invoice records", "exited")]);
    let mut marks = Marks::default();
    state.set_session_marks(Some(marks.clone()));
    archive_menu(&mut state);
    let archive = accept(&mut state, Change::Archive);
    save(&mut state, &mut marks, &archive);
    state.handle_key(Char('a'));
    find(&mut state, "invoice", "old");
    state.handle_key(Char('n'));
    let prompt = "Check the release";
    state.paste_draft(prompt);
    assert_eq!(
        state.handle_key(Enter),
        Some(TuiAction::Dispatch(prompt.into()))
    );
    state.start_dispatch();
    state.finish_dispatch(prompt, Err("Send rejected".into()));
    assert!(state.showing_archive());
    assert_eq!(state.sessions.query, "invoice");
    assert_eq!(state.draft, prompt);
    assert_eq!(state.selected_task().unwrap().id, "old");
    assert_eq!(
        state.handle_key(Enter),
        Some(TuiAction::Dispatch(prompt.into()))
    );
    state.start_dispatch();
    state.finish_dispatch(prompt, Ok(task("new", prompt, "launching")));
    assert!(!state.showing_archive());
    assert_eq!(state.sessions.query, "");
    assert!(state.draft.is_empty());
    assert_eq!(state.selected_task().unwrap().id, "new");
    assert_eq!(state.sessions.total_matching, 1);
    state.handle_key(Char('a'));
    assert_eq!(state.selected_task().unwrap().id, "old");
}

#[test]
fn a_close_receipt_can_follow_the_exit_event_for_only_that_pane() {
    let mut row = host_session("studio");
    row.state = TaskState::Idle;
    row.pid = Some(918);
    row.rex_block = Some("block-a".into());
    let mut state = compact_sessions(vec![row.clone()]);
    state.set_session_marks(Some(Marks::default()));
    archive_menu(&mut state);
    let close = accept(&mut state, Change::Archive);
    assert!(state.session_mark_after_close(&close));
    let mut exited = row.clone();
    exited.state = TaskState::Exited;
    exited.updated_at_secs += 1;
    exited.headline = "Closed from Vapor".into();
    for i in 0..11 {
        let mut changed = exited.clone();
        match i {
            0 => changed.rex_block = Some("other".into()),
            1 => changed.pid = Some(919),
            2 => changed.state = TaskState::Working,
            3 => changed.host_id = None,
            4 => changed.session_id = None,
            5 => changed.updated_at_secs = row.updated_at_secs - 1,
            6 => changed.created_at_secs += 1,
            7 => bind_summary(&mut changed),
            8 => changed.rex_window = Some("new".into()),
            9 => {
                changed.attention = Some(TaskAttention {
                    kind: AttentionKind::Question,
                    message: "Wait for confirmation?".into(),
                    since_secs: 21,
                })
            }
            _ => changed.state = TaskState::Idle,
        }
        state.update_tasks(vec![changed]);
        assert!(!state.session_mark_after_close(&close), "case {i}");
    }
    state.update_tasks(vec![row, exited.clone()]);
    assert!(!state.session_mark_current(&close));
    assert!(!state.session_mark_after_close(&close));
    state.update_tasks(vec![exited.clone()]);
    assert!(!state.session_mark_current(&close));
    assert!(state.session_mark_after_close(&close));
    let mut marks = Marks::default();
    save(&mut state, &mut marks, &close);
    assert!(!state.session_mark_after_close(&close));
    assert_eq!(state.sessions.total_matching, 0);
    exited.state = TaskState::Working;
    state.update_tasks(vec![exited]);
    assert_eq!(state.sessions.total_matching, 1, "never hide live work");
}

#[test]
fn only_a_personal_grid_has_a_question_preview_and_never_an_approval_or_error() {
    for kind in [
        AttentionKind::Permission,
        AttentionKind::Auth,
        AttentionKind::Error,
        AttentionKind::Limit,
        AttentionKind::Question,
    ] {
        let mut row = host_session("studio");
        row.attention = Some(TaskAttention {
            kind,
            message: "Keep the fade?".into(),
            since_secs: 19,
        });
        let mut state = compact_sessions(vec![row]);
        assert!(!session_frame(&state).contains("Keep the fade?"));
        state.set_session_marks(Some(Marks::default()));
        assert_eq!(
            session_frame(&state).contains("Keep the fade?"),
            kind == AttentionKind::Question,
            "{kind:?}"
        );
        state.set_session_marks(None);
        assert!(!session_frame(&state).contains("Keep the fade?"));
    }
}

#[test]
fn simultaneous_edits_keep_an_unrelated_menu_and_dismiss_a_changed_confirmation() {
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.set_session_marks(Some(Marks::default()));
    let pin = |mut window: TuiState| {
        window.handle_key(Char('.'));
        window.handle_key(End);
        window.handle_key(Up);
        let Some(TuiAction::SessionMark(request)) = window.handle_key(Enter) else {
            panic!("missing pin action")
        };
        assert_eq!(request.change, Change::Pin);
        request
    };
    let same = pin(state.clone());
    let mut other = state.clone();
    let mut independent = host_session("studio");
    independent.id = "second".into();
    other.update_tasks(vec![independent]);
    let mut marks = Marks::default();
    assert!(marks.apply(&pin(other)));
    archive_menu(&mut state);
    state.handle_key(Down);
    state.set_session_marks(Some(marks.clone()));
    assert_eq!(state.editor, InputMode::ContextMenu);
    assert!(session_frame(&state).contains("Stop before archiving?"));
    assert!(marks.apply(&same));
    state.set_session_marks(Some(marks));
    assert_eq!(state.editor, InputMode::Normal);
    assert!(!matches!(
        state.handle_key(Enter),
        Some(TuiAction::SessionMark(_))
    ));
}

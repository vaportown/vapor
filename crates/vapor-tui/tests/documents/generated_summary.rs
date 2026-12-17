// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Each packaged host must reproduce these projections in test-turn-system-mission.py.
use super::{
    KeyCode as Key, TuiAction, activate_label, checkpoint, compact_sessions, start_chapters, task,
};
use serde_json::{from_str, from_value, json};
use std::sync::Arc;
use vapor_proto::{HostId, NATIVE_SESSION_FACET, ProviderKind, SessionId};

// spec[verify summary.reader.disclosure] spec[verify summary.media.render]
#[test]
fn reopen_a_generated_turn_and_its_diagrams_after_a_lost_read() {
    let mut replies: serde_json::Value = from_str(include_str!("generated-summary.json")).unwrap();
    let mut item = task("session-automatic", "Sample", "working");
    item.provider = ProviderKind::Claude;
    item.host_id = Some(HostId("workstation".into()));
    item.session_id = Some(SessionId("automatic".into()));
    item.facets.insert(
        NATIVE_SESSION_FACET.into(),
        json!({"provider":"claude","id":"00000000-0000-4000-8000-000000000022"}),
    );
    let mut state = compact_sessions(vec![item]);
    let request = state
        .summary_query("workstation", &["session-automatic".into()])
        .unwrap();
    assert!(state.apply_session_summaries(
        &request,
        Some(from_value(replies["compact"].take()).unwrap())
    ));
    let grid = checkpoint(&state, 54, "generated-grid.svg");
    assert!(grid.contains("Drafted the news."), "{grid}");
    let current = start_chapters(&mut state);
    assert!(state.finish_chapters(&current, Some(replies["ready"].take())));
    let latest = checkpoint(&state, 54, "generated-latest.svg");
    assert!(
        latest.contains("Release announcement") && latest.contains("Drafted the news."),
        "{latest}"
    );
    state.handle_key(Key::Left);
    assert_eq!(state.handle_key(Key::Enter), Some(TuiAction::ReadChapters));
    let prior = state.pending_chapters().unwrap().clone();
    assert_eq!(prior.expand, Some(1));
    assert!(state.finish_chapters(&prior, Some(replies["expanded"].take())));
    state.handle_key(Key::Tab);
    let expanded = checkpoint(&state, 54, "generated-turns.svg");
    assert!(
        expanded.contains("Checked the sample.")
            && expanded.contains("The second sample passed.")
            && !expanded.contains("S01"),
        "{expanded}"
    );

    let Some(TuiAction::ReadOriginal(first)) = state.handle_key(Key::Char('x')) else {
        panic!()
    };
    assert_eq!(first.turn, 2);
    state.finish_original(&first, None);
    state.set_terminal_width(30);
    let lost = checkpoint(&state, 30, "generated-offline.svg");
    assert!(
        lost.contains("unavailable") && lost.contains("r Retry"),
        "{lost}"
    );
    let Some(TuiAction::ReadOriginal(next)) = activate_label(&mut state, &lost, "r Retry") else {
        panic!()
    };
    assert_eq!(first, next);
    assert!(!Arc::ptr_eq(&first, &next));
    assert!(activate_label(&mut state, &lost, "r Retry").is_none());
    assert!(state.handle_key(Key::Char('r')).is_none());
    let full = from_value::<vapor_proto::chapters::TurnReport>(replies["full"].take()).unwrap();
    state.finish_original(&first, Some(full.clone()));
    let pending = checkpoint(&state, 30, "generated-pending.svg");
    assert!(
        pending.contains("Opening original") && !pending.contains("S01"),
        "{pending}"
    );
    state.finish_original(&next, Some(full));
    let opened = checkpoint(&state, 30, "generated-original.svg");
    assert!(
        opened.contains("Reviewed the second sample.")
            && opened.contains("S01")
            && !opened.contains("Private"),
        "{opened}"
    );
    state.handle_key(Key::Char('['));
    state.set_terminal_width(110);
    let last = checkpoint(&state, 110, "generated-last.svg");
    assert!(
        last.contains("32/32")
            && last.contains("S32 response latency by platform across repeated runs")
            && !last.contains("Private"),
        "{last}"
    );
    let Some(TuiAction::ReadAttachment {
        request,
        save: true,
    }) = state.handle_key(Key::Char('s'))
    else {
        panic!()
    };
    assert!(request.accepts(&from_value(replies["media"].take()).unwrap()));
    state.handle_key(Key::Esc);
    state.set_terminal_width(54);
    let back = checkpoint(&state, 54, "generated-back.svg");
    assert_eq!(expanded, back);
    assert_eq!(
        state.handle_key(Key::Char('x')),
        Some(TuiAction::ReadOriginal(first))
    );
}

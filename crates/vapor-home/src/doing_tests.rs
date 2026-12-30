// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::sample;
use crate::view::Piece;
use vapor_proto::home::Now;

fn cx(width: u16) -> Cx {
    Cx {
        width,
        rows: 40,
        room: None,
        tall: true,
        foot: true,
        tiles: false,
        beside: None,
        focused: false,
        now: sample::NOW,
        utc_offset: 0,
        pictures: false,
    }
}

/// The row under the first session of the busy day while this goes on.
fn shown(live: Vec<Live>, width: u16) -> String {
    let mut home = sample::busy();
    let session = home.sessions[0].clone();
    home.live = vec![Now {
        id: session.id.clone(),
        live,
    }];
    line(&session, home.live(&session.id), &home, &cx(width), width).text()
}

// [sessions.live]
#[test]
fn a_result_names_its_repository_only_when_known() {
    assert_eq!(pull_label(Some("demo/api"), 7), "demo/api#7");
    assert_eq!(pull_label(Some("demo/\nwrong"), 7), "PR #7");
    assert_eq!(pull_label(None, 7), "PR #7");
}

// [sessions.live]
#[test]
fn a_pull_request_with_conflicts_stands_out() {
    let mut home = sample::busy();
    let session = home.sessions[0].clone();
    let mut row = |state, width| {
        let pull = Live::Pull {
            repo: None,
            number: 418,
            state,
            passed: 2,
            checks: 7,
        };
        home.live = vec![Now {
            id: session.id.clone(),
            live: vec![pull],
        }];
        let row = line(&session, home.live(&session.id), &home, &cx(width), width);
        let amber = row
            .left
            .iter()
            .any(|piece| matches!(piece, Piece::Text { tone, .. } if *tone == Tone::Caution));
        (row.text(), amber)
    };
    let conflicts = PullState::Conflicting;
    assert_eq!(row(conflicts, 25), ("PR #418 has conflicts".into(), true));
    assert_eq!(row(conflicts, 9), ("#418 ✗".into(), true));
    assert_eq!(row(PullState::Failed, 9), ("#418 ✗".into(), false));
}

#[test]
fn the_least_important_words_go_first_and_no_word_is_cut_in_the_middle() {
    let live = || {
        let steps = Live::Steps {
            name: "flaky-upload".into(),
            done: 4,
            of: 8,
        };
        let pull = Live::Pull {
            repo: None,
            number: 418,
            state: PullState::Checking,
            passed: 2,
            checks: 7,
        };
        vec![steps, pull, Live::Beside(12)]
    };
    let rows: Vec<_> = [77, 60, 50, 36, 30, 20, 6]
        .into_iter()
        .map(|width| shown(live(), width))
        .collect();
    assert_eq!(
        rows,
        [
            "flaky-upload 4/8 · PR #418 checks 2/7 · fix-upload-lock  12 in the background",
            "flaky-upload 4/8 · PR #418 checks 2/7  12 in the background",
            "flaky-upload 4/8 · PR #418 checks 2/7  12 bg",
            "flaky-upload 4/8 · #418 2/7  12 bg",
            "flaky-upload 4/8 · #418 2/7",
            "flaky-upload 4/8",
            "4/8",
        ]
    );
}

// [sessions.live]
#[test]
fn a_change_of_the_session_itself_stands_alone_in_every_state() {
    let mut home = sample::busy();
    let mut session = home.sessions[0].clone();
    let states = [
        SessionState::Working,
        SessionState::NeedsYou,
        SessionState::WaitingForUsage { until: None },
        SessionState::Done,
    ];
    for (change, words) in [
        (Changing::Switching, vapor_proto::SWITCHING_LOGIN),
        (Changing::Compacting, "Compacting its conversation"),
        (Changing::Login("claude-b".into()), "Moving to Claude clb"),
        (Changing::Login("codex-a".into()), "Moving to Codex coa"),
        (Changing::Login("gone".into()), "Moving to another login"),
        (Changing::Reopening, "Reopening"),
    ] {
        home.live = vec![Now {
            id: session.id.clone(),
            live: vec![
                Live::Doing("Editing upload_test.rs".into()),
                Live::Changing(change),
                Live::Beside(3),
            ],
        }];
        for state in states {
            session.state = state;
            for width in [38, 40, 58, 60, 78, 80] {
                let row = line(&session, home.live(&session.id), &home, &cx(width), width);
                assert_eq!(row.text(), words, "{state:?} at {width}");
                assert!(row.text().width() <= usize::from(width));
                let tile_row = above(&session, &home, width).unwrap();
                assert_eq!(tile_row.text(), words, "{state:?} at {width}");
                assert!(tile_row.text().width() <= usize::from(width));
            }
        }
    }
}

// [sessions.live]
#[test]
fn a_session_that_works_always_has_something_to_say() {
    // An earlier daemon never sends what goes on.
    assert!(shown(Vec::new(), 60).contains("fix-upload-lock"));
    let home = sample::busy();
    let mut session = home.sessions[0].clone();
    session.branch = Some("feature/restore-last-session-from-history".into());
    let row = line(&session, &[], &home, &cx(22), 22).text();
    assert!(row.starts_with("feature/") && row.ends_with('…'), "{row:?}");
}

#[test]
fn a_tile_has_what_goes_on_above_the_summary_and_not_in_it() {
    let home = sample::busy();
    let above = |id: &str| {
        let row = above(home.session(id).unwrap(), &home, 47)?;
        Some(row.text())
    };
    let works = "flaky-upload 4/8 · Editing upload_test.rs  3 bg";
    assert_eq!(above("s0").as_deref(), Some(works));
    // The badge and the last row carry the project and branch.
    assert_eq!(above("s9"), None);
    // The pull request of a finished session went on without it.
    assert_eq!(above("s5").as_deref(), Some("PR #402 merged"));
    assert_eq!(above("s6"), None);
    // The question of this one stands there instead.
    assert_eq!(above("s2"), None);
}

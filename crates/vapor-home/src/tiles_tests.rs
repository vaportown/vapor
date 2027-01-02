// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::keys::Input;
use crate::layout::{Frame, Region, Row};
use crate::paint::Canvas;
use crate::sample::{NOW, busy, rough};
use crate::saved::Saved;
use crate::screen::{Effect, Screen, parts};
use crate::theme::Theme;
use crate::view::Which;
use proptest::prelude::*;
use std::collections::BTreeSet;
use vapor_proto::dispatch::Launched;
use vapor_proto::home::{
    Changing, Effort, HomeEvent, HomeRequest, Live, MomentLine, Now, PullState,
};

fn cx(width: u16, rows: u16) -> Cx {
    Cx {
        width,
        rows,
        focused: false,
        now: NOW,
        utc_offset: 0,
        pictures: false,
        room: None,
        tall: false,
        foot: true,
        tiles: true,
        beside: None,
    }
}

/// The upload test, as the daemon sends it.
fn upload() -> Recent {
    #[derive(serde::Deserialize)]
    struct Fixture {
        event: HomeEvent,
    }
    let text = include_str!("../../vapor-proto/fixtures/home-recent-v1.json");
    let fixture: Fixture = serde_json::from_str(text).unwrap();
    let HomeEvent::Change(change) = fixture.event else {
        panic!("the fixture holds a change");
    };
    change.recent.into_iter().next().unwrap()
}

fn moment(kind: MomentKind, text: &str) -> Moment {
    Moment {
        at: NOW,
        kind,
        open: false,
        text: text.into(),
        lines: Vec::new(),
        added: None,
        removed: None,
    }
}

fn session(state: SessionState) -> Session {
    let home = busy();
    Session {
        state,
        ..home.session("s0").unwrap().clone()
    }
}

/// The words of each row, without the spaces at its end.
fn text(rows: &[Line]) -> Vec<String> {
    let row = |line: &Line| line.text().trim_end().to_owned();
    rows.iter().map(row).collect()
}

fn upload_tile(rows: u16) -> Vec<Line> {
    let session = session(SessionState::Working);
    tile(&session, Some(&upload()), &busy(), &cx(49, rows))
}

// [sessions.live] The same summary has different value before and after the turn ends.
#[test]
fn compact_cards_keep_the_result_at_rest_and_live_work_during_a_turn() {
    let mut home = busy();
    let mut s = session(SessionState::Done);
    s.title = "Fix retries".into();
    s.summary = "**Retries pass.**".into();
    home.live = vec![Now {
        id: s.id.clone(),
        live: vec![Live::Pull {
            repo: None,
            number: 81,
            state: PullState::Ready,
            passed: 6,
            checks: 6,
        }],
    }];
    for width in [34, 40, 60, 80] {
        let show = |s: &Session, rows| text(&tile(s, None, &home, &cx(width, rows)));
        for state in [SessionState::Done, SessionState::Closed] {
            s.state = state;
            assert_eq!(show(&s, 2)[1], "Retries pass.");
            let lines = show(&s, 4);
            assert_eq!(lines[1], "Retries pass.");
            assert!(lines[2].contains("#81"));
        }
        s.state = SessionState::Working;
        let lines = show(&s, 4);
        assert_eq!(lines.len(), 2);
        assert!(lines[1].contains("#81"));
    }
}

// [sessions.chapters] The digest writer can lag behind a complete reply.
#[test]
fn a_completed_turn_outranks_an_earlier_digest() {
    let mut home = busy();
    let mut row = session(SessionState::Done);
    row.summary = "Tests passed.".into();
    row.summary_at = Some(100);
    home.recent = vec![
        serde_json::from_value(serde_json::json!({
            "session":row.id,"seq":7, "moments":[
                {"at":100,"kind":"asked","text":"Test locally."},
                {"at":115,"kind":"said","text":"All green."},
                {"at":120,"kind":"asked","text":"Test in CI."},
                {"at":130,"kind":"said","text":"Tests failed.\n\nDetails."}
            ]
        }))
        .unwrap(),
    ];
    assert_eq!(Latest::new(&row, &home).summary, "");
    assert_eq!(summary(&row, &home), "Tests failed.");
    assert!(needs_excerpt(&row));
    row.summary_at = Some(120);
    row.summary = "CI failed on Linux.".into();
    assert_eq!(Latest::new(&row, &home).summary, row.summary);
    assert_eq!(summary(&row, &home), row.summary);
}

// [sessions.open] The list and reader agree when the saved result
// arrives before its digest, including after a trip back to the grid.
#[test]
fn finished_cards_wait_for_a_matching_answer_before_showing_the_digest() {
    let mut home = busy();
    let mut row = session(SessionState::Done);
    row.place = vapor_proto::home::Place::Nowhere;
    row.summary = "Tests passed.".into();
    row.summary_at = Some(100);
    home.needs.clear();
    home.live.clear();
    home.recent.clear();
    let card = |row: &Session, home: &Home| {
        text(&tile(row, home.recent(&row.id), home, &cx(40, 3))).join(" ")
    };
    assert!(!card(&row, &home).contains("Tests passed."));
    assert!(needs_excerpt(&row));
    home.recent.push(
        serde_json::from_value(serde_json::json!({
            "session":row.id,"seq":1, "turn":{"start":0,"asked_at":120,"answered":true},
            "moments":[{"at":130,"kind":"said","text":"Tests failed.\n\nSee CI."}]
        }))
        .unwrap(),
    );
    let pinned = card(&row, &home);
    assert!(
        pinned.contains("Tests failed.") && !pinned.contains("Tests passed."),
        "{pinned}"
    );
    row.summary_at = Some(120);
    row.summary = "Linux failed.".into();
    assert!(card(&row, &home).contains("Linux failed."));
    home.recent[0].moments.clear();
    assert!(!card(&row, &home).contains("Linux failed."));
}

// [sessions.live] An unanswered question is more urgent than the last outcome.
#[test]
fn compact_cards_put_the_request_before_distinct_context() {
    let mut home = busy();
    let mut s = session(SessionState::NeedsYou);
    s.title = "Ship".into();
    s.summary = "Tests passed.".into();
    let mut need = home.needs.remove(0);
    need.session = Some(s.id.clone());
    need.text = "Deploy to staging?".into();
    need.kind = NeedKind::Question;
    home.needs = vec![need];
    home.live.clear();
    let show = |s: &Session, rows| text(&tile(s, None, &home, &cx(40, rows)));
    assert_eq!(show(&s, 2)[1..], ["Deploy to staging?"]);
    let rows = show(&s, 3);
    assert_eq!(rows[1], "Deploy to staging?");
    assert!(rows[2].contains("Tests passed."));
    s.summary = "**Deploy to staging?**".into();
    assert_eq!(show(&s, 4)[1..], ["Deploy to staging?"]);
    s.summary = "Asks deploy to staging.".into();
    assert_eq!(show(&s, 4)[1..], ["Deploy to staging?"]);
    s.summary = "Deploy to staging? Tests passed.".into();
    assert_eq!(show(&s, 4)[1..], ["Deploy to staging?", "Tests passed."]);
    s.summary = "Tests passed.".into();
    s.state = SessionState::Done;
    s.turn_end = Some(TurnEnd::Input);
    let lines = show(&s, 3);
    assert!(lines[1].contains("Waiting for your input"));
    assert!(lines[2].contains("Tests passed."));
    s.state = SessionState::WaitingForUsage { until: None };
    s.turn_end = None;
    let lines = show(&s, 3);
    assert!(lines[1].contains("No usage left"));
    assert!(lines[2].contains("Tests passed."));
    s.summary = "No usage left. Tests passed.".into();
    assert_eq!(show(&s, 3), lines);
    s.summary = "No usage left.".into();
    assert_eq!(show(&s, 3).join(" ").matches("No usage left").count(), 1);
}

// [sessions.live] The wrapper's headline can reach Home as both the
// turn decision and the fallback summary before a digest arrives.
#[test]
fn a_session_card_shows_its_status_once_and_keeps_a_distinct_result() {
    let home = Home::empty();
    let mut s = session(SessionState::Done);
    s.title = "Check retries".into();
    for end in [TurnEnd::Checking, TurnEnd::Input] {
        s.turn_end = Some(end);
        let label = end.label();
        for width in [20, 34, 40, 60, 80] {
            for height in [3, 4, 12] {
                let show = |s: &Session| text(&tile(s, None, &home, &cx(width, height)));
                s.summary.clear();
                let once = show(&s);
                assert!(once.join(" ").contains(label), "{once:?}");
                for same in [
                    label.to_owned(),
                    format!(" **{label}** "),
                    format!("{label}."),
                ] {
                    s.summary = same;
                    assert_eq!(show(&s), once, "{width}x{height}");
                }
                if width >= 40 {
                    for separator in [". ", ".\n", "\n"] {
                        s.summary = format!("{label}{separator}Tests passed.");
                        assert_eq!(show(&s)[1..3], [label, "Tests passed."]);
                    }
                    s.summary = format!("{label} tomorrow.");
                    assert_eq!(show(&s)[2], s.summary);
                    s.summary = format!("{label}.\r\nTests passed. Ready to ship.");
                    assert_eq!(show(&s)[2], "Tests passed. Ready to ship.");
                }
            }
        }
    }
}

// [sessions.live] A login switch can supply both the live activity and
// the first summary. The reader and a short card need their own copy.
#[test]
fn a_live_step_does_not_repeat_its_own_summary() {
    let mut home = Home::empty();
    let mut s = session(SessionState::Working);
    s.title = "Fix retries".into();
    for (step, label) in [
        (
            Live::Changing(Changing::Switching),
            vapor_proto::SWITCHING_LOGIN,
        ),
        (Live::Doing("Reading tests".into()), "Reading tests"),
    ] {
        home.live = vec![Now {
            id: s.id.clone(),
            live: vec![step],
        }];
        for width in [20, 40, 60, 80] {
            for height in [2, 3, 6, 12] {
                let show = |s: &Session| text(&tile(s, None, &home, &cx(width, height)));
                s.summary.clear();
                let once = show(&s);
                assert!(once[1].starts_with(&label[..6]), "{once:?}");
                s.summary = label.into();
                assert_eq!(show(&s), once, "{width}x{height}");
                assert_eq!(Latest::new(&s, &home).summary, label);
                if width >= 40 && height >= 6 {
                    s.summary = "Tests passed.".into();
                    assert_eq!(show(&s)[1..3], [label, "Tests passed."]);
                }
            }
        }
    }
}

// [sessions.chapters] Only complete, repeated words can be dropped.
#[test]
fn a_question_prefix_cannot_cut_a_different_result_in_half() {
    let mut request = busy().needs.remove(1);
    request.text = "Run".into();
    assert_eq!(
        beside_request("Running 12 tests.", &request),
        "Running 12 tests."
    );
    request.text = "Run printf 'A. B'".into();
    assert_eq!(beside_request("Wants to run printf 'A. B'", &request), "");
    assert_eq!(
        beside_request("Wants to run printf 'A. B'. Tests passed.", &request),
        "Tests passed."
    );
    let different = "Wants to run printf 'A. C' first.";
    assert_eq!(beside_request(different, &request), different);
}

// [sessions.live] Rephrasing a question adds no context. Keep exact commands intact.
#[test]
fn a_card_does_not_repeat_the_command_or_question_in_its_summary() {
    let home = busy();
    for n in &home.needs {
        let Some(s) = n.session.as_deref().and_then(|id| home.session(id)) else {
            continue;
        };
        let shown = text(&tile(s, None, &home, &cx(80, 4))).join(" ");
        assert!(
            !shown.contains("Asks ") && !shown.contains("Wants to run "),
            "{shown}"
        );
        if n.kind == NeedKind::Permission {
            assert_eq!(shown.matches("rotate-keys.sh").count(), 1, "{shown}");
        }
    }
}

// [sessions.chapters] Never substitute a prior answer after a request or interruption.
#[test]
fn a_settled_card_without_a_digest_uses_only_a_current_final_reply() {
    let mut home = busy();
    home.live.clear();
    let mut s = session(SessionState::Done);
    s.title = "Retest".into();
    s.summary.clear();
    let mut recent = upload();
    recent.session.clone_from(&s.id);
    recent.moments = vec![moment(MomentKind::Said, "**Tests pass.**\n\nMore detail.")];
    home.recent = vec![recent];
    for (client, _) in Client::subscriptions() {
        s.client = client;
        let shown = |home: &Home| text(&tile(&s, home.recent(&s.id), home, &cx(40, 2)));
        assert_eq!(shown(&home)[1], "Tests pass.");
        home.recent[0]
            .moments
            .push(moment(MomentKind::Asked, "Try again"));
        assert_eq!(shown(&home).len(), 1);
        home.recent[0]
            .moments
            .push(moment(MomentKind::Update, "Starting"));
        assert_eq!(shown(&home).len(), 1);
        home.recent[0].moments.truncate(1);
    }
}

// [sessions.live] [screen.widths] [screen.tap]
#[test]
fn home_cards_use_two_title_and_two_summary_lines_before_clipping() {
    let mut home = busy();
    home.live.clear();
    let mut s = session(SessionState::Working);
    s.title = "Review the release notes for the new upload worker".into();
    s.summary = "Two new cases pass. The nightly test needs one more run.".into();
    for pictures in [false, true] {
        for width in [40, 60, 80] {
            let cx = Cx {
                pictures,
                ..cx(width, 4)
            };
            let rows = tile(&s, None, &home, &cx);
            let shown = text(&rows).join(" ");
            assert!(!shown.contains("clb") && !shown.contains("Opus"), "{shown}");
            let mark = if pictures { "(Claude)" } else { "Cld" };
            assert!(shown.contains(mark) && shown.contains("vapor"), "{shown}");
            let words = rows
                .iter()
                .map(|line| Line::new("", line.left.clone()).text())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                words.contains(&s.title) && words.contains(&s.summary),
                "{words}"
            );
            if width == 40 {
                assert_eq!(rows.len(), 4);
                assert_eq!(rows[1].join, Join::Space);
                assert_eq!(rows[3].join, Join::Space);
                assert!(rows[1].text().contains("vapor"));
            }
            for row in rows {
                assert_eq!(row.tap.as_ref().unwrap().0, "open s0");
                let cells = row
                    .left
                    .iter()
                    .chain(&row.right)
                    .map(Piece::width)
                    .sum::<usize>();
                let gap = 2 * usize::from(!row.left.is_empty() && !row.right.is_empty());
                assert!(
                    usize::from(row.indent) + cells + gap <= width.into(),
                    "{shown}"
                );
            }
        }
    }
}

// [screen.widths] [screen.tap] [missions.list]
#[test]
fn title_and_summary_continuations_open_their_own_card_on_home() {
    let mut home = busy();
    home.sessions.truncate(1);
    home.missions.truncate(1);
    home.live.clear();
    home.needs.clear();
    home.recently_closed = 0;
    let title = "Review the release notes for the upload worker";
    let summary = "Two new cases pass. The nightly test needs another run.";
    home.sessions[0].title = title.into();
    home.sessions[0].summary = summary.into();
    home.missions[0].title = title.into();
    home.missions[0].status = summary.into();
    home.missions[0].next_check = None;
    let mission = home.missions[0].id.clone();
    let saved = Saved::new(Some(home), serde_json::Map::new(), None);
    let mut screen = Screen::new(parts(), Some(saved), None);
    screen.clock(NOW, 0);
    for cols in [40, 60, 80, 144, 218] {
        screen.resize(cols, 52);
        let frame = screen.frame();
        let mut last = None;
        for (key, action) in [("s0", "open"), (mission.as_str(), "mission")] {
            let rows: Vec<_> = frame
                .rows
                .iter()
                .filter(|r| r.region == Region::Tiles && r.key == key)
                .collect();
            assert!((2..=4).contains(&rows.len()), "{cols} {key}: {rows:?}");
            if let Some(last) = last {
                assert!(
                    rows[0].y <= last + 6,
                    "{cols} columns left a gap before missions"
                );
            }
            last = rows.last().map(|row| row.y);
            if matches!(cols, 40 | 80) {
                assert_eq!(rows.len(), 4, "{cols} {key}: {rows:?}");
                assert_eq!((rows[1].join, rows[3].join), (Join::Space, Join::Space));
            }
            for row in rows {
                let hit = crate::targets::hit(frame, row.text.start, row.y).unwrap();
                assert_eq!(hit.tap.0, format!("{action} {key}"), "{cols}: {row:?}");
                assert!(
                    row.spots
                        .iter()
                        .all(|spot| !matches!(spot.what, crate::layout::What::Bar { .. }))
                );
            }
        }
    }
}

fn card_text(frame: &Frame, id: &str) -> String {
    use crate::layout::What;
    frame
        .rows
        .iter()
        .filter(|r| r.region == Region::Tiles && r.key == id)
        .flat_map(|r| {
            r.spots.iter().filter_map(|spot| match &spot.what {
                What::Words(words, _) if r.text.contains(&spot.x) => Some(words.as_str()),
                _ => None,
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// [sessions.live] [missions.list] [screen.widths] Two busy grids, with
// ten sessions and eighteen missions competing for the same height.
#[test]
fn both_lists_can_wrap_their_titles_and_updates_when_the_missions_scroll() {
    let home = crate::sample::packed();
    let saved = Saved::new(Some(home.clone()), serde_json::Map::new(), None);
    let mut screen = Screen::new(parts(), Some(saved), None);
    screen.clock(NOW, 0);
    screen.resize(164, 48);
    let frame = screen.frame();
    let session = &home.sessions[0];
    let mission = &home.missions[0];
    for (key, title, update) in [
        (&session.id, &session.title, &session.summary),
        (&mission.id, &mission.title, &mission.status),
    ] {
        let words = card_text(frame, key);
        assert!(words.contains(title), "{key}: {words}");
        assert!(words.contains(update), "{key}: {words}");
    }
}

// [missions.list] [screen.widths]
#[test]
fn mission_titles_use_available_rows_before_a_gap_even_on_a_busy_home() {
    let mut home = busy();
    home.needs.clear();
    let saved = Saved::new(Some(home.clone()), serde_json::Map::new(), None);
    let mut screen = Screen::new(parts(), Some(saved), None);
    screen.clock(NOW, 0);
    for (cols, rows) in [
        (40, 32),
        (60, 40),
        (80, 40),
        (144, 44),
        (160, 52),
        (200, 56),
    ] {
        screen.resize(cols, rows);
        let frame = screen.frame();
        for mission in home.missions.iter().take(if cols >= 144 { 5 } else { 2 }) {
            let words = card_text(frame, &mission.id);
            assert!(
                words.contains(&mission.title),
                "{cols}x{rows}, {}: {words}",
                mission.id
            );
            let update = if let Some(report) = &mission.summary.latest {
                assert!(words.contains("problem"), "{cols}x{rows}: {words}");
                assert!(!words.contains(&mission.status), "{cols}x{rows}: {words}");
                &report.text
            } else {
                &mission.status
            };
            assert!(
                words.contains(update),
                "{cols}x{rows}, {}: {words}",
                mission.id
            );
        }
    }
}

// [sessions.live]
#[test]
fn a_landing_rerun_replaces_the_old_check_in_the_tile_and_preview() {
    let mut session = session(SessionState::Done);
    session.title = "Upload".into();
    session.turn_end = Some(TurnEnd::Landing);
    session.summary = "demo/client#8 rerun passed".into();
    let mut home = busy();
    home.live = vec![Now {
        id: session.id.clone(),
        live: vec![Live::Pull {
            repo: None,
            number: 8,
            state: PullState::Failed,
            passed: 2,
            checks: 3,
        }],
    }];
    for width in [40, 80] {
        let cx = cx(width, 20);
        for rows in [
            tile(&session, None, &home, &cx),
            preview(&session, None, &[], &home, &cx),
        ] {
            let shown = text(&rows).join("\n");
            assert!(
                shown.contains("Landing · demo/client#8 rerun passed"),
                "{shown}"
            );
            assert!(!shown.contains("checks failed"), "{shown}");
        }
    }
}

// [sessions.options]
#[test]
fn the_preview_explains_missing_settings_before_reopening() {
    let mut closed = session(SessionState::Closed);
    for width in [40, 60, 80] {
        for missing in [true, false] {
            closed.uses_current_settings = missing;
            let rows = preview(&closed, None, &[], &busy(), &cx(width, 12));
            let words = text(&rows)
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(
                words.contains(
                    "No settings were saved for this session. It will use your current settings."
                ),
                missing,
                "{words}"
            );
        }
    }
}

#[test]
fn a_tile_says_what_a_session_does_what_it_said_and_what_it_did_since() {
    let rows = upload_tile(15);
    assert_eq!(
        text(&rows),
        [
            "● Fix the flaky upload test  vapor Cld 2m",
            "flaky-upload 4/8 · Editing upload_test.rs  3 bg",
            "Found the race: the retry starts before the",
            "lock is released.",
            "",
            "The retry starts before the lock is released,",
            "so two jobs write the same part.",
            "",
            "Edited  src/upload/queue.rs  +2  -2",
            "Ran     cargo test upload -- --count 50",
            "",
            "",
            "",
            "",
            "",
        ]
    );
    let open = Some(Tap("open s0".into()));
    assert!(rows.iter().all(|row| row.key == "s0" && row.tap == open));
}

// [sessions.live] [sessions.options] [screen.widths]
#[test]
fn only_the_preview_shows_the_dispatched_model_before_the_login_arrives() {
    let home = busy();
    let mut s = home.session("s9").unwrap().clone();
    s.effort = Some(Effort::Max);
    let login = s.login.take();
    for width in [40, 60, 80] {
        for pictures in [false, true] {
            let cx = Cx {
                pictures,
                ..cx(width, 12)
            };
            let client = if pictures { "(Codex)" } else { "Cdx" };
            for claimed in [None, login.clone()] {
                s.login = claimed;
                let tile = tile(&s, None, &home, &cx);
                let preview = preview(&s, None, &[], &home, &cx);
                let card = text(&tile).join(" ");
                assert!(card.contains(client) && !card.contains("Astra"), "{card}");
                let details = preview[1].text();
                assert!(
                    details.contains(client) && details.contains("Astra max"),
                    "{details}"
                );
            }
        }
    }
}

// [sessions.live] [sessions.options] [screen.widths]
#[test]
fn only_session_details_show_the_model_with_or_without_a_branch() {
    use Effort::{Max, Ultra, Xhigh};
    let home = busy();
    for (key, id, effort, ultra, label) in [
        ("s4", "gemini-4-neon-xhigh", Xhigh, false, "Neon xhigh"),
        ("s9", "gpt-6.3-astra", Ultra, false, "Astra ultra"),
        ("s9", "gpt-6.3-astra", Max, true, "Astra ultra"),
        ("s9", "gpt-6.3-astra", Max, false, "Astra max"),
    ] {
        let mut s = home.session(key).unwrap().clone();
        s.state = SessionState::Working;
        s.effort = Some(effort);
        s.ultra = ultra;
        s.launch = Some(Launched {
            client: s.client,
            model: id.into(),
            effort: s.effort,
            changed: true,
        });
        for width in [40, 50, 60, 80] {
            for pictures in [false, true] {
                let cx = Cx {
                    pictures,
                    ..cx(width, 3)
                };
                for branch in [Some("fix-upload-lock"), None] {
                    s.branch = branch.map(String::from);
                    let rows = tile(&s, None, &home, &cx);
                    let card = text(&rows).join(" ");
                    assert!(
                        !card.contains(label) && !card.contains("fix-upload-lock"),
                        "{card}"
                    );
                    let detail = fit::line(identity(&s, &home, &cx), super::branch(&s), width);
                    assert_eq!(
                        detail.left.last(),
                        Some(&Piece::new(Tone::Dim, label)),
                        "{width}: {detail:?}"
                    );
                    if width >= 50 && branch.is_some() {
                        assert!(detail.text().ends_with("fix-upload-lock"));
                    }
                }
            }
        }
    }
}

// [prompt.newest] [sessions.options]
#[test]
fn session_column_numbers_only_known_older_releases() {
    let mut home = busy();
    let mut s = home.session("s9").unwrap().clone();
    s.launch = Some(Launched {
        client: s.client,
        model: "gpt-6.3-astra-2026-12-01".into(),
        effort: s.effort,
        changed: false,
    });
    for (release, newest, expected) in [
        (None, None, "Astra high"),
        (Some("gpt-6.3-astra"), None, "Astra high"),
        (Some("gpt-6.3-astra-2026-12-15"), None, "Astra high"),
        (Some("gpt-6.10-astra"), None, "Astra 6.3 high"),
        (
            Some("gpt-6.3-astra"),
            Some("gpt-6.4-astra"),
            "Astra 6.3 high",
        ),
        (Some("gpt-6.2-astra"), None, "Astra high"),
        (Some("bad-release"), None, "Astra high"),
        (Some("gpt-7-sol"), None, "Astra high"),
    ] {
        let model = home
            .models
            .iter_mut()
            .flat_map(|r| &mut r.models)
            .find(|m| m.family == Family::Astra)
            .unwrap();
        model.release = release.map(String::from);
        model.newest = newest.map(String::from);
        let words = fit::line(identity(&s, &home, &cx(60, 3)), vec![], 60);
        assert_eq!(words.left.last(), Some(&Piece::new(Tone::Dim, expected)));
    }
}

// [sessions.options] [screen.foot]
#[test]
fn session_column_reads_neon_effort_once_and_preserves_unknown_models() {
    let home = busy();
    let mut s = home.session("s4").unwrap().clone();
    s.effort = None;
    for (id, compact, full) in [
        ("gemini-4-neon-xhigh", "Neon xhigh", "Neon 4 xhigh"),
        ("gemini-helium-low", "Helium low", "Helium low"),
        (
            "custom-preview-high",
            "custom-preview-high",
            "custom-preview-high",
        ),
    ] {
        s.launch = Some(Launched {
            client: s.client,
            model: id.into(),
            effort: None,
            changed: false,
        });
        assert_eq!(model(&s, &home), compact);
        let foot = fit::line(in_full(&s, &home, &cx(90, 3)), Vec::new(), 90);
        assert!(foot.text().contains(full), "{foot:?}");
    }
}

/// A tile keeps both lines about its work when the session runs what the person chose.
#[test]
fn second_look_a_launch_that_changed_nothing_takes_no_line_of_a_tile() {
    let ran = Session {
        launch: Some(vapor_proto::dispatch::Launched {
            client: vapor_proto::home::Client::Claude,
            model: "claude-opus-5-6".into(),
            effort: Some(vapor_proto::home::Effort::High),
            changed: false,
        }),
        ..session(SessionState::Working)
    };
    let rows = tile(&ran, Some(&upload()), &busy(), &cx(49, 15));
    assert_eq!(text(&rows), text(&upload_tile(15)));
    assert!(!text(&rows).join(" ").contains("Opus"));
}

// [sessions.live]
#[test]
fn short_working_tiles_keep_the_live_step_and_tall_tiles_add_history() {
    let has = |rows, words: &str| {
        text(&upload_tile(rows))
            .iter()
            .any(|row| row.contains(words))
    };
    let all = [
        "Fix the",
        "Found the race",
        "The retry starts",
        "Ran ",
        "Edited",
    ];
    for (rows, shown) in [
        (11, 5),
        (10, 4),
        (9, 3),
        (7, 3),
        // At six rows the last line holds the activity instead of a margin.
        (6, 3),
        (5, 1),
        (3, 1),
        (2, 1),
        (1, 1),
    ] {
        for (i, words) in all.iter().enumerate() {
            assert_eq!(has(rows, words), i < shown, "{words} with {rows} rows");
        }
    }
    let last = |rows| text(&upload_tile(rows)).pop().unwrap();
    assert_eq!(last(2), "flaky-upload 4/8 · Editing upload_test.rs  3 bg");
    assert_eq!(last(3), last(2));
    // Outside the grid, the second row can describe the current step.
    let list = Cx {
        tiles: false,
        ..cx(49, 2)
    };
    let task = session(SessionState::Working);
    let lines = tile(&task, Some(&upload()), &busy(), &list);
    assert_eq!(
        text(&lines)[1],
        "flaky-upload 4/8 · Editing upload_test.rs  3 bg"
    );
    assert_eq!(
        text(&upload_tile(7))[5],
        "The retry starts before the lock is released,…"
    );
}

#[test]
fn the_ground_shows_who_needs_the_person_and_who_works() {
    let until = None;
    for (state, ground) in [
        (SessionState::NeedsYou, Ground::Alarm),
        (SessionState::Working, Ground::Soft),
        (SessionState::Done, Ground::None),
        (SessionState::WaitingForUsage { until }, Ground::None),
        (SessionState::Closed, Ground::None),
    ] {
        let session = session(state);
        let rows = tile(&session, Some(&upload()), &busy(), &cx(49, 12));
        assert!(rows.iter().all(|row| row.ground == ground), "{state:?}");
        if ground != Ground::None {
            assert_eq!(rows.len(), 12, "{state:?}");
        }
        // The background stays in place as the first activity arrives.
        let empty = tile(&session, None, &busy(), &cx(49, 12));
        assert!(!empty.is_empty() && empty.iter().all(|row| row.ground == ground));
        // Every compact card includes its title on the same ground.
        for height in [2, 3, 4] {
            let card = tile(&session, None, &busy(), &cx(49, height));
            assert!(card.iter().all(|row| row.ground == ground), "{state:?}");
        }
    }
}

#[test]
fn the_last_step_shows_the_newest_line_that_came_back() {
    let mut recent = upload();
    let line = |text: &str| MomentLine {
        kind: LineKind::Plain,
        text: text.into(),
    };
    recent.moments.last_mut().unwrap().lines = vec![line("Run 30 of 50"), line("Run 31 of 50")];
    let session = session(SessionState::Working);
    let rows = tile(&session, Some(&recent), &busy(), &cx(49, 15));
    assert_eq!(text(&rows)[10], "        Run 31 of 50");
    assert!(!text(&rows).iter().any(|row| row.contains("Run 30")));
}

#[test]
fn an_attempt_that_failed_keeps_the_reason_in_the_tile_and_preview() {
    for (tool, reason) in [
        ("Edit src/parse.rs", "target content not found in file"),
        ("Command make test", "command timed out"),
    ] {
        let mut attempt = moment(MomentKind::Used, tool);
        attempt.lines.push(MomentLine {
            kind: LineKind::Failed,
            text: reason.into(),
        });
        let moments = [attempt];
        for width in [40, 60, 80] {
            let tile = gist(&moments, usize::from(width) - 3, 3, 4, Tone::Dim);
            let preview = record(&moments, width, 6, false);
            let visible = cut(reason, usize::from(width) - 4 - VERB);
            for (rows, expected) in [(text(&tile), reason), (text(&preview), visible.as_str())] {
                let mut shown = rows.iter().filter(|line| !line.is_empty());
                let first = shown.next().unwrap();
                assert!(first.contains(tool) && first.ends_with("failed"));
                assert_eq!(shown.next().unwrap().trim(), expected);
                assert_eq!(shown.next(), None);
            }
        }
    }
}

#[test]
fn a_stopped_step_keeps_its_verb_and_the_stop_in_the_tile_and_preview() {
    for (kind, target, verb) in [
        (MomentKind::Ran, "make deploy", "Ran"),
        (MomentKind::Edited, "src/parse.rs", "Edited"),
    ] {
        let mut step = moment(kind, target);
        step.lines.push(MomentLine {
            kind: LineKind::Plain,
            text: "Stopped while it ran".into(),
        });
        let moments = [step];
        for width in [40, 60, 80] {
            let tile = gist(&moments, usize::from(width) - 3, 3, 4, Tone::Dim);
            let preview = record(&moments, width, 6, false);
            for rows in [text(&tile), text(&preview)] {
                let mut shown = rows.iter().filter(|line| !line.is_empty());
                assert_eq!(shown.next().unwrap(), &format!("{verb:8}{target}"));
                assert_eq!(shown.next().unwrap().trim(), "Stopped while it ran");
                assert_eq!(shown.next(), None);
            }
        }
    }
}

#[test]
fn a_command_that_waits_for_the_persons_leave_has_not_run() {
    let command = |state| {
        let session = session(state);
        let mut recent = upload();
        recent.moments.last_mut().unwrap().open = true;
        let tile = tile(&session, Some(&recent), &busy(), &cx(49, 15));
        let preview = preview(&session, Some(&recent), &[], &busy(), &cx(81, 90));
        let running = |rows: &[Line]| {
            let rows = text(rows);
            rows.iter().any(|row| row.starts_with("Running cargo"))
        };
        assert!(
            text(&preview)
                .iter()
                .any(|row| row.starts_with("Ran     cargo"))
        );
        (running(&tile), running(&preview))
    };
    assert_eq!(command(SessionState::Working), (true, true));
    assert_eq!(command(SessionState::NeedsYou), (false, false));
}

#[test]
fn a_step_that_happened_stays_while_the_next_one_waits() {
    let home = busy();
    let mut recent = upload();
    recent.moments = vec![
        moment(MomentKind::Said, "I look at the parser first."),
        moment(MomentKind::Read, "src/parse.rs"),
    ];
    for width in [40, 60, 80] {
        let cx = cx(width, 40);
        let check = |recent: &Recent, state, editing| {
            let session = session(state);
            for rows in [
                tile(&session, Some(recent), &home, &cx),
                preview(&session, Some(recent), &[], &home, &cx),
            ] {
                let shown = text(&rows).join("\n");
                assert!(shown.contains("Read    src/parse.rs"), "{shown}");
                assert_eq!(shown.contains("src/test.rs"), editing, "{shown}");
                if editing {
                    assert!(shown.contains("Editing src/test.rs"), "{shown}");
                }
            }
        };
        check(&recent, SessionState::NeedsYou, false);
        let mut edit = moment(MomentKind::Edited, "src/test.rs");
        edit.open = true;
        recent.moments.push(edit);
        check(&recent, SessionState::Working, true);
        check(&recent, SessionState::NeedsYou, false);
        recent.moments.pop();
    }
}

// [queue.first] A summary should never quote the staged answers.
#[test]
fn a_question_tile_shows_the_prompt_and_leaves_the_review_in_the_form() {
    use vapor_proto::home::Client;
    let session = session(SessionState::NeedsYou);
    let mut home = busy();
    for client in Client::ALL {
        let mut need = home.needs[0].clone();
        need.session = Some(session.id.clone());
        need.kind = NeedKind::Question;
        crate::sample::set_question(&mut need, client, "Which build?", Some("Phone details"));
        home.needs = vec![need];
        assert_eq!(
            doing(&session, &home, &cx(40, 12)),
            "Which build?",
            "{client:?}"
        );
    }
    for client in [Client::Claude, Client::Antigravity, Client::OpenCode] {
        for (text, expected) in [
            (
                "Question 2 of 2\nWhich build?\n\nPhone\nTest on phone",
                "Which build?",
            ),
            (
                "Send these answers together?\n\nWhich build?\nPrivate draft",
                "Send these answers together?",
            ),
        ] {
            home.needs = vec![Need {
                session: Some(session.id.clone()),
                text: text.into(),
                client: Some(client),
                kind: NeedKind::Question,
                seen: "question-2".into(),
                ..home.needs[0].clone()
            }];
            assert_eq!(doing(&session, &home, &cx(40, 12)), expected);
            assert_eq!(home.needs[0].text, text);
        }
    }
}

#[test]
fn a_tile_says_what_a_session_waits_for() {
    let home = busy();
    let words = |id: &str, state| {
        let session = Session {
            state,
            ..home.session(id).unwrap().clone()
        };
        doing(&session, &home, &cx(49, 3))
    };
    let mut needs = home.needs.iter();
    let request = needs.find(|need| need.session.as_deref() == Some("s1"));
    assert_eq!(words("s1", SessionState::NeedsYou), request.unwrap().text);
    let until = Some(NOW + 2 * 86_400 + 40 * 60);
    let waits = SessionState::WaitingForUsage { until };
    assert_eq!(words("s0", waits), "No usage left. It returns Sat 4pm.");
    let waits = SessionState::WaitingForUsage { until: Some(NOW) };
    assert_eq!(words("s0", waits), "No usage left.");
    let summary = home.session("s5").unwrap().summary.clone();
    assert_eq!(words("s5", SessionState::Done), summary);
}

// [screen.foot]
/// Only a high risk is red.
#[test]
fn a_waiting_session_has_the_sign_and_the_name_of_its_request() {
    let session = session(SessionState::NeedsYou);
    let mut home = busy();
    let said = |home: &Home| {
        let words = in_full(&session, home, &cx(120, 3));
        let words = fit::line(words, Vec::new(), 120).text();
        words.split(" · ").next().unwrap().to_owned()
    };
    let asks = Need {
        session: Some(session.id.clone()),
        ..home.needs[0].clone()
    };
    for (kind, care, tone, mark, words) in [
        (
            NeedKind::Permission,
            true,
            Tone::NeedsYou,
            "!",
            "high-risk permission",
        ),
        (
            NeedKind::Permission,
            false,
            Tone::Caution,
            "!",
            "permission",
        ),
        (NeedKind::Question, false, Tone::Text, "?", "question"),
        (
            NeedKind::CheckSession,
            false,
            Tone::Caution,
            "▣",
            "session prompt",
        ),
        (NeedKind::SignIn, false, Tone::Text, "◇", "sign-in"),
    ] {
        let need = Need {
            kind,
            care,
            ..asks.clone()
        };
        // The person put the request off, so everything else of the session comes first.
        let of = |kind| Need {
            kind,
            ..asks.clone()
        };
        home.needs = vec![of(NeedKind::Review), of(NeedKind::Usage), need.clone()];
        assert_eq!(sign(&session, &home), Piece::new(tone, mark), "{kind:?}");
        assert_eq!(sign(&session, &home), queue::sign(&need));
        assert_eq!(said(&home), words);
    }
    home.needs.clear();
    assert_eq!(sign(&session, &home), Piece::new(Tone::Caution, "!"));
    assert_eq!(said(&home), "needs you");
}

#[test]
fn a_command_under_a_title_keeps_its_lines() {
    let mut home = busy();
    let session = session(SessionState::NeedsYou);
    let mut need = home.needs[0].clone();
    need.session = Some(session.id.clone());
    need.kind = NeedKind::Permission;
    need.text = "set -eu\nscripts/backup.sh --to /Volumes/Backup --verify".into();
    home.needs = vec![need];
    let under = |home: &Home, rows| {
        let rows = text(&tile(&session, None, home, &cx(40, rows)));
        rows[1..].to_vec()
    };
    let start = ["set -eu", "scripts/backup.sh --to /Volumes/Backu…"];
    assert_eq!(under(&home, 3), start);
    let shown = text(&preview(&session, None, &[], &home, &cx(40, 30)));
    let command = [
        "set -eu",
        "scripts/backup.sh --to /Volumes/Backup",
        "    --verify",
    ];
    assert!(shown.windows(3).any(|rows| rows == command), "{shown:?}");
    // A question is a text like any other.
    home.needs[0].kind = NeedKind::Question;
    home.needs[0].text = "Which of the two backups may go, the one from March or April?".into();
    let question = [
        "Which of the two backups may go, the",
        "one from March or April?",
    ];
    assert_eq!(under(&home, 3), question);
}

// [sessions.live] [screen.widths]
#[test]
fn a_short_question_leaves_room_for_the_title_and_client() {
    let mut home = busy();
    let mut session = session(SessionState::NeedsYou);
    session.title = "Review the upload service changes".into();
    let mut need = home.needs[0].clone();
    need.session = Some(session.id.clone());
    need.kind = NeedKind::Question;
    need.text = "Ship this build?".into();
    home.needs = vec![need];
    let rows = tile(&session, None, &home, &cx(40, 3));
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].join, Join::Space);
    assert!(rows[0].right.is_empty());
    assert!(rows[1].text().contains("changes") && rows[1].text().contains("Cld"));
    assert_eq!(rows[2].text(), "Ship this build?");
    assert!(!text(&rows).join(" ").contains('…'));
}

#[test]
fn a_long_title_goes_on_where_a_summary_is_missing() {
    let home = rough();
    let new = home.session("s0").unwrap();
    let rows = |height| text(&tile(new, None, &home, &cx(49, height)));
    let title = [
        "● Find out why the nightly export of the customer",
        "list stops … more than one page  vapor Cld 2m",
        "flaky-upload 4/8 · Editing upload_test.rs  3 bg",
    ];
    assert_eq!(rows(3), title);
    assert_eq!(rows(12)[..3], title);
    // One that fits has its row, as ever.
    let short = Session {
        summary: String::new(),
        ..session(SessionState::Working)
    };
    let rows = text(&tile(&short, None, &home, &cx(49, 3)));
    assert_eq!(
        rows,
        ["● Fix the flaky upload test  vapor Cld 2m", title[2]]
    );
}

#[test]
fn the_title_of_a_closed_session_is_dim_in_a_list_only() {
    let title = |state, rows| {
        let tile = tile(&session(state), None, &busy(), &cx(49, rows));
        let Piece::Text { tone, .. } = tile[0].left[2] else {
            panic!("the title is a text");
        };
        tone
    };
    assert_eq!(title(SessionState::Closed, 1), Tone::Dim);
    assert_eq!(title(SessionState::Closed, 3), Tone::Title);
    assert_eq!(title(SessionState::Done, 1), Tone::Title);
}

#[test]
fn a_closed_session_says_when_it_ended() {
    let ended = |ago| {
        let closed = Session {
            updated: NOW - ago,
            ..session(SessionState::Closed)
        };
        text(&tile(&closed, None, &busy(), &cx(49, 1))).remove(0)
    };
    assert_eq!(
        ended(11 * 60),
        "↺ Fix the flaky upload test  vapor Cld 3:09pm"
    );
    assert_eq!(
        ended(2 * 86_400),
        "↺ Fix the flaky upload test  vapor Cld Tue"
    );
}

#[test]
fn a_finished_reply_and_its_newer_turn_summary_stand_apart_from_the_chapter() {
    let home = busy();
    let mut session = session(SessionState::Done);
    session.summary = "The lock held for 50 runs.".into();
    let mut recent = upload();
    recent.moments = vec![moment(MomentKind::Said, "Both workers passed.")];
    let chapters: Vec<_> = home
        .chapters
        .iter()
        .rev()
        .filter(|c| c.session == "s0")
        .collect();
    let rows = preview(&session, Some(&recent), &chapters, &home, &cx(70, 25));
    let shown = text(&rows).join("\n");
    for want in [
        "Fix the race",
        "The lock held for 50 runs.",
        "Both workers passed.",
    ] {
        assert_eq!(shown.matches(want).count(), 1, "{shown}");
    }
}

#[test]
fn a_run_of_tools_leaves_the_latest_words_in_view() {
    let home = busy();
    let session = session(SessionState::Working);
    let mut recent = upload();
    recent.moments = vec![moment(MomentKind::Said, "The retry holds the lock.")];
    for _ in 0..30 {
        recent
            .moments
            .push(moment(MomentKind::Ran, "cargo test upload"));
    }
    let mut chapters: Vec<_> = home.chapters.iter().filter(|c| c.session == "s0").collect();
    chapters.reverse();
    for width in [40, 80, 120] {
        let cx = cx(width, 23);
        let rows = preview(&session, Some(&recent), &chapters, &home, &cx);
        let words = text(&rows).join("\n");
        assert!(words.contains("The retry holds the lock."), "{words}");
        assert!(words.contains("Fix the race"), "{words}");
        assert!(words.contains("30 commands"), "{words}");
        assert!(words.matches("cargo test upload").count() <= 1);
        assert!(rows.len() <= 23);
    }
}

#[test]
fn a_preview_keeps_the_turn_and_chapter_together_and_groups_the_team() {
    let home = busy();
    let mut session = session(SessionState::Working);
    session.summary = "Tests pass with one worker.".into();
    let mut recent = upload();
    let mut assigned = moment(MomentKind::Agent, "checks");
    assigned.open = true;
    let mut failed = moment(MomentKind::Ran, "cargo check");
    failed.lines.push(MomentLine {
        kind: LineKind::Failed,
        text: "compile error".into(),
    });
    recent.moments = vec![
        moment(MomentKind::Said, "The retry holds the lock."),
        moment(MomentKind::Asked, "Check both workers."),
        moment(MomentKind::Update, "Running both."),
        moment(MomentKind::ReasoningSummary, "Checking timing"),
        moment(MomentKind::Agent, "review"),
        assigned,
        failed,
        moment(MomentKind::Ran, "cargo test"),
    ];
    let chapters: Vec<_> = home
        .chapters
        .iter()
        .rev()
        .filter(|c| c.session == "s0")
        .collect();
    for width in [30, 40, 80, 120] {
        let rows = preview(&session, Some(&recent), &chapters, &home, &cx(width, 36));
        let lines = text(&rows);
        let words = lines.join("\n");
        for want in [
            "Tests pass with one worker.",
            "Fix the race",
            "The retry holds the lock.",
            "Running both.",
            "Checking timing",
            "Agents · 2",
            "● checks",
            "review",
            "cargo check",
            "cargo test",
        ] {
            assert!(words.contains(want), "{want} at {width}\n{words}");
        }
        assert_eq!(
            lines
                .iter()
                .any(|s| s.contains("checks") && s.contains("review")),
            width >= 80
        );
        assert!(rows.len() <= 36);
    }
    // A single free row must show the agents, not a heading on its own.
    let compact = text(&activity::inline(&session, Some(&recent), 80, 5));
    assert_eq!(compact.len(), 5);
    assert!(compact[4].contains("● checks") && compact[4].contains("○ review"));
    recent
        .moments
        .push(moment(MomentKind::Said, "Both worked."));
    let updated = text(&preview(
        &session,
        Some(&recent),
        &chapters,
        &home,
        &cx(80, 24),
    ))
    .join("\n");
    assert!(updated.contains("Both worked.") && !updated.contains("Running both."));
    assert!(!updated.contains("Checking timing"));
}

#[test]
fn the_preview_has_the_chapters_and_the_whole_record() {
    let home = busy();
    let session = session(SessionState::Working);
    let all: Vec<_> = home.chapters.iter().filter(|c| c.session == "s0").collect();
    let chapters: Vec<_> = all.into_iter().rev().collect();
    let shown = |cx: &Cx| preview(&session, Some(&upload()), &chapters, &home, cx);
    let rows = shown(&cx(81, 90));
    assert_eq!(
        text(&rows)[..18],
        [
            "● Fix the flaky upload test  2m",
            "Cld·clb · Opus high · 43% left  fix-upload-lock",
            "",
            "Now  3 in the background",
            "flaky-upload 4/8",
            "Editing upload_test.rs",
            "",
            "Chapters · 4",
            "4  Fix the race  40m",
            "The retry starts before the lock is released.",
            "3  Reproduce it  1h",
            "Fails 3 times in 50 with two uploads.",
            "2  Read the queue code  1h",
            "One worker owns the lock, two can retry.",
            "1  Set up the branch  1h",
            "Tests pass on a fresh checkout.",
            "",
            "",
        ]
    );
    assert!(rows[..17].iter().all(|row| row.ground == Ground::None));
    assert!(rows[17..].iter().all(|row| row.ground == Ground::Soft));
    let record = text(&rows[18..]).join("\n");
    assert!(record.starts_with("You     The upload test fails now and then."));
    let edit = "\
Edited  src/upload/queue.rs  +2  -2
          let job = self.next(worker)?;
        - self.retry(&job);
        - drop(lock);
        + drop(lock);
        + self.retry(&job);
          Ok(())
Ran     cargo test upload -- --count 50";
    assert!(record.ends_with(&format!("{edit}\n")), "{record}");
}

#[test]
fn what_goes_on_has_rows_of_its_own_that_move_nothing_below() {
    let mut home = busy();
    let mut now = |state, live: &[Live]| {
        home.live = vec![Now {
            id: "s0".into(),
            live: live.to_vec(),
        }];
        let chapters: Vec<_> = home.chapters[..4].iter().rev().collect();
        let rows = preview(&session(state), None, &chapters, &home, &cx(60, 60));
        let rows = text(&rows);
        let at = rows.iter().position(|row| row.starts_with("Now"));
        let below = rows.iter().position(|row| row == "Chapters · 4").unwrap();
        let shown = at.map_or_else(Vec::new, |at| rows[at..below].to_vec());
        (shown, below)
    };
    let doing = |words: &str| Live::Doing(words.into());
    let steps = Live::Steps {
        name: "review".into(),
        done: 1,
        of: 3,
    };
    let (none, at) = now(SessionState::Working, &[]);
    assert_eq!(none, ["Now", "Working", "", ""]);
    let one = [doing("Editing upload_test.rs"), Live::Beside(1)];
    let one = now(SessionState::Working, &one);
    assert_eq!(
        one.0,
        ["Now  1 in the background", "Editing upload_test.rs", "", ""]
    );
    let two = now(SessionState::Working, &[steps, doing("Reading")]);
    assert_eq!(two.0, ["Now", "review 1/3", "Reading", ""]);
    assert_eq!((one.1, two.1), (at, at));
    // A change of the session itself stands alone, and one at rest has only its pull request.
    let change = [
        doing("Reading"),
        Live::Changing(Changing::Compacting),
        Live::Beside(2),
    ];
    let change = now(SessionState::Working, &change).0;
    assert_eq!(change, ["Now", "Compacting its conversation", "", ""]);
    let pull = Live::Pull {
        repo: None,
        number: 402,
        state: PullState::Merged,
        passed: 7,
        checks: 7,
    };
    let merged = now(SessionState::Done, &[pull, doing("Reading")]).0;
    assert_eq!(merged, ["Now", "PR #402 merged", ""]);
    assert_eq!(now(SessionState::Done, &[]).0, [""; 0]);
}

// A mission shows its workers like this, one below the other.
#[test]
fn a_session_without_chapters_needs_no_heading_above_what_goes_on() {
    let session = session(SessionState::Working);
    let rows = text(&preview(&session, None, &[], &busy(), &cx(60, 20)));
    assert_eq!(
        rows,
        [
            "● Fix the flaky upload test  2m",
            "Cld·clb · Opus high · 43% left  fix-upload-lock",
            "",
            "flaky-upload 4/8  3 in the background",
            "Editing upload_test.rs",
            "",
            "Found the race: the retry starts before the lock is",
            "released.",
        ]
    );
}

#[test]
fn a_session_that_waits_says_for_what_beside_its_chapters() {
    let home = busy();
    let session = session(SessionState::WaitingForUsage { until: None });
    let chapters: Vec<_> = home.chapters[..4].iter().rev().collect();
    let rows = text(&preview(&session, None, &chapters, &home, &cx(60, 40)));
    let at = rows.iter().position(|row| row == "Now").unwrap();
    assert_eq!(rows[at + 1], "No usage left.");
    assert_eq!(rows[at + 3], "Chapters · 4");
}

#[test]
fn a_long_list_of_chapters_leaves_room_for_the_record() {
    let session = session(SessionState::Working);
    let chapter = |number| Chapter {
        session: "s0".into(),
        number,
        title: format!("Chapter {number}"),
        summary: "It went well.".into(),
        at: NOW - 86_400,
    };
    let all: Vec<_> = (1..=30).rev().map(chapter).collect();
    let all: Vec<_> = all.iter().collect();
    let shown = |tiles| {
        let cx = Cx {
            tiles,
            ..cx(81, 37)
        };
        preview(&session, Some(&upload()), &all, &busy(), &cx)
    };
    let lines = shown(false);
    let rows = text(&lines);
    let at = rows.iter().position(|row| row == "Chapters · 30  → all");
    let chapters = &rows[at.unwrap() + 1..][..13];
    assert_eq!(chapters[0], "30  Chapter 30  1d");
    assert_eq!(chapters[10..], ["25  Chapter 25  1d", "It went well.", ""]);
    assert!(rows.contains(&"Ran     cargo test upload -- --count 50".into()));
    // The list beside it has all of them. Tiles have no place for them.
    let tap = |lines: &[Line]| {
        let pieces = lines.iter().flat_map(|line| &line.right);
        let mut taps = pieces.filter_map(|piece| match piece {
            Piece::Text { tap, .. } => tap.clone(),
            _ => None,
        });
        taps.next()
    };
    assert_eq!(tap(&lines), Some(Tap("chapters s0".into())));
    assert_eq!(tap(&shown(true)), None);
}

#[test]
fn older_moments_come_in_above_and_move_nothing() {
    let all = upload().moments;
    let newest = &all[all.len() - 2..];
    let rows = |moments: &[Moment], more| text(&record(moments, 60, 12, more));
    let (first, then) = (rows(newest, true), rows(&all, false));
    assert_eq!((first.len(), then.len()), (12, 12));
    assert_eq!(first[..3], ["", "", ""]);
    assert_eq!(first[3..], then[3..]);
    // When nothing older follows, there is no gap above them.
    assert_eq!(rows(newest, false)[1..], then[3..]);
    // The preview knows it from the daemon.
    let recent = |more| Recent {
        moments: newest.to_vec(),
        more,
        turn: None,
        ..upload()
    };
    let session = session(SessionState::Working);
    let rows = |more| preview(&session, Some(&recent(more)), &[], &busy(), &cx(60, 40)).len();
    assert_eq!((rows(true), rows(false) < 40), (40, true));
}

#[test]
fn a_record_that_is_too_long_starts_with_whole_steps_and_a_row_for_each_one_before() {
    let rows = |rows| text(&record(&upload().moments, 60, rows, false));
    let newest = [
        "Edited  src/upload/queue.rs  +2  -2",
        "          let job = self.next(worker)?;",
        "        - self.retry(&job);",
        "        - drop(lock);",
        "        + drop(lock);",
        "        + self.retry(&job);",
        "          Ok(())",
        "Ran     cargo test upload -- --count 50",
        "",
    ];
    let some = rows(16);
    let before = [
        "",
        "Used    Grep fn retry",
        "Ran     cargo test upload -- --count 50  failed",
        "",
        "The retry starts before the lock is released, so two",
        "jobs write the same part.",
        "",
    ];
    assert_eq!(some, [&before[..], &newest].concat());
    // The words don't fit any more, so they are the ones with a row.
    let fewer = rows(12);
    let said = "The retry starts before the lock is released, so two jo…";
    assert_eq!(fewer, [&["", said, ""][..], &newest].concat());
    // A row that nothing fits into stands above, so the newest step stays at the end.
    let blank = rows(11);
    assert_eq!(blank, [&["", ""][..], &newest].concat());
}

#[test]
fn a_last_answer_that_is_too_long_shows_its_beginning() {
    let lines: Vec<_> = (1..=40).map(|n| format!("Result {n}")).collect();
    let said = moment(MomentKind::Said, &lines.join("\n"));
    let asked = moment(MomentKind::Asked, "What came out?");
    let rows = text(&record(&[asked, said], 60, 12, false));
    assert_eq!((rows.len(), &*rows[1]), (12, "Result 1"));
    assert_eq!(rows[10], "31 more lines");
    assert_eq!(record(&[], 60, 12, false), []);
    assert_eq!(record(&upload().moments, 60, 2, false), []);
}

#[test]
fn a_pasted_text_takes_a_few_rows() {
    let lines: Vec<_> = (1..=25).map(|n| format!("step {n}")).collect();
    let ran = moment(MomentKind::Ran, &lines.join("\n"));
    let rows = text(&record(std::slice::from_ref(&ran), 60, 90, false));
    assert_eq!(rows[1], "Ran     step 1");
    assert_eq!(rows[6..], ["        step 6", "        19 more lines", ""]);
    assert_eq!(one_row(&ran, 40, Tone::Text).text(), "Ran     step 1…");
}

#[test]
fn a_step_that_failed_says_so_in_one_word() {
    let mut ran = moment(
        MomentKind::Ran,
        "cargo test -p upload --test queue -- --nocapture",
    );
    let line = |text: &str| MomentLine {
        kind: LineKind::Failed,
        text: text.into(),
    };
    ran.lines = ["Exit code 101", "3 of 50 runs failed"].map(line).into();
    // The word has room of its own, so the command goes on in a second row.
    let (rows, _) = told(&ran, 60);
    assert_eq!(
        text(&rows),
        [
            "Ran     cargo test -p upload --test queue --  failed",
            "            --nocapture",
            "        Exit code 101",
            "        3 of 50 runs failed",
        ]
    );
    let red = |row: &Line| {
        let mut pieces = row.left.iter().chain(&row.right);
        pieces.any(|p| matches!(p, Piece::Text { tone, .. } if *tone == Tone::Removed))
    };
    let reds: Vec<_> = rows.iter().map(red).collect();
    assert_eq!(reds, [true, false, false, false]);
    // In a tile the word is as quiet as the others there.
    let row = one_row(&ran, 40, Tone::Quiet);
    assert!(row.text().ends_with("  failed") && !red(&row));
    for line in &mut ran.lines {
        line.kind = LineKind::Plain;
    }
    let one = "Ran     cargo test -p upload --test queue -- --nocapture";
    assert_eq!(text(&told(&ran, 60).0)[0], one);
}

#[test]
fn a_long_edit_says_how_many_of_its_lines_are_missing() {
    let line = |n| MomentLine {
        kind: LineKind::Added,
        text: format!("line {n}"),
    };
    let last = |added, rows| {
        let edit = Moment {
            lines: (1..=24).map(line).collect(),
            added: Some(added),
            removed: Some(0),
            ..moment(MomentKind::Edited, "notes.md")
        };
        let rows = text(&record(&[edit], 64, rows, false));
        rows[rows.len() - 2].clone()
    };
    assert_eq!(last(24, 90), "        + line 24");
    assert_eq!(last(25, 90), "        1 more line");
    assert_eq!(last(200, 90), "        176 more lines");
    // The same count when the preview has no room for the ones that came.
    assert_eq!(last(200, 12), "        192 more lines");
}

// [sessions.chapters] [screen.widths]
#[test]
fn markdown_reaches_the_compact_session_and_chapter_previews() {
    let mut home = busy();
    let mut session = home.sessions[0].clone();
    session.state = SessionState::Done;
    session.summary = "**Ready** on `main`".into();
    let mut chapter = home.chapters.remove(0);
    chapter.summary = "See [test results](https://github.com/demo/app/pull/51)".into();
    let mut recent = upload();
    recent.moments = vec![moment(MomentKind::Said, "Found **nine** fixes.")];
    for width in [40, 60, 80] {
        let cx = cx(width, 40);
        let inline = activity::inline(&session, Some(&recent), width.into(), 4);
        for (line, word) in inline.iter().zip(["Ready", "nine"]) {
            assert!(
                line.left.iter().any(|p| matches!(p, Piece::Text {
                text, tone: Tone::Markdown(mark), ..
            } if text == word && mark.bold)),
                "{line:?}"
            );
        }
        let lines = subtitle(&session, &home, &cx, 2, Tone::Dim);
        assert_eq!(text(&lines), ["Ready on main"]);
        let (lines, _) = newest(&[&chapter], &cx, &|s, _| Marked::default().plain(s));
        assert_eq!(lines[1].text(), "See test results #51");
        assert!(lines[1].left.iter().any(|p| matches!(p, Piece::Text {
            tap: Some(tap), tone: Tone::Markdown(mark), ..
        } if mark.pull && markdown::WebLink::is_tap(tap))));
    }
}

#[test]
fn the_signs_of_markdown_go_and_everything_else_stays() {
    for (text, shown) in [
        ("**Result:** it works.", "Result: it works."),
        ("Look at **`queue.rs`**.", "Look at queue.rs."),
        ("(**both** of them)", "(both of them)"),
        ("## What changed", "What changed"),
        ("#41 is open", "#41 is open"),
        (
            "Matches src/**/*.rs and **/*.md",
            "Matches src/**/*.rs and **/*.md",
        ),
        ("`a**b` is 2**3 or 2 ** 3", "a**b is 2**3 or 2 ** 3"),
        ("- one\n- two\n", "- one\n- two"),
        (
            "Run:\n```sh\n# twice\nls `pwd`\n```\nDone.",
            "Run:\n# twice\nls `pwd`\nDone.",
        ),
        (
            "See [**the plan**](docs/plan.md) and [#41](https://example.com/41).",
            "See the plan and #41.",
        ),
        (
            "handlers[0](event) and [a](b c)",
            "handlers[0](event) and [a](b c)",
        ),
        ("| a | b |\n|---|:-:|\n| 1 | 2 |", "a   b\n1   2"),
        ("| a | |\n|x| x + 1", "a\n|x| x + 1"),
        ("```\n| a | b |\n```", "| a | b |"),
        ("One\n\n---\n\nTwo -- three", "One\n\nTwo -- three"),
    ] {
        assert_eq!(plain(text), shown, "{text}");
    }
}

#[test]
fn times_are_short() {
    let clock = |at| time(at, NOW, 0);
    assert_eq!(clock(NOW), "3:20pm");
    assert_eq!(clock(NOW - 15 * 3600), "12:20am");
    assert_eq!(clock(NOW - 3 * 3600), "12:20pm");
    assert_eq!(clock(NOW - 16 * 3600), "Wed");
    // Midnight is where the person is.
    assert_eq!(time(NOW - 16 * 3600, NOW, 2 * 3600), "1:20am");
    // A week ago was a Thursday, too.
    assert_eq!(clock(NOW - 6 * 86_400), "Fri");
    assert_eq!(clock(NOW - 7 * 86_400), "17 Dec");
}

fn any_moment() -> impl Strategy<Value = Moment> {
    let kind = prop::sample::select(vec![
        MomentKind::Asked,
        MomentKind::Said,
        MomentKind::Ran,
        MomentKind::Read,
        MomentKind::Edited,
        MomentKind::Used,
    ]);
    let line = prop::sample::select(vec![
        LineKind::Plain,
        LineKind::Added,
        LineKind::Removed,
        LineKind::Failed,
    ]);
    let words = r"[a-z*`# \t\n鍵é👩‍🚀/-]{0,120}";
    let line = (line, r"[a-z \t鍵👩‍🚀]{0,60}").prop_map(|(kind, text)| MomentLine { kind, text });
    let lines = prop::collection::vec(line, 0..5);
    let count = prop::option::of(0_u32..2000);
    (kind, words, lines, count.clone(), count).prop_map(|(kind, text, lines, added, removed)| {
        Moment {
            lines,
            added,
            removed,
            ..moment(kind, &text)
        }
    })
}

#[test]
fn a_text_never_ends_early_without_a_sign() {
    // Arabic with its vowels, and a letter that macOS writes as three characters.
    for word in [
        "long ",
        "\u{627}\u{62e}\u{652}\u{62a}\u{650}\u{628}\u{64e} ",
        "e\u{302}\u{309}m ",
    ] {
        let rows = start(&word.repeat(60), 20, 3);
        assert_eq!((rows.len(), rows[2].ends_with('…')), (3, true), "{rows:?}");
    }
}

proptest! {
    #[test]
    fn any_record_fits(
        moments in prop::collection::vec(any_moment(), 0..12),
        width in 0_u16..100,
        rows in 0_u16..60,
        works in any::<bool>(),
    ) {
        let recent = Recent { session: "s0".into(), seq: 1, moments, more: false, turn: None };
        let state = if works { SessionState::Working } else { SessionState::NeedsYou };
        let (session, home, cx) = (session(state), busy(), cx(width, rows));
        let tile = tile(&session, Some(&recent), &home, &cx);
        prop_assert!(tile.len() <= usize::from(rows));
        let shown = preview(&session, Some(&recent), &[], &home, &cx);
        prop_assert!(shown.len() <= usize::from(rows));
        // The newest step is there as soon as two rows of it fit on their ground, whatever the
        // title and the facts above it take. The ground needs three more: one before it, and
        // its first and its last one.
        let above = preview(&session, None, &[], &home, &cx).len();
        // In fewer cells, a letter that takes two of them has no room beside the verb.
        let fits = width >= 14 && usize::from(rows) >= above + 5;
        let happened = past(&session, Some(&recent));
        if let Some(last) = happened.last().filter(|_| fits) {
            let newest = &text(&told(last, usize::from(width).saturating_sub(4)).0)[0];
            prop_assert!(text(&shown).contains(newest), "{newest:?} {:?}", text(&shown));
        }
    }
}

#[test]
fn the_words_beside_a_request_never_hide_a_step() {
    let moments = upload().moments;
    let said = |moment: &Moment| moment.kind == MomentKind::Said;
    let at = moments.iter().rposition(said).unwrap();
    assert!(at + 1 < moments.len());

    assert_eq!(last_words(&moments), Some(&moments[at]));
    let silent: Vec<_> = moments
        .iter()
        .filter(|m| !said(m) && m.kind != MomentKind::Update)
        .cloned()
        .collect();
    assert_eq!(steps(&moments)[..], silent);
    assert_eq!(last_words(&silent), None);
    assert_eq!(steps(&silent)[..], silent);
}

#[test]
fn facts_break_between_each_other() {
    let facts = ["Opus high", "~/src/api", "1 worker"].map(String::from);
    let rows = |width| text(&in_rows(facts.clone(), width));
    assert_eq!(rows(60), ["Opus high   ~/src/api   1 worker"]);
    assert_eq!(rows(22), ["Opus high   ~/src/api", "1 worker"]);
}

#[test]
fn the_facts_name_the_login_and_what_it_has_left() {
    let mut home = busy();
    let session = session(SessionState::Working);
    let rows = |home: &Home, width| text(&facts(&session, home, &cx(width as u16, 20), width));
    let wide = ["Cld·clb · Opus high · 43% left  fix-upload-lock"];
    assert_eq!(rows(&home, 79), wide);
    let narrow = ["Cld·clb · Opus high · 43%"];
    assert_eq!(rows(&home, 45), narrow);
    // The five hours end before the week does.
    let mut soon = home.clone();
    for login in &mut soon.usage.logins {
        login.windows[1].left = 12;
    }
    let five = ["Cld·clb · Opus high · 12% left  fix-upload-lock"];
    assert_eq!(rows(&soon, 79), five);
    // This model has a week of its own, and nothing of it is left.
    let fable = Session {
        family: Some(Family::Fable),
        ..session.clone()
    };
    let own = [
        "Cld·clb · Fable high · 43% left  fix-upload-lock",
        "Fable week 0% left",
    ];
    assert_eq!(text(&facts(&fable, &home, &cx(79, 20), 79)), own);
    // Nothing has read its usage yet.
    for login in &mut home.usage.logins {
        login.windows.clear();
    }
    let unread = ["Cld·clb · Opus high  fix-upload-lock"];
    assert_eq!(rows(&home, 79), unread);
    home.usage.logins.clear();
    let removed = ["Cld · Opus high  fix-upload-lock"];
    assert_eq!(rows(&home, 79), removed);
}

#[test]
fn a_folder_of_the_person_starts_with_a_tilde() {
    let home = vapor_os::paths::local_client_home().unwrap();
    assert_eq!(folder(home.join("src").to_str().unwrap()), "~/src");
    assert_eq!(folder("/src/api"), "/src/api");
}

#[test]
fn a_new_session_leaves_no_holes_and_a_long_title_is_there_in_full() {
    let title = "Find out why the nightly export of the customer list stops after the first \
                 thousand rows, and add a test that covers more than one page";
    let new = Session {
        title: title.into(),
        summary: String::new(),
        login: None,
        branch: None,
        ..session(SessionState::Working)
    };
    let rows = text(&preview(&new, None, &[], &busy(), &cx(60, 40)));
    assert_eq!(
        rows,
        [
            "● Find out why the nightly export of the customer  2m",
            "list stops after the first thousand rows, and add",
            "a test that covers more than one page",
            "Cld · Opus high",
            "",
            "flaky-upload 4/8  3 in the background",
            "Editing upload_test.rs",
        ]
    );
    let silent = Recent {
        session: "s0".into(),
        seq: 1,
        moments: Vec::new(),
        more: false,
        turn: None,
    };
    let same = preview(&new, Some(&silent), &[], &busy(), &cx(60, 40));
    assert_eq!(text(&same), rows);
}

#[test]
fn what_is_cut_leaves_the_edge_of_its_ground_free() {
    let mut recent = upload();
    let long = "cargo test -p upload --test retry ".repeat(4);
    let mut ran = moment(MomentKind::Ran, &long);
    let line = MomentLine {
        kind: LineKind::Plain,
        text: long,
    };
    ran.lines = vec![line.clone(), line];
    recent.moments = vec![ran];
    let home = busy();
    let session = session(SessionState::Working);
    let ends = |rows: Vec<Line>| {
        let rows = rows.into_iter().filter(|row| row.ground == Ground::Soft);
        let cut = rows.filter(|row| row.text().ends_with('…'));
        let ends = cut.map(|row| usize::from(row.indent) + row.text().width());
        ends.collect::<Vec<_>>()
    };
    let tile = tile(&session, Some(&recent), &home, &cx(49, 12));
    assert_eq!(ends(tile), [48, 48]);
    let preview = preview(&session, Some(&recent), &[], &home, &cx(60, 40));
    assert_eq!(ends(preview), [58, 58]);
}

#[test]
fn wide_letters_stay_inside() {
    let long = "アップロードのテストが失敗する原因を見つけました。再試行がロックの解放より先に始まります 🚀";
    let session = Session {
        title: long.into(),
        summary: long.into(),
        ..session(SessionState::NeedsYou)
    };
    let mut recent = upload();
    recent.moments.push(moment(MomentKind::Said, long));
    let mut home = busy();
    home.needs.clear();
    let widest = |rows: Vec<Line>| {
        let rows = rows.into_iter().filter(|row| row.right.is_empty());
        let wide = rows.map(|row| usize::from(row.indent) + row.text().width());
        wide.max().unwrap()
    };
    let tile = tile(&session, Some(&recent), &home, &cx(49, 15));
    assert!(text(&tile)[0].starts_with("! アップロード"));
    assert!(Line::new("", tile[1].left.clone()).text().ends_with("🚀"));
    assert!(text(&tile)[2].starts_with("アップロード"));
    assert_eq!(widest(tile), 48);
    let preview = preview(&session, Some(&recent), &[], &home, &cx(60, 40));
    let grounded = preview.iter().filter(|row| row.ground == Ground::Soft);
    assert_eq!(widest(grounded.cloned().collect()), 58);
    assert_eq!(widest(preview), 60);
}

#[test]
fn a_rough_day_has_a_tile_and_a_preview_for_every_session() {
    let home = rough();
    for session in &home.sessions {
        let recent = home.recent(&session.id);
        for rows in [1, 2, 3, 7, 15] {
            let tile = tile(session, recent, &home, &cx(49, rows));
            assert!(tile.len() <= usize::from(rows), "{}", session.title);
            let signs = ['●', '!', '?', '◇', '%', '○', '↺'];
            assert!(tile[0].text().starts_with(signs));
        }
        let rows = preview(session, recent, &[], &home, &cx(81, 80));
        let blank = |row: &Line| row.text().trim().is_empty() && row.ground == Ground::None;
        // One that works keeps a row for the second thing that goes on.
        let blanks = 2 + usize::from(session.state == SessionState::Working);
        assert!(!rows.windows(blanks).any(|rows| rows.iter().all(blank)));
        assert!(!rows.last().is_some_and(blank), "{:?}", text(&rows));
    }
    let long = home.needs.iter().map(|need| need.text.lines().count());
    assert_eq!(long.collect::<Vec<_>>(), [25, 1, 1, 1]);
    let answer = home.session("s5").unwrap();
    let rows = text(&preview(answer, home.recent("s5"), &[], &home, &cx(81, 80)));
    assert!(rows.contains(&"• #412, #415, and #420".into()), "{rows:?}");
}

// [screen.widths] [screen.fast]
#[test]
fn a_large_window_shows_sessions_side_by_side_and_reads_only_those() {
    let home = busy();
    let saved = Saved::new(Some(home.clone()), serde_json::Map::new(), None);
    let mut screen = Screen::new(parts(), Some(saved), None);
    screen.clock(NOW, 0);
    let session_tile = |r: &&Row| {
        r.region == Region::Tiles && r.which == Which::Sessions && home.session(&r.key).is_some()
    };
    let columns = |frame: &Frame| {
        let rows = frame.rows.iter().filter(session_tile);
        rows.map(|r| r.margins.from).collect::<BTreeSet<_>>().len()
    };
    for (cols, rows, across) in [
        (75, 60, 1),
        (76, 60, 2),
        (91, 60, 2),
        (92, 60, 1),
        (131, 60, 1),
        (132, 60, 2),
        (218, 60, 2),
        (219, 60, 2),
        (360, 93, 4),
    ] {
        screen.resize(cols, rows);
        assert_eq!(columns(screen.frame()), across, "{cols}");
    }
    let frame = screen.frame();
    // A tall grid also watches a two-row card with no transcript yet.
    // Otherwise its first update could never make it grow.
    let open: BTreeSet<_> = frame
        .rows
        .iter()
        .filter(session_tile)
        .filter(|row| home.session(&row.key).unwrap().state != SessionState::Closed)
        .map(|row| row.key.clone())
        .collect();
    let shown = Canvas::new(frame, 93, &Theme::default()).grid.text();
    let look = |screen: &mut Screen, ms| {
        screen.settle(ms);
        screen
            .effects()
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Ask(_, HomeRequest::Look { sessions, rows, .. }) => Some((sessions, rows)),
                _ => None,
            })
            .expect("the screen asks for what it shows")
    };
    let (read, _) = look(&mut screen, 1_000);
    // The closed ones have a row each, which says nothing of what they did.
    assert_eq!(read, open.into_iter().collect::<Vec<_>>());
    // Every session in Rex has a record, and the newest of it is there.
    let newest = read
        .iter()
        .filter_map(|id| past(home.session(id)?, home.recent(id)).last());
    let newest: Vec<_> = newest.map(|moment| plain(&moment.text)).collect();
    assert_eq!(newest.len(), 12);
    for text in newest {
        let start: String = text.chars().take(20).collect();
        assert!(shown.contains(&start), "{start}");
    }

    // Inline grids request live rows only for the sessions the person can see.
    screen.resize(80, 24);
    let visible = |screen: &mut Screen, ms| {
        let rows = screen.frame().rows.iter().filter(session_tile);
        let ids = rows.map(|r| r.key.clone()).collect::<BTreeSet<_>>();
        let (words, live) = look(screen, ms);
        assert!(words.is_empty());
        assert!(ids.iter().eq(live.iter()), "{ids:?} vs {live:?}");
        ids
    };
    let before = visible(&mut screen, 2_000);
    let first = screen.frame().rows.iter().find(session_tile).unwrap();
    let first_id = first.key.clone();
    let wheel = Input::Wheel {
        by: 5,
        col: first.margins.left,
        row: first.y,
    };
    screen.input(wheel, 2_100);
    let after = visible(&mut screen, 3_000);
    assert!(before.contains(&first_id) && !after.contains(&first_id));
    assert!(!after.is_subset(&before));
}

// [sessions.live] [sessions.search]
#[test]
fn review_and_input_stay_above_the_chapters_of_the_selected_session() {
    let mut home = busy();
    home.live.clear();
    let chapters: Vec<_> = home
        .chapters
        .iter()
        .rev()
        .filter(|c| c.session == "s0")
        .collect();
    let mut task = session(SessionState::Done);
    for end in [TurnEnd::Checking, TurnEnd::Input] {
        task.turn_end = Some(end);
        let rows = text(&preview(&task, None, &chapters, &home, &cx(81, 20)));
        let at = rows
            .iter()
            .position(|row| row.starts_with("Chapters"))
            .unwrap();
        assert!(rows[..at].iter().any(|row| row == end.label()), "{rows:?}");
    }
}

// [sessions.live] [screen.foot] [screen.widths]
#[test]
fn changing_switching_and_login_surface_in_tiles_preview_and_footer_at_40_60_and_80_columns() {
    let cases = [
        (
            Changing::Switching,
            vapor_proto::SWITCHING_LOGIN,
            "looking for a login with room",
        ),
        (
            Changing::Login("codex-a".into()),
            "Moving to Codex coa",
            "moving to Codex coa",
        ),
        (
            Changing::Compacting,
            "Compacting its conversation",
            "compacting its conversation",
        ),
        (Changing::Reopening, "Reopening", "reopening"),
    ];
    for (change, expected_row, expected_foot) in cases {
        let mut home = busy();
        home.live = vec![Now {
            id: "s0".into(),
            live: vec![
                Live::Doing("Editing upload_test.rs".into()),
                Live::Changing(change.clone()),
                Live::Beside(3),
            ],
        }];
        let task = session(SessionState::Working);
        let chapters: Vec<_> = home
            .chapters
            .iter()
            .rev()
            .filter(|c| c.session == "s0")
            .collect();
        let labels = Labels {
            group: Some("Vapor"),
            project: Some("vapor"),
        };
        for width in [40, 60, 80] {
            // Tile in_group (both low and full-height tiles).
            for height in [3, 12] {
                let tile_rows = in_group(
                    &task,
                    Some(&upload()),
                    &home,
                    &cx(width, height),
                    Labels { ..labels },
                );
                let live_row = tile_rows
                    .iter()
                    .find(|row| row.text() == expected_row)
                    .unwrap_or_else(|| {
                        panic!(
                            "missing {expected_row:?} in tile at {width}x{height}: {:?}",
                            text(&tile_rows)
                        )
                    });
                assert_eq!(live_row.indent, 2, "{width}x{height}");
                assert!(
                    usize::from(live_row.indent) + live_row.text().width() <= usize::from(width),
                    "{width}x{height}: {}",
                    live_row.text()
                );
            }

            // Preview now section.
            let prev_rows = preview(&task, None, &chapters, &home, &cx(width, 40));
            let now_at = prev_rows
                .iter()
                .position(|row| row.text() == "Now")
                .expect("preview has Now heading");
            let now_row = &prev_rows[now_at + 1];
            assert_eq!(now_row.text(), expected_row, "preview at {width}");
            assert!(
                usize::from(now_row.indent) + now_row.text().width() <= usize::from(width),
                "preview at {width}: {}",
                now_row.text()
            );

            // Footer in_full (alone and beside Enter details).
            let foot_cx = cx(width, 3);
            let bare = fit::line(in_full(&task, &home, &foot_cx), Vec::new(), width).text();
            assert!(
                bare.starts_with(expected_foot),
                "bare footer at {width}: {bare:?}"
            );
            assert!(
                bare.width() <= usize::from(width),
                "bare at {width}: {bare:?}"
            );
            assert!(!bare.contains('…'), "bare at {width}: {bare:?}");

            let enter = vec![Token::new(Tone::Dim, "Enter details").or(9, "↵")];
            let with_enter = fit::line(in_full(&task, &home, &foot_cx), enter, width).text();
            assert!(
                with_enter.starts_with(expected_foot),
                "footer with Enter at {width}: {with_enter:?}"
            );
            assert!(
                with_enter.width() <= usize::from(width),
                "footer with Enter at {width}: {with_enter:?}"
            );
            assert!(
                !with_enter.contains('…'),
                "footer with Enter at {width}: {with_enter:?}"
            );
        }

        // Switching also takes precedence in the footer when the session still reports waiting for usage.
        let waiting = session(SessionState::WaitingForUsage { until: None });
        let foot = fit::line(in_full(&waiting, &home, &cx(60, 3)), Vec::new(), 60).text();
        assert!(foot.starts_with(expected_foot), "waiting footer: {foot:?}");
    }
}

// [sessions.live] [sessions.options]
#[test]
fn session_cards_only_show_the_client_and_details_keep_the_login_and_branch() {
    let mut home = busy();
    let mut s = session(SessionState::Working);
    let login = home
        .usage
        .logins
        .iter_mut()
        .find(|l| Some(&l.id) == s.login.as_ref())
        .unwrap();
    login.name = "Example Person <mail@example.org>".into();
    login.code = "exp".into();
    s.launch = Some(vapor_proto::dispatch::Launched {
        client: s.client,
        model: "claude-opus-5-6".into(),
        effort: s.effort,
        changed: true,
    });
    for pictures in [true, false] {
        let cx = Cx {
            pictures,
            ..cx(47, 3)
        };
        let rows = tile(&s, None, &home, &cx);
        let shown = text(&rows).join(" ");
        for hidden in ["exp", "high", "fix-upload-lock", "@", "/src/"] {
            assert!(!shown.contains(hidden), "{shown}");
        }
        assert_eq!(
            rows[0].right.iter().any(|p| matches!(p, Piece::Mark(_))),
            pictures
        );
        let words = fit::line(identity(&s, &home, &cx), branch(&s), cx.width).text();
        assert!(words.contains("exp") && words.contains("high"), "{words}");
        assert!(
            words.ends_with("fix-upload-lock") && !words.contains('@'),
            "{words}"
        );
    }
}

// [sessions.options] [screen.widths]
#[test]
fn session_column_shortens_ultra_before_losing_the_icon_or_login() {
    let home = busy();
    let s = home.session("s7").unwrap();
    let cx = Cx {
        pictures: true,
        ..cx(38, 30)
    };
    let status = vec![
        Token::of(sign(s, &home)),
        Token::new(Tone::Text, "Working").gap(" "),
    ];
    let line = fit::line(identity(s, &home, &cx), status, cx.width);
    assert_eq!(line.text(), "(Claude) clb · Fable ultra  ● Working");
}

// [sessions.chapters] OpenCode has no grant to send the conversation
// to another model. Shorten the visible answer on this screen.
#[test]
fn opencode_shows_a_local_summary_only_for_the_current_turn() {
    for width in [40, 60, 80, 120, 240] {
        let mut home = busy();
        let mut session = session(SessionState::Done);
        session.client = Client::OpenCode;
        session.summary.clear();
        session.turn_end = None;
        session.title = "Check the upload and report which tests need another run".into();
        home.recent.clear();
        let compact = |home: &Home| {
            let recent = home.recent(&session.id);
            text(&tile(&session, recent, home, &cx(width, 2)))
        };
        let before = compact(&home);
        assert!(before.join(" ").contains("Opn"));
        assert!(before.iter().all(|line| !line.is_empty()));
        let mut recent = upload();
        recent.session.clone_from(&session.id);
        recent.moments = vec![
            moment(MomentKind::Asked, "Fix the test"),
            moment(
                MomentKind::Said,
                "**Two tests passed.**\n\nTest output follows.",
            ),
        ];
        home.recent = vec![recent];
        let cx = cx(width, 10);
        assert_eq!(doing(&session, &home, &cx), "Two tests passed.");
        assert_eq!(compact(&home)[1], "Two tests passed.");
        let line = doing::line(&session, &[], &home, &cx, width);
        assert_eq!(line.text(), "Two tests passed.");
        let inline = activity::inline(&session, Some(&home.recent[0]), width.into(), 4);
        let shown = text(&inline).join("\n");
        assert!(
            shown.contains("Two tests passed.") && !shown.contains("No summary yet"),
            "{shown}"
        );
        home.recent[0]
            .moments
            .push(moment(MomentKind::Asked, "Repeat"));
        assert_eq!(doing(&session, &home, &cx), "");
        assert_eq!(compact(&home), before);
        home.recent[0]
            .moments
            .push(moment(MomentKind::Update, "Turn interrupted."));
        assert_eq!(doing(&session, &home, &cx), "Turn interrupted.");
        assert_eq!(compact(&home)[1], "Turn interrupted.");
        let preview = preview(&session, Some(&home.recent[0]), &[], &home, &cx);
        let shown = text(&preview).join("\n");
        assert!(
            shown.contains("Turn interrupted.") && !shown.contains("Two tests passed."),
            "{shown}"
        );
        session.state = SessionState::Closed;
        assert_eq!(doing(&session, &home, &cx), "Turn interrupted.");
        session.summary = "A saved summary.".into();
        assert_eq!(doing(&session, &home, &cx), session.summary);
    }
}

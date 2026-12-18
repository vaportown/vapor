// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    KeyCode as Key, TuiAction, TuiState, checkpoint, click_label, compact_sessions,
    scrolling::screen,
};
use serde_json::json;
use vapor_proto::missions::{Mission, MissionStatus, MissionWake};

fn report() -> TuiState {
    let mut s = compact_sessions(vec![]);
    s.enable_session_input(true);
    s.set_terminal_width(30);
    s.snapshot.generated_at_secs = 1_797_494_400;
    assert_eq!(s.handle_key(Key::Char('5')), Some(TuiAction::LoadMissions));
    let m: Mission = serde_json::from_value(json!({
        "id":"report", "host":"studio", "revision":7, "status":"active",
        "brief":{"title":"Daily report for the release ".to_owned() + &"checklist ".repeat(32) + "and packaging",
            "instructions":"Verify the installer.","project":"Guides",
            "cwd":"/demo/guides","work_class":"taste","daily_microfuel":20000000,
            "capacity_microfuel":60000000,"estimate_microfuel":10000000,
            "wake":{"kind":"interval","every_secs":86400,"next_at_secs":1797582617}},
        "balance_microfuel":30000000,"goals":[], "pending_wake":false,
        "last_result":"Packages verified.\nFull log. ".to_owned() + &"Line. ".repeat(7000),
        "last_summary":"Packages verified."
    })).unwrap();
    s.replace_mission_page(vec![m], vec![], false);
    s
}

// spec[verify mission.reader.latest] spec[verify mission.reader.composer]
#[test]
fn a_daily_report_shows_the_outcome_before_settings_and_keeps_the_question() {
    let mut s = report();
    let list = checkpoint(&s, 30, "overview-list.svg");
    assert!(
        list.contains("Daily report") && list.contains("waiting"),
        "{list}"
    );
    assert!(matches!(
        s.handle_key(Key::Enter),
        Some(TuiAction::MissionHistory { .. })
    ));
    let detail = checkpoint(&s, 30, "overview-daily.svg");
    for hint in [
        "▰▰▰▱▱▱",
        "30.00",
        "20.00/day · ~10.00/pass",
        "Daily",
        "2026-12-18 08:30:17 UTC",
        "✦ Latest result",
        "Packages verified.",
        "i Ask about schedule or fuel",
    ] {
        assert!(detail.contains(hint), "{hint} missing from {detail}");
    }
    assert!(!detail.contains("Full log") && !detail.contains("1797582617"));
    s.handle_key(Key::End);
    let end = checkpoint(&s, 30, "overview-title.svg");
    assert!(end.contains("packaging"), "{end}");
    s.handle_key(Key::Home);
    click_label(&mut s, &detail, "Ask about");
    s.paste_reply("Move the report to Friday?");
    let mut m = s.missions[0].clone();
    m.revision += 1;
    m.status = MissionStatus::Paused;
    m.brief.wake = MissionWake::At {
        at_secs: 1_796_889_600,
    };
    m.last_result = Some("Installer signed.".into());
    m.last_summary = None;
    s.replace_mission_page(vec![m.clone()], vec![], false);
    assert_eq!(s.handle_key(Key::Enter), None);
    s.set_terminal_width(128);
    let paused = checkpoint(&s, 128, "overview-paused.svg");
    for hint in [
        "paused",
        "2026-12-10 08:00:00 UTC",
        "Installer signed.",
        "20.00 per day",
        "10.00 estimated per pass",
        "Move the report to Friday?",
        "Mission changed",
    ] {
        assert!(paused.contains(hint), "{hint} missing from {paused}");
    }
    assert!(!paused.contains("Next ") && !paused.contains("Packages verified."));
    assert_eq!(s.handle_key(Key::Esc), None);
    assert_eq!(s.handle_key(Key::Char('i')), None);
    assert!(screen(&s, 128, 22).contains("Move the report to Friday?"));
    assert_eq!(s.missions[0], m);
}

// spec[verify mission.reader.latest] spec[verify mission.reader.composer]
#[test]
fn exhaustion_and_ended_work_never_promise_another_pass() {
    let mut s = report();
    let mut m = s.missions[0].clone();
    m.balance_microfuel = -1;
    m.pending_wake = true;
    s.replace_mission_page(vec![m.clone()], vec![], false);
    assert!(screen(&s, 30, 22).contains("waiting for fuel"));
    s.handle_key(Key::Enter);
    let waiting = checkpoint(&s, 30, "overview-debt.svg");
    assert!(
        waiting.contains("0.000001 owed") && waiting.contains("waiting for fuel"),
        "{waiting}"
    );
    m.status = MissionStatus::Ended;
    m.active_run_id = Some("historical".into());
    m.revision += 1;
    s.replace_mission_page(vec![m], vec![], false);
    let ended = checkpoint(&s, 30, "overview-ended.svg");
    assert!(
        ended.contains("ended")
            && ended.contains("read only")
            && ended.contains("Packages verified."),
        "{ended}"
    );
    for hidden in [
        "Next ",
        "pass reserved",
        "waiting for fuel",
        "w wake",
        "p resume",
        "schedule or fuel",
    ] {
        assert!(!ended.contains(hidden), "{hidden} in {ended}");
    }
    assert_eq!(s.handle_key(Key::Char('w')), None);
}

// spec[verify mission.reader.latest]
#[test]
fn an_open_pass_is_visible_until_the_host_releases_it() {
    for width in [30, 128] {
        let mut s = report();
        s.set_terminal_width(width);
        let mut m = s.missions[0].clone();
        s.handle_key(Key::Enter);
        m.active_run_id = Some("last".into());
        for status in [MissionStatus::Paused, MissionStatus::Ended] {
            m.revision += 1;
            m.status = status;
            s.replace_mission_page(vec![m.clone()], vec![], false);
            let open = screen(&s, width, 22);
            assert!(open.contains("pass open"), "{open}");
            assert!(!open.contains("w wake"));
        }
        m.active_run_id = None;
        m.revision += 1;
        s.replace_mission_page(vec![m], vec![], false);
        let ended = screen(&s, width, 22);
        assert!(
            ended.contains("ended") && !ended.contains("pass open"),
            "{ended}"
        );
    }
}

// spec[verify mission.reader.latest]
#[test]
fn a_private_reply_wait_hides_the_event_key_and_disables_manual_wake() {
    for width in [30, 128] {
        let mut s = report();
        s.set_terminal_width(width);
        let mut m = s.missions[0].clone();
        m.brief.wake = MissionWake::Event {
            key: "vapor.request.v1/ntf_0123456789abcdef.123".into(),
        };
        s.replace_mission_page(vec![m.clone()], vec![], false);
        s.handle_key(Key::Enter);
        let waiting = screen(&s, width, 22);
        assert!(
            waiting.contains("private reply") && !waiting.contains("vapor.request"),
            "{waiting}"
        );
        assert!(!waiting.contains("w wake"));
        assert_eq!(s.handle_key(Key::Char('w')), None);
        m.revision += 1;
        m.brief.wake = MissionWake::Event {
            key: "publish".into(),
        };
        s.replace_mission_page(vec![m], vec![], false);
        let ordinary = screen(&s, width, 22);
        assert!(
            ordinary.contains("publish") && !ordinary.contains("private reply"),
            "{ordinary}"
        );
        assert!(s.handle_key(Key::Char('w')).is_some());
    }
}

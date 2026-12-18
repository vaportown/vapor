// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Two takes of one score, with the same project title and different credits.
use super::*;
use vapor_proto::panel::{App, Panel, Tab};
use vapor_tui::app::panel::{
    Answer, Request, files,
    music::{Action, Track},
};

fn take(n: usize) -> Tab {
    Tab {
        id: format!("take-{}", n.to_string().repeat(64)),
        app: App::Music,
        pinned: true,
        title: format!("Music · {}", n.to_string().repeat(12)),
        target: Some(format!(
            "f_{}:f_{}",
            n.to_string().repeat(26),
            (n + 2).to_string().repeat(26)
        )),
    }
}

fn two_takes() -> (TuiState, Instant) {
    let mut state = compact_sessions(vec![host_session("studio")]);
    state.handle_key(KeyCode::Enter);
    let now = Instant::now();
    let read = state.panel_request(now, true).unwrap();
    let Request::Read(subject) = &*read else {
        panic!()
    };
    let mut panel = Panel::initial(subject.clone());
    panel.tabs = vec![
        Tab {
            id: "forum".into(),
            app: App::Forum,
            pinned: true,
            title: "Forum".into(),
            target: None,
        },
        take(1),
        take(2),
    ];
    panel.focus = Some(take(2).id);
    state.finish_panel(&read, Some(Answer::Panel(panel)));
    state.handle_key(KeyCode::Char('v'));
    (state, now)
}

fn finish(state: &mut TuiState, now: Instant, n: usize, action: Action, notice: Option<&str>) {
    let read = state.panel_request(now, true).expect("local Files read");
    let Request::Files(files::Request::Music(q)) = &*read else {
        panic!("Selecting a take must never modify shared tabs")
    };
    assert_eq!(
        format!("{}:{}", q.project, q.audio),
        take(n).target.unwrap()
    );
    assert_eq!(q.action, action);
    assert_eq!(q.project_hash.as_deref(), take(n).id.strip_prefix("take-"));
    let track = Track {
        request: q.clone(),
        title: "Spring".into(),
        credits: if n == 1 {
            "Composer · self-reported"
        } else {
            "No clip credits"
        }
        .into(),
        audio_bytes: Some(1048576),
        notice: notice.map(str::to_owned),
    };
    state.finish_panel(&read, Some(Answer::Files(files::Answer::Music(track))));
}

// spec[verify app.music.project]
#[test]
fn music_switches_takes_without_reordering_or_exporting_an_unseen_replacement() {
    let (mut state, now) = two_takes();
    finish(&mut state, now, 2, Action::Preview, None);
    let edit = checkpoint(&state, 54, "music-edit.svg");
    assert!(edit.contains("No clip credits"), "{edit}");
    state.handle_key(KeyCode::Left);
    finish(&mut state, now, 1, Action::Preview, None);
    click_label(&mut state, &edit, "s Project");
    state.handle_key(KeyCode::Enter);
    assert!(
        state.panel_request(now, true).is_none(),
        "The edited take's controls must not act on the original"
    );
    let first = checkpoint(&state, 54, "music-first.svg");
    assert!(
        first.contains("Take 1/2")
            && first.contains("Composer")
            && !first.contains("No clip credits"),
        "{first}"
    );
    assert!(edit.contains("Take 2/2"), "{edit}");
    click_label(&mut state, &first, "Enter play");
    finish(
        &mut state,
        now,
        1,
        Action::Play,
        Some("Opened ./vapor-first.wav"),
    );
    let opened = checkpoint(&state, 54, "music-first-play.svg");
    assert!(opened.contains("Opened ./vapor-first.wav"), "{opened}");
    state.handle_key(KeyCode::Char('s'));
    finish(
        &mut state,
        now,
        1,
        Action::ExportProject,
        Some("Could not save project · s retry"),
    );
    let failed = checkpoint(&state, 54, "music-retry.svg");
    assert!(
        failed.contains("s retry") && failed.contains("Composer"),
        "{failed}"
    );
    state.handle_key(KeyCode::Char('s'));
    finish(
        &mut state,
        now,
        1,
        Action::ExportProject,
        Some("Saved ./vapor-first.vmusic"),
    );
    let saved = checkpoint(&state, 54, "music-recovered.svg");
    assert!(
        saved.contains("./vapor-first.vmusic") && !saved.contains("retry"),
        "{saved}"
    );
    state.handle_key(KeyCode::Char('l'));
    finish(
        &mut state,
        now,
        1,
        Action::ExportLink,
        Some("Player link in ./vapor-first.txt"),
    );
    let link = checkpoint(&state, 30, "music-link.svg");
    assert!(
        link.contains("Take 1/2") && link.contains("vapor-first.txt") && link.contains("l Link"),
        "{link}"
    );
    state.handle_key(KeyCode::Right);
    finish(&mut state, now, 2, Action::Preview, None);
    let returned = checkpoint(&state, 54, "music-return.svg");
    assert_eq!(returned, edit);
    state.handle_key(KeyCode::Char('w'));
    finish(
        &mut state,
        now,
        2,
        Action::ExportAudio,
        Some("Saved ./vapor-edit.wav"),
    );
    assert!(state.panel_request(now, true).is_none());
}

// spec[verify app.music.project]
#[test]
fn music_actions_expire_even_after_returning_to_the_same_pair() {
    let (mut state, now) = two_takes();
    finish(&mut state, now, 2, Action::Preview, None);
    let edit = checkpoint(&state, 54, "music-before-revisit.svg");
    state.handle_key(KeyCode::Left);
    let late = state.panel_request(now, true).unwrap();
    state.handle_key(KeyCode::Right);
    finish(&mut state, now, 2, Action::Preview, None);
    state.finish_panel(&late, None);
    click_label(&mut state, &edit, "w WAV");
    assert!(state.panel_request(now, true).is_none());
    let again = checkpoint(&state, 54, "music-after-revisit.svg");
    assert_eq!(again, edit);
    state.handle_key(KeyCode::Char('r'));
    finish(&mut state, now, 2, Action::Preview, None);
    state.handle_key(KeyCode::Char('w'));
    assert!(state.panel_request(now, true).is_none());
    state.handle_key(KeyCode::Esc);
    click_label(&mut state, &again, "l Link");
    assert!(state.panel_request(now, true).is_none());
    let unfocused = checkpoint(&state, 54, "music-stale-focus.svg");
    assert!(
        unfocused.contains("Link") && !unfocused.contains("Enter play"),
        "{unfocused}"
    );
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    KeyCode as Key, TuiAction, TuiState, activate_label, checkpoint, click_label, compact_sessions,
    host_session, scrolling::screen,
};
use crossterm::event::KeyModifiers;
use std::sync::Arc;
use vapor_proto::{
    missions::local::{Kept, KeptMission, KeptPage, Queued},
    session_approval::Subject,
};
use vapor_tui::app::kept::{Request, Response};

const FIRST: &str = "m_00000000000000000000000001";
const SECOND: &str = "m_00000000000000000000000002";
const PROMPT: &str = "Compare package sizes.";

fn session(width: u16) -> TuiState {
    let mut row = host_session("studio");
    row.title = "Installer build".into();
    row.pid = Some(100);
    let mut s = compact_sessions(vec![row]);
    s.set_terminal_width(width);
    s.enable_session_input(true);
    s.enable_manual_missions();
    s.kept_host(Some("studio"));
    if width < 100 {
        s.handle_key(Key::Enter);
    }
    s
}
fn subject() -> Subject {
    Subject {
        host_id: "studio".into(),
        task_id: "shared".into(),
        session_id: "wrapper".into(),
        created_at_secs: 12,
    }
}
fn submit(s: &mut TuiState) -> Option<TuiAction> {
    s.handle_modified_key(Key::Char('s'), KeyModifiers::CONTROL)
}
fn request(action: Option<TuiAction>) -> Arc<Request> {
    let Some(TuiAction::Kept(request)) = action else {
        panic!("expected a kept Mission request, saw {action:?}");
    };
    request
}
fn page(revision: u64) -> Response {
    let row = |id: &str, title: &str| KeptMission {
        id: id.into(),
        title: title.into(),
        project: Some("Guides".into()),
        status: "active".into(),
        revision,
        can_prompt: true,
        subject: None,
    };
    Response::Page(KeptPage {
        host_id: "studio".into(),
        missions: vec![row(FIRST, "Release notes"), row(SECOND, "Installer build")],
        next: None,
    })
}
fn queued(request: &Request) -> Response {
    let Request::Prompt(id, body) = request else {
        panic!()
    };
    Response::Queued(Queued {
        mission: id.clone(),
        request_id: body.request_id.clone(),
        entry: format!("req/{}", body.request_id),
        state: "queued".into(),
    })
}

// spec[verify mission.keep.no-copy]
#[test]
fn keep_uses_the_current_wrapper_and_replays_only_that_request() {
    let mut s = session(30);
    let view = checkpoint(&s, 30, "keep-session.svg");
    assert!(view.contains("F8 Keep"), "{view}");
    click_label(&mut s, &view, "F8 Keep");
    assert_eq!(submit(&mut s), None);
    let review = checkpoint(&s, 30, "keep-review.svg");
    assert!(
        review.contains("Installer build") && review.contains("Ctrl+S Keep"),
        "{review}"
    );
    let sent = request(activate_label(&mut s, &review, "Ctrl+S Keep"));
    let Request::Keep(body) = &*sent else {
        panic!()
    };
    assert_eq!(body.subject, subject());
    assert_eq!(submit(&mut s), None);
    s.finish_kept(&sent, Response::Unknown);
    assert_eq!(submit(&mut s), None);
    s.set_terminal_width(128);
    let retry = checkpoint(&s, 128, "keep-retry.svg");
    assert!(retry.contains("Ctrl+S Retry"), "{retry}");
    let same = request(submit(&mut s));
    assert_eq!(sent, same);
    assert!(!Arc::ptr_eq(&sent, &same));
    let done = || {
        Response::Kept(Kept {
            mission: SECOND.into(),
            subject: subject(),
            request_id: body.request_id.clone(),
            kept: true,
        })
    };
    s.finish_kept(&sent, done());
    assert!(!screen(&s, 128, 22).contains(SECOND));
    s.finish_kept(&same, done());
    let saved = checkpoint(&s, 128, "keep-saved.svg");
    assert!(
        saved.contains("Mission kept") && saved.contains(SECOND),
        "{saved}"
    );
    assert_eq!(submit(&mut s), None);
    assert_eq!(s.handle_key(Key::Esc), None);
    assert_eq!(
        s.selected_task().unwrap().session_id.as_ref().unwrap().0,
        "wrapper"
    );
    assert!(s.missions.is_empty());
    assert!(!screen(&s, 128, 22).contains("F8 Keep"));
}

// spec[verify mission.domain.prompt-into] spec[verify list.create-target]
#[test]
fn a_prompt_goes_to_the_painted_mission_and_survives_a_stale_revision() {
    let mut s = session(128);
    s.handle_key(Key::Char('n'));
    s.paste_draft(PROMPT);
    s.set_terminal_width(30);
    let draft = checkpoint(&s, 30, "kept-draft.svg");
    for label in ["Enter send", "Ctrl+N Mission", "F8 Kept", "Esc close"] {
        assert!(draft.contains(label), "{label} missing in {draft}");
    }
    let load = request(activate_label(&mut s, &draft, "F8 Kept"));
    assert!(matches!(&*load,Request::List{host,after:None} if host=="studio"));
    s.finish_kept(&load, page(2));
    let list = checkpoint(&s, 30, "kept-list.svg");
    assert!(
        list.contains("Installer build")
            && list.contains("Release notes")
            && list.contains(FIRST)
            && list.contains("Guides"),
        "{list}"
    );
    s.handle_key(Key::Down);
    assert_eq!(s.handle_key(Key::Enter), None);
    let moved = screen(&s, 30, 22);
    assert!(
        moved.contains("Release notes") && moved.contains(SECOND),
        "{moved}"
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(submit(&mut s), None);
    let review = checkpoint(&s, 30, "kept-target.svg");
    assert!(
        review.contains(PROMPT) && review.contains(SECOND),
        "{review}"
    );
    let send = request(submit(&mut s));
    let Request::Prompt(id, body) = &*send else {
        panic!()
    };
    assert_eq!(id, SECOND);
    assert_eq!(body.prompt, PROMPT);
    assert_eq!(body.expected_revision, 2);
    s.finish_kept(&send, Response::Changed);
    s.set_terminal_width(128);
    let stale = checkpoint(&s, 128, "kept-stale.svg");
    assert!(
        stale.contains("refresh") && stale.contains(PROMPT),
        "{stale}"
    );
    assert_eq!(submit(&mut s), None);
    let reread = request(s.handle_key(Key::Char('r')));
    s.finish_kept(&reread, page(3));
    let fresh = screen(&s, 128, 22);
    click_label(&mut s, &fresh, "Installer build");
    let next = checkpoint(&s, 128, "kept-review.svg");
    assert!(next.contains(PROMPT) && next.contains(SECOND), "{next}");
    let fresh = request(activate_label(&mut s, &next, "Ctrl+S Send"));
    let Request::Prompt(id, body2) = &*fresh else {
        panic!()
    };
    assert_eq!(id, SECOND);
    assert_eq!(body2.expected_revision, 3);
    assert_ne!(body2.request_id, body.request_id);
    s.finish_kept(&fresh, queued(&fresh));
    let complete = checkpoint(&s, 128, "kept-queued.svg");
    assert!(
        complete.contains("Prompt queued")
            && !complete.contains("started")
            && complete.contains(&body2.request_id),
        "{complete}"
    );
    assert_eq!(s.handle_key(Key::Esc), None);
    assert_eq!(s.handle_key(Key::Enter), None);
    assert!(s.draft.is_empty());
}

// spec[verify mission.keep.no-copy]
#[test]
fn keeping_a_session_needs_one_live_local_identity_until_confirmation() {
    for width in [30, 128] {
        let s = session(width);
        let old = screen(&s, width, 22);
        assert!(old.contains("F8 Keep"), "{old}");
        let live = s.selected_task().unwrap().clone();
        let mut review = s.clone();
        assert_eq!(review.handle_key(Key::F(8)), None);
        let shown = screen(&review, width, 22);
        assert!(shown.contains("Ctrl+S Keep"), "{shown}");
        for alteration in [
            "other host",
            "different session",
            "duplicate",
            "swapped process",
            "ended",
            "scheduled",
        ] {
            let mut replaced = live.clone();
            match alteration {
                "other host" => replaced.host_id = Some(vapor_proto::HostId("remote".into())),
                "different session" => replaced.created_at_secs += 1,
                "swapped process" => replaced.pid = Some(200),
                "ended" => replaced.state = vapor_proto::TaskState::Exited,
                "scheduled" => {
                    replaced
                        .facets
                        .insert("vapor.mission".into(), serde_json::json!({"id":"daily"}));
                }
                _ => {}
            }
            let rows = if alteration == "duplicate" {
                vec![live.clone(), replaced]
            } else {
                vec![replaced]
            };
            let mut stale = review.clone();
            stale.update_tasks(rows.clone());
            assert_eq!(submit(&mut stale), None);
            assert!(
                !screen(&stale, width, 22).contains("Ctrl+S Keep"),
                "{alteration}"
            );
            let mut before = s.clone();
            before.update_tasks(rows);
            click_label(&mut before, &old, "F8 Keep");
            assert!(
                !screen(&before, width, 22).contains("Ctrl+S Keep"),
                "{alteration}"
            );
        }
        review.kept_host(None);
        assert_eq!(submit(&mut review), None);
        assert!(!screen(&review, width, 22).contains("Ctrl+S Keep"));
    }
}
fn choose(s: &mut TuiState) {
    screen(s, 30, 22);
    let load = request(s.handle_key(Key::F(8)));
    s.finish_kept(&load, page(9));
    let view = screen(s, 30, 22);
    click_label(s, &view, "Installer build");
    assert!(screen(s, 30, 22).contains("Ctrl+S Send"));
}

// spec[verify mission.keep.no-copy] spec[verify mission.domain.prompt-into]
#[test]
fn short_receipts_and_prompt_errors_are_still_readable_after_the_origin_closes() {
    let mut keep = session(30);
    screen(&keep, 30, 8);
    keep.handle_key(Key::F(8));
    screen(&keep, 30, 8);
    let req = request(submit(&mut keep));
    let Request::Keep(k) = &*req else { panic!() };
    keep.finish_kept(
        &req,
        Response::Kept(Kept {
            mission: SECOND.into(),
            subject: subject(),
            request_id: k.request_id.clone(),
            kept: true,
        }),
    );
    assert!(!screen(&keep, 30, 8).contains(SECOND));
    assert_eq!(keep.handle_key(Key::End), None);
    let end = screen(&keep, 30, 8);
    assert!(end.contains("work here."), "{end}");
    keep.handle_key(Key::PageUp);
    assert!(screen(&keep, 30, 8).contains(SECOND));
    assert_eq!(submit(&mut keep), None);

    let mut send = session(30);
    send.handle_key(Key::Char('n'));
    send.paste_draft(PROMPT);
    choose(&mut send);
    let req = request(submit(&mut send));
    let Request::Prompt(_, p) = &*req else {
        panic!()
    };
    send.finish_kept(&req, queued(&req));
    assert!(!screen(&send, 30, 8).contains(SECOND));
    assert_eq!(send.handle_key(Key::End), None);
    let end = super::support::sized_surface(30, 8, "kept-receipt.svg", |frame| {
        vapor_tui::ui::draw_frame(frame, &send)
    });
    assert!(end.contains(SECOND) && end.contains(&p.request_id), "{end}");
    assert_eq!(submit(&mut send), None);

    let mut blocked = session(30);
    blocked.handle_key(Key::Char('n'));
    blocked.paste_draft("/voice off");
    screen(&blocked, 30, 22);
    blocked.handle_key(Key::F(8));
    assert!(!screen(&blocked, 30, 5).contains("prompt."));
    blocked.handle_key(Key::End);
    let end = screen(&blocked, 30, 5);
    assert!(end.contains("prompt."), "{end}");
    assert_eq!(submit(&mut blocked), None);
}

// spec[verify mission.domain.prompt-into] spec[verify ui.action.check-before-repeat]
#[test]
fn uncertain_prompt_never_falls_through_to_a_new_session() {
    let mut s = session(30);
    s.handle_key(Key::Char('n'));
    s.paste_draft(PROMPT);
    choose(&mut s);
    s.paste_draft("not part of the prompt");
    let sent = request(submit(&mut s));
    assert_eq!(s.draft, PROMPT);
    assert_eq!(s.handle_key(Key::Esc), None);
    let Response::Queued(mut wrong) = queued(&sent) else {
        panic!()
    };
    wrong.mission = FIRST.into();
    s.finish_kept(&sent, Response::Queued(wrong));
    let lost = checkpoint(&s, 30, "kept-unconfirmed.svg");
    assert!(lost.contains("Ctrl+S Retry"), "{lost}");
    // Keep the request ID on one line for copying into a receipt lookup.
    let Request::Prompt(_, body) = &*sent else {
        panic!()
    };
    assert!(sent.valid_for("studio"));
    assert!(
        lost.lines().any(|line| line.trim() == body.request_id),
        "{lost}"
    );
    assert_eq!(s.handle_key(Key::Esc), None);
    assert_eq!(s.handle_key(Key::Enter), None);
    let draft = checkpoint(&s, 30, "kept-unsent.svg");
    assert!(
        !draft.contains("Enter send") && draft.contains("F8") && draft.contains(PROMPT),
        "{draft}"
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(s.handle_key(Key::F(8)), None);
    assert_eq!(submit(&mut s), None);
    let retry = screen(&s, 30, 22);
    assert!(retry.contains("Ctrl+S Retry"), "{retry}");
    let same = request(submit(&mut s));
    assert_eq!(same, sent);
    s.finish_kept(&sent, queued(&sent));
    assert_eq!(s.draft, PROMPT);
    s.finish_kept(&same, queued(&same));
    let receipt = screen(&s, 30, 22);
    assert!(
        receipt.contains("Prompt queued")
            && receipt.lines().any(|line| line.trim() == body.request_id),
        "{receipt}"
    );
    assert!(s.draft.is_empty());
}

// spec[verify mission.domain.prompt-into] spec[verify ui.action.check-before-repeat]
#[test]
fn losing_access_cannot_redirect_a_pending_or_unconfirmed_prompt() {
    let mut s = session(30);
    s.handle_key(Key::Char('n'));
    s.paste_draft(PROMPT);
    choose(&mut s);
    let sent = request(submit(&mut s));
    for step in ["waiting", "lost", "back", "closed"] {
        let mut draft = s.clone();
        if step != "waiting" {
            draft.finish_kept(&sent, Response::Unknown);
        }
        if matches!(step, "back" | "closed") {
            draft.handle_key(Key::Esc);
            screen(&draft, 30, 22);
        }
        if step == "closed" {
            draft.handle_key(Key::Esc);
        }
        draft.enable_session_input(false);
        draft.finish_kept(&sent, queued(&sent));
        draft.kept_host(None);
        if step == "closed" {
            draft.handle_key(Key::Char('n'));
        }
        let view = if step == "closed" {
            checkpoint(&draft, 30, "kept-withdrawn.svg")
        } else {
            screen(&draft, 30, 22)
        };
        assert_eq!(draft.draft, PROMPT, "{step}");
        assert!(
            view.contains("Check Mission")
                && !view.contains("Enter send")
                && !view.contains("Ctrl+N")
                && !view.contains("F8 Kept"),
            "{step} {view}"
        );
        assert_eq!(draft.handle_key(Key::Enter), None);
        assert_eq!(
            draft.handle_modified_key(Key::Char('n'), KeyModifiers::CONTROL),
            None
        );
        draft.enable_session_input(true);
        draft.kept_host(Some("other"));
        assert!(!screen(&draft, 30, 22).contains("F8 Kept"));
        assert_eq!(draft.handle_key(Key::F(8)), None);
        draft.handle_key(Key::Char('!'));
        let view = screen(&draft, 30, 22);
        assert!(
            view.contains("Enter send") && !view.contains("Check Mission"),
            "{view}"
        );
        assert_eq!(
            draft.handle_key(Key::Enter),
            Some(TuiAction::Dispatch(format!("{PROMPT}!")))
        );
    }
}

// spec[verify mission.domain.prompt-into]
#[test]
fn host_and_page_membership_survive_navigation_or_disable_confirmation() {
    let mut s = session(30);
    s.handle_key(Key::Char('n'));
    s.paste_draft(PROMPT);
    screen(&s, 30, 22);
    let load = request(s.handle_key(Key::F(8)));
    let first = || {
        let Response::Page(p) = page(1) else { panic!() };
        p
    };
    for case in [
        "other host",
        "duplicate",
        "bad cursor",
        "path",
        "bad revision",
        "foreign wrapper",
    ] {
        let mut step = s.clone();
        let mut p = first();
        match case {
            "other host" => p.host_id = "remote".into(),
            "duplicate" => p.missions[1].id = FIRST.into(),
            "bad cursor" => p.next = Some(FIRST.into()),
            "path" => p.missions[1].id = "m_../../other".into(),
            "bad revision" => p.missions[1].revision = 0,
            _ => {
                p.missions[1].subject = Some(Subject {
                    host_id: "remote".into(),
                    ..subject()
                })
            }
        }
        step.finish_kept(&load, Response::Page(p));
        let refused = screen(&step, 30, 22);
        assert!(
            !refused.contains("Release notes") && refused.contains("refresh"),
            "{case} {refused}"
        );
        assert_eq!(step.handle_key(Key::Enter), None);
        assert_eq!(submit(&mut step), None);
    }
    let mut p = first();
    p.missions[0].can_prompt = false;
    p.missions[0].status = "paused".into();
    p.missions.truncate(1);
    p.next = Some(FIRST.into());
    s.finish_kept(&load, Response::Page(p));
    let disabled = checkpoint(&s, 30, "kept-paused.svg");
    assert!(
        disabled.contains("paused") && disabled.contains("] next"),
        "{disabled}"
    );
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(submit(&mut s), None);
    let next = request(s.handle_key(Key::Char(']')));
    assert!(matches!(&*next,Request::List{after:Some(id),..} if id==FIRST));
    let mut p = first();
    p.missions.remove(0);
    s.finish_kept(&next, Response::Page(p));
    let other = screen(&s, 30, 22);
    assert!(
        other.contains("Installer build") && !other.contains("Release notes"),
        "{other}"
    );
    let prev = request(s.handle_key(Key::Char('[')));
    assert_eq!(prev, load);
    assert!(!Arc::ptr_eq(&prev, &load));
    s.finish_kept(
        &prev,
        Response::Page(KeptPage {
            host_id: "studio".into(),
            missions: vec![],
            next: None,
        }),
    );
    let empty = checkpoint(&s, 30, "kept-empty.svg");
    assert!(
        empty.contains("No kept Missions") && empty.contains("Esc back"),
        "{empty}"
    );
    assert_eq!(s.handle_key(Key::Esc), None);
    assert_eq!(s.handle_key(Key::Enter), None);
    assert_eq!(s.draft, PROMPT);
}

// spec[verify list.create-target] spec[verify mission.domain.prompt-into]
#[test]
fn the_feature_and_plain_text_are_required_before_loading_any_mission() {
    for width in [30, 128] {
        let mut s = session(width);
        s.kept_host(None);
        assert!(!screen(&s, width, 22).contains("F8 Keep"));
        assert_eq!(s.handle_key(Key::F(8)), None);
        s.handle_key(Key::Char('n'));
        s.paste_draft(PROMPT);
        assert!(!screen(&s, width, 22).contains("F8 Kept"));
        assert_eq!(s.handle_key(Key::F(8)), None);
        assert_eq!(
            s.handle_key(Key::Enter),
            Some(TuiAction::Dispatch(PROMPT.into()))
        );
    }
    for draft in ["/voice off", "Read [doc](att:a1)", &"中".repeat(2731)] {
        let mut s = session(30);
        s.handle_key(Key::Char('n'));
        s.paste_draft(draft);
        // The composer can wrap a large paste in a text fence.
        let before = s.draft.clone();
        assert!(before.contains(draft));
        screen(&s, 30, 22);
        assert_eq!(s.handle_key(Key::F(8)), None);
        let blocked = screen(&s, 30, 22);
        assert!(
            blocked.contains("Esc back") && !blocked.contains("Ctrl+S"),
            "{blocked}"
        );
        s.handle_key(Key::Esc);
        assert_eq!(s.draft, before);
        assert_eq!(s.handle_key(Key::Enter), None);
    }
}

// spec[verify mission.keep.no-copy]
#[test]
fn resizing_preserves_the_subject_but_a_mismatched_keep_receipt_never_confirms_it() {
    let mut s = session(128);
    screen(&s, 128, 22);
    s.handle_key(Key::F(8));
    s.set_terminal_width(30);
    assert!(screen(&s, 30, 22).contains("Ctrl+S Keep"));
    let req = request(submit(&mut s));
    let Request::Keep(body) = &*req else { panic!() };
    for case in ["host", "wrapper", "clock", "request", "actor", "kept"] {
        let mut reply = Kept {
            mission: FIRST.into(),
            request_id: body.request_id.clone(),
            subject: subject(),
            kept: true,
        };
        match case {
            "host" => reply.subject.host_id = "other".into(),
            "wrapper" => reply.subject.session_id = "other".into(),
            "clock" => reply.subject.created_at_secs += 1,
            "request" => reply.request_id = "different".into(),
            "actor" => reply.mission = "root".into(),
            _ => reply.kept = false,
        }
        let mut attempt = s.clone();
        attempt.finish_kept(&req, Response::Kept(reply));
        let retry = screen(&attempt, 30, 22);
        assert!(
            !retry.contains("Mission kept") && retry.contains("Ctrl+S Retry"),
            "{case} {retry}"
        );
        assert_eq!(request(submit(&mut attempt)), req);
    }
}

// spec[verify mission.domain.prompt-into]
#[test]
fn a_late_read_untitled_target_or_newer_draft_cannot_change_the_prompt_destination() {
    let mut s = session(30);
    s.handle_key(Key::Char('n'));
    s.paste_draft(PROMPT);
    screen(&s, 30, 22);
    let stale = request(s.handle_key(Key::F(8)));
    s.handle_key(Key::Esc);
    screen(&s, 30, 22);
    let live = request(s.handle_key(Key::F(8)));
    assert!(!Arc::ptr_eq(&stale, &live));
    s.finish_kept(&stale, page(1));
    assert!(!screen(&s, 30, 22).contains("Release notes"));
    let Response::Page(mut updated) = page(2) else {
        panic!()
    };
    updated.missions[0].title = "\u{202e}".into();
    updated.missions[0].project = Some("   ".into());
    s.finish_kept(&live, Response::Page(updated));
    let view = screen(&s, 30, 22);
    click_label(&mut s, &view, "Untitled Mission");
    let review = screen(&s, 30, 22);
    assert!(
        review.contains(FIRST) && review.contains("No project set") && !review.contains('\u{202e}'),
        "{review}"
    );
    let mut changed = s.clone();
    changed.draft.push('!');
    assert_eq!(submit(&mut changed), None);
    assert!(!screen(&changed, 30, 22).contains("Ctrl+S Send"));
    let sent = request(submit(&mut s));
    s.draft.push('!');
    s.finish_kept(&sent, queued(&sent));
    assert_eq!(s.draft, format!("{PROMPT}!"));
}

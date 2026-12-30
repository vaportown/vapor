// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::projects::Catalog;

pub(super) const ORCHARD: &str = "/Users/me/src/orchard.test";

pub(super) fn enable(t: &mut Try) {
    t.home.choices.projects = vec![vapor_proto::home::ProjectMatch {
        folder: ORCHARD.into(),
        identity: "fixture".into(),
    }];
    t.prompt.projects = Catalog::fixture(ORCHARD);
}

fn fresh() -> Try {
    let mut t = Try::empty();
    enable(&mut t);
    t
}

fn sent(t: &Try, path: &str, auto: bool) {
    match t.sent.last() {
        Some(HomeRequest::StartInProject {
            choice, project, ..
        }) if auto => {
            assert_eq!(choice.folder.as_deref(), Some(path));
            assert_eq!(project.folder, path);
        }
        Some(HomeRequest::Start { choice, .. }) if !auto => {
            assert_eq!(choice.folder.as_deref(), Some(path))
        }
        _ => panic!("expected a start in {path}, auto={auto}"),
    }
}

// [prompt.choice]
#[test]
fn only_the_folder_follows_the_words() {
    let mut t = fresh();
    t.press("@sol space @max space");
    let before = t.prompt.pick.choice(&t.home);
    t.press("fix space orchard.test");
    let mut shown = before.clone();
    shown.folder = Some(ORCHARD.into());
    assert_eq!(t.prompt.pick.choice(&t.home), shown);
    for cols in [30, 40, 60, 80, 100] {
        t.cx.width = Margins::of(cols).width;
        for line in [t.foot(), t.place()] {
            assert!(line.contains("Auto · orchard.test"), "{line}");
            assert!(line.contains("Esc"), "{line}");
            assert!(line.width() <= usize::from(t.cx.width), "{line}");
        }
        // The lowest panes have no last row, so there it stands under the text.
        t.cx.foot = false;
        let rows = t.prompt.lines(&t.home, &t.cx);
        t.cx.foot = true;
        assert!(
            rows.iter()
                .any(|row| row.text().contains("Auto · orchard.test")),
            "{cols}"
        );
    }
    t.press("back");
    assert_eq!(t.prompt.pick.choice(&t.home), before);
    t.press("t enter");
    sent(&t, ORCHARD, true);
    assert!(
        matches!(t.sent.last(), Some(HomeRequest::StartInProject { choice, .. }) if *choice == shown)
    );
}

// [prompt.choice]
#[test]
fn an_overridden_project_never_becomes_a_history_hint() {
    let mut t = fresh();
    t.paste("fix orchard.test fruit tray");
    t.press("esc enter");
    sent(&t, API, false);
    t.reply(HomeReply::Started { id: "a".into() });
    t.restart(None);
    assert_eq!(t.prompt.history.for_projects().count(), 0);
    assert_eq!(
        t.prompt.history.older(""),
        Some("fix orchard.test fruit tray")
    );
    t.prompt.history.edited();
    enable(&mut t);
    t.paste("fix orchard.test plum selector");
    t.press("enter");
    sent(&t, ORCHARD, true);
    t.reply(HomeReply::Started { id: "b".into() });
    t.restart(None);
    assert_eq!(
        t.prompt.history.for_projects().collect::<Vec<_>>(),
        ["fix orchard.test plum selector"]
    );
}

// [prompt.choice]
#[test]
fn esc_or_a_tap_keeps_the_previous_folder_for_this_prompt() {
    for tap in [false, true] {
        let mut t = fresh();
        t.paste("fix orchard.test");
        assert_eq!(folder(&t), ORCHARD);
        if tap {
            t.tap("Esc undo");
        } else {
            assert_eq!(t.press("esc"), Did::Done);
        }
        t.press("space please enter");
        sent(&t, API, false);
        t.reply(HomeReply::Started { id: "a".into() });
        t.paste("fix orchard.test");
        assert_eq!(folder(&t), ORCHARD);
    }
}

fn chosen_folder(t: &Try) -> String {
    t.prompt.pick.choice(&t.home).folder.unwrap()
}

// [prompt.choice] [prompt.names]
#[test]
fn the_row_of_the_folder_offers_esc_only_where_it_undoes_the_folder() {
    let drafts = [
        ("fix orchard.test", ""),
        ("/model sonnet fix orchard.test", ""),
        ("/effort high fix orchard.test", ""),
        ("/model sonet fix orchard.test", ""),
        ("/model sonet fix orchard.test", "enter"),
    ];
    let mut wrong = Vec::new();
    for (tall, foot) in [(false, true), (true, true), (false, false)] {
        for cols in [40, 60, 80] {
            for (draft, key) in drafts {
                let mut t = Try::empty();
                enable(&mut t);
                (t.cx.tall, t.cx.foot) = (tall, foot);
                t.cx.width = Margins::of(cols).width;
                t.paste(draft);
                t.press(key);
                assert_eq!(chosen_folder(&t), ORCHARD);
                for press in 1.. {
                    let offers = |line: &Line| line.text().contains("Esc undo");
                    let offered = match foot {
                        true => t.lines().iter().any(offers),
                        false => t.prompt.lines(&t.home, &t.cx).iter().any(offers),
                    };
                    t.press("esc");
                    let undone = chosen_folder(&t) != ORCHARD;
                    // A narrow row can shorten the words, or leave them out.
                    if offered && !undone || cols == 80 && undone && !offered {
                        wrong.push(format!(
                            "{cols} columns, tall: {tall}, foot: {foot}, {draft:?} {key}, Esc {press}: offered {offered}, undone {undone}"
                        ));
                    }
                    if undone {
                        break;
                    }
                    assert!(press < 4, "{draft}");
                }
            }
        }
    }
    let all = wrong.join("\n");
    assert!(wrong.is_empty(), "{} times:\n{all}", wrong.len());
}

// [prompt.choice] [prompt.start]
#[test]
fn recalling_a_prompt_respects_its_folder_override_until_edited() {
    for cols in [40, 60, 80] {
        let mut t = fresh();
        t.cx.width = Margins::of(cols).width;
        t.paste("fix orchard.test menu");
        t.press("enter");
        t.reply(HomeReply::Started { id: "a".into() });
        t.typed_in(API, 1);
        t.paste("fix orchard.test");
        t.press("esc enter");
        sent(&t, API, false);
        t.reply(HomeReply::Started { id: "b".into() });
        t.restart(None);
        t.press("up");
        assert_eq!(t.text(), "fix orchard.test");
        assert_eq!(folder(&t), API);
        t.press("up");
        assert_eq!(folder(&t), ORCHARD);
        t.press("down");
        t.prompt.changed(&t.home, &t.cx);
        assert_eq!(folder(&t), API);
        assert!(!t.foot().contains("Auto"));
        t.press("down");
        assert_eq!(t.text(), "");
        t.press("up enter");
        assert_eq!(t.sent.len(), 3);
        sent(&t, API, false);
        t.reply(HomeReply::Started { id: "c".into() });
        t.press("up space please enter");
        sent(&t, ORCHARD, true);
    }
}

// [prompt.choice] [prompt.names]
#[test]
fn a_folder_file_or_mission_takes_precedence() {
    for keys in [
        "@api space",
        "@mission space",
        "@folder enter /Users/me/src/api enter",
    ] {
        let mut t = fresh();
        t.press("fix space orchard.test space");
        t.press(keys);
        t.press("enter");
        sent(&t, API, false);
    }

    let mut t = in_folder(&PATHS);
    enable(&mut t);
    t.press("see space @prompt tab");
    assert!(t.text().contains("src/prompt.rs"), "{}", t.text());
    t.paste("fix orchard.test");
    t.press("enter");
    sent(&t, API, false);
}

// [prompt.choice] [prompt.start]
#[test]
fn a_prompt_from_elsewhere_keeps_its_choice() {
    let mut t = fresh();
    t.home.choices.projects.clear();
    t.paste("fix orchard.test");
    assert_eq!(folder(&t), API);
    t.restart(None);
    enable(&mut t);
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    sent(&t, API, false);

    let mut t = fresh();
    t.reply(HomeReply::Draft {
        prompt: "fix orchard.test".into(),
        choice: t.prompt.pick.choice(&t.home),
    });
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    sent(&t, API, false);
}

// Enter takes the lit name first. That brings the picked folder back, which a mission has none of.
// [prompt.choice]
#[test]
fn a_lit_name_already_shows_where_a_closed_request_starts() {
    for closed in [false, true] {
        let mut t = fresh();
        if closed {
            t.give_back("Fix", "old");
            t.press("ctrl+a ctrl+a ctrl+x");
        }
        for text in ["Look", "fix orchard.test"] {
            t.paste(text);
            t.press("enter");
            t.reply(HomeReply::Started { id: "new".into() });
        }
        t.press("@mission space");
        if closed {
            t.press("ctrl+y");
        } else {
            t.paste("Fix");
        }
        t.press("space @sonnet");
        let shown = t.prompt.shown(&t.home).choice(&t.home).folder;
        assert_eq!(shown.as_deref() == Some(ORCHARD), !closed, "{closed}");
        t.press("enter");
        sent(&t, &shown.unwrap(), !closed);
    }
}

// A start in a folder that Vapor picked can't carry these limits.
// [prompt.choice] [prompt.start] [screen.select]
#[test]
fn the_limits_of_a_closed_session_win_over_a_folder_that_vapor_picks() {
    const REQUEST: &str = "Fix the upload";
    let send = |t: &mut Try, text: &str| {
        t.paste(text);
        t.press("enter");
        t.reply(HomeReply::Started { id: "new".into() });
    };
    // What goes out before the request comes back, and what stands around it.
    for (sent, before, after) in [
        (&[][..], "In orchard.test, ", ""),
        (&["Look"], "", " in orchard.test"),
        (&["Look"], "In orchard.test, ", ""),
        (&["Look", "fix orchard.test"], "", ""),
        (&["Look", "fix orchard.test"], "In willow.test, ", ""),
    ] {
        for paste in [false, true] {
            let mut t = fresh();
            let other = ("/src/willow.test".into(), "second".into());
            t.home
                .choices
                .projects
                .push(vapor_proto::home::ProjectMatch {
                    folder: other.0,
                    identity: other.1,
                });
            t.give_back(REQUEST, "old");
            t.press("ctrl+a ctrl+a ctrl+x");
            for text in sent {
                send(&mut t, text);
            }
            if !before.is_empty() {
                t.paste(before);
            }
            if paste {
                t.paste(REQUEST);
            } else {
                t.press("ctrl+y");
            }
            if !after.is_empty() {
                t.paste(after);
            }
            let text = format!("{before}{REQUEST}{after}");
            let name = format!("{sent:?} {text:?} {paste}");
            assert_eq!(t.text(), text, "{name}");
            assert!(!t.foot().contains("Auto"), "{name}: {}", t.foot());
            let choice = t.prompt.pick.choice(&t.home);
            t.sent.clear();
            t.press("enter");
            let start = t.sent.last();
            assert!(
                matches!(start, Some(HomeRequest::Start { prompt, from, choice: c, .. })
                    if *prompt == text && from.as_deref() == Some("old") && *c == choice),
                "{name}: {start:?}"
            );
            // It also waits for the daemon while the screen starts again.
            assert_eq!(resume(&t.prompt.save()).as_ref(), start, "{name}");
        }
    }
    // Without its words, the others choose the folder again.
    let mut t = fresh();
    t.give_back(REQUEST, "old");
    t.press("ctrl+a ctrl+a ctrl+x");
    send(&mut t, "Look");
    t.paste("In orchard.test, ");
    t.press("ctrl+y");
    assert_ne!(folder(&t), ORCHARD);
    t.press("ctrl+z");
    assert_eq!(folder(&t), ORCHARD);
    // A mission hides the folder of the start before. The Enter that takes a model shows it again.
    let mut t = fresh();
    t.give_back(REQUEST, "old");
    t.press("ctrl+a ctrl+a ctrl+x");
    send(&mut t, "Look");
    send(&mut t, "fix orchard.test");
    t.press("@mission space ctrl+y space @sonnet enter");
    let start = t.sent.last();
    assert!(
        matches!(start, Some(HomeRequest::Start { prompt, from, .. })
            if prompt == REQUEST && from.as_deref() == Some("old")),
        "{start:?}"
    );
}

// [prompt.start]
#[test]
fn interrupted_starts_keep_the_project_and_key_until_the_person_changes_folder() {
    let mut t = fresh();
    t.paste("fix orchard.test");
    t.press("enter");
    sent(&t, ORCHARD, true);
    let mut saved = t.prompt.save();
    assert!(
        saved.get("pending").is_none(),
        "an older screen would start it without checking trust"
    );
    saved["project_queue"][0]["choice"]["folder"] = json!(SITE);
    assert!(resume(&saved).is_none(), "damaged folder and project pair");
    t.restart(None);
    assert_eq!(t.sent[1], t.sent[0]);
    t.refuse("The folder changed.");
    t.press("enter");
    assert_eq!(t.sent[2], t.sent[0]);
    t.refuse("The folder changed.");
    for (tall, foot) in [(false, true), (true, true), (false, false)] {
        (t.cx.tall, t.cx.foot) = (tall, foot);
        // Beside what the refusal says, and not in the last row.
        let rows = t.prompt.lines(&t.home, &t.cx);
        let shows = |words: &str| rows.iter().any(|row| row.text().contains(words));
        assert!(shows("Esc undo"), "tall: {tall}, foot: {foot}");
        assert_eq!(shows("The folder changed."), tall || !foot);
    }
    t.cx.foot = true;
    t.press("esc enter");
    sent(&t, API, false);
    assert_ne!(t.starts()[3].0, t.starts()[0].0);
}

// [prompt.start]
#[test]
fn an_inherited_project_keeps_its_identity() {
    let mut t = fresh();
    t.paste("fix orchard.test");
    t.press("enter more enter");
    t.reply(HomeReply::Started { id: "a".into() });
    sent(&t, ORCHARD, true);
    t.reply(HomeReply::Started { id: "b".into() });
    t.press("@mission space review enter");
    sent(&t, API, false);
}

// [prompt.choice] [prompt.start]
#[test]
fn a_refresh_cannot_substitute_another_checkout_for_the_one_shown() {
    for replacement in [false, true] {
        let mut t = fresh();
        t.paste("fix orchard.test");
        let shown = t.home.choices.projects[0].clone();
        if replacement {
            t.home.choices.projects[0].identity = "replacement".into();
        } else {
            t.home.choices.projects.clear();
        }
        t.prompt.changed(&t.home, &t.cx);
        assert_eq!(folder(&t), ORCHARD);
        t.press("left enter");
        assert!(matches!(t.sent.as_slice(),
            [HomeRequest::StartInProject { project, .. }] if project.as_ref() == &shown));
    }
}

// [prompt.choice] [prompt.start]
#[test]
fn a_restart_keeps_the_inherited_project_until_new_words_select_another() {
    let mut t = fresh();
    t.paste("fix orchard.test");
    t.press("enter");
    t.reply(HomeReply::Started { id: "a".into() });
    t.restart(None);
    t.home
        .choices
        .projects
        .push(vapor_proto::home::ProjectMatch {
            folder: "/src/willow.test".into(),
            identity: "second".into(),
        });
    t.prompt.changed(&t.home, &t.cx);
    assert_eq!(
        t.prompt.history.for_projects().next(),
        Some("fix orchard.test")
    );
    assert_eq!(folder(&t), ORCHARD);
    t.paste("fix willow.test");
    assert_eq!(folder(&t), "/src/willow.test");
    t.press("esc enter");
    sent(&t, ORCHARD, true);
}

// [prompt.choice]
#[test]
fn a_project_changes_neither_the_default_nor_its_substitute() {
    let mut t = fresh();
    t.home.choices.instead = instead::astra();
    for model in &mut t.home.models[0].models {
        model.room = Room::UsedUp { until: None };
    }
    let mut expected = t.prompt.pick.choice(&t.home);
    let mut default = t.prompt.pick.wanted(&t.home);
    expected.folder = Some(ORCHARD.into());
    default.folder = Some(ORCHARD.into());
    t.paste("fix orchard.test");
    for cols in [30, 40, 60, 80, 100] {
        t.cx.width = Margins::of(cols).width;
        for line in [t.foot(), t.place()] {
            assert!(line.contains("Auto · orchard.test"), "{line}");
            assert!(line.width() <= usize::from(t.cx.width), "{line}");
        }
    }
    t.press("enter");
    assert!(matches!(t.sent.as_slice(), [HomeRequest::StartInProject {
        choice, instead_of: Some(wanted), ..
    }] if *choice == expected && *wanted == default));
}

// [prompt.choice]
#[test]
fn a_model_tap_uses_only_the_words_left_after_editing_a_mission() {
    let mut t = fresh();
    t.paste("fix orchard.test");
    t.press("space @mission space");
    assert_eq!(folder(&t), API);
    t.prompt.edited("fix docs".into(), &t.home, &t.cx);
    let model = Hit::Pick(Word::Target(Target::Model(Family::Sol)));
    t.prompt.tap(&Tap(model.tap()), &t.home, &t.cx);
    t.press("enter");
    sent(&t, API, false);
}

// [prompt.choice]
#[test]
fn typing_vapor_in_the_wrong_folder_leaves_a_fallback_not_a_pin() {
    for undo in [false, true] {
        let mut t = fresh();
        t.typed_in(SITE, 1);
        assert_eq!(folder(&t), SITE);
        t.paste("fix orchard.test");
        assert_eq!(folder(&t), ORCHARD);
        if undo {
            t.press("esc");
        }
        t.press("enter");
        sent(&t, if undo { SITE } else { ORCHARD }, !undo);
    }
}

// [prompt.start]
#[test]
fn selecting_a_file_from_an_automatic_project_keeps_the_identity_check() {
    let mut t = fresh();
    t.paste("fix orchard.test");
    t.prompt.files = Some(Indexed {
        folder: ORCHARD.into(),
        files: Files::named(&PATHS),
        since: NOW,
        fresh: false,
    });
    t.press("space @prompt tab");
    assert!(t.text().contains("src/prompt.rs"));
    t.home.choices.projects.clear();
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    sent(&t, ORCHARD, true);
}

#[test]
fn a_named_project_does_not_widen_the_working_directory() {
    let mut t = fresh();
    let inside = format!("{ORCHARD}/packages/site");
    t.typed_in(&inside, 1);
    t.paste("fix orchard.test");
    t.press("enter");
    sent(&t, &inside, false);
}

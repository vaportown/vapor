// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;

fn fresh(width: u16) -> Try {
    let mut t = Try::empty();
    t.home = crate::sample::connections();
    t.cx.width = Margins::of(width).width;
    t.prompt.changed(&t.home, &t.cx);
    t
}

// [prompt.choice] [screen.widths] [screen.restart] [prompt.start]
#[test]
fn named_connections_need_a_choice_and_keep_the_draft_on_cancel_or_lost_reply() {
    for cols in [40, 60, 80, 120] {
        let mut t = fresh(cols);
        assert!(t.home.models.is_empty() && t.home.usage.logins.is_empty());
        t.paste(TEXT);
        t.press("enter");
        assert!(t.sent.is_empty());
        let drawn = t.drawn(cols);
        assert!(
            drawn.contains("payments") && drawn.contains("reports"),
            "{drawn}"
        );
        t.press("down");
        let drawn = t.drawn(cols);
        for word in ["payments", "code-eu", "Payments", "Pinned"] {
            assert!(drawn.contains(word), "missing {word}, {cols}\n{drawn}");
        }
        assert!(!drawn.contains('%') && !drawn.contains("effort"), "{drawn}");
        let side = t.beside(48);
        assert!(
            side.contains("Payments") && side.contains("Codex provider"),
            "{side}"
        );
        t.press("esc");
        assert_eq!(t.text(), TEXT);
        assert!(t.prompt.pick.choice(&t.home).login.is_none());
        t.press("tab down down shift+tab");
        assert!(t.sent.is_empty());
        t.press("enter enter");
        let expected = &t.home.choices.connections[1];
        let [
            HomeRequest::Start {
                choice,
                prompt,
                instead_of: None,
                ..
            },
        ] = &t.sent[..]
        else {
            panic!("unexpected requests {:?}", t.sent);
        };
        assert!(choice::same(choice, &Choice::on_connection(expected)));
        assert_eq!(choice.folder.as_deref(), Some("/src/api"));
        assert_eq!(prompt, TEXT.trim_end());
        // The same pending request goes out when the screen reconnects.
        t.restart(None);
        assert_eq!(t.sent.len(), 2);
        assert_eq!(t.sent[0], t.sent[1]);
        t.refuse("The connection changed.");
        assert_eq!(t.text(), TEXT);
        assert_eq!(t.prompt.pick.choice(&t.home).connection_id(), Some("tools"));
    }
}

// [prompt.names] [prompt.choice]
#[test]
fn a_name_after_a_command_keeps_the_draft_before_a_connection_is_chosen() {
    let mut t = fresh(120);
    t.paste(TEXT);
    t.press("home space left /model space sonet");
    let draft = format!("/model sonet {TEXT}");
    assert!(t.foot().ends_with("Enter choose"), "{}", t.foot());
    // A connection has to be chosen as always.
    t.press("enter");
    assert!(matches!(t.prompt.under, Under::Models(_)));
    assert_eq!((t.text(), t.sent.len()), (&*draft, 0));
    t.press("down enter");
    assert!(matches!(t.prompt.under, Under::Nothing));
    assert!(t.foot().ends_with("Enter check name"), "{}", t.foot());
    // The question comes last, so that another Enter is the answer.
    t.press("enter");
    assert_eq!(
        t.line(),
        "/model doesn't know sonet. Press Enter again to send it anyway."
    );
    assert_eq!((t.text(), t.sent.len()), (&*draft, 0));
    t.press("enter");
    let starts = t.starts();
    assert_eq!((starts.len(), &*starts[0].1), (1, draft.trim()));
}

// [prompt.choice] [prompt.models]
#[test]
fn the_last_row_names_keys_that_work_while_no_connection_is_chosen() {
    let mut t = fresh(120);
    t.paste(TEXT);
    // Enter opens the list, also beside a message.
    t.prompt.say(Tone::Low, "Nothing changed.", 0);
    assert!(t.foot().ends_with("Enter choose"), "{}", t.foot());
    // In the open list it does nothing until something is chosen.
    t.press("enter ctrl+s");
    assert!(matches!(t.prompt.under, Under::Models(_)));
    assert!(t.foot().ends_with("Esc undo"), "{}", t.foot());
    t.press("enter");
    assert!(matches!(t.prompt.under, Under::Models(_)));
    t.press("down");
    assert!(t.foot().ends_with("Enter choose"), "{}", t.foot());
    t.prompt.say(Tone::Low, "Nothing changed.", 0);
    assert!(t.foot().ends_with("Enter choose"), "{}", t.foot());
    // Tab takes a listed name, and in the list of folders it does nothing.
    let mut t = fresh(120);
    t.press("@folder");
    assert_eq!(t.foot().trim(), "Enter choose");
    t.press("enter");
    assert_eq!(t.foot().trim(), "Esc undo · Enter choose");
    t.press("zzz");
    assert!(matches!(t.prompt.under, Under::Folders(..)));
    assert_eq!(t.foot().trim(), "Esc undo");
}

// [prompt.default] [prompt.choice]
#[test]
fn ctrl_s_without_a_choice_never_names_the_key_that_closes_the_list() {
    let mut both = Try::empty();
    both.home.choices.connections = crate::sample::connections().choices.connections;
    set_connection_default(&mut both, 0, false);
    both.home.choices.personal.home = Some(Client::Codex);
    both.home.choices.default.target = Target::Model(Family::Astra);
    for (mut t, a_choice) in [
        (fresh(120), "a connection"),
        (both, "a model or connection"),
    ] {
        t.cx.width = Margins::of(120).width;
        t.paste(TEXT);
        t.press("tab ctrl+s");
        assert!(matches!(t.prompt.under, Under::Models(_)));
        let (foot, words) = (
            t.foot(),
            format!("Choose {a_choice} before saving a default."),
        );
        assert!(
            foot.starts_with(&words) && foot.ends_with("Esc undo"),
            "{foot}"
        );
        assert!(!foot.contains("Tab"), "{foot}");
        t.press("tab");
        assert!(matches!(t.prompt.under, Under::Nothing));
        assert_eq!((t.text(), t.sent.len()), (TEXT, 0));
    }
}

// [prompt.choice] [screen.tap]
#[test]
fn a_tap_follows_the_revision_and_a_replacement_cannot_take_the_draft() {
    let mut t = fresh(40);
    t.paste(TEXT);
    t.press("tab");
    let tap = t
        .lines()
        .into_iter()
        .find(|line| line.text().contains("reports"))
        .unwrap()
        .tap
        .unwrap();
    t.home.choices.connections.reverse();
    t.prompt.changed(&t.home, &t.cx);
    t.prompt.tap(&tap, &t.home, &t.cx);
    let saved = t.prompt.pick.choice(&t.home);
    assert_eq!(saved.target, Target::Connection(Client::Claude));
    assert_eq!(saved.connection_id(), Some("reports"));
    t.home.choices.connections[1].revision = "b".repeat(64);
    t.home.choices.connections[1].payer = "New payer".into();
    // A login with room and the new revision both appear before Enter.
    let logins = sample();
    t.home.models = logins.models;
    t.home.usage = logins.usage;
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
    assert_eq!(t.prompt.pick.choice(&t.home), saved);
    t.tap("search");
    t.prompt.tap(&tap, &t.home, &t.cx);
    t.press("enter enter");
    assert!(matches!(&t.sent[..], [HomeRequest::Start {choice, ..}]
        if choice.target == Target::Connection(Client::Antigravity)
            && choice.connection_id() == Some("search")));
}

// [prompt.choice]
#[test]
fn a_folder_binding_hides_other_payers_and_the_mission_option() {
    let mut t = Try::empty();
    t.home.choices.connections = crate::sample::connections().choices.connections;
    t.home.choices.connection_projects = BTreeMap::from([
        ("/src".into(), "reports".into()),
        ("/src/api".into(), "tools".into()),
    ]);
    t.prompt.pick.pin("/src/api/tests".into());
    t.paste(TEXT);
    t.press("tab");
    let drawn = t.drawn(80);
    assert!(drawn.contains("tools"), "{drawn}");
    for other in ["reports", "payments", "Mission", "Opus"] {
        assert!(!drawn.contains(other), "{drawn}");
    }
    t.press("up down enter enter");
    assert!(matches!(&t.sent[..], [HomeRequest::Start {choice, ..}]
        if choice.connection_id() == Some("tools") && choice.folder.as_deref() == Some("/src/api/tests")));
}

// [prompt.choice]
#[test]
fn a_single_metered_choice_never_becomes_the_next_default() {
    let mut t = fresh(60);
    t.home.choices.connections.truncate(1);
    t.paste(TEXT);
    t.press("enter enter");
    assert!(t.sent.is_empty());
    t.press("down enter enter");
    assert_eq!(t.sent.len(), 1);
    t.reply(HomeReply::Started { id: "one".into() });
    assert!(t.prompt.pick.choice(&t.home).login.is_none());
    t.press("up");
    assert!(
        t.text().is_empty(),
        "private prompts must not enter shared history"
    );
    t.paste(TEXT);
    t.press("enter");
    assert_eq!(t.sent.len(), 1);
}

// [prompt.choice] [screen.widths]
#[test]
fn a_long_list_keeps_the_full_name_and_payer_of_the_highlighted_row() {
    let mut t = fresh(40);
    let mut extra = t.home.choices.connections[0].clone();
    for i in 1..=50 {
        extra.id = format!("shared-development-project-in-the-east-{i}");
        extra.payer = format!("Team {i}");
        t.home.choices.connections.push(extra.clone());
    }
    t.paste(TEXT);
    t.press("tab up");
    assert!(t.foot().contains("Team 50"));
    let preview = t.beside(30);
    assert!(preview.replace('\n', "").contains(&extra.id), "{preview}");
    t.press("enter enter");
    assert!(matches!(&t.sent[..], [HomeRequest::Start {choice, ..}]
        if choice.login.as_ref() == Some(&extra.token())));
}

// [prompt.choice] [prompt.models] [screen.widths] [limit.switch]
#[test]
fn a_mixed_picker_explains_both_choices_and_escape_restores_the_subscription() {
    for cols in [40, 60, 80, 120] {
        let mut t = Try::new();
        t.cx.width = Margins::of(cols).width;
        t.home.choices.connections = crate::sample::connections().choices.connections;
        let subscription = t.prompt.pick.choice(&t.home);
        t.press("tab");
        let shown = t.drawn(cols);
        for words in [
            "Subscription",
            "switch",
            "API or cloud",
            "payments",
            "Payer",
        ] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        let row = t
            .home
            .settings
            .rows
            .iter_mut()
            .find(|row| row.setting == vapor_proto::settings::Setting::SwitchLogins)
            .unwrap();
        row.on = false;
        t.prompt.changed(&t.home, &t.cx);
        assert!(
            t.drawn(cols).contains("switching is off"),
            "{}",
            t.drawn(cols)
        );
        t.tap("payments");
        let chosen = t.drawn(cols);
        for words in ["code-eu", "Payments", "label", "fallback", "choose", "Esc"] {
            assert!(chosen.contains(words), "{cols} missing {words}\n{chosen}");
        }
        let preview = t.beside(40);
        assert!(
            preview.contains("billing") && preview.contains("switch"),
            "{preview}"
        );
        t.press("esc");
        assert_eq!(t.prompt.pick.choice(&t.home), subscription);
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
        t.press("enter");
        assert!(
            matches!(&t.sent[..], [HomeRequest::Start { choice, .. }] if *choice == subscription)
        );
    }
}

// [prompt.choice] [screen.tap] [screen.widths]
#[test]
fn a_changed_or_unreadable_connection_keeps_the_draft_and_offers_a_way_back() {
    for cols in [40, 60, 80, 120] {
        let mut t = fresh(cols);
        t.paste(TEXT);
        t.press("tab down");
        let old = t.prompt.pick.choice(&t.home);
        let tap = t
            .lines()
            .into_iter()
            .find(|l| l.marked)
            .unwrap()
            .tap
            .unwrap();
        t.home.choices.connections_invalid = true;
        t.prompt.changed(&t.home, &t.cx);
        t.prompt.tap(&tap, &t.home, &t.cx);
        let blocked = t.drawn(cols);
        assert!(
            blocked.contains("vapor connections list") && blocked.contains("Esc"),
            "{blocked}"
        );
        assert!(
            !blocked.contains("payments") && !blocked.contains("start"),
            "{blocked}"
        );
        t.press("enter");
        assert!(t.sent.is_empty());
        assert_eq!(t.text(), TEXT);
        t.home.choices.connections_invalid = false;
        t.home.choices.connections[0].revision = "b".repeat(64);
        t.prompt.changed(&t.home, &t.cx);
        t.press("enter");
        assert!(t.sent.is_empty());
        assert_eq!(t.prompt.pick.choice(&t.home), old);
        let stale = t.drawn(cols);
        assert!(stale.contains("changed") && stale.contains("↑↓"), "{stale}");
        t.press("esc");
        assert_eq!(t.text(), TEXT);
        assert!(t.prompt.pick.choice(&t.home).connection_id().is_none());
    }
}

// [prompt.choice] [screen.widths]
#[test]
fn a_bound_folder_names_the_required_connection_and_explains_how_to_change_it() {
    for cols in [40, 60, 80, 120] {
        let mut t = Try::new();
        t.cx.width = Margins::of(cols).width;
        t.home.choices.connections = crate::sample::connections().choices.connections;
        t.prompt.pick.pin("/src/api/tests".into());
        t.press("tab");
        let Under::Models(models) = &mut t.prompt.under else {
            panic!("Tab did not open the model list");
        };
        models.go_to_levels(&t.prompt.pick, &t.home);
        t.home
            .choices
            .connection_projects
            .insert("/src/api".into(), "tools".into());
        t.prompt.changed(&t.home, &t.cx);
        t.press("enter");
        assert!(t.sent.is_empty());
        let shown = t.drawn(cols);
        for words in [
            "folder",
            "requires",
            "tools",
            "vapor connections here",
            "↑↓",
            "Esc",
        ] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        assert!(
            !shown.contains("Opus") && !shown.contains("payments"),
            "{shown}"
        );
        t.press("down");
        assert_eq!(t.prompt.pick.choice(&t.home).connection_id(), Some("tools"));
        t.press("esc enter");
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
    }
}

// [prompt.choice] [limit.switch]
#[test]
fn a_subscription_limit_never_sends_a_draft_to_an_available_connection() {
    let mut t = Try::new();
    t.home.choices.connections = crate::sample::connections().choices.connections;
    crate::picker::tests::hold_claude(&mut t.home, None);
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
    t.press("tab");
    let preview = t.beside(50);
    assert!(
        preview.contains("paused")
            && preview.contains("Resume")
            && preview.contains("never switches"),
        "{preview}"
    );
    t.tap("tools");
    t.press("enter enter");
    assert!(
        matches!(&t.sent[..], [HomeRequest::Start { choice, .. }] if choice.connection_id()==Some("tools"))
    );
}

// [prompt.choice] [screen.restart]
#[test]
fn removing_the_last_connection_keeps_the_draft_when_a_subscription_appears() {
    let mut t = fresh(40);
    t.paste(TEXT);
    t.press("tab down tab");
    let old = t.prompt.pick.choice(&t.home);
    t.home.choices.connections.clear();
    t.prompt.changed(&t.home, &t.cx);
    assert_eq!(t.press("enter"), Did::And(Then::Focus(Which::Setup)));
    t.restart(None);
    t.home = sample();
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
    assert_eq!(t.prompt.pick.choice(&t.home).login, old.login);
    let shown = t.drawn(40);
    assert!(
        shown.contains("vapor connections add") && shown.contains("pick a model"),
        "{shown}"
    );
    assert!(!shown.contains("pick a connection"), "{shown}");
    // The saved connection has gone. Down must reach the first visible model.
    t.press("down");
    let picked = t.prompt.pick.choice(&t.home);
    assert!(matches!(picked.target, Target::Model(_)), "{picked:?}");
    t.press("enter");
    assert_eq!(t.text(), TEXT);
    assert!(t.sent.is_empty());
    t.press("enter");
    assert!(matches!(
        &t.sent[..],
        [HomeRequest::Start { choice, prompt, .. }]
            if choice.target == picked.target && prompt == TEXT.trim_end()
    ));
}

// [prompt.choice] [screen.widths] [screen.tap]
#[test]
fn keeping_a_connection_returns_to_the_draft_and_escape_restores_it_next_time() {
    for cols in [40, 60, 80, 120] {
        let mut t = fresh(cols);
        t.paste(TEXT);
        t.press("tab down");
        let foot = t.foot();
        for words in ["Esc undo", "choose", "Payments"] {
            assert!(foot.contains(words), "{cols} missing {words}\n{foot}");
        }
        match cols {
            40 => drop(t.press("tab")),
            60 => drop(t.press("enter")),
            _ => t.tap("Enter choose"),
        }
        assert!(matches!(t.prompt.under, Under::Nothing));
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
        t.press("tab down");
        assert_eq!(t.prompt.pick.choice(&t.home).connection_id(), Some("tools"));
        t.press("esc");
        assert_eq!(
            t.prompt.pick.choice(&t.home).connection_id(),
            Some("payments")
        );
        assert_eq!(t.text(), TEXT);
        assert!(t.sent.is_empty());
    }
}

fn set_connection_default(t: &mut Try, index: usize, admin: bool) {
    let connection = &t.home.choices.connections[index];
    let policy = &mut t.home.choices.connection_policy;
    policy.defaults.insert(
        connection.source.provider(),
        vapor_proto::connection::ConnectionDefault {
            id: connection.id.clone(),
            revision: connection.revision.clone(),
            admin,
            stale: false,
        },
    );
}

// [prompt.choice] [screen.restart] [screen.widths]
#[test]
fn a_team_default_never_redirects_a_draft_or_picks_the_first_client() {
    for cols in [40, 60, 80, 120] {
        let mut t = fresh(cols);
        let p = &mut t.home.choices.connection_policy;
        p.managed = true;
        p.managed_preferences = true;
        p.connections_only = true;
        set_connection_default(&mut t, 1, true);
        set_connection_default(&mut t, 2, false);
        t.paste(TEXT);
        t.press("enter enter");
        let shown = t.drawn(cols);
        for words in ["Team default", "Your default", "tools", "reports", "Payer"] {
            assert!(shown.contains(words), "{cols} missing {words}\n{shown}");
        }
        assert!(t.sent.is_empty());
        assert!(t.prompt.pick.choice(&t.home).connection_id().is_none());
        t.tap("tools");
        let old = t.prompt.pick.choice(&t.home);
        t.press("ctrl+s");
        assert!(t.sent.is_empty(), "admin default");
        t.press("tab");
        set_connection_default(&mut t, 0, true);
        t.home.choices.connections.reverse();
        t.prompt.changed(&t.home, &t.cx);
        t.restart(None);
        assert_eq!(t.text(), TEXT);
        assert_eq!(t.prompt.pick.choice(&t.home), old);
        t.press("enter");
        assert!(matches!(&t.sent[..], [HomeRequest::Start { choice, .. }] if choice == &old));
    }
}

// [prompt.choice] [screen.tap] [usage.actions]
#[test]
fn saving_a_connection_remembers_the_reviewed_revision_and_never_sends_the_draft() {
    for cols in [40, 60, 80, 120] {
        let mut t = fresh(cols);
        t.paste(TEXT);
        t.press("tab down");
        let choice = t.prompt.pick.choice(&t.home);
        let shown = t.drawn(cols);
        assert!(
            shown.contains("Ctrl+S") && shown.contains("default"),
            "{shown}"
        );
        let tap = t
            .lines()
            .into_iter()
            .flat_map(|line| line.left.into_iter().chain(line.right))
            .find_map(|piece| match piece {
                Piece::Text { text, tap, .. } if text.contains("Ctrl+S") => tap,
                _ => None,
            })
            .unwrap();
        if cols == 40 {
            t.press("ctrl+s");
        } else {
            let did = t.prompt.tap(&tap, &t.home, &t.cx);
            t.note(did);
        }
        assert!(t.sent.is_empty());
        t.press("enter");
        assert_eq!(
            t.sent,
            [HomeRequest::ChangeDefault {
                revision: t.home.choices.personal.revision.clone(),
                edit: DefaultEdit::Connection {
                    selection: t.home.choices.connections[0].clone(),
                    previous: None,
                    folder: choice.folder.clone()
                }
            }]
        );
        assert_eq!(choice.folder.as_deref(), Some("/src/api"));
        assert_eq!(t.text(), TEXT);
        t.reply(HomeReply::Done);
        set_connection_default(&mut t, 0, false);
        t.prompt.changed(&t.home, &t.cx);
        t.press("down");
        let did = t.prompt.tap(&tap, &t.home, &t.cx);
        t.note(did);
        assert_eq!(t.sent.len(), 1, "a delayed tap changed the default");
        t.press("esc");
        assert_eq!(t.text(), TEXT);
    }
}

// [prompt.choice] [usage.actions]
#[test]
fn stale_defaults_offer_recovery_and_bound_or_changed_choices_cannot_be_saved() {
    let mut t = fresh(40);
    set_connection_default(&mut t, 0, false);
    t.home
        .choices
        .connection_policy
        .defaults
        .values_mut()
        .next()
        .unwrap()
        .stale = true;
    t.paste(TEXT);
    t.press("tab");
    let shown = t.drawn(40);
    assert!(shown.contains("vapor connections forget codex"), "{shown}");
    t.press("down");
    t.home.choices.connections[0].revision = "b".repeat(64);
    t.prompt.changed(&t.home, &t.cx);
    t.press("ctrl+s enter");
    assert!(t.sent.is_empty());
    t.home
        .choices
        .connection_projects
        .insert("/src".into(), "tools".into());
    t.prompt.changed(&t.home, &t.cx);
    t.press("down ctrl+s");
    let shown = t.drawn(40);
    assert!(
        !shown.contains("Ctrl+S") && shown.contains("tools"),
        "{shown}"
    );
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
}

// [prompt.choice] [screen.restart]
#[test]
fn an_empty_policy_cannot_release_a_draft_to_a_new_subscription() {
    let mut t = fresh(40);
    t.home.choices.connections.clear();
    t.home.choices.connection_policy.managed = true;
    t.home.choices.connection_policy.connections_only = true;
    t.paste(TEXT);
    t.press("enter");
    assert!(t.drawn(40).contains("administrator"));
    t.restart(None);
    t.home = sample();
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    assert_eq!(t.text(), TEXT);
    assert!(t.sent.is_empty());
    t.press("down enter enter");
    assert!(
        matches!(&t.sent[..], [HomeRequest::Start {choice, ..}] if matches!(choice.target, Target::Model(_)))
    );
}

// [prompt.default] [screen.guard]
#[test]
fn remembering_a_connection_requires_permission_and_a_known_folder() {
    let mut t = fresh(40);
    t.home.choices.connection_policy.managed = true;
    t.paste(TEXT);
    t.press("tab down");
    assert!(!t.drawn(40).contains("Ctrl+S"));
    t.press("ctrl+s");
    assert!(t.sent.is_empty());
    t.home.choices.connection_policy.managed_preferences = true;
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.drawn(40).contains("Ctrl+S"));
    t.home.choices.folders.clear();
    t.prompt.changed(&t.home, &t.cx);
    assert!(!t.drawn(40).contains("Ctrl+S"));
    t.press("ctrl+s");
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
}

// [prompt.default] [screen.widths]
#[test]
fn the_last_removed_connection_offers_recovery_for_a_personal_default() {
    let mut t = fresh(40);
    set_connection_default(&mut t, 0, false);
    t.home
        .choices
        .connection_policy
        .defaults
        .values_mut()
        .next()
        .unwrap()
        .stale = true;
    t.home.choices.connections.clear();
    t.paste(TEXT);
    t.press("enter down enter");
    let shown = t.drawn(40);
    assert!(
        shown.contains("vapor connections forget codex") && shown.contains("vapor connections add"),
        "{shown}"
    );
    assert!(
        !shown.contains("↑↓ pick") && !shown.contains("start"),
        "{shown}"
    );
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
}

// [prompt.default] [screen.guard]
#[test]
fn a_changed_default_does_not_reorder_the_open_list_or_replace_a_selection() {
    let mut t = fresh(40);
    set_connection_default(&mut t, 1, false);
    set_connection_default(&mut t, 2, false);
    t.paste(TEXT);
    t.press("tab down");
    let chosen = t.prompt.pick.choice(&t.home);
    assert_eq!(chosen.connection_id(), Some("tools"));
    set_connection_default(&mut t, 0, false);
    t.prompt.changed(&t.home, &t.cx);
    assert_eq!(t.prompt.pick.choice(&t.home), chosen);
    let first = t
        .lines()
        .into_iter()
        .find(|line| line.key.starts_with("connection/"))
        .unwrap();
    assert!(first.text().contains("tools"), "{}", first.text());
    t.press("down");
    assert_eq!(
        t.prompt.pick.choice(&t.home).connection_id(),
        Some("reports")
    );
    t.press("esc tab down");
    assert_eq!(
        t.prompt.pick.choice(&t.home).connection_id(),
        Some("payments")
    );
    assert!(t.sent.is_empty());
}

// [prompt.choice] [prompt.default] [screen.widths] [screen.restart]
#[test]
fn a_paid_default_never_falls_through_to_a_login_or_sends_a_draft_on_save() {
    for width in [40, 60, 80] {
        let mut t = Try::empty();
        t.cx.width = Margins::of(width).width;
        t.home.choices.connections = crate::sample::connections().choices.connections;
        t.home.choices.personal.home = Some(Client::Codex);
        t.home.choices.default.target = Target::Model(Family::Astra);
        set_connection_default(&mut t, 0, false);
        let previous = t
            .home
            .choices
            .connection_policy
            .defaults
            .values()
            .next()
            .cloned();
        assert!(t.drawn(width).contains("payments"), "{}", t.drawn(width));
        t.paste(TEXT);
        t.press("enter enter");
        assert!(t.sent.is_empty());
        t.tap("Sol");
        t.press("ctrl+s");
        assert!(t.sent.is_empty());
        let shown = t.drawn(width);
        assert!(
            shown.contains("payments") && shown.contains("Sol") && shown.contains("Cancel"),
            "{shown}"
        );
        t.press("esc");
        assert!(t.sent.is_empty());
        t.press("ctrl+s enter");
        assert_eq!(
            t.sent,
            [HomeRequest::ChangeDefault {
                revision: t.home.choices.personal.revision.clone(),
                edit: vapor_proto::home::DefaultEdit::Model {
                    client: Client::Codex,
                    model: Some(Family::Sol),
                    effort: None,
                    ultra: false,
                    previous
                }
            }]
        );
        assert_eq!(t.text(), TEXT);
    }
}

// [prompt.default] [screen.restart]
#[test]
fn a_changed_payer_while_confirming_never_saves_the_default_or_sends_the_prompt() {
    let mut t = fresh(40);
    t.paste(TEXT);
    t.press("tab down ctrl+s");
    assert!(t.sent.is_empty());
    t.home.choices.connections[0].revision = "new".into();
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    assert!(t.sent.is_empty());
    t.restart(None);
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
}

// [prompt.default] [sessions.by-hand]
#[test]
fn subscription_starts_use_each_models_own_effort_and_never_auto_choose_fable() {
    let mut home = sample();
    home.choices.models = vec![Family::Sol];
    home.choices.personal.models = home.choices.models.clone();
    home.choices.personal.ultra = vec![Family::Sol];
    let sol = picker::client_start(&home, Client::Codex).unwrap();
    assert_eq!(sol.family, Family::Sol);
    assert_eq!(sol.ultra, Some(true));
    let row = home
        .models
        .iter_mut()
        .find(|row| row.client == Client::Claude)
        .unwrap();
    row.models.retain(|m| m.family == Family::Fable);
    assert!(picker::client_start(&home, Client::Claude).is_none());
    home.choices.models.push(Family::Fable);
    home.choices.personal.models.push(Family::Fable);
    assert_eq!(
        picker::client_start(&home, Client::Claude).unwrap().family,
        Family::Fable
    );
}

// [prompt.default] [prompt.choice]
#[test]
fn invalid_or_unavailable_preferences_explain_the_next_start() {
    let mut t = Try::empty();
    t.home.choices.personal.models = vec![Family::Sonnet];
    for row in &mut t.home.models {
        row.models.retain(|m| m.family != Family::Sonnet);
    }
    t.paste(TEXT);
    assert!(
        t.drawn(60).contains("Sonnet unavailable"),
        "{}",
        t.drawn(60)
    );
    t.press("enter");
    assert!(
        matches!(t.sent.as_slice(),[HomeRequest::Start{choice,..}] if choice.target == Target::Model(Family::Opus))
    );
    let mut t = Try::empty();
    t.home
        .choices
        .personal
        .problems
        .insert(Client::Claude, "Check config.toml line 3.".into());
    t.paste(TEXT);
    let shown = t.drawn(60);
    assert!(shown.contains("config.toml line 3"), "{shown}");
    t.press("enter");
    assert!(t.sent.is_empty());
    t.tap("Sonnet");
    t.press("enter enter");
    assert!(
        matches!(t.sent.as_slice(), [HomeRequest::Start{choice,..}] if choice.target == Target::Model(Family::Sonnet))
    );
}

// [prompt.default] [sessions.by-hand]
#[test]
fn a_client_name_with_a_connection_default_needs_a_choice_but_subscription_is_explicit() {
    let mut t = Try::empty();
    t.home.choices.connections = crate::sample::connections().choices.connections;
    set_connection_default(&mut t, 0, false);
    t.paste(TEXT);
    t.press("@codex space");
    assert!(t.drawn(60).contains("payments"), "{}", t.drawn(60));
    t.press("enter");
    assert!(t.sent.is_empty());
    assert_eq!(
        picker::client_start(&t.home, Client::Codex).unwrap().family,
        Family::Astra
    );
    t.tap("Astra 6.3");
    t.press("enter enter");
    assert!(
        matches!(t.sent.as_slice(),[HomeRequest::Start{choice,..}] if choice.target==Target::Model(Family::Astra))
    );
}

// [prompt.default] [settings.now]
#[test]
fn turning_off_saved_ultra_explicitly_keeps_the_level() {
    let mut t = Try::empty();
    t.home.choices.personal.models = vec![Family::Opus];
    t.home.choices.personal.ultra = vec![Family::Opus];
    t.home.choices.personal.efforts = vec![(Family::Opus, Effort::Max)];
    t.press("tab");
    t.tap("Ultra on");
    t.press("ctrl+s");
    assert!(
        matches!(
            t.sent.as_slice(),
            [HomeRequest::ChangeDefault {
                edit: DefaultEdit::Model {
                    model: Some(Family::Opus),
                    effort: Some(Effort::Max),
                    ultra: false,
                    ..
                },
                ..
            }]
        ),
        "{:?}",
        t.sent
    );
}

// [prompt.default] [prompt.choice]
#[test]
fn local_takes_priority_and_a_substitute_never_bypasses_a_paid_default() {
    let mut t = Try::empty();
    t.home.choices.connections = crate::sample::connections().choices.connections;
    t.home.choices.connections.truncate(1);
    set_connection_default(&mut t, 0, false);
    t.home.choices.personal.home = Some(Client::Codex);
    t.home.choices.default.target = Target::Model(Family::Local);
    assert!(!t.prompt.pick.unselected(&t.home));
    assert!(defaults::notice(&t.prompt.pick, &t.home).is_none());
    t.home.choices.default.target = Target::Model(Family::Astra);
    t.home.choices.personal.home = Some(Client::Claude);
    t.home.models.retain(|r| r.client != Client::Claude);
    t.paste(TEXT);
    let shown = t.drawn(60);
    assert!(shown.contains("payments"), "{shown}");
    t.press("enter enter");
    assert!(t.sent.is_empty());
}

// [prompt.default] [prompt.choice]
#[test]
fn a_fallback_cannot_choose_a_login_for_a_paid_client() {
    let mut t = Try::empty();
    t.home.choices.connections = crate::sample::connections().choices.connections;
    set_connection_default(&mut t, 0, false);
    t.home.choices.instead = instead::astra();
    t.paste(TEXT);
    let shown = t.drawn(60);
    assert!(shown.contains("payments"), "{shown}");
    t.press("enter enter");
    assert!(t.sent.is_empty());
}

// [prompt.default] [prompt.choice] [screen.guard]
#[test]
fn home_offers_the_requested_clients_connection_first_without_picking_it() {
    for required in [None, Some("tools")] {
        let mut t = fresh(40);
        set_connection_default(&mut t, 0, false);
        set_connection_default(&mut t, 2, false);
        if let Some(id) = required {
            t.home
                .choices
                .connection_projects
                .insert("/src/api".into(), id.into());
        }
        t.home.choices.personal.home = Some(Client::Claude);
        t.paste(TEXT);
        t.press("tab enter");
        assert!(t.prompt.pick.choice(&t.home).connection_id().is_none());
        assert!(t.sent.is_empty());
        t.press("down");
        assert_eq!(
            t.prompt.pick.choice(&t.home).connection_id(),
            required.or(Some("reports"))
        );
        assert!(t.sent.is_empty());
    }
}

// [prompt.choice] [prompt.default]
#[test]
fn choosing_a_login_is_an_explicit_one_session_choice_on_a_paid_default() {
    let mut t = Try::empty();
    t.home.choices.connections = crate::sample::connections().choices.connections;
    set_connection_default(&mut t, 0, false);
    t.home.choices.personal.home = Some(Client::Codex);
    t.home.choices.default.target = Target::Model(Family::Astra);
    t.paste(TEXT);
    let tap = Tap(Hit::Login("codex-a".into()).tap());
    assert_eq!(t.prompt.tap(&tap, &t.home, &t.cx), Did::Done);
    assert!(!t.prompt.pick.unselected(&t.home));
    t.press("enter");
    assert!(
        matches!(t.sent.as_slice(),[HomeRequest::Start{choice,..}] if choice.target==Target::Model(Family::Astra) && choice.login.as_deref()==Some("codex-a")),
        "{:?}",
        t.sent
    );
}

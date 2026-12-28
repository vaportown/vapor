// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
        t.press("tab down down shift+tab ctrl+s");
        assert!(t.sent.is_empty());
        t.press("enter");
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
    t.press("enter");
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
    t.press("up down enter");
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
    t.press("down enter");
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
    t.press("enter");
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
        for words in ["code-eu", "Payments", "label", "fallback", "start", "Esc"] {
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
        preview.contains("hold") && preview.contains("never switches"),
        "{preview}"
    );
    t.tap("tools");
    t.press("enter");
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
}

// [prompt.choice] [screen.widths] [screen.tap]
#[test]
fn keeping_a_connection_returns_to_the_draft_and_escape_restores_it_next_time() {
    for cols in [40, 60, 80, 120] {
        let mut t = fresh(cols);
        t.paste(TEXT);
        t.press("tab down");
        let foot = t.foot();
        for words in ["keep", "Esc undo", "start", "Payments"] {
            assert!(foot.contains(words), "{cols} missing {words}\n{foot}");
        }
        if cols == 40 {
            t.press("tab");
        } else {
            t.tap(if foot.contains("Tab keep") {
                "Tab keep"
            } else {
                "⇥ keep"
            });
        }
        assert!(matches!(t.prompt.under, Under::Nothing));
        assert_eq!(t.text(), TEXT);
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

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Another model that stands in for the default while that has no room.

use super::*;
use vapor_proto::dispatch::Launched;
use vapor_proto::home::Instead;

const WHY: &str = "Claude is full until 6pm";

/// Every login of Claude is full, and the daemon would start this model.
fn full(family: Family, effort: Effort) -> Try {
    let mut t = Try::empty();
    crate::sample::name_models(&mut t.home);
    for model in &mut t.home.models[0].models {
        model.room = Room::UsedUp {
            until: Some(NOW + 9_600),
        };
    }
    t.home.choices.instead = Some(stand_in(family, effort));
    t.paste(TEXT);
    t
}

fn stand_in(family: Family, effort: Effort) -> Instead {
    Instead {
        choice: Choice {
            openrouter_model: None,
            target: Target::Model(family),
            effort: Some(effort),
            ultra: false,
            folder: None,
            login: (family == Family::Astra).then(|| "codex-a".into()),
        },
        why: WHY.into(),
    }
}

pub(super) fn astra() -> Option<Instead> {
    Some(stand_in(Family::Astra, Effort::Max))
}

/// What starts, and the default that it stands in for.
fn starts(t: &Try) -> Vec<(String, Option<String>)> {
    let start = |request: &HomeRequest| match request {
        HomeRequest::Start {
            choice, instead_of, ..
        } => {
            assert_eq!(choice.login, None, "nobody chose one");
            Some((names::words(choice), instead_of.as_ref().map(names::words)))
        }
        _ => None,
    };
    t.sent.iter().filter_map(start).collect()
}

fn instead(starts: &str, of: &str) -> (String, Option<String>) {
    (starts.into(), Some(of.into()))
}

// [prompt.choice] [screen.restart]
#[test]
fn a_refresh_cannot_change_the_client_of_a_draft() {
    for cols in [40, 60, 80, 120] {
        let mut t = Try::empty();
        t.cx.width = Margins::of(cols).width;
        t.home.choices.instead = astra();
        for model in &mut t.home.models[0].models {
            model.room = Room::UsedUp { until: None };
        }
        t.press("fix space");
        assert!(t.head().contains("Astra"));
        // A new reading withdraws the alternative. The default is signed out.
        t.home.choices.instead = None;
        for model in &mut t.home.models[0].models {
            model.room = Room::NoLogin;
            model.order.clear();
        }
        t.prompt.changed(&t.home, &t.cx);
        t.press("the space test");
        t.restart(None);
        let head = t.head();
        assert!(
            head.contains("Astra") && !head.contains("signed out"),
            "{head}"
        );
        assert!(t.sent.is_empty());
        t.press("enter");
        let [HomeRequest::Start { prompt, choice, .. }] = t.sent.as_slice() else {
            panic!("{:?}", t.sent)
        };
        assert_eq!(prompt, "fix the test");
        assert_eq!(names::words(choice), "Astra max");
    }
}

// [prompt.choice] [prompt.default]
#[test]
fn a_new_fallback_waits_for_the_next_prompt() {
    let mut t = Try::empty();
    t.paste("Ask Claude about Codex");
    let opus = &mut t.home.models[0].models[1];
    opus.room = Room::UsedUp { until: None };
    opus.order.clear();
    t.home.choices.instead = astra();
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.head().contains("Opus"), "{}", t.head());
    t.press("enter");
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), "Ask Claude about Codex");
    t.press("ctrl+c");
    assert!(t.head().contains("Astra"), "{}", t.head());
    t.press("ask space @sol space enter");
    assert_eq!(starts(&t), [("Sol max".into(), None)]);
}

// [prompt.choice]
#[test]
fn losing_a_named_login_cannot_turn_a_draft_into_an_automatic_start() {
    let mut t = Try::empty();
    picker::tests::all_logins(&mut t.home);
    let tap = Tap(Hit::Login("claude-a".into()).tap());
    t.prompt.tap(&tap, &t.home, &t.cx);
    t.press("fix");
    t.home.usage.logins.retain(|l| l.id != "claude-a");
    t.prompt.changed(&t.home, &t.cx);
    assert!(t.head().contains("unavailable"), "{}", t.head());
    t.press("enter");
    assert!(t.sent.is_empty(), "{:?}", t.sent);
    assert_eq!(t.text(), "fix");
    t.press("space @codex space enter");
    assert_eq!(t.starts().len(), 1);
}

// [prompt.choice]
#[test]
fn the_heading_uses_the_login_that_would_take_the_fallback() {
    let mut t = full(Family::Astra, Effort::Max);
    t.home.usage.logins = crate::sample::busy().usage.logins;
    let astra = t.home.models[1]
        .models
        .iter_mut()
        .find(|m| m.family == Family::Astra)
        .unwrap();
    astra.order = vec!["codex-a".into(), "codex-b".into()];
    // The login that comes first for a named model may not take an automatic switch.
    t.home.choices.instead.as_mut().unwrap().choice.login = Some("codex-b".into());
    let login = t
        .home
        .usage
        .logins
        .iter()
        .find(|l| l.id == "codex-b")
        .unwrap();
    assert!(t.head().contains(&login.code), "{}", t.head());
    t.press("tab");
    assert!(t.beside(60).contains("Uses Codex B."), "{}", t.beside(60));
    t.press("enter enter");
    assert_eq!(starts(&t), [instead("Astra max", "Opus max")]);
}

// [prompt.choice]
#[test]
fn a_changed_switch_never_guesses_a_login_from_the_model_list() {
    for withdrawn in [true, false] {
        let mut t = full(Family::Astra, Effort::Max);
        t.home.usage.logins = crate::sample::busy().usage.logins;
        t.home.choices.instead.as_mut().unwrap().choice.login = Some("codex-b".into());
        if withdrawn {
            t.home.choices.instead = None;
            t.prompt.changed(&t.home, &t.cx);
        } else {
            t.press("shift+tab");
        }
        let head = t.head();
        assert!(head.contains("Astra"), "{head}");
        assert!(!head.contains("coa") && !head.contains("cob"), "{head}");
        t.press("tab");
        assert!(!t.beside(60).contains("Uses Codex"), "{}", t.beside(60));
        t.press("enter enter");
        assert_eq!(t.starts().len(), 1);
    }
}

// [prompt.choice]
#[test]
fn a_missing_model_is_not_a_sign_out() {
    let mut t = full(Family::Astra, Effort::Max);
    t.press("shift+tab");
    t.home.choices.instead = None;
    let codex = t.home.models.remove(1);
    t.prompt.changed(&t.home, &t.cx);
    let head = t.head();
    assert!(
        head.contains("Astra") && head.contains("unavailable"),
        "{head}"
    );
    t.press("enter");
    assert!(t.sent.is_empty());
    assert_eq!(t.text(), TEXT);
    t.home.models.insert(1, codex);
    t.home.choices.instead = astra();
    t.prompt.changed(&t.home, &t.cx);
    t.press("enter");
    assert_eq!(starts(&t), [instead("Astra max Ultra", "Opus max Ultra")]);
}

// [prompt.models]
#[test]
fn enter_starts_what_stands_in_for_the_default_and_says_why() {
    let mut t = full(Family::Astra, Effort::Max);
    let head = t.head();
    assert!(head.starts_with("Codex · Astra 6.3 · max "), "{head}");
    assert!(head.ends_with("coa 18% ~25h"), "{head}");
    let model = t.prompt.head(&t.home, &t.cx).unwrap().rows(75, false, true);
    let pieces = model.into_iter().flat_map(|row| row.left);
    let tone = |piece: Piece| match piece {
        Piece::Text { text, tone, .. } if text.contains("Astra 6.3") => Some(tone),
        _ => None,
    };
    let tone = pieces.into_iter().find_map(tone);
    assert_eq!(tone, Some(Tone::Changed), "it isn't the default");

    // The keys make room for the reason, and then the folder and the reason itself do.
    assert_eq!(
        t.foot().find(WHY),
        Some("~/src/api · ".len()),
        "{}",
        t.foot()
    );
    for (width, foot) in [(50, "~/src/api · "), (27, "Opus: back at 6pm")] {
        t.cx.width = width;
        assert!(t.foot().starts_with(foot), "{}", t.foot());
        assert!(t.foot().ends_with("start"), "{}", t.foot());
    }
    t.cx.width = 75;
    assert_eq!(t.place(), format!("~/src/api · {WHY}"));

    t.press("enter");
    assert_eq!(starts(&t), [instead("Astra max", "Opus max")]);
    t.reply(HomeReply::Started { id: "s0".into() });
    let line = format!("✓ Started Astra max. {WHY}.  ↵ open");
    assert_eq!(t.line(), line);
    // The daemon says that Astra isn't what the person wants, and the heading said so before.
    t.home.sessions = crate::sample::busy().sessions;
    t.home.sessions[0].login = Some("codex-a".into());
    t.home.sessions[0].launch = Some(Launched {
        client: Client::Codex,
        model: "gpt-6.3-astra".into(),
        effort: Some(Effort::Max),
        changed: true,
    });
    let line = format!("✓ Started Astra max on coa. {WHY}.  ↵ open");
    assert_eq!(t.line(), line);
}

#[test]
fn another_effort_is_for_the_default_and_for_what_stands_in_for_it() {
    let mut t = full(Family::Astra, Effort::Max);
    t.press("shift+tab");
    assert!(t.head().contains("Astra 6.3 · max  Ultra"), "{}", t.head());
    t.press("enter");
    assert_eq!(starts(&t), [instead("Astra max Ultra", "Opus max Ultra")]);

    // Neon has neither max nor Ultra, and no stand-in thinks less than at medium. A key that
    // changes nothing on the screen would look broken, so one press passes over those levels.
    let mut t = full(Family::Neon, Effort::Xhigh);
    for level in ["medium", "high", "xhigh", "medium"] {
        t.press("shift+tab");
        let head = t.head();
        assert!(
            head.starts_with(&format!("Antigravity · Neon · {level}")),
            "{head}"
        );
    }
    t.press("enter");
    assert_eq!(starts(&t), [instead("Neon medium", "Opus low")]);

    // Only the default is saved, never what stands in for it.
    let mut t = full(Family::Astra, Effort::Max);
    t.press("ctrl+s");
    assert!(t.sent.is_empty());
    t.press("shift+tab ctrl+s");
    assert!(
        matches!(
            &t.sent[..],
            [HomeRequest::ChangeDefault {
                edit: DefaultEdit::Model {
                    model: Some(Family::Opus),
                    effort: Some(Effort::Max),
                    ultra: true,
                    ..
                },
                ..
            }]
        ),
        "{:?}",
        t.sent
    );
}

#[test]
fn a_model_that_somebody_names_starts_or_says_why_not() {
    let mut t = full(Family::Astra, Effort::Max);
    t.press("@opus space enter");
    assert_eq!(t.line(), "No login has room for Opus. It's back at 6pm.");
    assert!(starts(&t).is_empty());
    t.press("@sol space enter");
    assert_eq!(starts(&t), [("Sol max".into(), None)]);

    // Esc in the list leads back to what stood there.
    let mut t = full(Family::Astra, Effort::Max);
    t.press("tab right right esc enter");
    assert_eq!(starts(&t), [instead("Astra max", "Opus max")]);
}

#[test]
fn opus_can_stand_in_for_another_model_of_its_client() {
    let mut t = full(Family::Opus, Effort::Max);
    t.press("ctrl+c");
    t.home.usage.logins = crate::sample::busy().usage.logins;
    // On the same client a session starts in model order, even if the first
    // login to reset is different.
    t.home.models[0].models[1].order = vec!["claude-a".into(), "claude-b".into()];
    t.home.choices.instead.as_mut().unwrap().choice.login = Some("claude-b".into());
    t.home.models[0].models[1].room = Room::Ready;
    t.home.choices.default.target = Target::Model(Family::Fable);
    t.paste(TEXT);
    assert!(
        t.head().starts_with("Claude · Opus 5.6 · max "),
        "{}",
        t.head()
    );
    assert!(t.head().contains("cla"), "{}", t.head());
    t.press("shift+tab enter");
    assert_eq!(starts(&t), [instead("Opus max Ultra", "Fable max Ultra")]);
}

#[test]
fn a_start_that_something_else_would_take_by_then_comes_back() {
    let mut t = full(Family::Astra, Effort::Max);
    t.press("enter");
    // Claude has room again.
    t.home.choices.instead = None;
    let opus = &mut t.home.models[0].models[1];
    opus.room = Room::Ready;
    t.refuse("Claude has room again.");
    assert_eq!(
        (t.text(), t.line()),
        (TEXT, "Claude has room again.".into())
    );
    assert!(
        t.head().starts_with("Claude · Opus 5.6 · max "),
        "{}",
        t.head()
    );
    t.press("enter");
    let want = [instead("Astra max", "Opus max"), ("Opus max".into(), None)];
    assert_eq!(starts(&t), want);
    let keys: HashSet<_> = t.starts().into_iter().map(|(key, ..)| key).collect();
    assert_eq!(keys.len(), 2, "a key belongs to one choice");
}

#[test]
fn a_restart_asks_for_the_same_start_again() {
    let mut t = full(Family::Astra, Effort::Max);
    t.press("shift+tab enter");
    t.restart(None);
    let [first, second] = t.sent.as_slice() else {
        panic!("{:?}", t.sent);
    };
    assert_eq!(first, second);
}

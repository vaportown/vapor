// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Another model that stands in for the default while that has no room.

use super::*;
use vapor_proto::dispatch::Launched;
use vapor_proto::home::Instead;

const WHY: &str = "Claude is full until 6pm";

/// Every login of Claude is full, and the daemon would start this model.
fn full(family: Family, effort: Effort) -> Try {
    let mut t = Try::new();
    crate::sample::name_models(&mut t.home);
    for model in &mut t.home.models[0].models {
        model.room = Room::UsedUp {
            until: Some(NOW + 9_600),
        };
    }
    t.home.choices.instead = Some(stand_in(family, effort));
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
    let [HomeRequest::SetDefault { choice }] = t.sent.as_slice() else {
        panic!("{:?}", t.sent);
    };
    assert_eq!(names::words(choice), "Opus max Ultra");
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
    t.home.models[0].models[1].room = Room::Ready;
    t.home.choices.default.target = Target::Model(Family::Fable);
    assert!(
        t.head().starts_with("Claude · Opus 5.6 · max "),
        "{}",
        t.head()
    );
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

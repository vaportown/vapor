// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read the two original requests. The kernel's derived subject lists and
//! refusal logic are both under test.

use vapor_kernel::effects::{Command, Intent};

pub(super) fn blocks(unknown: &Intent, next: &Intent) -> bool {
    use Intent::{MissionStart, Other, SessionAnswer, SessionPrompt, SessionStart};
    match (unknown, next) {
        (
            SessionStart {
                child: a,
                prompt: p,
                ..
            },
            SessionStart {
                child: b,
                prompt: q,
                ..
            },
        ) => a.name == b.name || p == q,
        (SessionStart { prompt: p, .. }, SessionPrompt { prompt: q, .. }) => p == q,
        (
            SessionPrompt { session: a, .. } | SessionAnswer { session: a, .. },
            SessionStart {
                continues: Some(b), ..
            },
        )
        | (SessionPrompt { session: a, .. }, SessionPrompt { session: b, .. })
        | (SessionAnswer { session: a, .. }, SessionAnswer { session: b, .. }) => a == b,
        (MissionStart { name: a, .. }, MissionStart { name: b, .. }) => a == b,
        (
            Other {
                command: a,
                subject: Some(x),
                ..
            },
            Other {
                command: b,
                subject: Some(y),
                ..
            },
        ) => a == b && *a != Command::SessionStop && x == y,
        _ => false,
    }
}

#[test]
fn unknown_session_effects_match_the_refusal_table() {
    use super::{ChildName, ChildRef, EffectRow, EffectState, MissionId, Origin, Restart, Tables};
    use vapor_kernel::Config;
    use vapor_kernel::effects::{ChildSpec, PromptRef, StopMode};

    let s = ChildRef::parse("session/one").unwrap();
    let t = ChildRef::parse("session/two").unwrap();
    let start = |name, text, continues| Intent::SessionStart {
        child: ChildSpec::new(ChildName::parse(name).unwrap(), Restart::Temporary),
        prompt: PromptRef::literal(text),
        continues,
        generation: 1,
    };
    let prompt = |session, text| Intent::SessionPrompt {
        session,
        prompt: PromptRef::literal(text),
    };
    // For each unknown request, indices of later requests it must block.
    let cases: [(Intent, &[usize]); 8] = [
        (start("a", "p", None), &[0, 1, 2, 3, 5]),
        (start("b", "p", None), &[0, 1, 3, 5]),
        (start("a", "q", Some(s.clone())), &[0, 2, 4]),
        (prompt(s.clone(), "p"), &[2, 3, 4]),
        (prompt(s.clone(), "q"), &[2, 3, 4]),
        (prompt(t, "p"), &[5]),
        (
            Intent::SessionAnswer {
                session: s.clone(),
                choice: "yes".into(),
            },
            &[2, 6],
        ),
        (
            Intent::SessionStop {
                session: s,
                mode: StopMode::Now,
            },
            &[],
        ),
    ];
    let config = Config::default();
    let mission = MissionId::root();
    for (i, (unknown, refused)) in cases.iter().enumerate() {
        let row = EffectRow {
            mission: mission.clone(),
            key: "1:1.0".parse().unwrap(),
            command: unknown.command(),
            class: unknown.command().class(),
            intent: unknown.clone(),
            digest: unknown.digest(),
            origin: Origin::Person,
            once: None,
            subjects: unknown.subjects(&config),
            child: None,
            state: EffectState::Unknown,
            reason: None,
            result: None,
            resolved_by: None,
            notify: false,
        };
        let mut tables = Tables::default();
        tables.effects.insert((mission.clone(), row.key), row);
        for (j, (next, _)) in cases.iter().enumerate() {
            let expected = refused.contains(&j);
            assert_eq!(blocks(unknown, next), expected, "simulator {i} -> {j}");
            assert_eq!(
                tables.unknown_blocks(&mission, next, &config),
                expected,
                "kernel {i} -> {j}"
            );
        }
    }
}

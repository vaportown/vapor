// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_core::RoutingPolicy;
use vapor_proto::home::{Home, Login};

fn login(client: Client, state: LoginState) -> Usage {
    let mut usage = Home::empty().usage;
    usage.logins.push(Login {
        id: "one".into(),
        client,
        name: "one".into(),
        plan: None,
        state,
        windows: Vec::new(),
        speed: None,
        usual_speed: None,
        sessions: 0,
        read: None,
        trouble: None,
        to_claim: 0,
        claim_by: None,
        claims_itself: false,
        sign_in_expires: None,
    });
    usage
}

#[tokio::test]
async fn people_are_asked_about_summaries_until_they_answer() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let claude = login(Client::Claude, LoginState::Ready);

    // Without a Claude login there is nobody to ask.
    for nobody in [
        Home::empty().usage,
        login(Client::Codex, LoginState::Ready),
        login(Client::Claude, LoginState::SignedOut),
        login(
            Client::Claude,
            LoginState::OnHold {
                until: None,
                reason: "resting".into(),
            },
        ),
    ] {
        assert_eq!(summaries(&state, &nobody), Summaries::Off);
    }
    assert_eq!(summaries(&state, &claude), Summaries::NotAsked);

    // A no is an answer, so the question doesn't come back.
    assert_eq!(set_summaries(&state, false).await, Ok(HomeReply::Done));
    assert_eq!(summaries(&state, &claude), Summaries::Off);

    assert_eq!(set_summaries(&state, true).await, Ok(HomeReply::Done));
    assert_eq!(summaries(&state, &claude), Summaries::On);
    let db = state.vapor_store().unwrap();
    let stored = db.auto_summary_status(&state.host_id().0, 0).unwrap();
    assert_eq!(stored.source, "all");
    assert_eq!(stored.daily_microfuel, u64::from(SUMMARY_FUEL) * 1_000_000);
}

#[tokio::test]
async fn a_second_yes_keeps_the_limits_a_person_chose() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let db = state.vapor_store().unwrap();
    let host = &state.host_id().0;
    let own = db.set_auto_summary(host, "claude", 50, 5, 1).unwrap();
    assert_eq!(set_summaries(&state, true).await, Ok(HomeReply::Done));
    let now = db.auto_summary_status(host, 1).unwrap();
    assert_eq!(now.revision(), own.revision());
    assert_eq!(
        (now.source.as_str(), now.daily_microfuel),
        ("claude", 50_000_000)
    );
}

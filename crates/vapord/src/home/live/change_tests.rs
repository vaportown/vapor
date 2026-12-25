// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Every login here is made up.

use super::*;
use crate::home::sessions::tests::task;
use serde_json::json;
use vapor_core::RoutingPolicy;
use vapor_proto::{AccountRecord, AcquireLeaseRequest, Lease, ModelTier, ProviderKind};

fn change(what: Changing, since: Secs) -> Change {
    Change { what, since }
}

fn to(login: &str) -> Changing {
    Changing::Login(login.into())
}

/// A daemon with three logins and the session "a", which runs on the first one.
struct Bench {
    state: DaemonState,
    changes: Changes,
    now: Secs,
}

impl Bench {
    fn new() -> Self {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        for login in ["claude:1", "claude:2", "claude:3"] {
            let login: AccountRecord = serde_json::from_value(json!({
                "id": login, "label": format!("{login}@example.com"), "provider": "claude",
                "pinned_host": null, "config_dir": format!("/logins/{login}"),
                "readiness": "ready", "usage": null, "active_sessions": 0,
                "active_frontier_sessions": 0, "supports_images": true
            }))
            .unwrap();
            state.ledger().blocking_write().upsert_account(login);
        }
        let mut a = task("a");
        a.session_id = Some(SessionId("wrapper".into()));
        state.hold_tasks().upsert(a);
        let bench = Self {
            state,
            changes: Changes::default(),
            now: DaemonState::now_secs(),
        };
        bench.runs("claude:1");
        bench
    }

    /// Changes the session's record.
    fn put(&self, change: impl FnOnce(&mut TaskRecord)) {
        let mut a = self.state.get_task("a").unwrap();
        change(&mut a);
        self.state.hold_tasks().upsert(a);
    }

    fn runs(&self, login: &str) {
        self.put(|a| a.account_id = Some(AccountId(login.into())));
    }

    /// The wrapper takes a place on this login, so many seconds ago.
    fn takes(&self, login: &str, ago: Secs) -> Lease {
        let others = ["claude:1", "claude:2", "claude:3"];
        let others = others.iter().filter(|other| **other != login);
        let request = AcquireLeaseRequest {
            session_id: SessionId("wrapper".into()),
            host_id: self.state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            exclude_accounts: others.map(|other| AccountId((*other).into())).collect(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 300,
        };
        let mut ledger = self.state.ledger().blocking_write();
        let lease = ledger.acquire(&request, self.now - ago, &RoutingPolicy::default());
        lease.unwrap()
    }

    fn leaves(&self, lease: &Lease) {
        let mut ledger = self.state.ledger().blocking_write();
        assert!(ledger.release(lease.token).is_some());
    }

    fn read(&mut self) -> Option<Change> {
        self.changes.read(&self.state, "a")
    }
}

#[test]
fn a_session_can_move_to_another_login_twice() {
    let mut a = Bench::new();
    let first = a.takes("claude:1", 100);
    assert_eq!(a.read(), None);
    let second = a.takes("claude:2", 50);
    let moves = a.now - 50;
    assert_eq!(a.read(), Some(change(to("claude:2"), moves)));
    // It leaves the old one a moment before anybody hears of the move, or after it.
    a.leaves(&first);
    assert_eq!(a.read(), Some(change(to("claude:2"), moves)));
    a.runs("claude:2");
    assert_eq!(a.read(), None);

    a.takes("claude:3", 10);
    assert_eq!(a.read(), Some(change(to("claude:3"), a.now - 10)));
    a.runs("claude:3");
    assert_eq!(a.read(), None);
    a.leaves(&second);
    assert_eq!(a.read(), None);
}

#[test]
fn a_move_that_fails_leaves_nothing() {
    let mut a = Bench::new();
    a.takes("claude:1", 100);
    let next = a.takes("claude:2", 50);
    assert!(a.read().is_some());
    a.leaves(&next);
    assert_eq!(a.read(), None);
    // Its wrapper is gone, and the place on the next login stays until its time is up.
    a.takes("claude:3", 400);
    assert_eq!(a.read(), None);
}

#[test]
fn a_session_comes_back_until_its_client_says_something() {
    let mut a = Bench::new();
    let running = |a: &mut TaskRecord| {
        a.state = TaskState::Working;
        a.headline = "Running on claude:1".into();
        a.updated_at_secs += 5;
    };
    // The wrapper of a session that runs can say this at any time.
    a.put(running);
    assert_eq!(a.read(), None);

    for (headline, resumes) in [("", true), (REOPENING, false)] {
        let mut since = 0;
        a.put(|a| {
            a.state = TaskState::Launching;
            a.headline = headline.into();
            a.facets.remove(RESUME_FACET);
            if resumes {
                a.facets.insert(RESUME_FACET.into(), json!({"id": "1"}));
            }
            since = a.updated_at_secs;
        });
        let reopens = Some(change(Changing::Reopening, since));
        assert_eq!(a.read(), reopens, "{headline}");
        a.put(running);
        assert_eq!(a.read(), reopens, "{headline}");
        a.put(|a| {
            a.state = TaskState::Idle;
            a.headline = "Ready".into();
        });
        assert_eq!(a.read(), None, "{headline}");
    }

    // A new session starts, and nothing comes back.
    a.put(|a| {
        a.state = TaskState::Launching;
        a.headline = "Launching".into();
        a.facets.remove(RESUME_FACET);
    });
    assert_eq!(a.read(), None);
}

#[test]
fn a_client_shortens_its_conversation_until_its_next_word() {
    let mut a = Bench::new();
    a.takes("claude:1", 100);
    let says = |words: LiveActivity| {
        move |a: &mut TaskRecord| {
            a.headline = words.label().into();
            a.updated_at_secs += 5;
        }
    };
    a.put(says(LiveActivity::Thinking));
    assert_eq!(a.read(), None);
    a.put(says(LiveActivity::Compacting));
    let compacts = Some(change(Changing::Compacting, 30));
    assert_eq!(a.read(), compacts);
    // Something else about the session was written down.
    a.put(|a| a.updated_at_secs = 90);
    assert_eq!(a.read(), compacts);
    a.put(says(LiveActivity::Thinking));
    assert_eq!(a.read(), None);
}

#[test]
fn a_change_stands_for_a_second_and_ends_with_the_next_work() {
    let moves = change(to("claude:2"), 1_000);
    let says = Some(Live::Changing(to("claude:2")));
    let does = |since| Doing {
        what: "cargo test".into(),
        since,
        ended: None,
    };
    for (doing, clock, expected) in [
        (None, 1_001, None),
        (None, 1_002, says.clone()),
        (None, 1_119, says.clone()),
        // Nobody ended it.
        (None, 1_120, None),
        // This ran into the limit.
        (Some(does(990)), 1_010, says),
        (Some(does(1_005)), 1_010, None),
    ] {
        assert_eq!(moves.live(doing.as_ref(), clock), expected, "at {clock}");
    }
    let compacts = change(Changing::Compacting, 1_000);
    let says = Some(Live::Changing(Changing::Compacting));
    assert_eq!(compacts.live(None, 1_600), says);
    assert_eq!(compacts.live(Some(&does(1_605)), 1_610), None);
}

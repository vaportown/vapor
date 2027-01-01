// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::home::carry_out;
use crate::home::sessions::tests::task;
use serde_json::{Value, json};
use vapor_proto::home::{Effort, HomeRequest};
use vapor_proto::{
    AccountReadiness, AcquireLeaseRequest, BasisPoints, ModelTier, ProviderKind, QuotaWindow,
    SessionId, TaskOrigin, TaskState, UsageSnapshot,
};

fn board(state: &DaemonState) -> (Vec<ModelRow>, Choices) {
    let now = DaemonState::now_secs();
    super::board(state, now, &state.logins_now(now).unwrap())
}

/// A daemon with its own folder.
struct Place(tempfile::TempDir, DaemonState);

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = Self::daemon(&dir);
        Self(dir, state)
    }

    fn daemon(dir: &tempfile::TempDir) -> DaemonState {
        let path = dir.path().join("state/pool.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        DaemonState::new(Default::default(), Some(path), None).with_home_dir(dir.path().into())
    }

    fn account(id: &str, provider: ProviderKind, readiness: AccountReadiness) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: Some(format!("/logins/{id}")),
            readiness,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    async fn login(&self, id: &str, provider: ProviderKind, readiness: AccountReadiness) {
        let login = Self::account(id, provider, readiness);
        self.1.upsert_account(login).await.unwrap();
    }

    /// Adds a Claude login that used this much of the week that ends then.
    async fn week(&self, id: &str, used: BasisPoints, until: Secs) {
        self.week_for(id, ProviderKind::Claude, used, until).await;
    }

    async fn week_for(&self, id: &str, provider: ProviderKind, used: BasisPoints, until: Secs) {
        let mut login = Self::account(id, provider, AccountReadiness::Ready);
        login.usage = Some(UsageSnapshot {
            observed_at_secs: DaemonState::now_secs(),
            weekly: Some(QuotaWindow {
                used,
                resets_at_secs: Some(until),
                window_secs: 604_800,
            }),
            ..Default::default()
        });
        self.1.upsert_account(login).await.unwrap();
    }

    /// Writes what each login answered: its ID, a family, and the release.
    fn answers(&self, answers: &[(&str, &str, &str)]) {
        let mut lists = json!({});
        for (login, family, release) in answers {
            let answer = &mut lists[login];
            if answer.is_null() {
                *answer = json!({"folder": "", "program": "", "asked": 1, "read": 1, "offers": []});
            }
            let highest = if *family == "neon" { "xhigh" } else { "max" };
            let offer = json!({
                "login": login, "family": family, "release": release, "efforts": ["high", highest],
            });
            answer["offers"].as_array_mut().unwrap().push(offer);
        }
        self.write(".cache/vapor/models.json", &lists);
    }

    fn write(&self, name: &str, value: &Value) {
        let file = self.0.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, value.to_string()).unwrap();
    }

    /// The board in words: the client, then each model with its release and its room.
    fn board(&self) -> Vec<String> {
        let model = |m: &Model| {
            let release = m.release.as_deref().unwrap_or("?");
            format!("{} {release} {:?}", m.family.name(), m.room)
        };
        let rows = read(&self.1);
        let row = |r: &ModelRow| {
            let models: Vec<_> = r.models.iter().map(model).collect();
            format!("{}: {}", r.client.name(), models.join(", "))
        };
        rows.iter().map(row).collect()
    }
}

fn choice(family: Family, effort: Effort, folder: &str) -> Choice {
    Choice {
        openrouter_model: None,
        target: Target::Model(family),
        effort: Some(effort),
        ultra: false,
        folder: Some(folder.into()),
        login: None,
    }
}

// [prompt.newest]
#[tokio::test]
async fn a_row_has_what_some_login_offers_at_its_newest_release() {
    let place = Place::new();
    assert!(read(&place.1).is_empty(), "nothing to pick without a login");

    place
        .login("claude:a", ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    place
        .login("claude:b", ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    place.answers(&[
        ("claude:a", "opus", "claude-opus-5-5"),
        ("claude:b", "opus", "claude-opus-5-6"),
        ("claude:b", "sonnet", "claude-sonnet-5"),
    ]);
    // Neither login offers Fable, so it isn't on the board.
    let board = ["Claude: Opus claude-opus-5-6 Ready, Sonnet claude-sonnet-5 Ready"];
    assert_eq!(place.board(), board);
}

// [prompt.newest]
#[tokio::test]
async fn a_login_with_an_older_release_or_a_lower_level_comes_after_the_others() {
    let place = Place::new();
    let now = DaemonState::now_secs();
    let used = BasisPoints(4_000);
    for (day, login) in ["claude:old", "claude:low", "claude:max"]
        .iter()
        .enumerate()
    {
        let until = now + 90_000 * (1 + day as Secs);
        place.week(login, used, until).await;
    }
    let answer = |login: &str, release: &str, efforts: &[&str]| {
        let offer = json!({
            "login": login, "family": "opus", "release": release, "efforts": efforts,
        });
        json!({"folder": "", "program": "", "asked": 1, "read": 1, "offers": [offer]})
    };
    let lists = json!({
        "claude:old": answer("claude:old", "claude-opus-5-5", &["high", "ultra"]),
        "claude:low": answer("claude:low", "claude-opus-5-6", &["low", "high"]),
        "claude:max": answer("claude:max", "claude-opus-5-6", &["high", "max"]),
    });
    place.write(".cache/vapor/models.json", &lists);
    let opus = || read(&place.1).remove(0).models.remove(0);
    let all = [Effort::Low, Effort::High, Effort::Max];
    assert_eq!(opus().efforts, all, "ultra belongs to the older release");
    // Max is the usual level, so the login that lacks it comes later.
    assert_eq!(opus().order, ["claude:max", "claude:low", "claude:old"]);
    assert_eq!(opus().order_for(Some(Effort::Max), false), opus().order);
    assert_eq!(
        opus().order_for(Some(Effort::High), false),
        ["claude:low", "claude:max", "claude:old"]
    );

    // A session that names no level takes the logins as for one that both of them have.
    let mut request = AcquireLeaseRequest {
        session_id: SessionId("one".into()),
        host_id: place.1.host_id().clone(),
        provider: ProviderKind::Claude,
        tier: ModelTier::Standard,
        exclude_accounts: vec![AccountId("claude:old".into())],
        allow_model_fallback: true,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 60,
    };
    for login in &opus().order_for(Some(Effort::High), false)[..2] {
        let lease = place.1.acquire_lease(request.clone()).await.unwrap();
        assert_eq!(&lease.unwrap().account_id.0, login);
        request.exclude_accounts.push(AccountId(login.clone()));
    }

    let max = choice(Family::Opus, Effort::Max, "/src/api");
    set_default(&place.1, max).await.unwrap();
    assert_eq!(opus().order, ["claude:max", "claude:low", "claude:old"]);

    // Only the older release has room, and the row says so.
    let newest = || (opus().release.unwrap(), opus().newest);
    assert_eq!(newest(), ("claude-opus-5-6".into(), None));
    for login in ["claude:low", "claude:max"] {
        place.week(login, BasisPoints::FULL, now + 500_000).await;
    }
    assert_eq!(opus().order, ["claude:old"]);
    let want = ("claude-opus-5-5".into(), Some("claude-opus-5-6".into()));
    assert_eq!(newest(), want);
    place
        .week("claude:old", BasisPoints::FULL, now + 90_000)
        .await;
    assert_eq!(opus().newest, None, "nothing can start");
}

#[tokio::test]
async fn a_login_that_has_not_answered_offers_a_guess_without_a_name() {
    let place = Place::new();
    place
        .login("codex:a", ProviderKind::Codex, AccountReadiness::Ready)
        .await;
    assert_eq!(
        place.board(),
        ["Codex: Astra ? Ready, Sol ? Ready, Terra ? Ready"]
    );
}

// [limit.wait]
#[tokio::test]
async fn only_a_known_reset_in_the_next_five_hours_keeps_a_waiting_session_awake() {
    use crate::awake::request;
    use vapor_os::keep_awake::Power::{Any, External};
    use vapor_proto::{AttentionKind, TaskAttention};

    let place = Place::new();
    let state = &place.1;
    let now = DaemonState::now_secs();
    let mut waiting = task("waiting");
    waiting.pid = Some(41);
    waiting.account_id = Some(AccountId("claude:a".into()));
    waiting.attention = Some(TaskAttention {
        kind: AttentionKind::Limit,
        message: String::new(),
        since_secs: now,
    });
    state.hold_tasks().upsert(waiting.clone());
    assert_eq!(request(state, now), None, "no known reset");

    let reset = now + 3 * 86_400;
    place.week("claude:a", BasisPoints::FULL, reset).await;
    place.answers(&[("claude:a", "opus", "claude-opus-5-6")]);
    assert_eq!(request(state, now), None, "days left");
    assert_eq!(request(state, reset - 18_001), None);
    assert_eq!(request(state, reset - 18_000), Some(External));
    assert_eq!(request(state, reset - 1), Some(External));
    assert_eq!(request(state, reset), None);
    assert_eq!(request(state, reset + 1), None);

    let mut running = task("running");
    running.pid = Some(42);
    state.hold_tasks().upsert(running.clone());
    assert_eq!(request(state, reset - 60), Some(Any));
    running.state = TaskState::Idle;
    state.hold_tasks().upsert(running);
    assert_eq!(request(state, reset - 60), Some(External));
    waiting.attention.as_mut().unwrap().kind = AttentionKind::Permission;
    state.hold_tasks().upsert(waiting);
    assert_eq!(request(state, reset - 60), None);
}

// [limit.wait] [limit.other-client]
#[tokio::test]
async fn a_waiting_session_names_the_first_reset_it_can_use() {
    use vapor_proto::home::SessionState::{Done, WaitingForUsage};
    use vapor_proto::{AttentionKind, RESUME_FACET, TaskAttention};

    let place = Place::new();
    let state = &place.1;
    let now = DaemonState::now_secs();
    let (other, same, own) = (now + 600, now + 3600, now + 7200);
    place.week("claude:a", BasisPoints::FULL, own).await;
    place.week("claude:b", BasisPoints::FULL, same).await;
    place.week("claude:c", BasisPoints::FULL, now + 60).await;
    place
        .week_for("codex:a", ProviderKind::Codex, BasisPoints::FULL, other)
        .await;
    place.answers(&[
        ("claude:a", "opus", "claude-opus-5-6"),
        ("claude:b", "opus", "claude-opus-5-6"),
        ("claude:c", "sonnet", "claude-sonnet-5-2"),
        ("codex:a", "sol", "gpt-6.2-sol"),
    ]);
    assert_eq!(
        Shelf::read(state).model(Family::Sol).unwrap().room,
        Room::UsedUp { until: Some(other) }
    );
    let mut waiting = task("waiting");
    waiting.model = Some("claude-opus-5-6".into());
    waiting.account_id = Some(AccountId("claude:a".into()));
    waiting.attention = Some(TaskAttention {
        kind: AttentionKind::Limit,
        message: String::new(),
        since_secs: now,
    });
    let shown = |task: &vapor_proto::TaskRecord| {
        state.hold_tasks().upsert(task.clone());
        crate::home::sessions::read(state, &[]).1[0].state
    };
    let at = |time| WaitingForUsage { until: Some(time) };
    assert_eq!(shown(&waiting), at(other));
    let results = crate::home::sessions::search(state, "waiting").0;
    assert_eq!(results[0].state, at(other));
    state.usage_notes().keep_same_client(true);
    assert_eq!(shown(&waiting), at(same));
    let model = waiting.model.take();
    assert_eq!(shown(&waiting), at(now + 60));
    waiting.model = model;
    state.usage_notes().keep_same_client(false);
    waiting.facets.insert(
        RESUME_FACET.into(),
        json!({"id":"saved","account_id":"claude:a"}),
    );
    assert_eq!(shown(&waiting), at(other));
    waiting.facets.remove(RESUME_FACET);
    place.write(
        ".config/vapor/settings.json",
        &json!({"switch-logins": "bad"}),
    );
    assert_eq!(shown(&waiting), at(own));
    place.write(
        ".config/vapor/settings.json",
        &json!({"switch-logins":false}),
    );
    assert_eq!(shown(&waiting), at(own));
    waiting.account_id = None;
    assert_eq!(shown(&waiting), WaitingForUsage { until: None });
    place.write(
        ".config/vapor/settings.json",
        &json!({"switch-logins":true}),
    );
    assert_eq!(shown(&waiting), at(other));
    place
        .login("claude:b", ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    assert_eq!(shown(&waiting), WaitingForUsage { until: None });
    waiting.attention = None;
    waiting.state = TaskState::Idle;
    assert_eq!(shown(&waiting), Done);
}

#[tokio::test]
async fn a_session_on_a_separate_login_waits_there_and_no_other_session_does() {
    use vapor_proto::home::SessionState::WaitingForUsage;
    use vapor_proto::{AttentionKind, Sharing, TaskAttention};

    let place = Place::new();
    let state = &place.1;
    let now = DaemonState::now_secs();
    place.answers(&[
        ("claude:work", "opus", "claude-opus-5-6"),
        ("claude:home", "opus", "claude-opus-5-6"),
    ]);
    let shown = |login: &str| {
        let mut waiting = task("waiting");
        waiting.account_id = Some(AccountId(login.into()));
        waiting.attention = Some(TaskAttention {
            kind: AttentionKind::Limit,
            message: String::new(),
            since_secs: now,
        });
        state.hold_tasks().upsert(waiting);
        crate::home::sessions::read(state, &[]).1[0].state
    };
    for (work, home) in [(now + 600, now + 3_600), (now + 3_600, now + 600)] {
        place.week("claude:work", BasisPoints::FULL, work).await;
        place.week("claude:home", BasisPoints::FULL, home).await;
        let id = AccountId("claude:work".into());
        state.set_sharing(&id, Sharing::Separate).await.unwrap();
        for (login, back) in [("claude:work", work), ("claude:home", home)] {
            assert_eq!(shown(login), WaitingForUsage { until: Some(back) });
        }
    }
    // Nobody knows when the person lifts a hold, whatever the other login says.
    let held = AccountReadiness::Held {
        reason: "travel".into(),
    };
    place.login("claude:work", ProviderKind::Claude, held).await;
    assert_eq!(shown("claude:work"), WaitingForUsage { until: None });
}

#[tokio::test]
async fn a_start_gets_a_separate_login_only_by_its_name() {
    let place = Place::new();
    let ready = AccountReadiness::Ready;
    for id in ["claude:home", "claude:work"] {
        place.login(id, ProviderKind::Claude, ready.clone()).await;
    }
    place.answers(&[
        ("claude:home", "opus", "claude-opus-5-5"),
        ("claude:work", "opus", "claude-opus-5-6"),
        ("claude:work", "fable", "claude-fable-5-2"),
    ]);
    let work = AccountId("claude:work".into());
    let separate = vapor_proto::Sharing::Separate;
    place.1.set_sharing(&work, separate).await.unwrap();
    assert_eq!(
        place.board(),
        ["Claude: Fable claude-fable-5-2 NoLogin, Opus claude-opus-5-5 Ready"]
    );
    let order = |family| Shelf::read(&place.1).model(family).unwrap().order;
    assert_eq!(order(Family::Opus), ["claude:home"]);
    // The board says where the model is, and a start that names the login gets it.
    assert_eq!(order(Family::Fable), ["claude:work"]);
    let start = |login| launch(&place.1, Family::Fable, login);
    assert_eq!(start(None).unwrap_err().0, Refusal::SignedOut);
    assert_eq!(start(Some("claude:work")), Ok(()));

    // It is the only one of its client.
    let home = AccountId("claude:home".into());
    place.1.remove_account(&home, true).await.unwrap();
    assert_eq!(start(None), Ok(()));
}

// [usage.actions] The picker and the terminal agree about the first login.
#[tokio::test]
async fn private_agy_default_leads_only_when_it_can_run_the_model() {
    let place = Place::new();
    let kind = ProviderKind::Antigravity;
    let mut private = Place::account("agy:work", kind, AccountReadiness::Ready);
    private.host_id = Some(place.1.host_id().clone());
    private.pinned_host = private.host_id.clone();
    private.facets.insert(
        vapor_proto::AGY_PROFILE.into(),
        json!({"email":"work@example.org", "version":"1.6.7"}),
    );
    private
        .facets
        .insert(vapor_proto::AGY_DEFAULT.into(), true.into());
    let shared = Place::account("agy:home", kind, AccountReadiness::Ready);
    let order = || Shelf::read(&place.1).model(Family::Neon).unwrap().order;
    {
        let mut ledger = place.1.ledger().write().await;
        ledger.upsert_account(shared);
        ledger.upsert_account(private.clone());
    }
    place.answers(&[
        ("agy:home", "neon", "gemini-4-neon"),
        ("agy:work", "neon", "gemini-4-neon"),
    ]);
    assert_eq!(order(), ["agy:work", "agy:home"]);
    private.readiness = AccountReadiness::SignedOut;
    place.1.ledger().write().await.upsert_account(private);
    assert_eq!(order(), ["agy:home"]);
}

#[tokio::test]
async fn a_used_up_model_says_when_the_first_login_returns() {
    let place = Place::new();
    let now = DaemonState::now_secs();
    let (soon, late) = (now + 3_600, now + 90_000);
    place.week("claude:a", BasisPoints::FULL, late).await;
    place.week("claude:b", BasisPoints::FULL, soon).await;
    place.answers(&[
        ("claude:a", "opus", "claude-opus-5-6"),
        ("claude:b", "opus", "claude-opus-5-6"),
        ("claude:c", "opus", "claude-opus-5-6"),
        ("claude:d", "opus", "claude-opus-5-6"),
    ]);
    let until = |at: Option<Secs>| {
        let room = Room::UsedUp { until: at };
        [format!("Claude: Opus claude-opus-5-6 {room:?}")]
    };
    assert_eq!(place.board(), until(Some(soon)));
    // One more login reached a limit that no meter shows. If Vapor tries it again before the
    // first known reset, nobody knows which one is first.
    for (at, first) in [(soon + 60, Some(soon)), (soon - 60, None)] {
        let paused = AccountReadiness::Limited {
            resets_at_secs: Some(at),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        place.login("claude:d", ProviderKind::Claude, paused).await;
        assert_eq!(place.board(), until(first));
    }
    let no = launch(&place.1, Family::Opus, None).unwrap_err();
    assert_eq!(no, No::new(Refusal::UsedUp, "No login has room for Opus."));

    // One login with room is enough.
    place.week("claude:c", BasisPoints::ZERO, late).await;
    assert_eq!(place.board(), ["Claude: Opus claude-opus-5-6 Ready"]);
    assert_eq!(launch(&place.1, Family::Opus, None), Ok(()));
}

#[tokio::test]
async fn the_last_tenth_is_no_room_while_a_mission_is_active() {
    let place = Place::new();
    let reset = DaemonState::now_secs() + 90_000;
    place.week("claude:a", BasisPoints(9_200), reset).await;
    place.answers(&[("claude:a", "opus", "claude-opus-5-6")]);
    let mut shelf = Shelf::read(&place.1);
    let opus = |shelf: &Shelf| {
        let opus = shelf.model(Family::Opus).unwrap();
        (opus.room, opus.order.len())
    };
    let ready = (Room::Ready, 1);
    assert_eq!(opus(&shelf), ready, "no mission is active");

    shelf.reserve = Some(Vec::new());
    let until = Some(reset - RESERVE_ENDS_SECS);
    assert_eq!(opus(&shelf), (Room::UsedUp { until }, 0));
    // The manager can go on with the other login.
    shelf.reserve = Some(vec![AccountId("codex:b".into())]);
    assert_eq!(opus(&shelf), ready);
}

// [missions.wait]
/// Nobody presses Enter for a worker, so it costs money only where no other login could run its
/// mission.
#[tokio::test]
async fn a_worker_leaves_a_login_billed_per_token_to_the_person() {
    let place = Place::new();
    // Claude Code says that such a login has no limits.
    let paid = "claude:paid";
    place
        .login(paid, ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    let opus = |allowed: &[Family]| {
        let rows = for_worker(&place.1, allowed);
        let mut models = rows.into_iter().flat_map(|row| row.models);
        let opus = models.find(|model| model.family == Family::Opus).unwrap();
        (opus.room, opus.order)
    };
    let on_paid = (Room::Ready, vec![paid.to_owned()]);
    assert_eq!(opus(&[]), on_paid, "it is the only one");

    // The other one is full, and it could do the work later.
    let soon = DaemonState::now_secs() + 90_000;
    let full = BasisPoints::FULL;
    place
        .week_for("codex:plan", ProviderKind::Codex, full, soon)
        .await;
    assert_eq!(opus(&[]), (Room::UsedUp { until: None }, vec![]));
    assert_eq!(opus(&[Family::Opus, Family::Astra]).0, opus(&[]).0);
    // This mission may not use the models of the other client.
    assert_eq!(opus(&[Family::Opus]), on_paid);

    // The person starts what they want.
    assert_eq!(launch(&place.1, Family::Opus, None), Ok(()));

    place.week("claude:plan", full, soon).await;
    let until = Some(soon);
    assert_eq!(opus(&[Family::Opus]), (Room::UsedUp { until }, vec![]));
    place.week("claude:plan", BasisPoints::ZERO, soon).await;
    let on_plan = (Room::Ready, vec!["claude:plan".to_owned()]);
    assert_eq!(opus(&[]), on_plan);

    // No worker runs on a separate login, so that one can't take the work.
    let plan = AccountId("claude:plan".into());
    let separate = vapor_proto::Sharing::Separate;
    place.1.set_sharing(&plan, separate).await.unwrap();
    assert_eq!(opus(&[Family::Opus]), on_paid);
}

// [limit.switch]
/// A start that names no login uses none that is billed per token. So the screen doesn't promise
/// room there, or the pane would open and end at once, after the prompt has left the screen.
#[tokio::test]
async fn a_start_without_a_login_finds_no_room_on_one_billed_per_token() {
    let place = Place::new();
    set_default(&place.1, choice(Family::Opus, Effort::Max, "/src/api"))
        .await
        .unwrap();
    let claude = ProviderKind::Claude;
    place
        .login("claude:paid", claude, AccountReadiness::Ready)
        .await;
    place.answers(&[
        ("claude:paid", "opus", "claude-opus-5-6"),
        ("claude:plan", "opus", "claude-opus-5-6"),
        ("codex:plan", "astra", "gpt-6.3-astra"),
    ]);
    let start = |login| launch(&place.1, Family::Opus, login).map_err(|no| no.0);
    assert_eq!(start(None), Ok(()), "the client has no other login");
    assert!(!starts_by_name(&place, "claude:paid"));
    let out = AccountReadiness::SignedOut;
    place.login("claude:plan", claude, out).await;
    assert_eq!(start(None), Ok(()), "nobody is signed in on the other one");
    assert!(!starts_by_name(&place, "claude:paid"));

    let soon = DaemonState::now_secs() + 90_000;
    let codex = ProviderKind::Codex;
    place.week("claude:plan", BasisPoints::FULL, soon).await;
    place
        .week_for("codex:plan", codex, BasisPoints::ZERO, soon)
        .await;
    assert_eq!(start(Some("claude:paid")), Ok(()), "the person chose it");
    assert!(starts_by_name(&place, "claude:paid"));
    assert!(!starts_by_name(&place, "claude:plan"));
    let astra = board(&place.1).1.instead.map(|instead| instead.choice);
    let astra = astra.map(|choice| choice.target);
    assert_eq!(
        (start(None), astra),
        (Err(Refusal::UsedUp), Some(Target::Model(Family::Astra))),
        "Astra stands in for Opus"
    );
    let why = launch(&place.1, Family::Opus, None).unwrap_err().1;
    let paid = "Only Claude paid has room for Opus, and it can be billed per token. Choose New \
                session on its page under Usage.";
    assert_eq!(why, paid);

    let held = vapor_core::ranking::hold_readiness("travel".into(), None);
    place.login("claude:paid", claude, held).await;
    assert_eq!(start(Some("claude:paid")), Err(Refusal::UsedUp));
    assert!(!starts_by_name(&place, "claude:paid"));
}

/// Whether the login's page offers to start a session there.
fn starts_by_name(place: &Place, id: &str) -> bool {
    let logins = usage::read(&place.1).logins;
    logins.iter().find(|login| login.id == id).unwrap().by_name
}

// [limit.switch] [usage.same-files]
/// A separate login takes no start that names none. So it is no other login for such a start.
#[tokio::test]
async fn a_login_billed_per_token_starts_where_the_only_other_one_is_separate() {
    let place = Place::new();
    let ready = AccountReadiness::Ready;
    place
        .login("claude:paid", ProviderKind::Claude, ready)
        .await;
    let soon = DaemonState::now_secs() + 90_000;
    place.week("claude:work", BasisPoints::FULL, soon).await;
    place.answers(&[
        ("claude:paid", "opus", "claude-opus-5-6"),
        ("claude:work", "opus", "claude-opus-5-6"),
    ]);
    let start = || launch(&place.1, Family::Opus, None).map_err(|no| no.0);
    assert_eq!(start(), Err(Refusal::UsedUp));
    assert!(starts_by_name(&place, "claude:paid"));
    let work = AccountId("claude:work".into());
    let separate = place.1.set_sharing(&work, vapor_proto::Sharing::Separate);
    separate.await.unwrap();
    assert_eq!(start(), Ok(()));
    assert!(!starts_by_name(&place, "claude:paid"));
}

#[tokio::test]
async fn a_signed_out_login_keeps_its_row_and_starts_nothing() {
    let place = Place::new();
    place
        .login(
            "claude:a",
            ProviderKind::Claude,
            AccountReadiness::SignedOut,
        )
        .await;
    place.answers(&[("claude:a", "opus", "claude-opus-5-6")]);
    assert_eq!(place.board(), ["Claude: Opus claude-opus-5-6 NoLogin"]);
    let say = "No signed-in login offers Opus.";
    let no = launch(&place.1, Family::Opus, None).unwrap_err();
    assert_eq!(no, No::new(Refusal::SignedOut, say));
}

#[tokio::test]
async fn a_chosen_login_starts_the_model_itself_or_says_why_not() {
    let place = Place::new();
    let soon = DaemonState::now_secs() + 3_600;
    place.week("claude:full", BasisPoints::FULL, soon).await;
    for (id, readiness) in [
        ("claude:free", AccountReadiness::Ready),
        ("claude:older", AccountReadiness::Ready),
        ("claude:out", AccountReadiness::SignedOut),
    ] {
        place.login(id, ProviderKind::Claude, readiness).await;
    }
    place.answers(&[
        ("claude:free", "opus", "claude-opus-5-6"),
        ("claude:full", "opus", "claude-opus-5-6"),
        ("claude:out", "opus", "claude-opus-5-6"),
        ("claude:older", "sonnet", "claude-sonnet-5-6"),
    ]);
    // Another login has room the whole time, and it never takes the place of the chosen one.
    let on = |id: &str| launch(&place.1, Family::Opus, Some(id));
    assert_eq!(on("claude:free"), Ok(()));
    for (id, why, say) in [
        (
            "claude:full",
            Refusal::UsedUp,
            "Claude full has no room for Opus.",
        ),
        (
            "claude:out",
            Refusal::SignedOut,
            "Claude out is signed out.",
        ),
        (
            "claude:older",
            Refusal::SignedOut,
            "Claude older doesn't offer Opus.",
        ),
        ("claude:gone", Refusal::Gone, "That login is gone."),
    ] {
        assert_eq!(on(id), Err(No::new(why, say)));
    }
    let other_client = launch(&place.1, Family::Astra, Some("claude:free"));
    assert_eq!(other_client.unwrap_err().0, Refusal::Gone);
}

#[tokio::test]
async fn opencode_has_a_row_once_the_person_set_it_up() {
    let place = Place::new();
    place
        .login("claude:a", ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    assert_eq!(read(&place.1).len(), 1);
    place.write(
        ".local/share/vapor-opencode/allowance.json",
        &json!({"connection": {"kind": "test"}}),
    );
    let rows = read(&place.1);
    assert_eq!(rows[1].client, Client::OpenCode);
    assert!(launch(&place.1, Family::DeepSeek, None).is_err());
    let families: Vec<_> = rows[1].models.iter().map(|m| m.family).collect();
    assert_eq!(
        families,
        [
            Family::Mistral,
            Family::Kimi,
            Family::Glm,
            Family::OpenRouter
        ]
    );
    assert!(rows[1].models.iter().all(|m| {
        m.room == Room::Ready && (m.family == Family::OpenRouter || m.release.is_some())
    }));
}

// [prompt.default]
#[test]
fn local_is_the_default_when_it_is_the_only_model() {
    let place = Place::new();
    for path in [
        ".local/share/vapor-opencode/managed/ollama",
        ".ollama/models/manifests/one",
    ] {
        std::fs::create_dir_all(place.0.path().join(path)).unwrap();
    }
    let default = choices(&place.1).default;
    assert_eq!(default.target, Target::Model(Family::Local));
    assert_eq!(default.effort, None);
    launch(&place.1, Family::Local, None).unwrap();
}

// [prompt.default]
#[tokio::test]
async fn best_uses_persistent_only_where_codex_offers_it() {
    let place = Place::new();
    place
        .login("codex:a", ProviderKind::Codex, AccountReadiness::Ready)
        .await;
    let levels = |efforts: &[&str]| {
        place.write(
            ".cache/vapor/models.json",
            &json!({
                "codex:a": {"folder": "", "program": "", "asked": 1, "read": 1,
                    "offers": [{"login": "codex:a", "family": "astra",
                        "release": "gpt-6.3-astra", "efforts": efforts}]}
            }),
        );
    };
    let state = &place.1;
    let expect = |level| {
        let start = choices(state).default;
        assert_eq!(start.effort, Some(level));
        assert_eq!(usual(state, Family::Astra), Some(level));
        let settings = crate::settings::read(state).quality.unwrap();
        assert_eq!(
            settings.means(settings.value),
            format!("Astra at {}", level.name())
        );
        let offer = Lists::read(place.0.path())
            .offer(&AccountId("codex:a".into()), Family::Astra)
            .unwrap();
        let args = offer.args(&wish(&start).unwrap());
        assert_eq!(
            args[3],
            format!("model_reasoning_effort=\"{}\"", level.name())
        );
    };
    levels(&["medium", "max", "ultra", "persistent"]);
    expect(Effort::Persistent);
    levels(&["medium", "xhigh", "max", "ultra"]);
    expect(Effort::Max);
    levels(&["medium", "high"]);
    expect(Effort::High);
    levels(&["medium", "max", "persistent"]);
    place.write(
        ".config/vapor/settings.json",
        &json!({"model-quality": "balanced"}),
    );
    expect(Effort::Medium);
}

// [prompt.default]
#[tokio::test]
async fn the_default_follows_the_logins_until_the_person_sets_one() {
    let place = Place::new();
    let default = |state: &DaemonState| choices(state).default;
    assert_eq!(default(&place.1).target, Target::Model(Family::Astra));
    place
        .login("codex:a", ProviderKind::Codex, AccountReadiness::Ready)
        .await;
    assert_eq!(default(&place.1).target, Target::Model(Family::Astra));
    assert_eq!(default(&place.1).effort, Some(Effort::Persistent));

    let astra = choice(Family::Astra, Effort::Max, "/src/api");
    assert_eq!(
        set_default(&place.1, astra.clone()).await,
        Ok(HomeReply::Done)
    );
    place
        .login("claude:a", ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    // The daemon started again.
    let again = Place::daemon(&place.0);
    let want = Choice {
        folder: None,
        ..astra
    };
    assert_eq!(default(&again), want);
}

// [limit.other-client] [prompt.start]
#[tokio::test]
async fn paid_fallback_needs_consent_a_limit_and_three_exhausted_subscriptions() {
    use vapor_proto::home::DefaultEdit;
    use vapor_providers::opencode::wallet::Wallet;
    let place = Place::new();
    let state = &place.1;
    let root = place.0.path().join(".local/share/vapor-opencode");
    vapor_os::private_file::create_dir(&root, true).unwrap();
    let wallet = Wallet::inspect(&root).unwrap();
    wallet
        .update(|l| {
            l.connection = Some("ab".repeat(16));
            Ok(())
        })
        .unwrap();
    let until = DaemonState::now_secs() + 86_400;
    for (id, provider) in [
        ("claude:a", ProviderKind::Claude),
        ("codex:b", ProviderKind::Codex),
        ("agy:c", ProviderKind::Antigravity),
    ] {
        place.week_for(id, provider, BasisPoints::FULL, until).await;
    }
    let choices = || board(state).1;
    let off = choices();
    assert_eq!(off.instead, None);
    assert!(paid_stand_in(state).is_err());
    let seen = off.paid_fallback.unwrap();
    assert_eq!(seen.weekly, None);
    assert!(!seen.enabled);
    personal::change_default(
        state,
        off.personal.revision,
        DefaultEdit::PaidFallback {
            seen,
            enabled: true,
        },
    )
    .await
    .unwrap();
    let on = choices();
    assert_eq!(on.paid_fallback.unwrap().weekly.as_deref(), Some("$10.00"));
    let offer = on.instead.unwrap();
    assert_eq!(offer.choice.target, Target::Model(Family::Mistral));
    assert_eq!(offer.choice.login, None);
    assert!(paid_stand_in(state).is_ok());
    place.week("claude:a", BasisPoints(1000), until).await;
    assert!(paid_stand_in(state).is_err());
    place.week("claude:a", BasisPoints::FULL, until).await;
    wallet
        .update(|l| {
            l.set_limit(None);
            Ok(())
        })
        .unwrap();
    assert_eq!(choices().instead, None);
    assert!(paid_stand_in(state).is_err());
}

// [prompt.default] The client list may arrive in a different order from the
// subscriptions the person wants to use.
#[tokio::test]
async fn an_empty_profile_uses_astra_and_a_saved_order_can_prefer_another_subscription() {
    let place = Place::new();
    let until = DaemonState::now_secs() + 86_400;
    for (id, client) in [
        ("claude:a", ProviderKind::Claude),
        ("codex:b", ProviderKind::Codex),
        ("agy:c", ProviderKind::Antigravity),
    ] {
        place.week_for(id, client, BasisPoints(2000), until).await;
    }
    place.answers(&[
        ("claude:a", "opus", "claude-opus-5-6"),
        ("codex:b", "astra", "gpt-6.3-astra"),
        ("agy:c", "neon", "gemini-4-neon"),
    ]);
    let choices = || board(&place.1).1;
    assert_eq!(choices().default.target, Target::Model(Family::Astra));
    let file = place.0.path().join(".config/vapor/config.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "[defaults]\norder = ['claude', 'agy', 'codex']\n").unwrap();
    assert_eq!(choices().personal.error, None);
    assert_eq!(choices().default.target, Target::Model(Family::Opus));
    place.week("claude:a", BasisPoints(10_000), until).await;
    let next = choices().instead.unwrap().choice;
    assert_eq!(next.target, Target::Model(Family::Neon));
    assert_eq!(next.login.as_deref(), Some("agy:c"));
    place
        .week_for(
            "agy:c",
            ProviderKind::Antigravity,
            BasisPoints(10_000),
            until,
        )
        .await;
    assert_eq!(
        choices().instead.unwrap().choice.target,
        Target::Model(Family::Astra)
    );
}

// [prompt.default] Settings can replace one starting client with an order
// without changing per-client choices or accepting a stale edit.
#[tokio::test]
async fn the_order_accepts_each_settings_change_once_and_preserves_the_model() {
    use vapor_proto::home::{DefaultEdit, SubscriptionOrder};
    let place = Place::new();
    let file = place.0.path().join(".config/vapor/config.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "[defaults]\nhome = 'claude'\ncodex = 'sol'\n").unwrap();
    let before = board(&place.1).1.personal;
    assert_eq!(before.subscription_order().clients()[0], Client::Claude);
    let save = |order| {
        personal::change_default(
            &place.1,
            before.revision.clone(),
            DefaultEdit::Order { order },
        )
    };
    let order = SubscriptionOrder::default().prefer(ProviderKind::Grok);
    save(order).await.unwrap();
    assert!(save(SubscriptionOrder::default()).await.is_err());
    let loaded = board(&Place::daemon(&place.0)).1.personal;
    assert_eq!(loaded.order, Some(order));
    assert_eq!(loaded.home, None);
    assert_eq!(loaded.models, [Family::Sol]);
}

// [prompt.default] One Claude start doesn't change a saved choice.
#[tokio::test]
async fn home_starts_with_astra_after_one_claude_session_and_a_restart() {
    let place = Place::new();
    for (id, client) in [
        ("claude:a", ProviderKind::Claude),
        ("codex:b", ProviderKind::Codex),
    ] {
        place.login(id, client, AccountReadiness::Ready).await;
    }
    place.answers(&[
        ("claude:a", "opus", "claude-opus-5-6"),
        ("codex:b", "astra", "gpt-6.3-astra"),
    ]);
    let config = place.0.path().join(".config/vapor/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let home = |state| board(state).1.default.target;
    std::fs::write(&config, "[defaults]\nhome = 'claude'\ncodex = 'astra'\n").unwrap();
    assert_eq!(home(&place.1), Target::Model(Family::Opus));
    std::fs::write(&config, "[defaults]\nhome = 'codex'\ncodex = 'astra'\n").unwrap();
    assert_eq!(home(&place.1), Target::Model(Family::Astra));
    started(&place.1, &choice(Family::Opus, Effort::Max, "/src/api"));
    assert_eq!(home(&place.1), Target::Model(Family::Astra));
    let again = DaemonState::load_or_new(
        Default::default(),
        Some(place.0.path().join("state/pool.json")),
        None,
    )
    .unwrap()
    .with_home_dir(place.0.path().into());
    assert_eq!(home(&again), Target::Model(Family::Astra));
}

// [prompt.default] The person's Codex login is gone, and Claude Code remains.
#[tokio::test]
async fn a_saved_default_without_its_login_never_becomes_fable() {
    let place = Place::new();
    place
        .login("claude:a", ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    let astra = choice(Family::Astra, Effort::Max, "/src/api");
    set_default(&place.1, astra).await.unwrap();
    let target = choices(&place.1).default.target;
    let best = [Family::Astra, Family::Opus].map(Target::Model);
    assert!(best.contains(&target), "{target:?}");
}

// [prompt.default]
#[tokio::test]
async fn another_model_stands_in_while_the_default_has_no_room() {
    let place = Place::new();
    let state = &place.1;
    set_default(state, choice(Family::Opus, Effort::Max, "/src/api"))
        .await
        .unwrap();
    let now = DaemonState::now_secs();
    let (soon, late) = (now + 3 * 3_600, now + 90 * 3_600);
    let clock = |at| clock(at, now, vapor_os::terminal::utc_offset(at).unwrap_or(0));
    let half = BasisPoints(5_000);
    place.answers(&[
        ("claude:a", "fable", "claude-fable-5-2"),
        ("claude:a", "opus", "claude-opus-5-6"),
        ("codex:late", "astra", "gpt-6.3-astra"),
        ("codex:soon", "astra", "gpt-6.3-astra"),
        ("codex:paid", "astra", "gpt-6.3-astra"),
    ]);
    // What stands in, the login that would take it, and why.
    let instead = || {
        let Instead { choice, why } = board(state).1.instead?;
        assert_eq!((choice.effort, &choice.folder), (Some(Effort::Max), &None));
        let Target::Model(family) = choice.target else {
            panic!("{choice:?}")
        };
        Some((family.name(), choice.login.unwrap(), why))
    };
    let some = |model, login: &str, why: String| Some((model, login.to_owned(), why));
    let codex = ProviderKind::Codex;
    place.week("claude:a", half, late).await;
    place.week_for("codex:late", codex, half, late).await;
    place.week_for("codex:soon", codex, half, soon).await;
    assert_eq!(instead(), None, "the default has room");

    // The next client's first model, on the login whose limit resets first.
    place.week("claude:a", BasisPoints::FULL, late).await;
    let full = format!("Claude is full until {}", clock(late));
    let astra = some("Astra", "codex:soon", full);
    assert_eq!(instead(), astra);
    let on = |setting: &str, on: bool| {
        let file = ".config/vapor/settings.json";
        place.write(file, &json!({ setting: on }));
    };
    on("switch-logins", false);
    assert_eq!(instead(), None);
    on("switch-logins", true);
    state.usage_notes().keep_same_client(true);
    assert_eq!(instead(), None);
    state.usage_notes().keep_same_client(false);
    assert_eq!(instead(), astra);
    let out = AccountReadiness::SignedOut;
    place.login("claude:a", ProviderKind::Claude, out).await;
    let why = "Claude is signed out".to_owned();
    assert_eq!(instead(), some("Astra", "codex:soon", why));

    // Fable has a week of its own beside the one of all models.
    let fable = choice(Family::Fable, Effort::Max, "/src/api");
    set_default(state, fable).await.unwrap();
    let mut login = Place::account("claude:a", ProviderKind::Claude, AccountReadiness::Ready);
    let week = |used| QuotaWindow {
        used,
        resets_at_secs: Some(late),
        window_secs: 604_800,
    };
    login.usage = Some(UsageSnapshot {
        observed_at_secs: now,
        weekly: Some(week(half)),
        groups: vec![vapor_proto::QuotaGroup {
            name: "fable".into(),
            models: vec!["fable".into()],
            five_hour: None,
            weekly: Some(week(BasisPoints::FULL)),
        }],
        ..Default::default()
    });
    state.upsert_account(login).await.unwrap();
    state.usage_notes().keep_same_client(true);
    let why = format!("Fable is full until {}", clock(late));
    assert_eq!(instead(), some("Opus", "claude:a", why));
    state.usage_notes().keep_same_client(false);
    place.week("claude:a", BasisPoints::FULL, late).await;
    assert_eq!(instead(), astra);

    // Every token costs money there, and nobody chose it.
    place
        .login("codex:paid", codex, AccountReadiness::Ready)
        .await;
    for id in ["codex:late", "codex:soon"] {
        place.week_for(id, codex, BasisPoints::FULL, late).await;
    }
    assert_eq!(instead(), None);
}

// [prompt.default] [usage.same-files]
#[tokio::test]
async fn a_separate_login_never_stands_in_for_the_default() {
    let place = Place::new();
    let state = &place.1;
    set_default(state, choice(Family::Opus, Effort::Max, "/src/api"))
        .await
        .unwrap();
    let now = DaemonState::now_secs();
    place.answers(&[
        ("claude:a", "opus", "claude-opus-5-6"),
        ("codex:home", "astra", "gpt-6.3-astra"),
        ("codex:work", "astra", "gpt-6.3-astra"),
    ]);
    let late = now + 90 * 3_600;
    place.week("claude:a", BasisPoints::FULL, late).await;
    let (codex, half) = (ProviderKind::Codex, BasisPoints(5_000));
    place.week_for("codex:home", codex, half, late).await;
    place
        .week_for("codex:work", codex, half, now + 3 * 3_600)
        .await;
    let takes_it = || board(state).1.instead?.choice.login;
    assert_eq!(takes_it().as_deref(), Some("codex:work"));
    // Nobody chose Codex, so it doesn't matter that it has no other login in the end.
    for (id, next) in [("codex:work", Some("codex:home")), ("codex:home", None)] {
        let id = AccountId(id.into());
        let separate = vapor_proto::Sharing::Separate;
        state.set_sharing(&id, separate).await.unwrap();
        assert_eq!(takes_it().as_deref(), next);
    }
}

// [prompt.default]
#[tokio::test]
async fn fable_requires_an_explicit_choice_even_when_it_is_the_only_offer() {
    let place = Place::new();
    place
        .login("claude:a", ProviderKind::Claude, AccountReadiness::Ready)
        .await;
    let fable = ("claude:a", "fable", "claude-fable-5-5");
    let opus = ("claude:a", "opus", "claude-opus-5-6");
    let default = || choices(&place.1).default.target;
    place.answers(&[fable, opus]);
    assert_eq!(default(), Target::Model(Family::Opus));
    place.answers(&[fable]);
    assert_ne!(default(), Target::Model(Family::Fable));
    let reply = change_default(
        &place.1,
        String::new(),
        vapor_proto::home::DefaultEdit::Model {
            client: Client::Claude,
            model: Some(Family::Fable),
            effort: None,
            ultra: false,
            previous: None,
        },
    )
    .await;
    assert_eq!(reply, Ok(HomeReply::Done));
    assert_eq!(default(), Target::Model(Family::Fable));
}

#[tokio::test]
async fn a_start_is_the_first_recent_choice_and_folder_after_a_restart() {
    let place = Place::new();
    let mut old = task("old");
    old.cwd = "/src/old".into();
    old.host_id = Some(place.1.host_id().clone());
    (old.state, old.origin) = (TaskState::Launching, TaskOrigin::Dispatch);
    place.1.add_session(old).await.unwrap();
    assert_eq!(last_folder(&place.1), "/src/old");

    let sol = choice(Family::Sol, Effort::Xhigh, "/src/api");
    started(&place.1, &sol);
    started(&place.1, &choice(Family::Opus, Effort::High, "/src/site"));
    let again = Place::daemon(&place.0);
    again.reload_tasks();
    let again = choices(&again);
    let recent: Vec<_> = again.recent.iter().map(|c| c.target).collect();
    let want = [Target::Model(Family::Opus), Target::Model(Family::Sol)];
    assert_eq!(recent, want);
    assert_eq!(again.folders, ["/src/site", "/src/api", "/src/old"]);
}

#[tokio::test(start_paused = true)]
async fn the_screen_hears_in_which_folder_vapor_was_typed_also_without_rex() {
    let place = Place::new();
    started(&place.1, &choice(Family::Opus, Effort::High, "/src/api"));
    let mut changes = place.1.home_signal().subscribe();
    let typed = |folder: Option<&str>| HomeRequest::Show {
        from: None,
        folder: folder.map(str::to_owned),
        front: false,
    };
    // Rex isn't there, and the screen in another terminal takes the folder all the same.
    let reply = carry_out(&place.1, typed(Some("/src/site"))).await;
    assert!(matches!(reply, HomeReply::Refused { .. }), "{reply:?}");
    assert!(changes.has_changed().unwrap());
    let now = choices(&place.1);
    assert_eq!(now.typed.as_ref().unwrap().folder, "/src/site");
    // Nothing was started there, so the last folder is the same.
    assert_eq!(now.folders, ["/src/api"]);

    // Rex's own key brings the screen forward and names no folder.
    changes.mark_unchanged();
    carry_out(&place.1, typed(None)).await;
    assert!(!changes.has_changed().unwrap());
    assert_eq!(choices(&place.1).typed, now.typed);
}

// [prompt.names]
#[tokio::test(start_paused = true)]
async fn a_prompt_for_a_mission_becomes_its_brief() {
    let place = Place::new();
    let folder = place.0.path().to_string_lossy();
    let prompt = "Keep the tests green.\nAsk before a release.";
    let start = HomeRequest::Start {
        from: None,
        key: "one".into(),
        prompt: prompt.into(),
        choice: Choice {
            openrouter_model: None,
            target: Target::Mission,
            effort: None,
            ultra: false,
            folder: Some(folder.clone().into()),
            login: None,
        },
        instead_of: None,
    };
    let reply = carry_out(&place.1, start).await;
    let missions = place.1.vapor_store().unwrap().mission_records().unwrap();
    let [mission] = &missions[..] else {
        panic!("{reply:?} left {} missions", missions.len());
    };
    assert_eq!((&*mission.brief, &*mission.folder), (prompt, &*folder));
    let id = mission.id.clone();
    assert_eq!(reply, HomeReply::Started { id });
}

#[tokio::test]
async fn a_new_person_starts_in_their_own_folder() {
    let place = Place::new();
    assert_eq!(last_folder(&place.1), place.0.path().to_string_lossy());
}

#[tokio::test]
async fn a_damaged_file_costs_the_choices_and_nothing_else() {
    let place = Place::new();
    started(&place.1, &choice(Family::Sol, Effort::Xhigh, "/src/api"));
    std::fs::write(file(&place.1).unwrap(), "{\"chosen\": tr").unwrap();
    assert!(choices(&place.1).recent.is_empty());
    let config = place.0.path().join(".config/vapor/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let prefs = "[defaults]\ncodex = 'sol'\n";
    std::fs::write(&config, prefs).unwrap();
    started(&place.1, &choice(Family::Opus, Effort::High, "/src/api"));
    let again = choices(&place.1);
    assert_eq!(again.recent.len(), 1);
    assert_eq!(again.models, [Family::Sol]);
    assert_eq!(std::fs::read_to_string(config).unwrap(), prefs);
}

#[tokio::test]
async fn choosing_a_local_model_refreshes_the_opencode_watch_immediately() {
    use vapor_proto::settings::LocalChoice;

    let place = Place::new();
    let watch = OpenCodeWatch::start(place.1.effective_home_dir());
    watch.refresh(&place.1, opencode_offers).await;
    assert!(read(&place.1).is_empty());

    let reply = carry_out(
        &place.1,
        HomeRequest::Set {
            to: BTreeMap::new(),
            quality: None,
            local_model: Some(LocalChoice::Use("muse-glimmer-1.5:30b".into())),
            confirm: false,
        },
    )
    .await;
    assert_eq!(reply, HomeReply::Done);
    let rows = read(&place.1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client, Client::OpenCode);
    assert_eq!(rows[0].models.len(), 1);
    let local = &rows[0].models[0];
    assert_eq!(local.family, Family::Local);
    assert_eq!(local.release.as_deref(), Some("muse-glimmer-1.5:30b"));
    assert_eq!(local.name(), "Muse Glimmer 1.5:30b");

    let cleared = carry_out(
        &place.1,
        HomeRequest::Set {
            to: BTreeMap::new(),
            quality: None,
            local_model: Some(LocalChoice::Clear),
            confirm: false,
        },
    )
    .await;
    assert_eq!(cleared, HomeReply::Done);
    assert!(read(&place.1).is_empty());
    drop(watch);
}

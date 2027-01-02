// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reserve] Real manager, task and mission records, with a fake
//! subscription meter, clients, panels and clock.

use super::*;
use vapor_core::missions::scaling::{Windows, capacity, supports};
use vapor_proto::home::{Cost, LoginState, Outlook, Usage};
use vapor_providers::claude_usage::SummaryWindows;

const LOGIN: &str = "claude:a";
const HOUR: u64 = 3600;

fn meter(now: u64) -> UsageSnapshot {
    let window = |hours, used| QuotaWindow {
        used: BasisPoints(used),
        resets_at_secs: Some(now + hours * HOUR),
        window_secs: hours * HOUR,
    };
    UsageSnapshot {
        observed_at_secs: now,
        five_hour: Some(window(5, 1500)),
        weekly: Some(QuotaWindow {
            resets_at_secs: Some(now + DAY),
            ..window(7 * 24, 2000)
        }),
        ..Default::default()
    }
}

fn spare(client: Client, now: u64) -> Usage {
    let out = Outlook::Spare {
        percent: 50,
        expires: now + DAY,
        several: false,
    };
    let mut usage: Usage = serde_json::from_value(json!({
        "outlook":out, "clients":[{"client":client,"outlook":out,"left":80}],
        "logins":[{"id":LOGIN,"client":client,"name":"a","state":LoginState::Ready,
            "windows":[],"speed":2,"usual_speed":4,"sessions":0,"read":now}]
    }))
    .unwrap();
    usage.logins[0].expiring = Some(vapor_proto::home::Expiring {
        reset: now + DAY,
        weekly_bps: 8000,
        short_ratio: Some(390),
        short_spend: 0,
    });
    usage
}

fn allowed(bed: &Bed) -> (Usage, AccountRecord) {
    let mut account = bed
        .stand
        .logins()
        .into_iter()
        .find(|a| a.id.0 == LOGIN)
        .unwrap();
    account.usage = Some(meter(bed.now()));
    (spare(Client::Claude, bed.now()), account)
}

// [missions.reserve] The projection can change ahead of the weekly reading,
// and the weekly reading can change before either projection.
#[test]
fn starts_follow_the_smaller_forecast_and_the_remaining_subscription() {
    let bed = Bed::new();
    let now = bed.now();
    let (mut u, mut a) = allowed(&bed);
    let pace = |u: &Usage, a: &AccountRecord| {
        capacity(u, a, Family::Opus, Windows::SessionAndWeek, now)
            .map(|c| (c.spacing, c.simultaneous))
    };
    for (speed, expected) in [
        (0, Some((450, 8))),
        (18, Some((720, 5))),
        (22, Some((1200, 3))),
        (25, Some((1800, 2))),
        (27, Some((3600, 1))),
        (28, Some((3600, 1))),
        (29, None),
        (u32::MAX, None),
    ] {
        u.logins[0].speed = Some(speed);
        assert_eq!(pace(&u, &a), expected, "speed {speed}");
    }
    u.logins[0].speed = Some(0);
    u.logins[0].usual_speed = Some(30);
    assert_eq!(pace(&u, &a), None);
    u.logins[0].usual_speed = Some(0);
    for (used, expected) in [
        (2000, Some((450, 8))),
        (7800, Some((600, 6))),
        (8500, Some((1800, 2))),
        (8800, None),
        (10_000, None),
    ] {
        a.usage.as_mut().unwrap().weekly.as_mut().unwrap().used = BasisPoints(used);
        assert_eq!(pace(&u, &a), expected, "weekly spend {used}");
    }
    let (mut u, a) = allowed(&bed);
    for out in [
        Outlook::OnPace { resets: now + DAY },
        Outlook::NotRead,
        Outlook::NotSetUp,
        Outlook::NoneUsable,
        Outlook::Stale { read: now - 600 },
        Outlook::TooSoon { left: 98 },
        Outlook::Empty {
            resets: Some(now + DAY),
            to_claim: 2,
        },
        Outlook::Depleted {
            at: now + HOUR,
            resets: Some(now + DAY),
            to_claim: 1,
        },
        Outlook::Spare {
            percent: 0,
            expires: now + DAY,
            several: true,
        },
        Outlook::Spare {
            percent: 90,
            expires: now,
            several: false,
        },
    ] {
        let good = u.outlook;
        u.outlook = out;
        assert_eq!(pace(&u, &a), None, "pool {out:?}");
        u.outlook = good;
        u.clients[0].outlook = out;
        assert_eq!(pace(&u, &a), None, "client {out:?}");
        u.clients[0].outlook = good;
    }
}

// [missions.reserve] Neither a shared client's forecast nor a fallback
// model can stand in for missing or contradictory account data.
#[test]
fn every_client_needs_its_own_included_pool_and_current_meter() {
    let bed = Bed::new();
    let now = bed.now();
    for model in Family::ALL {
        let client = model.client();
        let allowed_model = match client {
            Client::OpenCode => false,
            Client::Antigravity => matches!(model, Family::Neon | Family::Carbon | Family::Helium),
            _ => true,
        };
        assert_eq!(supports(model), allowed_model);
        let mut a = allowed(&bed).1;
        a.provider = client.provider().unwrap_or(ProviderKind::Claude);
        let u = spare(client, now);
        assert_eq!(
            capacity(&u, &a, model, Windows::SessionAndWeek, now).is_some(),
            allowed_model,
            "{model:?}"
        );
        if !allowed_model {
            continue;
        }
        for problem in 0..30 {
            let (mut a, mut u) = (a.clone(), u.clone());
            let login = &mut u.logins[0];
            let data = a.usage.as_mut().unwrap();
            let week = data.weekly.as_mut().unwrap();
            let hours = data.five_hour.as_mut().unwrap();
            match problem {
                0 => a.readiness = AccountReadiness::SignedOut,
                1 => a.id.0.push('x'),
                2 => login.state = LoginState::Kept,
                3 => login.trouble = Some("Not available.".into()),
                4 => login.by_name = true,
                5 => login.speed = None,
                6 => login.read = None,
                7 => login.sign_in_expires = Some(now + 60),
                8 => week.window_secs = 30 * DAY,
                9 => week.resets_at_secs = None,
                10 => week.resets_at_secs = Some(now + 2 * DAY),
                11 => hours.used = BasisPoints(8000),
                12 => hours.resets_at_secs = Some(now),
                13 => hours.window_secs = DAY,
                14 => data.five_hour = None,
                15 => data.weekly = None,
                16 => a.usage = None,
                17 | 18 => {
                    data.observed_at_secs = if problem == 17 { now + 1 } else { now - 600 };
                    login.read = Some(data.observed_at_secs);
                }
                19 => u.clients[0].left = Some(2),
                20 => u.clients.clear(),
                21 | 22 => {
                    let mut w: vapor_proto::home::Window = serde_json::from_value(json!({
                        "name":"One model", "left":15, "resets":now+HOUR, "only":model
                    }))
                    .unwrap();
                    if problem == 22 {
                        w.only = None;
                        w.families.push(model);
                    }
                    login.windows.push(w);
                }
                23 => login.expiring = None,
                24 => login.expiring.as_mut().unwrap().weekly_bps = 1100,
                25 => login.expiring.as_mut().unwrap().short_spend = 7000,
                26 => login.expiring.as_mut().unwrap().short_ratio = None,
                27 => login.expiring.as_mut().unwrap().short_ratio = Some(0),
                28 => login.expiring.as_mut().unwrap().short_ratio = Some(10_001),
                _ => {
                    a.provider = if a.provider == ProviderKind::Claude {
                        ProviderKind::Codex
                    } else {
                        ProviderKind::Claude
                    };
                }
            }
            assert_eq!(
                capacity(&u, &a, model, Windows::SessionAndWeek, now),
                None,
                "{model:?} {problem}"
            );
        }
    }
}

// [missions.reserve] A large shared balance cannot override a model's
// own short limit, even if the compact display omits it.
#[test]
fn a_named_model_uses_the_tighter_window_even_when_the_display_omits_it() {
    let bed = Bed::new();
    let now = bed.now();
    let (u, mut a) = allowed(&bed);
    let space = |a: &AccountRecord| {
        capacity(&u, a, Family::Opus, Windows::SessionAndWeek, now).map(|c| c.simultaneous)
    };
    assert_eq!(space(&a), Some(8));
    let mut group = vapor_proto::QuotaGroup {
        name: "oPuS".into(),
        models: Vec::new(),
        five_hour: meter(now).five_hour,
        weekly: meter(now).weekly,
    };
    let mut with = |g: &vapor_proto::QuotaGroup| {
        a.usage.as_mut().unwrap().groups = vec![g.clone()];
        space(&a)
    };
    assert_eq!(with(&group), Some(8));
    group.five_hour.as_mut().unwrap().used = BasisPoints(5_001);
    assert_eq!(with(&group), Some(3));
    group.five_hour.as_mut().unwrap().used = BasisPoints(7_200);
    assert_eq!(with(&group), Some(1));
    group.five_hour.as_mut().unwrap().used = BasisPoints(7_999);
    assert_eq!(with(&group), None);
    group.five_hour.as_mut().unwrap().used = BasisPoints(8_000);
    assert_eq!(with(&group), None);
    group.name = "Other".into();
    assert_eq!(with(&group), Some(8));
    group.models.push("Opus".into());
    assert_eq!(with(&group), None);
    group.five_hour = None;
    group.weekly.as_mut().unwrap().used = BasisPoints(8_800);
    assert_eq!(with(&group), None);
    group.weekly.as_mut().unwrap().used = BasisPoints(1_000);
    group.weekly.as_mut().unwrap().resets_at_secs = None;
    assert_eq!(with(&group), None);
}

fn available(bed: &Bed) {
    let now = bed.now();
    let mut row = ready(Family::Opus, Effort::High);
    row.models[0].order = vec![LOGIN.into()];
    row.models[0].efforts = Effort::ALL.to_vec();
    let mut w = bed.stand.world();
    w.models = vec![row];
    w.meter = Some(meter(now));
    w.spare = Some(spare(Client::Claude, now));
    drop(w);
    for account in bed.stand.logins() {
        bed.stand.state.usage_notes().note_mission_meter(
            &account,
            true,
            Some(SummaryWindows::SessionAndWeek),
        );
    }
}

fn waiting() -> (Bed, String) {
    let bed = Bed::new();
    let id = bed.start("Local checks");
    let act = json!([{
        "do":"scale", "by":"earlier", "client":"claude", "model":"opus",
        "effort":null, "brief":"Compare one more local example and report."
    }]);
    bed.clients([says(
        "The scheduled check remains in place.",
        bed.now() + DAY,
        act,
    )]);
    bed.wait(120);
    let (m, manager) = bed.mission(&id);
    assert_eq!(manager.trouble.failed, 0);
    assert!(manager.workers.is_empty());
    assert_eq!(m.check_at, Some(T0 + DAY));
    assert!(bed.panes().is_empty());
    (bed, id)
}

fn reserve(bed: &Bed, id: &str) -> Task {
    available(bed);
    assert!(bed.desk.look(bed.clock()).unwrap().is_empty());
    assert!(bed.mission(id).1.extra_opening());
    assert!(bed.panes().is_empty());
    bed.desk
        .look(bed.clock())
        .unwrap()
        .into_iter()
        .find(|t| {
            matches!(
                t,
                Task::Do {
                    what: Do::Open { .. },
                    ..
                }
            )
        })
        .expect("one optional start")
}

// [missions.reserve]
#[test]
fn admitting_a_pass_survives_restart_and_keeps_the_login_schedule_and_prompt() {
    let (mut bed, id) = waiting();
    let task = reserve(&bed, &id);
    let expected = task.key();
    let reservation = bed.mission(&id);
    bed.restart();
    available(&bed);
    bed.run();
    assert_eq!(bed.panes().as_slice(), std::slice::from_ref(&expected));
    let opened = bed.mission(&id);
    assert_eq!(opened.0.check_at, reservation.0.check_at);
    assert_eq!(opened.0.run_at, reservation.0.run_at);
    assert_eq!(opened.0.max_workers, reservation.0.max_workers);
    let worker = bed.worker(&id);
    assert_eq!(worker.model, Family::Opus);
    assert_eq!(worker.session.as_ref(), Some(&expected));
    let record = bed.stand.state.get_task(&expected).unwrap();
    assert_eq!(record.facets[FIRST_LOGIN], LOGIN);
    let w = bed.stand.world();
    let prompt = &w.said.iter().find(|(key, _)| key == &expected).unwrap().1;
    assert!(
        prompt.contains("one optional pass") && prompt.contains("Compare one more local example")
    );
    assert!(prompt.contains("Do not make external reads or writes"));
    drop(w);
    let mut a = bed.stand.logins().remove(0);
    let u = spare(Client::Claude, bed.now());
    let space = capacity(&u, &a, Family::Opus, Windows::SessionAndWeek, bed.now()).unwrap();
    let pass = crate::missions::Spare {
        priced_peers: Vec::new(),
        login: a.id.clone(),
        family: Family::Opus,
        reset: space.expires,
        spacing: space.spacing,
        required: space.required(),
        cost: space.cost,
        until: bed.now() + 120,
        brief_revision: opened.0.brief_revision,
    };
    assert!(pass.fits(&a, &u, Windows::SessionAndWeek, bed.now()));
    assert!(!pass.fits(&a, &u, Windows::SessionAndWeek, pass.until));
    let mut other = a.clone();
    other.id.0.push('x');
    assert!(!pass.fits(&other, &u, Windows::SessionAndWeek, bed.now()));
    a.usage = None;
    assert!(!pass.fits(&a, &u, Windows::SessionAndWeek, bed.now()));
    bed.stand.world().spare = None;
    bed.wait(60);
    assert_eq!(bed.panes(), [expected]);
    assert_eq!(bed.worker(&id).stage, Stage::Open);
}

// [missions.reserve] Simulate a race after the reservation and before
// asking Rex. A missed start can never turn into a regular queued retry.
#[test]
fn new_demand_or_a_refusal_cancels_the_offer_and_nothing_else() {
    for change in 0..16 {
        let (mut bed, id) = waiting();
        let task = reserve(&bed, &id);
        let account = bed.stand.logins().remove(0);
        let mut w = bed.stand.world();
        let on_pace = Outlook::OnPace {
            resets: bed.now() + DAY,
        };
        match change {
            0 => w.spare = None,
            1 => w.spare.as_mut().unwrap().outlook = on_pace,
            2 => w.spare.as_mut().unwrap().clients[0].outlook = on_pace,
            3 => w.spare.as_mut().unwrap().logins[0].speed = Some(21),
            4 => w.models[0].models[0].cost = Some(Cost::PerRequest),
            5 => w.models[0].models[0].order = vec!["claude:b".into()],
            6 => w.models[0].models[0].family = Family::Sonnet,
            7 => w.models[0].models[0].efforts.clear(),
            8 => w.used_up = true,
            9 => w.meter = None,
            10 => *lock(&bed.stand.now) += 121,
            11 => bed
                .stand
                .state
                .usage_notes()
                .note_mission_meter(&account, false, None),
            12 => w.meter.as_mut().unwrap().weekly.as_mut().unwrap().used = BasisPoints(2001),
            13 => bed.stand.state.mission_memory().set_extra_slots(0),
            14 => w.spare.as_mut().unwrap().logins[0]
                .same_login_as
                .push("claude:b".into()),
            _ => w.spare.as_mut().unwrap().logins[0].trouble = Some("No reading.".into()),
        }
        drop(w);
        bed.desk
            .hear(bed.desk.carry_out(&task, bed.clock()), bed.clock());
        bed.restart();
        bed.run();
        available(&bed);
        bed.wait(HOUR);
        let (m, manager) = bed.mission(&id);
        assert!(bed.panes().is_empty(), "opened after change {change}");
        assert_eq!(m.status, Status::Active);
        assert_eq!(m.check_at, Some(T0 + DAY));
        assert_eq!(manager.hired, 1);
        assert!(!manager.extra_opening());
        let worker = bed.worker(&id);
        assert!(matches!(worker.stage, Stage::Ended { closing: false, .. }));
        assert!(!worker.owes && !worker.no_usage);
        assert_eq!(bed.turns().len(), 1);
    }
}

// [missions.reserve] A snapshot may survive a service restart. Its authority
// for extra usage never does. Only a new native reading can renew it.
#[test]
fn a_restart_cannot_substitute_a_cached_login_or_a_replacement_meter() {
    let (mut bed, id) = waiting();
    let _task = reserve(&bed, &id);
    let mut account = bed.stand.logins().remove(0);
    let notes = bed.stand.state.usage_notes();
    assert_eq!(notes.mission_meter(&account), Some(Windows::SessionAndWeek));
    account.usage.as_mut().unwrap().observed_at_secs += 1;
    assert_eq!(notes.mission_meter(&account), None);
    account.usage.as_mut().unwrap().observed_at_secs -= 1;
    account.provider = ProviderKind::Codex;
    assert_eq!(notes.mission_meter(&account), None);
    account.provider = ProviderKind::Claude;
    assert_eq!(notes.mission_meter(&account), Some(Windows::SessionAndWeek));
    bed.restart();
    assert_eq!(bed.stand.state.usage_notes().mission_meter(&account), None);
    bed.run();
    available(&bed);
    bed.wait(HOUR);
    assert!(bed.panes().is_empty());
    assert_eq!(bed.mission(&id).0.check_at, Some(T0 + DAY));
    assert_eq!(bed.turns().len(), 1);
}

// [missions.reserve] A wrapper asks for its first lease before registering.
// The daemon can only grant that lease against the pending task.
#[test]
fn the_first_lease_checks_the_pending_worker_before_the_session_exists() {
    use crate::missions::WorkerLogins;
    use vapor_proto::settings::Setting;

    let (bed, id) = waiting();
    let pending = reserve(&bed, &id);
    let key = pending.key();
    let receipt = bed.desk.carry_out(&pending, bed.clock());
    let state = &bed.stand.state;
    let runtime = &bed.stand.tokio;
    let setting = |on| {
        runtime
            .block_on(crate::settings::set(
                state,
                [(Setting::MissionScaling, on)].into(),
                true,
            ))
            .unwrap();
    };
    let wrapper = SessionId("pending-worker".into());
    bed.stand.change(&key, |t| {
        t.session_id = None;
        t.state = TaskState::Launching;
    });
    let request = |id: &str| runtime.block_on(closed_to(state, &wrapper, Some(id), bed.now()));
    assert!(state.task_id_for_session(&wrapper.0).is_none());
    setting(true);
    let WorkerLogins::One(pass, _) = request(&key) else {
        panic!("expected one pinned login")
    };
    assert_eq!(pass.login.0, LOGIN);
    assert_eq!(pass.family, Family::Opus);
    let (mut newer, row) = allowed(&bed);
    assert!(pass.fits(&row, &newer, Windows::SessionAndWeek, bed.now()));
    newer.logins[0].same_login_as.push("claude:b".into());
    assert!(!pass.fits(&row, &newer, Windows::SessionAndWeek, bed.now()));
    assert!(matches!(request("missing"), WorkerLogins::None));
    bed.desk.hear(receipt, bed.clock());
    assert!(matches!(request(&key), WorkerLogins::One(..)));
    setting(false);
    assert!(matches!(request(&key), WorkerLogins::None));
    setting(true);
    bed.stand.change(&key, |t| t.state = TaskState::Working);
    assert!(matches!(request(&key), WorkerLogins::None));
    bed.stand
        .change(&key, |t| t.session_id = Some(wrapper.clone()));
    assert!(matches!(request(&key), WorkerLogins::One(..)));
    let other = SessionId("unrelated".into());
    assert!(matches!(
        runtime.block_on(closed_to(state, &other, Some(&key), bed.now())),
        WorkerLogins::None
    ));
    assert!(matches!(
        runtime.block_on(closed_to(state, &wrapper, None, bed.now())),
        WorkerLogins::One(..)
    ));
    bed.stand.change(&key, |t| {
        t.facets
            .insert(vapor_proto::missions::SPARE.into(), json!({}));
    });
    assert!(matches!(request(&key), WorkerLogins::None));
    assert!(matches!(
        runtime.block_on(closed_to(state, &wrapper, None, bed.now())),
        WorkerLogins::None
    ));
}

// [missions.reserve] A proposal can outlast a burst of ordinary work.
// Release it exactly once when both forecasts and the latest reading agree.
#[test]
fn changing_demand_gates_a_waiting_offer_without_waking_the_manager() {
    let (bed, id) = waiting();
    let before = bed.mission(&id);
    for i in 0..5 {
        available(&bed);
        {
            let mut w = bed.stand.world();
            let outlook = Outlook::OnPace {
                resets: bed.now() + DAY,
            };
            let u = w.spare.as_mut().unwrap();
            match i {
                0 => u.outlook = outlook,
                1 => u.clients[0].outlook = outlook,
                2 => u.logins[0].speed = Some(31),
                3 => u.logins[0].usual_speed = Some(31),
                _ => w.meter.as_mut().unwrap().weekly.as_mut().unwrap().used = BasisPoints(9_000),
            }
        }
        for account in bed.stand.logins() {
            bed.stand.state.usage_notes().note_mission_meter(
                &account,
                true,
                Some(SummaryWindows::SessionAndWeek),
            );
        }
        bed.run();
        assert!(bed.panes().is_empty());
        assert_eq!(bed.turns().len(), 1);
        let (m, manager) = bed.mission(&id);
        assert_eq!(m.revision, before.0.revision);
        assert_eq!(m.check_at, before.0.check_at);
        assert_eq!(manager.hired, 0);
        assert_eq!(manager.scaling, before.1.scaling);
    }
    available(&bed);
    bed.run();
    bed.run();
    let (m, manager) = bed.mission(&id);
    assert_eq!(bed.panes().len(), 1);
    assert_eq!(manager.hired, 1);
    assert_eq!(m.check_at, before.0.check_at);
    assert_eq!(bed.turns().len(), 1);
}

// [missions.reserve] Absence of a session window is not a full window.
// Keep weekly-only subscriptions useful without treating partial readings
// or short-only profiles as confirmed weekly plans.
#[test]
fn only_a_confirmed_single_window_can_fund_a_weekly_only_start() {
    let (bed, id) = waiting();
    let now = bed.now();
    available(&bed);
    let notes = bed.stand.state.usage_notes();
    let mut a = bed.stand.logins().remove(0);
    for incomplete in [None, Some(SummaryWindows::WeeklyOnly(now + DAY))] {
        notes.note_mission_meter(&a, true, incomplete);
        assert_eq!(notes.mission_meter(&a), None);
    }
    notes.note_mission_meter(&a, true, Some(SummaryWindows::SessionAndWeek));
    assert_eq!(notes.mission_meter(&a), Some(Windows::SessionAndWeek));
    a.usage.as_mut().unwrap().five_hour = None;
    let u = spare(Client::Claude, now);
    let confirmed = Some(SummaryWindows::WeeklyOnly(now + DAY));
    for windows in [
        None,
        Some(SummaryWindows::SessionAndWeek),
        Some(SummaryWindows::WeeklyOnly(now + DAY - 1)),
    ] {
        notes.note_mission_meter(&a, true, windows);
        assert_eq!(notes.mission_meter(&a), None);
    }
    notes.note_mission_meter(&a, true, confirmed);
    let weekly = notes.mission_meter(&a).unwrap();
    assert_eq!(weekly, Windows::WeeklyOnly);
    assert_eq!(
        capacity(&u, &a, Family::Opus, Windows::SessionAndWeek, now),
        None
    );
    let starts =
        |a: &AccountRecord| capacity(&u, a, Family::Opus, weekly, now).map(|v| v.simultaneous);
    for (used, allowed) in [
        (2000, Some(24)),
        (5100, Some(14)),
        (6700, Some(6)),
        (8000, None),
    ] {
        a.usage.as_mut().unwrap().weekly.as_mut().unwrap().used = BasisPoints(used);
        assert_eq!(starts(&a), allowed);
    }
    a.usage.as_mut().unwrap().weekly.as_mut().unwrap().used = BasisPoints(2000);
    a.provider = ProviderKind::Codex;
    let codex = spare(Client::Codex, now);
    assert!(capacity(&codex, &a, Family::Astra, weekly, now).is_some());
    notes.note_mission_meter(&a, true, None);
    assert_eq!(notes.mission_meter(&a), Some(weekly));
    notes.note_mission_meter(&a, false, None);
    assert_eq!(notes.mission_meter(&a), None);
    a.usage.as_mut().unwrap().groups = vec![vapor_proto::QuotaGroup {
        name: "Sol".into(),
        models: Vec::new(),
        five_hour: meter(now).five_hour,
        weekly: None,
    }];
    assert_eq!(
        capacity(&codex, &a, Family::Sol, weekly, now),
        None,
        "no local short forecast for this model"
    );
    assert!(capacity(&codex, &a, Family::Astra, weekly, now).is_some());
    a.usage.as_mut().unwrap().groups.clear();
    a.provider = ProviderKind::Grok;
    let grok = spare(Client::Grok, now);
    assert!(capacity(&grok, &a, Family::Grok, weekly, now).is_some());
    a.usage
        .as_mut()
        .unwrap()
        .weekly
        .as_mut()
        .unwrap()
        .window_secs = 30 * DAY;
    assert_eq!(capacity(&grok, &a, Family::Grok, weekly, now), None);
    a.usage
        .as_mut()
        .unwrap()
        .weekly
        .as_mut()
        .unwrap()
        .window_secs = 7 * DAY;
    a.provider = ProviderKind::Antigravity;
    notes.note_mission_meter(&a, true, None);
    assert_eq!(notes.mission_meter(&a), None);
    assert_eq!(
        capacity(
            &spare(Client::Antigravity, now),
            &a,
            Family::Neon,
            weekly,
            now
        ),
        None
    );
    a.provider = ProviderKind::Claude;
    bed.stand.world().meter = a.usage.clone();
    bed.run();
    assert!(bed.panes().is_empty());
    notes.note_mission_meter(&a, true, confirmed);
    bed.run();
    bed.run();
    assert_eq!(bed.panes().len(), 1);
    assert_eq!(bed.worker(&id).stage, Stage::Open);
    assert_eq!(bed.mission(&id).0.check_at, Some(T0 + DAY));
}

// [missions.reserve] The display can show another pool when the first-party
// reading is missing. That fallback never authorizes a worker.
#[test]
fn antigravity_needs_the_gemini_limits_on_the_current_meter() {
    let bed = Bed::new();
    let now = bed.now();
    let notes = bed.stand.state.usage_notes();
    let mut a = allowed(&bed).1;
    a.provider = ProviderKind::Antigravity;
    let mut buckets = vec![
        json!({"id":"3p-5h","remaining_fraction":0.9,"reset_time":now+HOUR}),
        json!({"id":"3p-weekly","remaining_fraction":0.8,"reset_time":now+DAY}),
    ];
    let mut check = |buckets: &[serde_json::Value], expected| {
        let report = json!({"buckets":buckets}).to_string();
        a.usage = Some(vapor_providers::antigravity::parse_agy_usage_json(&report, now).unwrap());
        notes.note_mission_meter(&a, true, None);
        assert_eq!(notes.mission_meter(&a), expected);
        if let Some(windows) = expected {
            assert!(
                capacity(
                    &spare(Client::Antigravity, now),
                    &a,
                    Family::Neon,
                    windows,
                    now
                )
                .is_some()
            );
        }
    };
    check(&buckets, None);
    buckets.push(json!({"id":"gemini-weekly","remaining_fraction":0.7,"reset_time":now+DAY}));
    check(&buckets, None);
    buckets.push(json!({"id":"gemini-5h","remaining_fraction":0.8,"reset_time":now+HOUR}));
    check(&buckets, Some(Windows::SessionAndWeek));
    check(&buckets[..2], None);
}

// [missions.reserve] A task exists before its wrapper has a login. Simulate
// edits before and after Rex acknowledges opening that task.
#[test]
fn mission_edits_can_withdraw_a_pending_lease() {
    use crate::missions::WorkerLogins;
    use vapor_proto::missions::{Edit, Limit, Schedule};
    use vapor_proto::settings::Setting;
    for acknowledged in [false, true] {
        for change in 0..4 {
            let (bed, id) = waiting();
            let pending = reserve(&bed, &id);
            let key = pending.key();
            let receipt = bed.desk.carry_out(&pending, bed.clock());
            bed.stand.change(&key, |t| {
                t.session_id = None;
                t.state = TaskState::Launching;
            });
            if acknowledged {
                bed.desk.hear(receipt, bed.clock());
            }
            let state = &bed.stand.state;
            bed.stand
                .tokio
                .block_on(crate::settings::set(
                    state,
                    [(Setting::MissionScaling, true)].into(),
                    true,
                ))
                .unwrap();
            let wrapper = SessionId("unregistered".into());
            let request = || {
                bed.stand
                    .tokio
                    .block_on(closed_to(state, &wrapper, Some(&key), bed.now()))
            };
            assert!(
                matches!(request(), WorkerLogins::One(..)),
                "before edit {change} receipt {acknowledged}"
            );
            if change == 3 {
                state.mission_memory().set_extra_slots(0);
                assert!(matches!(request(), WorkerLogins::None));
                state.mission_memory().set_extra_slots(1);
                assert!(
                    matches!(request(), WorkerLogins::One(..)),
                    "count this reservation once"
                );
                continue;
            }
            let before = bed.mission(&id).0;
            let edit = match change {
                0 => {
                    bed.uses(&id, 512);
                    Edit {
                        limit: Some(Limit::Fuel(500)),
                        ..Default::default()
                    }
                }
                1 => Edit {
                    schedule: Some(Schedule::Every {
                        secs: DAY,
                        next: bed.now() + 60,
                    }),
                    ..Default::default()
                },
                _ => Edit {
                    max_workers: Some(if before.max_workers > 1 { 1 } else { 2 }),
                    ..Default::default()
                },
            };
            bed.db()
                .edit_mission(&id, &edit, Author::Person, None, bed.now())
                .unwrap();
            let after = bed.mission(&id).0;
            assert_eq!(before.brief_revision, after.brief_revision);
            assert!(
                matches!(request(), WorkerLogins::None),
                "after edit {change} receipt {acknowledged}"
            );
        }
    }
}

// [missions.reserve] Exercise the scheduler, the actual worktree and task
// records and the fake clients. There is one login, enough surplus for 20
// starts, and six missions with four separate assignments each.
#[test]
#[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
fn twenty_workers_share_one_login_and_yield_to_ordinary_demand() {
    let bed = Bed::new();
    repository(&bed);
    let ids: Vec<_> = (0..6)
        .map(|i| bed.start(&format!("Local checks {i}")))
        .collect();
    let reset = bed.now() + DAY;
    for i in 0..ids.len() {
        let actions: Vec<_> = (0..4).map(|j|json!({
            "do":"scale","by":"parallel","client":"claude","model":"opus",
            "effort":null,"brief":format!("Compare local example {i}-{j} with its baseline.")
        })).collect();
        bed.clients([says(
            "Independent checks are available.",
            reset,
            json!(actions),
        )]);
    }
    bed.wait(120);
    assert_eq!(bed.turns().len(), ids.len());
    assert!(bed.panes().is_empty());
    let tick = |slots, spare_percent, twin| {
        *lock(&bed.stand.now) += 180;
        // These clients are working throughout the simulated hour.
        // Without updates, a 20-minute silence requires manager review.
        for key in bed.panes() {
            bed.stand.change(&key, |_| {});
        }
        available(&bed);
        {
            let mut w = bed.stand.world();
            bed.stand.state.mission_memory().set_extra_slots(slots);
            if twin {
                // Like the live ledger, Stand::logins returns raw rows.
                // Only the forecast knows the two entries share a week.
                w.models[0].models[0].order = vec!["claude:b".into()];
                let login = &mut w.spare.as_mut().unwrap().logins[0];
                login.id = "claude:b".into();
                login.same_login_as = vec![LOGIN.into()];
            }
            let snapshot = w.meter.as_mut().unwrap();
            snapshot.weekly.as_mut().unwrap().resets_at_secs = Some(reset);
            snapshot.five_hour = None;
            let u = w.spare.as_mut().unwrap();
            let outlook = if spare_percent == 0 {
                Outlook::OnPace { resets: reset }
            } else {
                Outlook::Spare {
                    percent: spare_percent,
                    expires: reset,
                    several: false,
                }
            };
            u.clients[0].outlook = outlook;
            u.outlook = outlook;
            u.logins[0].expiring.as_mut().unwrap().reset = reset;
        }
        for a in bed.stand.logins() {
            bed.stand.state.usage_notes().note_mission_meter(
                &a,
                true,
                Some(SummaryWindows::WeeklyOnly(reset)),
            );
        }
        bed.run();
    };
    for n in 1..=20 {
        tick(20, 41, false);
        assert_eq!(
            bed.panes().len(),
            n,
            "start {n}, turns {}, notes {:?}",
            bed.turns().len(),
            ids.iter()
                .map(|id| bed.log(id, EntryKind::Problem))
                .collect::<Vec<_>>()
        );
        if n == 6 {
            assert!(ids.iter().all(|id| bed.mission(id).1.hired == 1));
            for (room, percent) in [(6, 41), (20, 0), (20, 10)] {
                tick(room, percent, false);
                assert_eq!(bed.panes().len(), n);
            }
        }
    }
    tick(40, 41, false);
    tick(40, 41, true);
    let keys = bed.panes();
    assert_eq!(keys.len(), 20, "all twenty debits still count");
    assert_eq!(keys.iter().collect::<HashSet<_>>().len(), 20);
    let mut folders = HashSet::new();
    for key in &keys {
        let task = bed.stand.state.get_task(key).unwrap();
        assert_eq!(task.state, TaskState::Working);
        assert_eq!(task.facets[FIRST_LOGIN], LOGIN);
        assert!(folders.insert(task.cwd));
    }
    for id in &ids {
        let (m, manager) = bed.mission(id);
        assert_eq!(m.check_at, Some(reset));
        assert!((3..=4).contains(&manager.hired));
    }
    assert_eq!(bed.turns().len(), ids.len());
    tick(40, 50, true);
    assert_eq!(
        bed.panes().len(),
        21,
        "a higher forecast releases the next task"
    );
}

// [missions.reserve] A hint survives an idle pass, but never a mission
// edit or daemon restart. It cannot approve or cancel work.
#[test]
fn an_offer_explains_its_wait_only_on_the_observed_revision() {
    use vapor_proto::missions::{MissionSummary, ScaleBy, ScaleWait, Scaling};
    let (mut bed, id) = waiting();
    let why = |bed: &Bed, edited: bool| {
        let (mut m, _) = bed.mission(&id);
        if edited {
            m.revision += 1;
        }
        let mut summary = MissionSummary {
            scalable: Some(Scaling::Offered {
                by: ScaleBy::Earlier,
                until: T0 + DAY,
                count: 1,
            }),
            ..Default::default()
        };
        bed.stand
            .state
            .mission_memory()
            .show_scaling(&m, &mut summary);
        summary.scale_wait
    };
    assert_eq!(why(&bed, false), Some(ScaleWait::Settings));
    available(&bed);
    bed.stand.state.mission_memory().set_extra_slots(0);
    bed.run();
    assert_eq!(why(&bed, false), Some(ScaleWait::Machine));
    assert_eq!(why(&bed, true), None);
    bed.restart();
    assert_eq!(why(&bed, false), None);
    bed.stand.state.mission_memory().set_extra_slots(3);
    available(&bed);
    bed.run();
    assert_eq!(bed.panes().len(), 1);
    assert_eq!(why(&bed, false), None);
}

// [missions.reserve] A worker's final usage can arrive after its archive is
// closed and the service has restarted. Only the next meter releases it.
#[test]
fn archiving_is_not_a_quota_refresh() {
    let (mut bed, first) = waiting();
    let read = bed.now();
    let reset = read + 1800;
    let single_slot = |bed: &Bed, at| {
        available(bed);
        {
            let mut w = bed.stand.world();
            let mut snapshot = meter(at);
            snapshot.weekly.as_mut().unwrap().resets_at_secs = Some(reset);
            w.meter = Some(snapshot);
            let mut usage = spare(Client::Claude, at);
            let spare = Outlook::Spare {
                percent: 3,
                expires: reset,
                several: false,
            };
            usage.outlook = spare;
            usage.clients[0].outlook = spare;
            usage.logins[0].expiring.as_mut().unwrap().reset = reset;
            w.spare = Some(usage);
        }
        for a in bed.stand.logins() {
            bed.stand.state.usage_notes().note_mission_meter(
                &a,
                true,
                Some(SummaryWindows::SessionAndWeek),
            );
        }
    };
    single_slot(&bed, read);
    bed.run();
    let key = bed.worker(&first).session.unwrap();
    bed.finish(&key, "Compared the example.");
    bed.stand
        .tokio
        .block_on(crate::home::missions::act(
            &bed.desk.state,
            first.clone(),
            MissionAct::Archive,
        ))
        .unwrap();
    bed.run();
    assert_eq!(bed.mission(&first).0.status, Status::Archived);
    bed.restart();
    let second = bed.start("More checks");
    bed.clients([says(
        "Check a different example if time permits.",
        read + DAY,
        json!([{
            "do":"scale","by":"earlier","client":"claude","model":"opus",
            "effort":null,"brief":"Compare the second saved case."
        }]),
    )]);
    single_slot(&bed, read);
    bed.wait(120);
    assert_eq!(bed.mission(&second).1.hired, 0);
    single_slot(&bed, bed.now());
    bed.run();
    assert_eq!(bed.mission(&second).1.hired, 1);
    bed.wait(600);
    assert!(
        bed.db()
            .managed_missions()
            .unwrap()
            .iter()
            .all(|row| row.mission.id != first)
    );
}

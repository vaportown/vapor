// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The list, tried on pools of logins. `A` to `D` are Claude Code logins, `X` and `Y` Codex,
//! and `G` is Antigravity.

use super::*;
use proptest::prelude::*;
use vapor_proto::BasisPoints;

const NOW: u64 = 1_800_000_000;

fn hours(count: f64) -> u64 {
    NOW.saturating_add_signed((count * 3_600.0).round() as i64)
}

/// What is left in percent, and when the limit resets.
fn limit(left: f64, resets_in: f64) -> Option<QuotaWindow> {
    Some(QuotaWindow {
        used: BasisPoints(10_000 - (left * 100.0).round() as u16),
        resets_at_secs: Some(hours(resets_in)),
        window_secs: 0,
    })
}

fn client(id: &str) -> ProviderKind {
    match id {
        "X" | "Y" => ProviderKind::Codex,
        "G" => ProviderKind::Antigravity,
        "R" => ProviderKind::Grok,
        _ => ProviderKind::Claude,
    }
}

// [limit.other-client] An absence, a refusal, a reserve, or a busy login does not
// prove that a subscription is exhausted.
#[test]
fn a_paid_handoff_requires_full_subscriptions_even_for_the_last_login() {
    let all = [week("X", 0., 2.), week("A", 0., 2.), week("G", 0., 2.)];
    assert!(subscriptions_exhausted(&all, NOW));
    assert!(!subscriptions_exhausted(&all[..2], NOW));
    let mut with_grok = all.to_vec();
    with_grok.push(week("R", 10., 2.));
    assert!(!subscriptions_exhausted(&with_grok, NOW));
    with_grok[3] = week("R", 0., 2.);
    assert!(subscriptions_exhausted(&with_grok, NOW));
    with_grok.remove(0);
    assert!(!subscriptions_exhausted(&with_grok, NOW));
    assert!(!subscriptions_exhausted(&all, hours(2.)));
    let mut pool = all.to_vec();
    for other in [
        week("Y", 0.1, 2.),
        week("B", 70., 2.).model(0.),
        week("Y", 0., 2.).undated(),
        week("Y", 0., 2.).offer(),
        week("Y", 0., 2.).door(Door::Shut),
        week("Y", 70., 2.).door(Door::Refused(Some(hours(2.)))),
        week("Y", 0., 0.1),
    ] {
        pool.push(other);
        assert!(!subscriptions_exhausted(&pool, NOW));
        pool.pop();
    }
    pool.push(week("Y", 90., 50.).five(0., 3.));
    assert!(subscriptions_exhausted(&pool, NOW));
    pool.last_mut().unwrap().per_token = true;
    assert!(subscriptions_exhausted(&pool, NOW));
    pool[0].per_token = true;
    assert!(!subscriptions_exhausted(&pool, NOW));
}

/// A login by its week.
fn week(id: &str, left: f64, resets_in: f64) -> Login {
    Login {
        id: AccountId(id.into()),
        client: client(id),
        five_hour: None,
        week: limit(left, resets_in),
        model: None,
        door: Door::Open,
        per_token: false,
        reserve: false,
        at_work: 0,
        reset: None,
    }
}

impl Login {
    fn five(mut self, left: f64, resets_in: f64) -> Self {
        self.five_hour = limit(left, resets_in);
        self
    }

    fn model(mut self, left: f64) -> Self {
        self.model = self.week.clone();
        self.model.as_mut().unwrap().used = limit(left, 0.0).unwrap().used;
        self
    }

    fn offer(mut self) -> Self {
        self.reset = Some(FreeReset {
            ends: None,
            claimed_at: None,
        });
        self
    }

    fn offer_for(mut self, hours_left: f64) -> Self {
        self.reset = Some(FreeReset {
            ends: Some(hours(hours_left)),
            claimed_at: None,
        });
        self
    }

    fn claimed(mut self, minutes_ago: u64) -> Self {
        self.reset = Some(FreeReset {
            ends: None,
            claimed_at: Some(NOW - minutes_ago * MINUTE),
        });
        self
    }

    fn door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    /// The reading names no reset for the week.
    fn undated(mut self) -> Self {
        self.week.as_mut().unwrap().resets_at_secs = None;
        self
    }

    fn at_work(mut self, sessions: u32) -> Self {
        self.at_work = sessions;
        self
    }

    fn reserve(mut self) -> Self {
        self.reserve = true;
        self
    }
}

fn on(id: &str) -> Session {
    Session {
        login: AccountId(id.into()),
        client: client(id),
        home: client(id),
        opus: false,
        switch_logins: true,
        other_clients: true,
        order: SubscriptionOrder::default(),
        claim_resets: true,
    }
}

// [limit.other-client]
#[test]
fn when_antigravity_is_full_the_default_order_prefers_codex_over_an_earlier_claude_reset() {
    let logins = [
        week("G", 0.0, 40.0),
        week("A", 80.0, 2.0),
        week("X", 80.0, 36.0),
    ];
    let step = at_limit(&on("G"), &logins, |_| Offered::Same, NOW).step;
    assert_eq!(step, Step::Move(AccountId("X".into())));
}

// [limit.other-client] The choice must reach both the full and short-turn paths.
#[test]
fn every_order_skips_the_full_client_and_never_promotes_a_metered_login() {
    use ProviderKind::*;
    let mut orders = vec![SubscriptionOrder::default()];
    for _ in 1..ProviderKind::ALL.len() {
        for order in orders.clone() {
            for preferred in ProviderKind::ALL {
                let next = order.prefer(preferred);
                if !orders.contains(&next) {
                    orders.push(next);
                }
            }
        }
    }
    assert_eq!(orders.len(), 24);
    for order in orders {
        let mut clients = [("A", Claude), ("X", Codex), ("G", Antigravity), ("R", Grok)];
        clients.sort_by_key(|&(_, c)| order.position(c));
        let [(a, _), (b, _), (c, _), (d, _)] = clients;
        for (own, next, last) in [(a, b, c), (b, a, d), (c, a, b), (d, a, c)] {
            let session = Session { order, ..on(own) };
            for left in [8.0, 95.0] {
                let mut logins = [
                    week(own, 0.0, 24.0),
                    week(last, 85.0, 9.0),
                    week(next, left, 72.0),
                ];
                let answer = |rows: &[Login]| at_limit(&session, rows, |_| Offered::Same, NOW).step;
                assert_eq!(
                    answer(&logins),
                    Step::Move(AccountId(next.into())),
                    "{order:?}"
                );
                logins[2].per_token = true;
                assert_eq!(answer(&logins), Step::Move(AccountId(last.into())));
                logins[1].per_token = true;
                assert!(matches!(answer(&logins), Step::Wait(_)));
            }
        }
    }
}

struct Case {
    name: &'static str,
    session: Session,
    logins: Vec<Login>,
    lacking: &'static [(&'static str, u8)],
    answer: &'static str,
}

fn say(answer: &Answer) -> String {
    let step = match &answer.step {
        Step::Stay => "stay".into(),
        Step::StayWithOpus => "stay with Opus".into(),
        Step::Claim(id) => format!("claim {}", id.0),
        Step::Move(id) => format!("go to {}", id.0),
        Step::Wait(None) => "wait".into(),
        Step::Wait(Some((id, at))) => {
            let left = at.saturating_sub(NOW);
            let (h, m) = (left / HOUR, left % HOUR / MINUTE);
            format!("wait for {}, {h} h {m} min", id.0)
        }
    };
    format!("{} {step}", answer.line)
}

impl Case {
    fn run(&self, off: Option<Rule>) -> String {
        let offers = |login: &Login| {
            let less = self.lacking.iter().find(|(id, _)| *id == login.id.0);
            less.map_or(Offered::Same, |(_, far)| Offered::Less(*far))
        };
        let list = List {
            session: &self.session,
            logins: &self.logins,
            offers,
            now: NOW,
            off,
        };
        say(&list.answer())
    }
}

/// The session's login refused it at its limit, unless the case is about something else.
fn cases() -> Vec<Case> {
    const REFUSED: Door = Door::Refused(None);
    let at_limit = |name: &'static str, id: &str, mut logins: Vec<Login>, answer: &'static str| {
        let own = logins.iter_mut().find(|login| login.id.0 == id).unwrap();
        own.door = REFUSED;
        Case {
            name,
            session: on(id),
            logins,
            lacking: &[],
            answer,
        }
    };
    let open = |name: &'static str, id: &str, logins: Vec<Login>, answer: &'static str| Case {
        name,
        session: on(id),
        logins,
        lacking: &[],
        answer,
    };
    let with = |mut case: Case, change: fn(&mut Session)| {
        change(&mut case.session);
        case
    };
    let lacking = |mut case: Case, lacking| {
        case.lacking = lacking;
        case
    };
    let from_claude = |session: &mut Session| session.home = ProviderKind::Claude;
    let from_codex = |session: &mut Session| session.home = ProviderKind::Codex;
    let from_antigravity = |session: &mut Session| session.home = ProviderKind::Antigravity;
    let has_opus = |session: &mut Session| session.opus = true;
    vec![
        at_limit(
            "1: the own five hours are back in nine minutes",
            "A",
            vec![
                week("A", 50.0, 90.0).five(0.0, 0.15),
                week("B", 60.0, 100.0).five(80.0, 3.0),
            ],
            "1 wait for A, 0 h 9 min",
        ),
        open(
            "2: a later reading shows room",
            "A",
            vec![week("A", 46.0, 57.0), week("B", 60.0, 100.0)],
            "1 stay",
        ),
        at_limit(
            "3: a free reset, and other logins with room",
            "A",
            vec![
                week("A", 0.0, 110.0).offer(),
                week("B", 60.0, 60.0),
                week("X", 90.0, 90.0),
            ],
            "2 claim A",
        ),
        at_limit(
            "4: the week ends within the day",
            "A",
            vec![week("A", 0.0, 20.0).offer(), week("B", 60.0, 60.0)],
            "3 go to B",
        ),
        at_limit(
            "5: the same without another Claude login",
            "A",
            vec![week("A", 0.0, 20.0).offer(), week("X", 90.0, 90.0)],
            "5 go to X",
        ),
        at_limit(
            "6: the same with three hours to go",
            "A",
            vec![week("A", 0.0, 3.0).offer(), week("X", 90.0, 90.0)],
            "5 go to X",
        ),
        at_limit(
            "7: the own week ends in 40 minutes",
            "A",
            vec![week("A", 0.0, 0.67).offer(), week("X", 90.0, 90.0)],
            "5 go to X",
        ),
        at_limit(
            "8: only the five hours are full",
            "X",
            vec![
                week("X", 70.0, 48.0).five(0.0, 2.0).offer(),
                week("Y", 60.0, 100.0).five(90.0, 3.0),
            ],
            "3 go to Y",
        ),
        at_limit(
            "9: the same, and only Claude Code has room",
            "X",
            vec![
                week("X", 70.0, 48.0).five(0.0, 2.0).offer(),
                week("A", 60.0, 100.0),
            ],
            "5 go to A",
        ),
        at_limit(
            "10: the same alone",
            "X",
            vec![week("X", 70.0, 48.0).five(0.0, 2.0).offer()],
            "8 wait for X, 2 h 0 min",
        ),
        at_limit(
            "five full hours alone never use up a reset, whatever it gives back",
            "X",
            vec![week("X", 70.0, 156.0).five(0.0, 2.0).offer()],
            "8 wait for X, 2 h 0 min",
        ),
        at_limit(
            "11: a Codex week full on its first day",
            "X",
            vec![week("X", 0.0, 144.0).offer(), week("Y", 60.0, 100.0)],
            "2 claim X",
        ),
        at_limit(
            "12: a Codex week full with two days to go",
            "X",
            vec![week("X", 0.0, 48.0).offer(), week("Y", 60.0, 100.0)],
            "3 go to Y",
        ),
        at_limit(
            "13: the same without another Codex login",
            "X",
            vec![week("X", 0.0, 48.0).offer(), week("A", 60.0, 100.0)],
            "4 claim X",
        ),
        at_limit(
            "14: the same with 20 hours to go",
            "X",
            vec![week("X", 0.0, 20.0).offer(), week("A", 60.0, 100.0)],
            "5 go to A",
        ),
        at_limit(
            "15: like 12, and the offer ends tonight",
            "X",
            vec![week("X", 0.0, 48.0).offer_for(8.0), week("Y", 60.0, 100.0)],
            "2 claim X",
        ),
        at_limit(
            "16: another full Codex login has a free reset",
            "X",
            vec![
                week("X", 0.0, 48.0),
                week("Y", 0.0, 120.0).offer(),
                week("A", 60.0, 100.0),
            ],
            "4 claim Y",
        ),
        at_limit(
            "17: the next login has 0.1% left",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 0.1, 20.0),
                week("D", 60.0, 130.0),
            ],
            "3 go to D",
        ),
        at_limit(
            "18: the next login has 8% left for two hours",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 8.0, 2.0),
                week("D", 60.0, 130.0),
            ],
            "3 go to B",
        ),
        at_limit(
            "19: the same with three sessions at work there",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 8.0, 2.0).at_work(3),
                week("D", 60.0, 130.0),
            ],
            "3 go to D",
        ),
        at_limit(
            "20: the other Claude login has 4% left",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 4.0, 60.0),
                week("X", 70.0, 90.0),
            ],
            "5 go to X",
        ),
        at_limit(
            "21: 19 December, 13:13. Fable's weeks are full, and Opus would run",
            "X",
            vec![
                week("X", 0.0, 144.5),
                week("G", 0.08, 6.0).five(100.0, 3.0),
                week("A", 36.0, 47.8),
                week("B", 47.0, 53.8).at_work(1),
            ],
            "5 go to A",
        ),
        with(
            open(
                "22: 19 December, 18:32. Fable's week is full on both Claude logins",
                "A",
                vec![
                    week("A", 36.0, 42.5).model(0.0),
                    week("B", 47.0, 48.5).model(0.0),
                    week("G", 0.07, 0.7).five(100.0, 3.0).at_work(2),
                    week("X", 100.0, 168.0),
                    week("Y", 100.0, 168.0),
                ],
                "3 stay with Opus",
            ),
            has_opus,
        ),
        at_limit(
            "23: little is left everywhere",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 4.0, 60.0),
                week("X", 8.0, 90.0),
            ],
            "6 go to B",
        ),
        at_limit(
            "24: nothing is left anywhere",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 0.5, 60.0),
                week("X", 1.0, 90.0),
            ],
            "8 wait for B, 60 h 0 min",
        ),
        at_limit(
            "25: another Claude login is back in 50 minutes",
            "A",
            vec![
                week("A", 0.0, 72.0),
                week("B", 0.0, 0.84),
                week("X", 70.0, 90.0),
            ],
            "5 go to X",
        ),
        at_limit(
            "26 and 27: only Codex has room, also for a reopened session",
            "A",
            vec![
                week("A", 0.0, 72.0),
                week("B", 0.0, 80.0),
                week("X", 70.0, 90.0),
            ],
            "5 go to X",
        ),
        at_limit(
            "28: Codex is on hold",
            "A",
            vec![
                week("A", 0.0, 72.0),
                week("X", 70.0, 90.0).door(Door::Shut),
                week("G", 80.0, 100.0).five(90.0, 3.0),
            ],
            "6 go to G",
        ),
        at_limit(
            "Codex has little left, and Antigravity has much",
            "A",
            vec![
                week("A", 0.0, 72.0),
                week("X", 8.0, 90.0),
                week("G", 80.0, 30.0).five(90.0, 3.0),
            ],
            "6 go to X",
        ),
        at_limit(
            "only Antigravity has a little left",
            "A",
            vec![
                week("A", 0.0, 72.0),
                week("X", 0.0, 90.0),
                week("G", 8.0, 100.0).five(90.0, 3.0),
            ],
            "6 go to G",
        ),
        with(
            at_limit(
                "the session began in Antigravity, and that has room again",
                "X",
                vec![
                    week("X", 0.0, 90.0),
                    week("A", 8.0, 60.0),
                    week("G", 80.0, 100.0).five(90.0, 3.0),
                ],
                "5 go to G",
            ),
            from_antigravity,
        ),
        at_limit(
            "29: Antigravity expires first",
            "A",
            vec![
                week("A", 0.0, 72.0),
                week("X", 70.0, 90.0),
                week("G", 80.0, 30.0).five(90.0, 3.0),
            ],
            "5 go to X",
        ),
        with(
            at_limit(
                "30: away from home, and this client has room",
                "X",
                vec![
                    week("X", 0.0, 90.0),
                    week("Y", 50.0, 100.0),
                    week("A", 90.0, 60.0),
                ],
                "3 go to Y",
            ),
            from_claude,
        ),
        with(
            at_limit(
                "31: away from home, and this client is full",
                "X",
                vec![
                    week("X", 0.0, 90.0),
                    week("G", 90.0, 20.0).five(90.0, 3.0),
                    week("A", 90.0, 60.0),
                ],
                "5 go to A",
            ),
            from_claude,
        ),
        with(
            at_limit(
                "return to the original conversation before the preferred client",
                "G",
                vec![
                    week("G", 0.0, 100.0),
                    week("A", 60.0, 50.0),
                    week("X", 60.0, 10.0),
                ],
                "5 go to A",
            ),
            from_claude,
        ),
        with(
            at_limit(
                "home goes before a client that expires first",
                "G",
                vec![
                    week("G", 0.0, 100.0),
                    week("A", 60.0, 50.0),
                    week("X", 60.0, 90.0),
                ],
                "5 go to X",
            ),
            from_codex,
        ),
        at_limit(
            "32: a login that the session left got its reset since",
            "B",
            vec![
                week("A", 100.0, 110.0),
                week("B", 0.0, 60.0),
                week("X", 70.0, 90.0),
            ],
            "3 go to A",
        ),
        lacking(
            at_limit(
                "33: the other Claude login offers less",
                "A",
                vec![
                    week("A", 0.0, 72.0),
                    week("B", 60.0, 80.0),
                    week("X", 70.0, 90.0),
                ],
                "5 go to X",
            ),
            &[("B", 0)],
        ),
        lacking(
            at_limit(
                "the same, and no other client has room",
                "A",
                vec![week("A", 0.0, 72.0), week("B", 60.0, 80.0)],
                "8 wait for A, 72 h 0 min",
            ),
            &[("B", 0)],
        ),
        lacking(
            at_limit(
                "no login of the client lists the model any more",
                "A",
                vec![
                    week("A", 0.0, 72.0),
                    week("B", 60.0, 50.0),
                    week("D", 60.0, 100.0),
                ],
                "6 go to D",
            ),
            &[("A", 1), ("B", 1), ("D", 0)],
        ),
        lacking(
            open(
                "nobody is signed in to the own login, and the other Claude login offers less",
                "A",
                vec![
                    week("A", 50.0, 72.0).door(Door::Shut),
                    week("B", 60.0, 80.0),
                    week("X", 70.0, 90.0),
                ],
                "5 go to X",
            ),
            &[("B", 0)],
        ),
        lacking(
            open(
                "the same, and the free reset of the one that offers less ends today",
                "A",
                vec![
                    week("A", 50.0, 72.0).door(Door::Shut),
                    week("B", 0.0, 80.0).offer_for(10.0),
                    week("X", 70.0, 90.0),
                ],
                "5 go to X",
            ),
            &[("B", 0)],
        ),
        open(
            "34: the running model's week is full, and another login has room for it",
            "A",
            vec![
                week("A", 50.0, 72.0).model(0.0),
                week("B", 40.0, 80.0).model(40.0),
            ],
            "3 go to B",
        ),
        at_limit(
            "35: the five hours end long before the week",
            "A",
            vec![
                week("A", 1.0, 100.0).five(0.0, 1.0),
                week("B", 40.0, 80.0).five(0.0, 3.0),
            ],
            "8 wait for B, 3 h 0 min",
        ),
        at_limit(
            "36: the last tenth is for missions",
            "A",
            vec![week("A", 0.0, 72.0), week("B", 9.0, 80.0).reserve()],
            "8 wait for A, 72 h 0 min",
        ),
        with(
            at_limit(
                "37: switching logins is off",
                "A",
                vec![week("A", 0.0, 20.0).offer(), week("B", 60.0, 60.0)],
                "7 claim A",
            ),
            |session| session.switch_logins = false,
        ),
        with(
            at_limit(
                "38: other clients are off",
                "A",
                vec![week("A", 0.0, 72.0), week("X", 70.0, 90.0)],
                "8 wait for A, 72 h 0 min",
            ),
            |session| session.other_clients = false,
        ),
        with(
            at_limit(
                "39: claims are off",
                "A",
                vec![week("A", 0.0, 110.0).offer(), week("B", 60.0, 60.0)],
                "3 go to B",
            ),
            |session| session.claim_resets = false,
        ),
        with(
            open(
                "40: Fable has room elsewhere, and Opus here",
                "A",
                vec![
                    week("A", 46.0, 110.0).model(0.0),
                    week("B", 60.0, 100.0).model(40.0),
                ],
                "3 go to B",
            ),
            has_opus,
        ),
        with(
            at_limit(
                "41: the same, and later the whole week is full",
                "A",
                vec![
                    week("A", 0.0, 110.0).model(0.0),
                    week("B", 60.0, 100.0).model(40.0),
                ],
                "3 go to B",
            ),
            has_opus,
        ),
        at_limit(
            "Vapor claims the own reset",
            "A",
            vec![week("A", 0.0, 110.0).claimed(1), week("B", 60.0, 60.0)],
            "1 wait for A, 0 h 2 min",
        ),
        at_limit(
            "the claim got no answer, and isn't pressed twice",
            "A",
            vec![week("A", 0.0, 110.0).claimed(4), week("B", 60.0, 60.0)],
            "3 go to B",
        ),
        at_limit(
            "Vapor claims the reset of another login, and a third one has one, too",
            "D",
            vec![
                week("A", 0.0, 110.0).offer(),
                week("B", 0.0, 110.0).claimed(1),
                week("D", 0.0, 110.0),
            ],
            "4 claim B",
        ),
        at_limit(
            "the own week ends within the hour",
            "A",
            vec![week("A", 0.0, 0.7).offer()],
            "8 wait for A, 0 h 42 min",
        ),
        at_limit(
            "a claim would give back three points",
            "X",
            vec![week("X", 0.0, 5.0).offer()],
            "8 wait for X, 5 h 0 min",
        ),
        at_limit(
            "Claude's reset leaves the five hours full",
            "A",
            vec![week("A", 0.0, 110.0).five(0.0, 2.0).offer()],
            "8 wait for A, 2 h 0 min",
        ),
        at_limit(
            "Codex's reset covers the five hours",
            "X",
            vec![week("X", 0.0, 144.0).five(0.0, 2.0).offer()],
            "2 claim X",
        ),
        open(
            "before the limit: four sessions at 97%",
            "A",
            vec![
                week("A", 3.0, 110.0).at_work(3).offer(),
                week("B", 60.0, 60.0),
            ],
            "2 claim A",
        ),
        open(
            "before the limit: 99%, and the week ends within the day",
            "A",
            vec![week("A", 1.0, 20.0).offer(), week("B", 60.0, 60.0)],
            "3 go to B",
        ),
        at_limit(
            "another login refused although its meters show room",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 60.0, 60.0).door(REFUSED),
                week("X", 70.0, 90.0),
            ],
            "5 go to X",
        ),
        open(
            "the client named the end, and the meters show room",
            "A",
            vec![week("A", 40.0, 110.0).door(Door::Refused(Some(hours(0.1))))],
            "1 wait for A, 0 h 6 min",
        ),
        open(
            "the end that the client named has passed",
            "A",
            vec![week("A", 40.0, 110.0).door(Door::Refused(Some(hours(-0.1))))],
            "1 stay",
        ),
        at_limit(
            "the end that the client named has passed, and a limit without a date is full",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 0.0, 0.0)
                    .undated()
                    .door(Door::Refused(Some(hours(-1.0)))),
            ],
            "8 wait for A, 110 h 0 min",
        ),
        at_limit(
            "a limit without a date is full, and the client named its end",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 0.0, 0.0)
                    .undated()
                    .door(Door::Refused(Some(hours(2.0)))),
            ],
            "8 wait for B, 2 h 0 min",
        ),
        open(
            "nobody knows when the refusal ends",
            "A",
            vec![week("A", 40.0, 110.0).door(REFUSED)],
            "8 wait",
        ),
        at_limit(
            "a login billed per token",
            "A",
            vec![
                week("A", 0.0, 72.0),
                Login {
                    week: None,
                    per_token: true,
                    ..week("P", 0.0, 0.0)
                },
            ],
            "8 wait for A, 72 h 0 min",
        ),
        at_limit(
            "two logins with room: what expires first goes first",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 60.0, 100.0),
                week("D", 60.0, 50.0),
            ],
            "3 go to D",
        ),
        at_limit(
            "two logins with little left: the fuller one",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 4.0, 60.0),
                week("D", 8.0, 90.0),
            ],
            "6 go to D",
        ),
        at_limit(
            "the same, and two sessions work on the fuller one",
            "A",
            vec![
                week("A", 0.0, 110.0),
                week("B", 4.0, 60.0),
                week("D", 8.0, 90.0).at_work(2),
            ],
            "6 go to B",
        ),
        open(
            "the session leaves the last tenth of its own login",
            "A",
            vec![week("A", 9.0, 80.0).reserve(), week("X", 70.0, 90.0)],
            "5 go to X",
        ),
        at_limit(
            "the last tenth is free in the hour before the reset",
            "A",
            vec![week("A", 0.0, 72.0), week("B", 9.0, 0.9).reserve()],
            "3 go to B",
        ),
        at_limit(
            "the offer of another login ends today",
            "A",
            vec![
                week("A", 0.0, 20.0),
                week("B", 50.0, 100.0).offer_for(10.0),
                week("D", 60.0, 50.0),
            ],
            "2 claim B",
        ),
        open(
            "nothing is claimed on a login on hold",
            "A",
            vec![
                week("A", 0.0, 110.0).offer().door(Door::Shut),
                week("B", 60.0, 60.0),
            ],
            "3 go to B",
        ),
    ]
}

// [limit.switch] [limit.other-client] [limit.wait]
#[test]
fn every_case_gets_its_answer() {
    let wrong: Vec<String> = cases()
        .iter()
        .filter(|case| case.run(None) != case.answer)
        .map(|case| {
            let answer = case.run(None);
            format!(
                "{}\n  expected {}\n  got      {answer}",
                case.name, case.answer
            )
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_rule_turned_off_changes_some_case() {
    let cases = cases();
    let unseen: Vec<Rule> = RULES
        .iter()
        .copied()
        .filter(|rule| cases.iter().all(|c| c.run(Some(*rule)) == c.answer))
        .collect();
    assert!(unseen.is_empty(), "no case notices {unseen:?}");
}

// Each session that comes takes a part of what is left.
#[test]
fn twenty_sessions_spread_over_the_logins_with_room() {
    let mut logins = [
        week("A", 0.0, 110.0).door(Door::Refused(None)),
        week("B", 40.0, 60.0),
        week("D", 90.0, 130.0),
    ];
    for _ in 0..20 {
        let answer = at_limit(&on("A"), &logins, |_| Offered::Same, NOW);
        let Step::Move(id) = answer.step else {
            panic!("{answer:?}");
        };
        logins.iter_mut().find(|l| l.id == id).unwrap().at_work += 1;
    }
    assert_eq!((logins[1].at_work, logins[2].at_work), (12, 8));
}

#[test]
fn a_login_has_turns_until_what_is_left_counts_as_nothing() {
    let has = |left, resets_in, sessions| {
        let login = week("A", left, resets_in).at_work(sessions);
        login.has_turns(NOW)
    };
    assert!(has(2.0, 40.0, 0) && !has(1.0, 40.0, 0));
    // Several sessions at work use up more between two readings.
    assert!(has(4.0, 40.0, 1) && !has(2.0, 40.0, 1));
    // The reset has passed, and the reading is older.
    assert!(has(0.0, -1.0, 3));
    assert!(!week("A", 50.0, 40.0).five(0.0, 2.0).has_turns(NOW));
}

// [limit.claim]
#[test]
fn the_daemon_claims_what_would_be_lost_or_missed() {
    use Claims::{Asked, LastCall, Unasked};
    let claims = |id: &str, left, resets_in, claims, sessions, ends: Option<f64>| {
        let week = limit(left, resets_in).unwrap();
        pays(client(id), &week, claims, ends.map(hours), sessions, NOW)
    };
    let (far, day) = (110.0, 24.0);
    // Shortly before the limit, for a third of a week and with more than a day to go.
    assert!(claims("A", 1.0, far, Unasked, 1, None));
    assert!(!claims("A", 2.0, far, Unasked, 1, None));
    assert!(claims("A", 3.0, far, Unasked, 4, None));
    assert!(!claims("A", 1.0, 20.0, Unasked, 1, None));
    assert!(!claims("A", 1.0, 20.0, Unasked, 1, Some(day)));
    // Codex starts a new week, so what counts is how much of the old one is ahead.
    assert!(claims("X", 1.0, 6.0 * day, Unasked, 1, None));
    assert!(!claims("X", 0.0, 2.0 * day, Unasked, 1, None));
    // A session asks for less, down to five points.
    assert!(claims("A", 0.0, 20.0, Asked, 1, None));
    assert!(!claims("A", 0.0, 1.0, Asked, 1, None));
    assert!(claims("X", 0.0, 2.0 * day, Asked, 1, None));
    assert!(!claims("X", 0.0, 8.0, Asked, 1, None));
    assert!(claims("A", 10.0, far, Asked, 1, None));
    // The limit of five hours is full, and most of the week is left.
    assert!(!claims("A", 11.0, far, Asked, 1, None));
    assert!(claims("A", 40.0, far, Asked, 1, Some(20.0)));
    // The last call for an offer needs a third of a week.
    assert!(claims("A", 60.0, far, LastCall, 1, Some(2.0)));
    assert!(!claims("A", 70.0, far, LastCall, 1, Some(2.0)));
    assert!(!claims("A", 60.0, 1.0, LastCall, 1, Some(2.0)));
    assert!(claims("X", 30.0, 5.5 * day, LastCall, 1, Some(2.0)));
    assert!(!claims("X", 30.0, 4.0 * day, LastCall, 1, Some(2.0)));
    // In its last hour, whatever comes back.
    assert!(claims("A", 97.0, far, Unasked, 1, Some(0.9)));
    assert!(!claims("A", 97.0, far, Unasked, 1, Some(1.1)));
    assert!(!claims("A", 100.0, far, Unasked, 1, Some(0.9)));
    assert!(claims("X", 30.0, 5.0 * day, Unasked, 1, Some(0.9)));
    assert!(!claims("X", 60.0, 4.0 * day, Unasked, 1, Some(0.9)));
    // Antigravity has none, and nobody knows what a Codex week without a date would give back.
    assert!(!claims("G", 0.0, far, Asked, 1, None));
    let undated = week("X", 0.0, far).undated().week.unwrap();
    assert!(!pays(ProviderKind::Codex, &undated, Asked, None, 1, NOW));
    // Two thirds of a month are ahead.
    let mut month = limit(0.0, 20.0 * day).unwrap();
    month.window_secs = 30 * DAY;
    assert!(pays(ProviderKind::Codex, &month, Unasked, None, 1, NOW));
    month.resets_at_secs = Some(hours(9.0 * day));
    assert!(!pays(ProviderKind::Codex, &month, Unasked, None, 1, NOW));
}

/// Often no time, or one near now, because the rules change there.
fn some_time(until: u64) -> impl Strategy<Value = Option<u64>> {
    prop_oneof![
        1 => Just(None),
        2 => (NOW - HOUR..=NOW + HOUR).prop_map(Some),
        3 => (NOW..NOW + until).prop_map(Some),
    ]
}

fn some_limit() -> impl Strategy<Value = Option<QuotaWindow>> {
    let left = prop_oneof![Just(0), 0..400_u16, 0..2_000_u16, 0..=10_000_u16];
    let resets = some_time(WEEK);
    let limit = (left, resets).prop_map(|(left, resets_at_secs)| QuotaWindow {
        used: BasisPoints(10_000 - left),
        resets_at_secs,
        window_secs: 0,
    });
    proptest::option::of(limit)
}

fn some_login() -> impl Strategy<Value = Login> {
    let client = prop_oneof![
        Just(ProviderKind::Claude),
        Just(ProviderKind::Codex),
        Just(ProviderKind::Antigravity),
        Just(ProviderKind::Grok)
    ];
    let time = || some_time(2 * DAY);
    let door = prop_oneof![
        5 => Just(Door::Open),
        2 => time().prop_map(Door::Refused),
        1 => Just(Door::Shut),
    ];
    let claimed_at = proptest::option::weighted(0.2, NOW - 2 * CLAIM_SECS..=NOW);
    let reset = (time(), claimed_at);
    let reset = reset.prop_map(|(ends, claimed_at)| FreeReset { ends, claimed_at });
    (
        (some_limit(), some_limit(), some_limit()),
        (client, door, proptest::option::of(reset)),
        (proptest::bool::weighted(0.1), any::<bool>(), 0..4_u32),
    )
        .prop_map(|(limits, (client, door, reset), rest)| Login {
            id: AccountId(String::new()),
            client,
            five_hour: limits.0,
            week: limits.1,
            model: limits.2,
            door,
            per_token: rest.0,
            reserve: rest.1,
            at_work: rest.2,
            reset,
        })
}

fn some_pool() -> impl Strategy<Value = (Session, Vec<Login>)> {
    let logins = proptest::collection::vec(some_login(), 1..6);
    let on = proptest::bool::weighted(0.8);
    (
        logins,
        any::<bool>(),
        any::<bool>(),
        (on, on, on),
        prop::sample::select(ProviderKind::ALL.to_vec()),
    )
        .prop_map(|(mut logins, away, opus, settings, rank)| {
            for (login, id) in logins.iter_mut().zip("abcdef".chars()) {
                login.id = AccountId(id.into());
            }
            let client = logins[0].client;
            let session = Session {
                login: logins[0].id.clone(),
                client,
                home: if away { ProviderKind::Claude } else { client },
                opus,
                switch_logins: settings.0,
                other_clients: settings.1,
                order: SubscriptionOrder::default().prefer(rank),
                claim_resets: settings.2,
            };
            (session, logins)
        })
}

fn some_offer(login: &Login) -> Offered {
    match login.id.0.as_str() {
        "b" => Offered::Less(0),
        "d" => Offered::Nothing,
        _ => Offered::Same,
    }
}

proptest! {
    #[test]
    fn the_order_accepts_each_subscription_exactly_once_on_the_wire(
        indices in proptest::collection::vec(0usize..5, 0..7)
    ) {
        let clients = ["codex", "claude", "antigravity", "grok", "opencode"];
        let raw: Vec<_> = indices.iter().map(|i| clients[*i]).collect();
        let value = serde_json::to_value(&raw).unwrap();
        let parsed = serde_json::from_value::<SubscriptionOrder>(value.clone());
        let mut sorted = indices;
        sorted.sort();
        prop_assert_eq!(parsed.is_ok(), sorted == [0, 1, 2] || sorted == [0, 1, 2, 3]);
        if let Ok(order) = parsed {
            let mut expected = raw;
            if expected.len() == 3 { expected.push("grok"); }
            prop_assert_eq!(serde_json::to_value(order).unwrap(), serde_json::json!(expected));
        }
    }

    #[test]
    fn a_session_goes_only_where_it_may((session, logins) in some_pool()) {
        let answer = at_limit(&session, &logins, some_offer, NOW);
        let find = |id: &AccountId| logins.iter().find(|l| l.id == *id).unwrap();
        let full = |limit: &Option<QuotaWindow>| limit.as_ref().is_some_and(|limit| {
            limit.used.0 >= 9_900 && limit.resets_at_secs.is_none_or(|at| at > NOW)
        });
        if let Step::Move(id) | Step::Claim(id) = &answer.step {
            let login = find(id);
            prop_assert!(login.door != Door::Shut);
            if *id != session.login {
                prop_assert!(session.switch_logins && !login.per_token);
                prop_assert!(session.other_clients || login.client == session.client);
                prop_assert!(some_offer(login) != Offered::Nothing);
            }
        }
        match &answer.step {
            Step::Move(id) => {
                let login = find(id);
                prop_assert!(*id != session.login);
                prop_assert!(!full(&login.five_hour) && !full(&login.week) && !full(&login.model));
                prop_assert!(!matches!(login.door, Door::Refused(until) if until.is_none_or(|at| at > NOW)));
                // It takes less only when nothing equal has room.
                let equal = |other: &Login| {
                    some_offer(other) == Offered::Same
                        && other.id != session.login
                        && !other.per_token
                        && (session.other_clients || other.client == session.client)
                        && has_room(other, NOW)
                };
                prop_assert!(some_offer(login) == Offered::Same || !logins.iter().any(equal));
            }
            Step::Claim(id) => {
                let login = find(id);
                let ends = login.week.as_ref().unwrap().resets_at_secs;
                prop_assert!(session.claim_resets && login.reset.is_some());
                prop_assert!(login.client != ProviderKind::Antigravity);
                prop_assert!(ends.is_none_or(|at| at > NOW + HOUR));
                // The daemon never keeps a reset that the list asks for.
                let (week, ends) = (login.week.as_ref().unwrap(), offer_ends(login));
                let sessions = login.at_work + 1;
                prop_assert!(pays(login.client, week, Claims::Asked, ends, sessions, NOW));
            }
            Step::Wait(Some((_, at))) => prop_assert!(*at > NOW),
            Step::Stay | Step::StayWithOpus | Step::Wait(None) => {}
        }
    }

    #[test]
    fn the_order_of_the_logins_changes_nothing(
        ((session, logins), turn) in (some_pool(), 0..6_usize),
    ) {
        let answer = at_limit(&session, &logins, some_offer, NOW);
        let mut turned = logins.clone();
        turned.reverse();
        turned.rotate_left(turn % logins.len());
        prop_assert_eq!(answer, at_limit(&session, &turned, some_offer, NOW));
    }

    #[test]
    fn more_room_never_makes_the_answer_worse(
        ((mut session, mut logins), which, limit, more, claims)
            in (some_pool(), 0..6_usize, 0..3_u8, 0..=10_000_u16, any::<bool>()),
    ) {
        session.claim_resets = claims;
        let before = at_limit(&session, &logins, some_offer, NOW);
        // A free reset is worth less while more is left, so there this holds for the login that
        // the session goes to.
        let which = match &before.step {
            Step::Move(id) if claims => logins.iter().position(|l| l.id == *id).unwrap(),
            Step::Stay | Step::StayWithOpus => 0,
            _ if claims => return Ok(()),
            _ => which % logins.len(),
        };
        let login = &mut logins[which];
        if login.door == Door::Refused(None) {
            return Ok(()); // More room in its meters says less about the reason.
        }
        let limits = [&mut login.five_hour, &mut login.week, &mut login.model];
        let Some(limit) = limits.into_iter().nth(limit.into()).unwrap() else { return Ok(()) };
        limit.used.0 = limit.used.0.saturating_sub(more);
        let after = at_limit(&session, &logins, some_offer, NOW);
        prop_assert!(after.line <= before.line, "{before:?} {after:?}");
        if let (8, 8, Step::Wait(before)) = (before.line, after.line, &before.step)
            && let Some((_, then)) = before
        {
            let Step::Wait(Some((_, at))) = after.step else { panic!("{after:?}") };
            prop_assert!(at <= *then);
        }
    }
}

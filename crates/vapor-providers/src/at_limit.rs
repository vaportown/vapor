// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A login as the list at a limit takes it ([`vapor_core::order`]). The sessions and the daemon
//! describe a login here alone, so they can't see two different ones.

use crate::interrupted::account_held;
use crate::{antigravity, claude_usage, model_cache};
use serde::{Deserialize, Serialize};
use vapor_core::order::{Door, FreeReset, Login};
use vapor_core::ranking::{METER_LIMIT, limit_is_a_guess, operator_hold, window_limited};
use vapor_proto::home::Secs;
use vapor_proto::{
    AccountReadiness, AccountRecord, BasisPoints, ExclusiveSlotMeta, ExclusiveSlotState,
    ProviderKind, QuotaGroup, QuotaWindow, UsageSnapshot,
};

const DAY: Secs = 24 * 3_600;
/// The mark on a login whose last tenth is kept for missions.
pub const RESERVE: &str = "mission_reserve";
const NOTES: &str = "vapor.at_limit";

/// What only the daemon knows about a login. Sessions read it from the list of logins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notes {
    /// Sessions in a turn there, and those that have just come.
    pub at_work: u32,
    /// The free reset that Vapor may claim without the person.
    pub reset: Option<FreeReset>,
}

impl Notes {
    pub fn of(login: &AccountRecord) -> Self {
        let notes = login.facets.get(NOTES).cloned();
        notes
            .and_then(|notes| serde_json::from_value(notes).ok())
            .unwrap_or_default()
    }

    /// Nothing to say leaves the login as it is.
    pub fn put_on(&self, login: &mut AccountRecord) {
        login.facets.remove(NOTES);
        if *self != Self::default() {
            login.facets.insert(NOTES.into(), serde_json::json!(self));
        }
    }
}

/// The limit that a free reset is for. A plan that has one for the month shows it in the place
/// of the five hours.
pub fn week(usage: &UsageSnapshot) -> Option<&QuotaWindow> {
    let month = usage.five_hour.as_ref();
    let month = month.filter(|limit| limit.window_secs > DAY);
    usage.weekly.as_ref().or(month)
}

/// [limit.other-client] A refused model may leave room for another one. Only
/// subscription-wide meters count toward a paid fallback.
pub fn subscriptions_exhausted<'a>(
    accounts: impl IntoIterator<Item = &'a AccountRecord>,
    now: Secs,
) -> bool {
    let mut logins = Vec::new();
    for account in accounts {
        if vapor_core::ranking::unread(account)
            || account
                .usage
                .as_ref()
                .is_some_and(|u| u.observed_at_secs > now)
        {
            return false;
        }
        if vapor_core::ranking::per_token(account) {
            continue;
        }
        // Antigravity can report independent limits. Its summary shows the
        // tightest Gemini window, even when another group has room.
        if account.provider == ProviderKind::Antigravity
            && let Some(usage) = &account.usage
            && !usage.groups.iter().all(|group| {
                group
                    .five_hour
                    .iter()
                    .chain(&group.weekly)
                    .any(|w| vapor_core::order::full_past_short_wait(w, now))
            })
        {
            return false;
        }
        logins.push(describe(account, None, now));
    }
    vapor_core::order::subscriptions_exhausted(&logins, now)
}

/// Describes a login for a session that would run `model` there, such as `opus`.
pub fn describe(login: &AccountRecord, model: Option<&str>, now: Secs) -> Login {
    let usage = login.usage.as_ref();
    // Nobody knows for long what a full meter without a date says.
    let counts = |limit: &&QuotaWindow| {
        limit.used < BasisPoints::FULL
            || limit.resets_at_secs.is_some()
            || usage.is_some_and(|usage| window_limited(limit, usage.observed_at_secs, now))
    };
    let third_party = login.provider == ProviderKind::Antigravity
        && model.is_some_and(|m| {
            vapor_core::choice::family_for(vapor_proto::home::Client::Antigravity, m)
                .is_some_and(|f| f.is_antigravity_third_party())
        });
    let tightest = |limit: fn(&QuotaGroup) -> Option<&QuotaWindow>| {
        let groups = usage.into_iter().flat_map(|usage| &usage.groups);
        let matching = groups.filter(|group| {
            if third_party {
                antigravity::is_third_party_group(group)
            } else {
                antigravity::is_gemini_group(group)
            }
        });
        matching.filter_map(limit).max_by_key(|limit| limit.used)
    };
    let (five_hour, week) = match usage {
        // The first two meters are those of the fullest group, maybe of another maker's models.
        Some(usage) if login.provider == ProviderKind::Antigravity && !usage.groups.is_empty() => (
            tightest(|group| group.five_hour.as_ref()),
            tightest(|group| group.weekly.as_ref()),
        ),
        Some(_) if third_party => (None, None),
        Some(usage) => {
            let (five_hour, week) = (usage.five_hour.as_ref(), week(usage));
            let is_month = usage.weekly.is_none() && week.is_some();
            (five_hour.filter(|_| !is_month), week)
        }
        None => (None, None),
    };
    let own_week = model.and_then(|model| claude_usage::model_weeks(login, Some(model)).next());
    let Notes { at_work, reset } = Notes::of(login);
    Login {
        id: login.id.clone(),
        client: login.provider,
        five_hour: five_hour.filter(counts).cloned(),
        week: week.filter(counts).cloned(),
        model: own_week.filter(counts).cloned(),
        door: door(login, model, third_party, now),
        per_token: false,
        reserve: login.facets.get(RESERVE).and_then(|kept| kept.as_bool()) == Some(true),
        at_work,
        reset,
    }
}

fn door(login: &AccountRecord, model: Option<&str>, third_party: bool, now: Secs) -> Door {
    let away = ExclusiveSlotMeta::from_record(login)
        .is_some_and(|slot| slot.state != ExclusiveSlotState::Active);
    if away || operator_hold(&login.readiness) || account_held(login) {
        return Door::Shut;
    }
    // On Antigravity, a meter-reported limit tracks Gemini; third-party Claude models have
    // their own independent `3p` quota pool.
    let gemini_meter_only = third_party
        && matches!(
            &login.readiness,
            AccountReadiness::Limited { reason, .. } if reason == METER_LIMIT
        );
    match &login.readiness {
        AccountReadiness::Ready => match model {
            Some(model) if model_cache::refused(login, model, now) => Door::Refused(None),
            _ => Door::Open,
        },
        AccountReadiness::Limited { .. } if gemini_meter_only => match model {
            Some(model) if model_cache::refused(login, model, now) => Door::Refused(None),
            _ => Door::Open,
        },
        AccountReadiness::Limited { .. } if limit_is_a_guess(login, now) => Door::Refused(None),
        AccountReadiness::Limited {
            resets_at_secs: at @ Some(_),
            ..
        } => Door::Refused(*at),
        // Without a time, nobody is signed in, or Vapor doesn't know yet who is.
        AccountReadiness::Limited { .. }
        | AccountReadiness::SignedOut
        | AccountReadiness::Held { .. } => Door::Shut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::order::{Offered, Session, Step, at_limit};
    use vapor_core::ranking::{LIMIT_SEEN, METER_LIMIT, hold_readiness};
    use vapor_proto::AccountId;
    use vapor_proto::home::Family;

    const NOW: Secs = 1_800_000_000;
    const HOUR: Secs = 3_600;

    fn limit(left: u16, resets_in: Option<Secs>) -> Option<QuotaWindow> {
        Some(QuotaWindow {
            used: BasisPoints(10_000 - left * 100),
            resets_at_secs: resets_in.map(|at| NOW + at),
            window_secs: 7 * 24 * HOUR,
        })
    }

    fn login(
        id: &str,
        five_hour: Option<QuotaWindow>,
        weekly: Option<QuotaWindow>,
    ) -> AccountRecord {
        let provider = match id.split_once(':').unwrap().0 {
            "claude" => ProviderKind::Claude,
            "codex" => ProviderKind::Codex,
            _ => ProviderKind::Antigravity,
        };
        AccountRecord {
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: NOW - 60,
                five_hour,
                weekly,
                ..Default::default()
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
            facets: Default::default(),
        }
    }

    fn group(login: &mut AccountRecord, name: &str, model: &str, weekly: Option<QuotaWindow>) {
        login.usage.as_mut().unwrap().groups.push(QuotaGroup {
            name: name.into(),
            models: vec![model.into()],
            five_hour: None,
            weekly,
        });
    }

    // [limit.other-client] An unread subscription can have room. A Codex
    // reading with no limits identifies a per-token login instead.
    #[test]
    fn paid_fallback_waits_for_an_unread_subscription() {
        let full = limit(0, Some(2 * HOUR));
        let mut pool = ["claude:a", "codex:b", "agy:c"]
            .map(|id| login(id, None, full.clone()))
            .to_vec();
        pool.push(login("codex:d", None, None));
        assert!(subscriptions_exhausted(&pool, NOW));
        pool[0].usage.as_mut().unwrap().observed_at_secs = NOW + HOUR;
        assert!(!subscriptions_exhausted(&pool, NOW));
        pool[0].usage.as_mut().unwrap().observed_at_secs = NOW;
        pool[3].usage = None;
        assert!(!subscriptions_exhausted(&pool, NOW));
    }

    // [limit.other-client] A full Gemini meter does not speak for another
    // Antigravity allowance, including the one Claude models can use.
    #[test]
    fn paid_fallback_checks_each_antigravity_group() {
        let full = limit(0, Some(2 * HOUR));
        let mut pool = ["claude:a", "codex:b", "agy:c"].map(|id| login(id, None, full.clone()));
        group(&mut pool[2], "gemini", "Gemini Neon", full.clone());
        group(&mut pool[2], "3p", "Claude Opus", limit(75, Some(DAY)));
        assert!(!subscriptions_exhausted(&pool, NOW));
        for (meter, exhausted) in [
            (None, false),
            (limit(0, None), false),
            (limit(0, Some(60)), false),
            (full, true),
        ] {
            pool[2].usage.as_mut().unwrap().groups[1].weekly = meter;
            assert_eq!(subscriptions_exhausted(&pool, NOW), exhausted);
        }
    }

    /// What a session on `own` does there, with every login that can run its model.
    fn answer(own: &str, model: &str, logins: &[AccountRecord]) -> (u8, Step) {
        let logins: Vec<_> = logins
            .iter()
            .map(|login| describe(login, Some(model), NOW))
            .collect();
        let client = logins.iter().find(|l| l.id.0 == own).unwrap().client;
        let session = Session {
            login: AccountId(own.into()),
            client,
            home: client,
            opus: false,
            switch_logins: true,
            other_clients: true,
            order: Default::default(),
            claim_resets: true,
        };
        let answer = at_limit(&session, &logins, |_| Offered::Same, NOW);
        (answer.line, answer.step)
    }

    fn go(id: &str) -> Step {
        Step::Move(AccountId(id.into()))
    }

    // [limit.switch]
    #[test]
    fn one_models_full_week_closes_the_login_for_that_model_alone() {
        let mut own = login("claude:a", None, limit(40, Some(90 * HOUR)));
        group(&mut own, "fable", "fable", limit(0, Some(90 * HOUR)));
        let other = login("claude:b", None, limit(60, Some(100 * HOUR)));
        let logins = [own, other];
        assert_eq!(answer("claude:a", "fable", &logins), (3, go("claude:b")));
        assert_eq!(answer("claude:a", "opus", &logins), (1, Step::Stay));
        // Codex names a group too, but it is about models that no session of Vapor's runs.
        let mut own = login("codex:a", None, limit(40, Some(90 * HOUR)));
        group(&mut own, "astra", "astra", limit(0, Some(90 * HOUR)));
        assert_eq!(answer("codex:a", "astra", &[own]), (1, Step::Stay));
    }

    // [limit.switch]
    #[test]
    fn antigravity_goes_by_the_meters_of_its_gemini_models() {
        // The first two meters show the group that is fullest.
        let mut agy = login("agy:local", None, limit(0, Some(90 * HOUR)));
        group(
            &mut agy,
            "Claude and GPT models",
            "opus",
            limit(0, Some(90 * HOUR)),
        );
        group(
            &mut agy,
            "Gemini Models",
            "neon",
            limit(70, Some(50 * HOUR)),
        );
        assert_eq!(describe(&agy, None, NOW).week, limit(70, Some(50 * HOUR)));
        assert_eq!(answer("agy:local", "neon", &[agy]), (1, Step::Stay));
        let old = login("agy:local", None, limit(0, Some(90 * HOUR)));
        assert_eq!(describe(&old, None, NOW).week, limit(0, Some(90 * HOUR)));
    }

    // [limit.claim]
    #[test]
    fn a_plan_with_one_limit_for_the_month_has_it_as_its_week() {
        let mut month = limit(0, Some(400 * HOUR));
        month.as_mut().unwrap().window_secs = 720 * HOUR;
        let mut row = login("codex:a", month.clone(), None);
        let said = describe(&row, None, NOW);
        assert_eq!((said.five_hour, said.week), (None, month.clone()));
        // Beside a week it stays what it is.
        row.usage.as_mut().unwrap().weekly = limit(40, Some(90 * HOUR));
        let said = describe(&row, None, NOW);
        assert_eq!(
            (said.five_hour, said.week),
            (month, limit(40, Some(90 * HOUR)))
        );
    }

    #[test]
    fn a_full_meter_without_a_date_counts_for_a_quarter_of_an_hour() {
        let mut row = login("claude:a", limit(0, None), limit(60, Some(90 * HOUR)));
        assert_eq!(describe(&row, None, NOW).five_hour, limit(0, None));
        row.usage.as_mut().unwrap().observed_at_secs = NOW - 16 * 60;
        assert_eq!(describe(&row, None, NOW).five_hour, None);
        // One with something left says so for as long as nothing newer is there.
        row.usage.as_mut().unwrap().five_hour = limit(30, None);
        assert_eq!(describe(&row, None, NOW).five_hour, limit(30, None));
    }

    // [limit.wait]
    #[test]
    fn a_login_is_open_refused_or_shut() {
        let limited = |reason: &str, at| AccountReadiness::Limited {
            reason: reason.into(),
            resets_at_secs: at,
        };
        let held = "Held until tomorrow";
        let soon = Some(NOW + HOUR);
        let out = crate::onboarding::signed_out_of_codex();
        for (readiness, week, door) in [
            (AccountReadiness::Ready, 60, Door::Open),
            (limited(METER_LIMIT, soon), 0, Door::Refused(soon)),
            (limited(LIMIT_SEEN, soon), 0, Door::Refused(soon)),
            // No meter is full, so the time only says when Vapor tries again.
            (limited(LIMIT_SEEN, soon), 60, Door::Refused(None)),
            (limited("Restricted", None), 60, Door::Shut),
            (AccountReadiness::SignedOut, 60, Door::Shut),
            (out, 60, Door::Shut),
            (hold_readiness("mine".into(), None), 60, Door::Shut),
            (hold_readiness("mine".into(), soon), 60, Door::Shut),
            (limited(held, soon), 60, Door::Shut),
        ] {
            let mut row = login("codex:a", None, limit(week, Some(90 * HOUR)));
            row.readiness = readiness.clone();
            assert_eq!(describe(&row, None, NOW).door, door, "{readiness:?}");
        }
        // A refusal of one model closes the login for that model until a newer reading.
        let mut row = login("codex:a", None, limit(60, Some(90 * HOUR)));
        assert!(model_cache::note_refusal(&mut row, Family::Astra, NOW - 30));
        assert_eq!(describe(&row, Some("astra"), NOW).door, Door::Refused(None));
        assert_eq!(describe(&row, Some("sol"), NOW).door, Door::Open);
        row.usage.as_mut().unwrap().observed_at_secs = NOW - 10;
        assert_eq!(describe(&row, Some("astra"), NOW).door, Door::Open);
        // Only the owner of the shared Antigravity sign-in can use it.
        let mut agy = login("agy:b", None, limit(60, Some(90 * HOUR)));
        for (state, door) in [
            (ExclusiveSlotState::Active, Door::Open),
            (ExclusiveSlotState::Parked, Door::Shut),
            (ExclusiveSlotState::Switching, Door::Shut),
        ] {
            let slot = ExclusiveSlotMeta {
                state,
                email: None,
                browser_profile: None,
                last_active_at_secs: None,
                last_switch_error: None,
            };
            slot.apply_to_record(&mut agy);
            assert_eq!(describe(&agy, None, NOW).door, door, "{state:?}");
        }
    }

    #[test]
    fn a_session_learns_from_the_daemon_who_works_there_and_what_it_may_claim() {
        let notes = Notes {
            at_work: 3,
            reset: Some(FreeReset {
                ends: Some(NOW + HOUR),
                claimed_at: Some(NOW - 5),
            }),
        };
        let mut row = login("claude:a", None, limit(0, Some(90 * HOUR)));
        assert_eq!(
            Notes::of(&row),
            Notes::default(),
            "an older daemon says nothing"
        );
        notes.put_on(&mut row);
        row.facets.insert(RESERVE.into(), true.into());
        let said = describe(&row, None, NOW);
        assert_eq!(
            (said.at_work, said.reset, said.reserve),
            (3, notes.reset, true)
        );
        // A later daemon may say more, and never less than it knows.
        row.facets
            .insert(NOTES.into(), serde_json::json!({"at_work": 2, "new": 1}));
        assert_eq!(Notes::of(&row).at_work, 2);
        row.facets.insert(NOTES.into(), "damaged".into());
        assert_eq!(Notes::of(&row), Notes::default());
        Notes::default().put_on(&mut row);
        assert!(!row.facets.contains_key(NOTES));
    }

    #[test]
    fn antigravity_third_party_describe_ignores_gemini_meter_limit_and_uses_3p_windows() {
        let mut agy = login("antigravity:a", limit(0, Some(HOUR)), limit(50, Some(DAY)));
        agy.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(NOW + HOUR),
            reason: METER_LIMIT.into(),
        };
        agy.usage.as_mut().unwrap().groups = vec![
            QuotaGroup {
                name: "gemini".into(),
                models: vec!["Gemini Neon".into()],
                five_hour: limit(0, Some(HOUR)),
                weekly: limit(50, Some(DAY)),
            },
            QuotaGroup {
                name: "3p".into(),
                models: vec!["Claude Opus 5.5".into()],
                five_hour: limit(100, Some(5 * HOUR)),
                weekly: limit(99, Some(6 * DAY)),
            },
        ];
        // Gemini model is refused; 3p Claude model is open with 3p windows.
        let gemini = describe(&agy, Some("neon"), NOW);
        assert_eq!(gemini.door, Door::Refused(Some(NOW + HOUR)));
        let opus = describe(&agy, Some("claude opus"), NOW);
        assert_eq!(opus.door, Door::Open);
        assert_eq!(opus.week.as_ref().unwrap().used, BasisPoints(100));
        assert_eq!(opus.five_hour.as_ref().unwrap().used, BasisPoints(0));

        // Without groups, 3p must not fall back to top-level Gemini windows.
        agy.usage.as_mut().unwrap().groups.clear();
        let no_groups = describe(&agy, Some("claude opus"), NOW);
        assert!(no_groups.week.is_none());
        assert!(no_groups.five_hour.is_none());
    }
}

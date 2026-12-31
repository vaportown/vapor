// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What this session does at its limit. The list in [`vapor_core::order`] decides, both when the
//! session looks for another login and while it waits. Here the session says what it runs, and
//! what it knows about each login.

use super::availability::Snapshot;
use super::*;
use vapor_core::choice::release;
use vapor_core::order::{self, Answer, Door, Login, Offered, Session, Step};
use vapor_core::strength::{self, Fit};
use vapor_proto::dispatch::Started;
use vapor_proto::home::Family;
use vapor_proto::settings::Quality;
use vapor_providers::at_limit::describe;
use vapor_providers::model_cache::Lists;

/// The session and every login that it may use, by one reading of the pool.
pub(super) struct Question {
    session: Session,
    logins: Vec<Login>,
    offers: BTreeMap<AccountId, Offered>,
    now: u64,
}

impl Question {
    /// `out` are the logins that the session tried in vain.
    pub(super) fn answer(&self, out: impl Fn(&AccountId) -> bool, use_reserve: bool) -> Answer {
        self.ask(self.logins.iter().cloned().map(|mut login| {
            if login.door == Door::Open && login.id != self.session.login && out(&login.id) {
                login.door = Door::Shut;
            }
            login.reserve &= !use_reserve;
            login
        }))
    }

    /// For a new conversation. The session's own login takes that one too.
    pub(super) fn anew(mut self) -> Self {
        for login in &mut self.logins {
            if login.id == self.session.login && matches!(login.door, Door::Refused(_)) {
                login.door = Door::Open;
            }
        }
        self
    }

    /// Whether the session would go there if it knew no other login.
    pub(super) fn would_take(&self, id: &AccountId) -> bool {
        let alone = self.logins.iter().filter(|login| login.id == *id);
        matches!(self.ask(alone.cloned()).step, Step::Move(_))
    }

    fn ask(&self, logins: impl Iterator<Item = Login>) -> Answer {
        let logins: Vec<_> = logins.collect();
        let offers = |login: &Login| self.offers[&login.id];
        order::at_limit(&self.session, &logins, offers, self.now)
    }

    /// The login whose free reset Vapor is claiming, if the session waits for that, and until
    /// when it does.
    pub(super) fn waits_for_claim(&self, answer: &Answer) -> Option<(AccountId, u64)> {
        let login = match (&answer.step, answer.line) {
            (Step::Claim(login), _) | (Step::Wait(Some((login, _))), 1) => login,
            _ => return None,
        };
        let reset = self.logins.iter().find(|known| known.id == *login)?.reset?;
        let until = reset.claimed_at?.saturating_add(order::CLAIM_SECS);
        (until > self.now).then(|| (login.clone(), until))
    }
}

/// What a session that stays at its limit waits for.
pub(super) struct Waits {
    /// It looks again by then, whatever it sees.
    pub(super) at_most: Duration,
    /// No login has room, and it takes the first one that gets some.
    pub(super) anywhere: bool,
    /// What Vapor knows about the end of the wait, as a sentence.
    pub(super) says: Option<String>,
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// What the person reads about a session that stays at its limit.
    pub(super) fn hold(&self, reason: &str, active: &LivePty, waits: &Waits) -> Status {
        let model = claude_limited_model(&active.screen);
        let misses = self.switch_misses.borrow();
        let says = rotation_failed_headline(reason, model.as_ref(), &misses, waits);
        Status::needs_you(AttentionKind::Limit, says)
    }

    /// What to ask for the session that runs on `own`, a login of `client`.
    pub(super) fn question(
        &self,
        own: &AccountId,
        client: ProviderKind,
        pool: &Snapshot,
        images: bool,
    ) -> Question {
        let now = pool.at;
        let runs_on = pool.accounts.iter().find(|login| login.id == *own);
        let may_use = |login: &&AccountRecord| {
            login.id == *own
                || ranking::admits(login, pool.host(&self.config), &[], images)
                    && login.takes_session_from(runs_on)
        };
        let own_door = self.own_door(&pool.accounts, now);
        let refused = pool.still_limited(self);
        let own_wait = self.own_wait.borrow();
        let (mut logins, mut offers) = (Vec::new(), BTreeMap::new());
        for kind in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            let of_kind = pool.accounts.iter().filter(|login| login.provider == kind);
            let rows: Vec<_> = of_kind.filter(may_use).collect();
            for (row, (offered, family)) in rows.iter().zip(self.offered(client, &rows, pool)) {
                let mut model = family.map(|family| family.name().to_ascii_lowercase());
                // The client's own words about its limit count more than what Vapor knows.
                if kind == client
                    && let Some(named) = pool.limited_models.first()
                    && !(model.as_ref()).is_some_and(|m| pool.limited_models.contains(m))
                {
                    model = Some(named.clone());
                }
                let mut login = describe(row, model.as_deref(), now);
                login.per_token = pool.person_only(&self.config, row, |_| true);
                if login.id == *own {
                    if login.door != Door::Shut || own_door == Door::Open {
                        login.door = own_door;
                    }
                    if let (Door::Refused(_), Some(wait)) = (own_door, &*own_wait) {
                        let read = row.usage.as_ref().map(|usage| usage.observed_at_secs);
                        wait.fill(&mut login, read);
                    }
                } else if login.door == Door::Open && refused.contains(&login.id) {
                    login.door = Door::Refused(None);
                }
                let asked = own_wait
                    .as_ref()
                    .and_then(|wait| wait.claim_of(&login.id, now));
                if asked.is_some() {
                    // Without a claim under way, that one came to nothing.
                    login.reset = login.reset.filter(|reset| reset.claimed_at.is_some());
                }
                offers.insert(login.id.clone(), offered);
                logins.push(login);
            }
        }
        let session = Session {
            login: own.clone(),
            client,
            home: self.home(),
            opus: false,
            switch_logins: pool.allows_switch(&self.config, false),
            other_clients: pool.allows_switch(&self.config, true),
            order: pool.order,
            // The daemon leaves out the resets that Vapor may not claim. A client that only
            // warns has refused nothing.
            claim_resets: self.on_claim_reset.is_some() && own_wait.is_some(),
        };
        Question {
            session,
            logins,
            offers,
            now,
        }
    }

    /// Has the daemon claim the free reset of this login. Its next list says how that went.
    /// False when nobody can be asked.
    pub(super) fn claim_free_reset(&self, login: &AccountId, pool: &Snapshot) -> bool {
        let row = pool.accounts.iter().find(|row| row.id == *login);
        let wait = self.own_wait.borrow();
        let (Some(row), Some(wait), Some(claim)) = (row, &*wait, &self.on_claim_reset) else {
            return false;
        };
        wait.note_claim(login, None);
        wait.note_claim(login, claim(row).map(|answer| answer.status));
        true
    }

    /// What each of these logins of one client offers of the session's work, and the model that
    /// would run there. `client` is the one that the session is in.
    fn offered(
        &self,
        client: ProviderKind,
        rows: &[&AccountRecord],
        pool: &Snapshot,
    ) -> Vec<(Offered, Option<Family>)> {
        let Some(kind) = rows.first().map(|login| login.provider) else {
            return Vec::new();
        };
        let lists = &pool.models;
        if kind != self.home() {
            return self.offered_away(kind, rows, lists);
        }
        let Some(wanted) = self.model_in(kind) else {
            return rows.iter().map(|_| (Offered::Same, None)).collect();
        };
        let groups = lists.groups(rows.iter().copied(), &wanted);
        let some_list_it = rows
            .iter()
            .any(|row| self.lists_it(&row.id, &wanted, lists));
        let offered = rows.iter().map(|row| {
            let place = groups.iter().position(|group| group.contains(&row.id));
            let offered = match place {
                None => Offered::Nothing,
                Some(_) if self.lists_it(&row.id, &wanted, lists) => Offered::Same,
                // On the way home the best that any login lists has to do.
                Some(0) if !some_list_it && client != kind => Offered::Same,
                Some(place) => less(place),
            };
            (offered, Some(wanted.family))
        });
        offered.collect()
    }

    /// Whether a login offers less than the session runs, when that opens again. That is enough
    /// where the session can wait on no login of the client that has its model. It never waits
    /// for one that the person keeps apart from it.
    pub(super) fn opens_with_less_on(
        &self,
        login: &AccountRecord,
        lists: &Lists,
        pool: &Snapshot,
    ) -> bool {
        let Some(wanted) = self.at_home().filter(|_| login.provider == self.home()) else {
            return false;
        };
        let from = self.comes_from();
        let from = (pool.accounts.iter()).find(|login| Some(&login.id) == from.as_ref());
        let has_it = |other: &AccountRecord| {
            let shut = other.readiness == AccountReadiness::SignedOut
                || ranking::operator_hold(&other.readiness)
                || vapor_providers::interrupted::account_held(other)
                || !ranking::admits(other, pool.host(&self.config), &[], false);
            other.provider == login.provider
                && (login.provider != ProviderKind::Antigravity
                    || agy_can_resume(Some(login), other))
                && !shut
                && other.takes_session_from(from)
                && self.lists_it(&other.id, &wanted, lists)
        };
        !self.lists_it(&login.id, &wanted, lists) && pool.accounts.iter().any(has_it)
    }

    /// Whether a login of the client that the session began in has its model at its level: the
    /// release that runs, or a newer one.
    fn lists_it(&self, login: &AccountId, wanted: &Started, lists: &Lists) -> bool {
        let kept = self.kept.borrow();
        let kept = kept.get(&self.home());
        if let Some(kept) = kept.filter(|kept| kept.model().and_then(release).is_some()) {
            return kept.fits(login, lists, wanted);
        }
        // The name of the family alone means its newest release.
        let newest = lists.newest(wanted.family);
        newest.is_none_or(|newest| !lists.lacks(login, &newest.release))
            && wanted.word().is_none_or(|level| {
                let offer = lists.offer(login, wanted.family);
                offer.is_some_and(|offer| offer.efforts.contains(&level))
            })
    }

    /// The same for a client that the session didn't begin in. There the client's own models
    /// stand in for the session's.
    fn offered_away(
        &self,
        kind: ProviderKind,
        rows: &[&AccountRecord],
        lists: &Lists,
    ) -> Vec<(Offered, Option<Family>)> {
        let client = model_cache::client(kind);
        let models = strength::models(client);
        let wish = self.at_home();
        // The person can have picked another model in there.
        let runs = self.model_in(kind).map(|started| started.family);
        let offered = rows.iter().map(|row| {
            let Some(wish) = &wish else {
                return (Offered::Same, runs.or(models.first().copied()));
            };
            let listed = |family| lists.offer(&row.id, family).map(|offer| offer.efforts);
            let Some(found) = strength::counterpart(wish, client, Quality::Best, listed) else {
                return (Offered::Nothing, None);
            };
            let place = models.iter().position(|model| *model == found.runs.family);
            let offered = match found.fit {
                Fit::Same | Fit::Equal => Offered::Same,
                Fit::Weaker => less(place.unwrap_or(0)),
            };
            (offered, runs.or(Some(found.runs.family)))
        });
        offered.collect()
    }
}

fn less(place: usize) -> Offered {
    Offered::Less(u8::try_from(place).unwrap_or(u8::MAX))
}

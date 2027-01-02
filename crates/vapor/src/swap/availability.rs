// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A new sign-in, freed slot, or policy change can make a switch possible before the next
//! reset. Only a parked session samples availability. A sample is a reason
//! to run the normal selection again, never permission to launch or type.

use super::at_limit::{Question, Waits};
use super::*;
use vapor_core::order::{Answer, Step};
use vapor_core::strength::{self, Fit};
use vapor_proto::settings::Quality;
use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};
use vapor_providers::host_identity;
use vapor_providers::model_cache::Lists;

#[derive(Clone)]
pub(super) struct Refusal {
    pub(super) at: u64,
    pub(super) until: u64,
    pub(super) usage: Option<UsageSnapshot>,
}

pub(super) fn windows(usage: &UsageSnapshot) -> impl Iterator<Item = &QuotaWindow> {
    let groups = usage.groups.iter();
    let of_models = groups.flat_map(|group| group.five_hour.iter().chain(&group.weekly));
    usage.five_hour.iter().chain(&usage.weekly).chain(of_models)
}

impl Refusal {
    pub(super) fn after_upgrade(at: u64, until: u64) -> Self {
        Self {
            at,
            until,
            usage: None,
        }
    }

    /// The reading at the refusal is up to a few minutes old and can show room. A later one
    /// that shows a full limit says which limit it was and when it ends.
    fn learn(&mut self, account: &AccountRecord, now: u64) {
        let Some(fresh) = &account.usage else { return };
        let read = fresh.observed_at_secs;
        if read <= self.at || read > now {
            return;
        }
        if let Some(end) = ranking::limit_lifts_at(account, read) {
            self.until = end;
            self.usage = Some(fresh.clone());
        }
    }

    /// Whether the login is open again. The daemon asks the same function about its limits.
    fn renewed(&self, account: &AccountRecord, third_party: bool, now: u64) -> bool {
        let Some(fresh) = &account.usage else {
            return false;
        };
        if account.readiness != AccountReadiness::Ready
            || fresh.observed_at_secs <= self.at
            || fresh.observed_at_secs > now
        {
            return false;
        }
        // When Claude confirms the claim before the new meters arrive,
        // the daemon publishes just the time of that receipt.
        if account.provider == ProviderKind::Claude
            && fresh.groups.is_empty()
            && fresh.five_hour.is_none()
            && fresh.weekly.is_none()
        {
            return true;
        }
        let previous = self
            .usage
            .as_ref()
            .filter(|usage| windows(usage).next().is_some());
        if let Some(old) = previous {
            // A Gemini session on Antigravity is unaffected by a 3p-only limit; a 3p session
            // is not renewed just because Gemini still has room.
            let third_party_only =
                !third_party && vapor_providers::antigravity::only_third_party_limit(account, now);
            return third_party_only
                || vapor_providers::reset_eligibility::session_renewed(
                    account.provider,
                    old,
                    fresh,
                    now,
                );
        }
        let room = windows(fresh).all(|w| {
            w.used < BasisPoints::FULL
                && match w.resets_at_secs {
                    Some(end) => end > now,
                    None => {
                        account.provider != ProviderKind::Antigravity && w.used == BasisPoints::ZERO
                    }
                }
        });
        // Without an old meter, the start of the window itself can prove a reset.
        let begun = windows(fresh).any(|w| {
            w.resets_at_secs.is_some_and(|end| {
                let start = end.saturating_sub(w.window_secs);
                start > self.at && start <= fresh.observed_at_secs
            })
        });
        room && begun
    }
}

/// The last list consulted before a lease request. The time matters if
/// a meter resets while a replacement is still starting.
#[derive(Default)]
pub(super) struct Snapshot {
    pub(super) accounts: Vec<AccountRecord>,
    installation: Option<HostId>,
    pub(super) at: u64,
    same_client: bool,
    own_only: bool,
    pub(super) order: vapor_proto::home::SubscriptionOrder,
    pub(super) paid_fallback: bool,
    pub(super) models: model_cache::Lists,
    /// The Claude models that the limit on the screen is about.
    pub(super) limited_models: Vec<String>,
    /// The logins that the session has tried, and the one that it is on.
    pub(super) out: Vec<AccountId>,
}

/// The logins that the person keeps apart from this session. `own` is the login where it runs or
/// its conversation is, `None` for a new session.
pub(super) fn apart<'a>(
    logins: &'a [AccountRecord],
    own: Option<&'a AccountRecord>,
    config: &RunnerConfig,
    host: &HostId,
) -> impl Iterator<Item = &'a AccountId> {
    // The person can separate a login while a session runs there.
    let latest = |own: &'a AccountRecord| {
        let same = logins.iter().find(|login| login.id == own.id);
        same.unwrap_or(own)
    };
    let own = own.map(latest);
    let is_apart = ranking::kept_apart(logins, own, config.provider, host, &[]);
    let apart = logins.iter().filter(move |login| is_apart(login));
    apart.map(|login| &login.id)
}

pub(super) fn reserved(login: &AccountRecord) -> bool {
    let kept = login.facets.get(vapor_providers::at_limit::RESERVE);
    kept.and_then(serde_json::Value::as_bool) == Some(true)
}

impl Snapshot {
    pub(super) fn host<'a>(&'a self, config: &'a RunnerConfig) -> &'a HostId {
        self.installation.as_ref().unwrap_or(&config.host_id)
    }

    fn read(
        transport: &impl PoolTransport,
        pool: Option<&Path>,
        previous: bool,
        home: Option<&Path>,
    ) -> Result<Self, String> {
        let mut accounts = transport.list_accounts()?;
        // A pin can name this machine by its installation, by its name, or as "local", and the
        // session knows only one of them.
        let installation = vapor_os::paths::local_client_home()
            .and_then(|home| host_identity::load_host_id(&home));
        let name = host_identity::local_hostname();
        for login in &mut accounts {
            if !login.has_agy_profile()
                && host_identity::local_enrollment(login, installation.as_ref(), &name)
            {
                login.pinned_host = None;
            }
        }
        let at = now_secs();
        let same_client = pool.and_then(saved_same_client).unwrap_or(previous);
        Ok(Self {
            // Keep disk reads off the terminal thread. A login with room can lack the model.
            models: home.map(model_cache::Lists::read).unwrap_or_default(),
            paid_fallback: home.is_some_and(|dir| {
                vapor_providers::opencode::wallet::Wallet::for_home(dir)
                    .and_then(|wallet| wallet.snapshot())
                    .is_ok_and(|ledger| ledger.may_fallback())
            }),
            order: home
                .and_then(|dir| vapor_providers::defaults::read(dir).ok().flatten())
                .filter(|p| p.error.is_none())
                .map(|p| p.subscription_order())
                .unwrap_or_default(),
            accounts,
            installation,
            at,
            same_client,
            ..Self::default()
        })
    }

    /// The logins as they are once a lease is there. One can have joined meanwhile.
    pub(super) fn again(&self, transport: &impl PoolTransport) -> Result<Self, String> {
        let mut now = Self::read(transport, None, self.same_client, None)?;
        now.own_only = self.own_only;
        now.order = self.order;
        Ok(now)
    }

    // Run on the selection worker, after waiting for the pool.
    fn refresh_switching(&mut self, reader: Option<&settings::Reader>) {
        self.own_only = reader.is_some_and(|reader| {
            !reader
                .request()
                .blocking_recv()
                .is_ok_and(|(s, _)| s.switch_logins)
        });
    }

    pub(super) fn stay_on_login(&mut self) {
        self.own_only = true;
    }

    /// Which other logins the session may use, both for the watch and the lease.
    pub(super) fn allows_switch(&self, config: &RunnerConfig, other_client: bool) -> bool {
        !self.own_only && (!other_client || (config.allow_cross_provider && !self.same_client))
    }

    /// Whether this login is left to the person, because it is billed per token. Nothing goes
    /// there by itself while one of the others that `count` could take it, not even a full one.
    /// One that nobody has read yet counts as a subscription, and the daemon reads it before the
    /// session goes there. A worker waits for that, because nobody presses Enter for what it
    /// costs.
    pub(super) fn person_only(
        &self,
        config: &RunnerConfig,
        login: &AccountRecord,
        count: impl Fn(&AccountRecord) -> bool,
    ) -> bool {
        let could = |other: &&AccountRecord| {
            let pin = other.pinned_host.as_ref();
            pin.is_none_or(|pin| pin == self.host(config))
                && (other.provider == config.provider
                    || config.allow_cross_provider && !self.same_client)
                && count(other)
        };
        ranking::per_token(login)
            && (config.worker || !ranking::unread(login))
            && !ranking::for_new_work(&self.accounts)
                .into_iter()
                .filter(could)
                .all(ranking::per_token)
    }

    // Use the pool reading that prompted this decision, both while watching
    // for room and when the worker actually requests a lease.
    pub(super) fn still_limited<T: PoolTransport + 'static>(
        &self,
        runner: &PtySessionRunner<T>,
    ) -> Vec<AccountId> {
        let third_party = runner
            .picked()
            .is_some_and(|s| s.family.is_antigravity_third_party());
        let mut limited = runner.limited.borrow_mut();
        limited.retain(|id, refusal| {
            let row = self.accounts.iter().find(|row| &row.id == id);
            if let Some(row) = row {
                refusal.learn(row, self.at);
            }
            refusal.until > self.at
                && !row.is_some_and(|row| refusal.renewed(row, third_party, self.at))
        });
        limited.keys().cloned().collect()
    }
}

/// Why Vapor uses none of its own accord that costs money.
pub(super) fn left_to_the_person(login: &AccountRecord) -> String {
    let name = label(login.display_name());
    format!("{name} shows no limits and can be billed per token, so Vapor leaves it to you.")
}

// The account list omits the policy. The local daemon saves its effective
// choice atomically with the pool. Only the daemon can grant a switch.
fn saved_same_client(path: &Path) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Pool {
        policy: vapor_core::contracts::RoutingPolicy,
    }
    let bytes = std::fs::read(path).ok()?;
    let pool: Pool = serde_json::from_slice(&bytes).ok()?;
    Some(!pool.policy.allow_cross_provider)
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// Whether the session would go on with less on this login of another client: with a
    /// smaller model than the client's first one, or at a lower level. Nobody chose that, so
    /// the session goes to the next login, or waits.
    pub(super) fn runs_less_on(&self, login: &AccountRecord, lists: &Lists) -> bool {
        login.provider != self.config.provider && self.runs_weaker_on(login, lists)
    }

    fn runs_weaker_on(&self, login: &AccountRecord, lists: &Lists) -> bool {
        let home = self.config.provider;
        let ran = || self.kept.borrow().get(&home)?.started(home);
        let best = || strength::start(model_cache::client(home), Quality::Best);
        let found = self.picked().or_else(ran).or_else(best).and_then(|wish| {
            let offered = |family| lists.offer(&login.id, family).map(|offer| offer.efforts);
            let client = model_cache::client(login.provider);
            strength::counterpart(&wish, client, Quality::Best, offered)
        });
        found.is_none_or(|found| found.fit == Fit::Weaker)
    }

    /// Whether a worker that opens again leaves its own login, because that is billed per token
    /// and another one of its client can run the same, maybe after a limit. The conversation
    /// couldn't go to those in `tried`.
    pub(super) fn leaves_paid(
        &self,
        now: &Snapshot,
        own: &AccountRecord,
        tried: &[AccountId],
        lists: &Lists,
    ) -> bool {
        use AccountReadiness::{Held, SignedOut};
        let could = |login: &AccountRecord| {
            let pin = login.pinned_host.as_ref();
            login.provider == own.provider
                && login.takes_session_from(Some(own))
                && pin.is_none_or(|pin| pin == now.host(&self.config))
                && !tried.contains(&login.id)
                && !ranking::per_token(login)
                && !matches!(login.readiness, Held { .. } | SignedOut)
                && !vapor_providers::interrupted::account_held(login)
                && !self.runs_weaker_on(login, lists)
        };
        self.config.worker
            && ranking::per_token(own)
            && now.allows_switch(&self.config, false)
            && now.accounts.iter().any(could)
    }

    fn policy_file(&self) -> Option<PathBuf> {
        if !self.config.allow_cross_provider {
            return None;
        }
        if let Some((home, _)) = &self.config.started {
            return home
                .is_absolute()
                .then(|| crate::daemon::default_state_path(home));
        }
        (self.local_access.is_some() || self.rex_recovery)
            .then(crate::client::LocalPoolStore::default_path)
            .filter(|path| path.is_absolute())
    }

    pub(super) fn sample_for_lease(
        &self,
        req: &AcquireLeaseRequest,
        initial: bool,
        before: &mut Snapshot,
    ) -> Result<(), String> {
        // Sample before asking for a lease. An arrival between a failed
        // request and the wait notice must be new to the next check.
        // Even a pinned client can have logins with different models.
        let opens = initial && self.starts_from().is_some();
        let needs_list = !initial
            || opens
            || self.config.first_login.is_some()
            || self.config.worker
            || self.config.started.is_some()
            || req.provider != ProviderKind::Antigravity
            || req.allow_cross_provider;
        if needs_list {
            let pool = if initial { None } else { self.policy_file() };
            let sample = Snapshot::read(
                self.transport.as_ref(),
                pool.as_deref(),
                before.same_client,
                self.lists_folder().as_deref(),
            )?;
            *before = Snapshot {
                limited_models: std::mem::take(&mut before.limited_models),
                ..sample
            };
            if !initial || opens {
                before.refresh_switching(self.config.settings.as_ref().map(|(reader, _)| reader));
            }
        }
        Ok(())
    }

    /// Looks again when the first login has room by what is known now, and before that at each
    /// reading that opens one.
    pub(super) fn park_at_limit(
        &self,
        active: &AccountRecord,
        images: bool,
        generation: u64,
        before: &Snapshot,
    ) -> Park {
        let watch = Watch::new(self, active, images, before);
        let now = now_secs();
        let name = |id: &AccountId| {
            let login = before.accounts.iter().find(|login| login.id == *id);
            label(login.map_or(&*id.0, |login| login.display_name()))
        };
        let nobody = watch.answer.line == 8 && watch.claim.is_none();
        let (until, says) = match (&watch.claim, &watch.answer.step) {
            (Some((login, at)), _) => {
                let says = format!("Vapor is claiming the free reset of {}.", name(login));
                (Some(*at), Some(says))
            }
            (None, Step::Wait(Some((login, at)))) => {
                let offset = vapor_os::terminal::utc_offset(*at).unwrap_or(0);
                let back = vapor_core::usage_outlook::back(*at, now, offset);
                (Some(*at), Some(format!("{} is {back}.", name(login))))
            }
            _ => (None, None),
        };
        let anywhere = nobody && (says.is_none() || !before.own_only);
        // The person can still choose one that costs money.
        let paid = before.accounts.iter().find(|login| {
            anywhere
                && before.person_only(&self.config, login, |_| true)
                && before.allows_switch(&self.config, login.provider != active.provider)
                && login.takes_session_from(Some(active))
                && ranking::is_account_eligible(login, before.host(&self.config), &[], images, now)
        });
        let paid = paid.map(left_to_the_person);
        let says: Vec<_> = says.into_iter().chain(paid).collect();
        let until = until.map(|at| Duration::from_secs(at.saturating_sub(now)));
        let waits = Waits {
            at_most: rewalk_delay(until, self.config.pace),
            anywhere,
            says: (!says.is_empty()).then(|| says.join(" ")),
        };
        Park::new(waits, generation, watch)
    }
}

pub(super) struct Watch {
    /// What the session does by the last reading.
    pub(super) answer: Answer,
    /// The login whose free reset Vapor is claiming, and until when the session waits for that.
    claim: Option<(AccountId, u64)>,
    /// The logins that the session tried in vain, with the sessions that each had then. One
    /// deserves another try when fewer are left, or once it had no room in between.
    out: BTreeMap<AccountId, (u32, u32)>,
    own_only: bool,
    paid_available: bool,
    pub(super) reserve: bool,
    limited_models: Vec<String>,
    next: Instant,
    pending: Option<mpsc::Receiver<Snapshot>>,
    same_client: bool,
    images: bool,
}

fn sessions(login: &AccountRecord) -> (u32, u32) {
    (login.active_sessions, login.active_frontier_sessions)
}

impl Watch {
    pub(super) fn new<T: PoolTransport + 'static>(
        runner: &PtySessionRunner<T>,
        current: &AccountRecord,
        images: bool,
        before: &Snapshot,
    ) -> Self {
        let question = runner.question(&current.id, current.provider, before, images);
        let tried = before.accounts.iter().filter(|login| {
            // The others have no room at the moment.
            before.out.contains(&login.id) && question.would_take(&login.id)
        });
        let out = tried.map(|login| (login.id.clone(), sessions(login)));
        let mut watch = Self {
            answer: Answer {
                line: 8,
                step: Step::Wait(None),
            },
            claim: None,
            out: out.collect(),
            own_only: before.own_only,
            paid_available: runner.paid_available(current, before),
            reserve: false,
            limited_models: before.limited_models.clone(),
            same_client: before.same_client,
            next: Instant::now(),
            pending: None,
            images,
        };
        watch.ask(&question);
        let first = watch.interval(runner.config.pace);
        watch.next += first;
        watch
    }

    /// Whether the session has somewhere to go, or a free reset to claim.
    fn ask(&mut self, question: &Question) -> bool {
        let answer = |use_reserve| question.answer(|id| self.out.contains_key(id), use_reserve);
        let goes = |answer: &Answer| matches!(answer.step, Step::Move(_));
        let now = answer(false);
        self.reserve = !goes(&now) && goes(&answer(true));
        self.claim = question.waits_for_claim(&now);
        self.answer = now;
        goes(&self.answer) || matches!(self.answer.step, Step::Claim(_)) && self.claim.is_none()
    }

    fn interval(&self, pace: Pace) -> Duration {
        let usual = pace.idle_recheck.max(Duration::from_secs(1));
        // The readings after a claim come within seconds.
        let claims = self.claim.is_some();
        if claims {
            usual.min(Duration::from_secs(5))
        } else {
            usual
        }
    }

    pub(super) fn switching(&mut self, enabled: bool, now: Instant) {
        if !enabled {
            self.reserve = false;
            self.out.clear();
        } else if self.own_only {
            // Ask immediately, even if the next usage poll is twenty seconds away.
            self.next = now;
        }
        self.own_only = !enabled;
    }

    // The PTY owner never waits for the host. One lookup at a time, with
    // the original reset timer still live even if the host stops responding.
    pub(super) fn changed<T: PoolTransport + 'static>(
        &mut self,
        now: Instant,
        runner: &PtySessionRunner<T>,
        current: &AccountRecord,
    ) -> bool {
        if let Some(rx) = &self.pending {
            let result = rx.try_recv();
            if matches!(result, Err(mpsc::TryRecvError::Empty)) {
                return false;
            }
            self.pending = None;
            // A failed read says nothing about any login. Only an unconfirmed offer goes.
            self.reserve = false;
            let changed = result.is_ok_and(|mut sample| {
                sample.own_only = self.own_only;
                sample.limited_models.clone_from(&self.limited_models);
                self.same_client = sample.same_client;
                let question = runner.question(&current.id, current.provider, &sample, self.images);
                self.out.retain(|id, before| {
                    let login = sample.accounts.iter().find(|login| login.id == *id);
                    let as_many = login
                        .map(sessions)
                        .is_some_and(|(all, frontier)| all >= before.0 && frontier >= before.1);
                    as_many && question.would_take(id)
                });
                // [limit.other-client] A refusal can arrive before the full
                // meter. Wake once when it catches up, never on every poll
                // after a failed OpenCode start. The walk checks again.
                let paid = runner.paid_available(current, &sample);
                let new_offer = paid && !self.paid_available;
                self.paid_available = paid;
                self.ask(&question) || new_offer
            });
            self.next = now + self.interval(runner.config.pace);
            return changed;
        }
        if now >= self.next {
            self.next = now + self.interval(runner.config.pace);
            let transport = Arc::clone(&runner.transport);
            let pool = runner.policy_file();
            let previous = self.same_client;
            let home = runner.lists_folder();
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("vapor-availability".into())
                .spawn(move || {
                    if let Ok(sample) = Snapshot::read(
                        transport.as_ref(),
                        pool.as_deref(),
                        previous,
                        home.as_deref(),
                    ) {
                        let _ = tx.send(sample);
                    }
                })
                .is_ok()
            {
                self.pending = Some(rx);
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::LocalPoolStore;

    fn account(id: &str) -> AccountRecord {
        AccountRecord {
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
            facets: Default::default(),
        }
    }

    fn runner() -> PtySessionRunner<LocalPoolStore> {
        let mut config = RunnerConfig::new(ProviderKind::Codex, "/work");
        config.allow_cross_provider = false;
        PtySessionRunner::new(config, LocalPoolStore::in_memory())
    }

    // [limit.other-client] The paid route and the subscription pool obey
    // the same restriction while a session is running.
    #[test]
    fn grok_restrictions_cannot_fall_off_on_a_switch() {
        let pool = Snapshot::default();
        let with = |args: &[&str]| {
            let mut config = RunnerConfig::new(ProviderKind::Grok, "/work");
            config.extra_args = args.iter().map(|s| s.to_string()).collect();
            PtySessionRunner::new(config, LocalPoolStore::in_memory())
        };
        for args in [
            &["--sandbox", "read-only"][..],
            &["--sandbox=workspace"],
            &["--deny", "Shell"],
            &["--tools", "Read"],
            &["--disallowed-tools=Edit"],
            &["--no-subagents"],
            &["--no-memory"],
            &["--disable-web-search"],
            &["--rules", "Read only"],
        ] {
            let runner = with(args);
            assert!(!pool.allows_switch(&runner.config, true), "{args:?}");
        }
        let normal = with(&["--effort", "high", "--", "--sandbox"]);
        assert!(pool.allows_switch(&normal.config, true));
    }

    // [limit.other-client] Read the same files as the selection worker.
    #[test]
    fn paid_fallback_follows_the_saved_order_and_respects_a_separate_login() {
        use vapor_providers::opencode::{allowance::Usd, wallet::Wallet};
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".config/vapor/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "[defaults]\norder = ['codex', 'agy', 'claude']\n").unwrap();
        let root = home.path().join(".local/share/vapor-opencode");
        vapor_os::private_file::create_dir(&root, true).unwrap();
        let wallet = Wallet::inspect(&root).unwrap();
        wallet
            .update(|l| {
                l.connection = Some("ca".repeat(16));
                l.set_limit(Usd::budget("7"));
                Ok(())
            })
            .unwrap();
        let mut runner = runner();
        runner.config.allow_cross_provider = true;
        let pool = LocalPoolStore::in_memory();
        let at = now_secs();
        let login = |id, provider, used| {
            let mut login = account(id);
            login.provider = provider;
            login.usage = Some(UsageSnapshot {
                observed_at_secs: at,
                weekly: Some(QuotaWindow {
                    used,
                    resets_at_secs: Some(at + 2 * 86_400),
                    window_secs: 604_800,
                }),
                ..Default::default()
            });
            pool.upsert_account(login.clone()).unwrap();
            login
        };
        let own = login("codex:a", ProviderKind::Codex, BasisPoints::FULL);
        let load = || Snapshot::read(&pool, None, false, Some(home.path())).unwrap();
        let others = |used| {
            login("claude:b", ProviderKind::Claude, used);
            login("agy:c", ProviderKind::Antigravity, used)
        };
        let first = others(BasisPoints(100));
        let answer = |sample: &Snapshot| {
            runner
                .question(&own.id, own.provider, sample, false)
                .answer(|_| false, true)
        };
        assert_eq!(answer(&load()).step, Step::Move(first.id));
        others(BasisPoints::FULL);
        assert!(!runner.paid_candidate(&own, &load()));
        wallet.update(|l| l.set_fallback(true)).unwrap();
        let mut ready = load();
        assert!(runner.paid_candidate(&own, &ready));
        // A refusal can precede the usage reading. Wait for the meter, then
        // wake the ordinary walk once, even if OpenCode can't start.
        let runner = runner.with_paid_fallback(mpsc::channel().0, |_| async {
            panic!("a meter update must only request a new walk")
        });
        let mut earlier = load();
        let reading = earlier
            .accounts
            .iter_mut()
            .find(|a| a.id == own.id)
            .unwrap();
        reading
            .usage
            .as_mut()
            .unwrap()
            .weekly
            .as_mut()
            .unwrap()
            .used = BasisPoints(9500);
        let mut watch = Watch::new(&runner, &own, false, &earlier);
        let poll = |watch: &mut Watch, sample| {
            let (tx, rx) = mpsc::channel();
            tx.send(sample).unwrap();
            watch.pending = Some(rx);
            watch.changed(Instant::now(), &runner, &own)
        };
        assert!(!poll(&mut watch, earlier));
        assert!(poll(&mut watch, load()));
        assert!(!poll(&mut watch, load()));
        assert!(!poll(&mut Watch::new(&runner, &own, false, &ready), load()));
        // An unpinned login the lease walk can try comes before spending.
        // A login pinned to another machine cannot take this session.
        let mut remote = account("codex:remote");
        remote.host_id = Some(vapor_proto::HostId("other-machine".into()));
        ready.accounts.push(remote.clone());
        assert!(!runner.paid_candidate(&own, &ready));
        ready.accounts.pop();
        remote.pinned_host.clone_from(&remote.host_id);
        ready.accounts.push(remote);
        assert!(runner.paid_candidate(&own, &ready));
        let mut metered = own.clone();
        metered.usage = Some(UsageSnapshot::default());
        assert!(!runner.paid_candidate(&metered, &ready));
        ready.same_client = true;
        assert!(!runner.paid_candidate(&own, &ready));
        let mut separate = own.clone();
        separate.set_sharing(vapor_proto::Sharing::Separate);
        assert!(!runner.paid_candidate(&separate, &load()));
        others(BasisPoints(100));
        assert!(!runner.paid_candidate(&own, &load()));
    }

    // [missions.wait]
    #[test]
    fn no_waiting_session_wakes_for_a_login_billed_per_token() {
        let now = 1_800_000_000;
        let read = |used| {
            Some(UsageSnapshot {
                observed_at_secs: now,
                weekly: Some(QuotaWindow {
                    used,
                    resets_at_secs: Some(now + 300_000),
                    window_secs: 604_800,
                }),
                ..Default::default()
            })
        };
        let mut full = account("codex:full");
        full.usage = read(BasisPoints::FULL);
        let mut runner = runner();
        for worker in [false, true] {
            runner.config.worker = worker;
            // The other login shows a limit, or none, or nobody has read it yet.
            let bare = Some(UsageSnapshot {
                observed_at_secs: now,
                ..Default::default()
            });
            for (usage, goes) in [(read(BasisPoints(0)), true), (bare, false), (None, !worker)] {
                let mut other = account("codex:other");
                other.usage = usage;
                let sample = Snapshot {
                    accounts: vec![full.clone(), other],
                    at: now,
                    ..Default::default()
                };
                let watch = Watch::new(&runner, &full, false, &sample);
                assert_eq!(matches!(watch.answer.step, Step::Move(_)), goes);
            }
        }
    }

    // [limit.wait] Claude Code shows a login that rested as 0% used, without a date.
    #[test]
    fn a_rested_login_without_a_date_is_back_after_its_reset() {
        let now = 1_800_000_000;
        let refusal = now - 120;
        let meter = |(used, reset): (u16, Option<u64>), window_secs| {
            Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: reset,
                window_secs,
            })
        };
        let reading = |at, five_hours, week| UsageSnapshot {
            observed_at_secs: at,
            five_hour: meter(five_hours, 18_000),
            weekly: meter(week, 604_800),
            ..Default::default()
        };
        let (soon, days) = (Some(now + 3_600), Some(now + 300_000));
        // After an upgrade the old meters may be missing. Only the new
        // week's start can prove a reset here, not the idle five hours.
        let unknown = Refusal::after_upgrade(refusal, now + 300_000);
        let mut login = account("claude:b");
        login.provider = ProviderKind::Claude;
        login.usage = Some(reading(now, (0, None), (100, days)));
        assert!(!unknown.renewed(&login, false, now));
        login.usage = Some(reading(now, (0, None), (100, Some(now + 604_800))));
        assert!(unknown.renewed(&login, false, now));
        for (refused, renewed) in [
            // The five hours were full, and the week goes on.
            (
                reading(refusal, (10_000, soon), (4_000, days)),
                reading(now, (0, None), (4_000, days)),
            ),
            // The week was full, and a claimed reset empties both.
            (
                reading(refusal, (6_000, soon), (10_000, days)),
                reading(now, (0, None), (0, None)),
            ),
        ] {
            let mut runner = runner();
            runner.config.provider = ProviderKind::Claude;
            let mut current = account("claude:a");
            current.provider = ProviderKind::Claude;
            let mut other = account("claude:b");
            other.provider = ProviderKind::Claude;
            other.usage = Some(refused.clone());
            runner.note_limited(&other, refusal);
            let mut watch = Watch::new(&runner, &current, false, &Snapshot::default());
            let mut poll = |usage: UsageSnapshot| {
                let mut row = other.clone();
                row.usage = Some(usage);
                let (tx, rx) = mpsc::channel();
                tx.send(Snapshot {
                    accounts: vec![row],
                    at: now,
                    same_client: false,
                    ..Default::default()
                })
                .unwrap();
                watch.pending = Some(rx);
                watch.changed(Instant::now(), &runner, &current)
            };
            // A reading from before the refusal proves nothing, and neither does a full meter.
            assert!(!poll(UsageSnapshot {
                observed_at_secs: refusal,
                ..renewed.clone()
            }));
            assert!(!poll(UsageSnapshot {
                observed_at_secs: now,
                ..refused
            }));
            assert!(poll(renewed));
            assert!(runner.limited.borrow().is_empty());
        }
    }

    // [limit.wait] After a free reset, Claude Code names no reset time for the unused
    // five-hour limit. Its own `/limit-reset` says that "your weekly reset day stays".
    #[test]
    fn a_login_is_back_in_the_walk_after_its_free_reset() {
        let now = 1_800_000_000;
        let (refused, claimed) = (now - 7_200, now - 3_600);
        let week_ends = now + 3 * 86_400;
        let window = |(used, resets_at_secs), window_secs| {
            Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs,
                window_secs,
            })
        };
        let reading = |at, five_hour, weekly| UsageSnapshot {
            observed_at_secs: at,
            five_hour: window(five_hour, 18_000),
            weekly: window(weekly, 604_800),
            ..Default::default()
        };
        let full = (10_000, Some(week_ends));
        let back = |five_hour, weekly| {
            let runner = runner();
            let mut login = account("claude:b");
            login.provider = ProviderKind::Claude;
            login.usage = Some(reading(refused - 60, (4_000, Some(now + 3_600)), full));
            runner.note_limited(&login, refused);
            login.usage = Some(reading(now - 60, five_hour, weekly));
            let pool = Snapshot {
                accounts: vec![login],
                at: now,
                ..Default::default()
            };
            pool.still_limited(&runner).is_empty()
        };
        let unused = back((0, None), (100, Some(claimed + 604_800)));
        let same_end = back((300, Some(now + 14_400)), (100, Some(week_ends)));
        assert_eq!((unused, same_end), (true, true));
        // A new date or a rollover of the other meter cannot release this week.
        assert!(!back((0, None), (9_501, Some(claimed + 604_800))));
        assert!(back((0, None), (9_500, Some(week_ends))));
    }

    // [limit.wait] Claude can acknowledge a claim before the meters are available.
    #[test]
    fn a_receipt_after_the_refusal_reopens_only_a_ready_claude_login() {
        let refusal = Refusal::after_upgrade(100, 500);
        let mut row = account("claude:b");
        row.provider = ProviderKind::Claude;
        for at in [99, 100, 101, 103] {
            row.usage = Some(UsageSnapshot {
                observed_at_secs: at,
                ..Default::default()
            });
            assert_eq!(refusal.renewed(&row, false, 102), at == 101);
        }
        row.usage.as_mut().unwrap().observed_at_secs = 101;
        row.readiness = AccountReadiness::Held {
            reason: "hold".into(),
        };
        assert!(!refusal.renewed(&row, false, 102));
        row.readiness = AccountReadiness::Ready;
        row.provider = ProviderKind::Codex;
        assert!(!refusal.renewed(&row, false, 102));
    }

    // [limit.wait] The daemon can learn of a reset before our fallback timer expires.
    #[test]
    fn a_new_window_wakes_the_session_and_puts_the_login_back_in_the_walk() {
        let mut runner = runner();
        runner.config.allow_cross_provider = true;
        let current = account("codex:a");
        let mut other = account("antigravity:work");
        other.provider = ProviderKind::Antigravity;
        let now = 1_800_000_000;
        let refusal = now - 120;
        let old = now + 3_600;
        let new = now + 18_000;
        let reading = |at, used, reset| UsageSnapshot {
            observed_at_secs: at,
            five_hour: Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: Some(reset),
                window_secs: 18_000,
            }),
            ..Default::default()
        };
        other.usage = Some(reading(refusal - 60, 9_900, old));
        runner.note_limited(&other, refusal);
        let mut watch = Watch::new(&runner, &current, false, &Snapshot::default());
        let mut poll = |row: &AccountRecord| {
            let (tx, rx) = mpsc::channel();
            tx.send(Snapshot {
                accounts: vec![row.clone()],
                at: now,
                same_client: false,
                ..Default::default()
            })
            .unwrap();
            watch.pending = Some(rx);
            watch.changed(Instant::now(), &runner, &current)
        };
        for usage in [
            None,
            Some(reading(refusal, 600, new)),
            Some(reading(now + 1, 600, new)),
            // Less than five points lower proves nothing, not even with a new reset time.
            Some(reading(now, 9_401, new)),
            Some(reading(now, 10_000, new)),
        ] {
            other.usage = usage;
            assert!(!poll(&other));
        }
        other.usage = Some(reading(now, 600, new));
        other.readiness = AccountReadiness::Held {
            reason: "hold".into(),
        };
        assert!(!poll(&other));
        assert!(runner.limited.borrow().contains_key(&other.id));
        other.readiness = AccountReadiness::Ready;
        assert!(poll(&other));
        assert!(runner.limited.borrow().is_empty());

        // With no meter to compare, a window that began after the refusal is enough.
        let unknown = Refusal::after_upgrade(refusal, old);
        assert!(unknown.renewed(&other, false, now));
        other.usage = Some(reading(now, 600, old));
        assert!(!unknown.renewed(&other, false, now));
    }

    // [limit.wait] Antigravity too can give usage back without a new reset time.
    #[test]
    fn an_antigravity_login_is_back_when_the_limit_that_was_full_fell() {
        let now = 1_800_000_000;
        let (refused, end) = (now - 120, now + 3_600);
        let window = |used, window_secs| {
            Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: Some(end),
                window_secs,
            })
        };
        let login = |at, (gemini, others): (u16, u16)| {
            let group = |name: &str, used| vapor_proto::QuotaGroup {
                name: name.into(),
                models: Vec::new(),
                five_hour: window(100, 18_000),
                weekly: window(used, 604_800),
            };
            let mut row = account("antigravity:work");
            row.provider = ProviderKind::Antigravity;
            row.usage = Some(UsageSnapshot {
                observed_at_secs: at,
                five_hour: window(100, 18_000),
                weekly: window(gemini, 604_800),
                groups: vec![group("gemini", gemini), group("3p", others)],
                ..Default::default()
            });
            row
        };
        for (before, after, open) in [
            ((10_000, 2_000), (9_500, 2_000), true),
            ((10_000, 2_000), (9_501, 2_000), false),
            ((10_000, 2_000), (10_000, 0), false),
            // Only the Claude and GPT models have no room.
            ((10_000, 10_000), (600, 10_000), true),
            ((2_000, 10_000), (2_000, 10_000), true),
        ] {
            let refusal = Refusal {
                at: refused,
                until: end,
                usage: login(refused - 60, before).usage,
            };
            let renewed = refusal.renewed(&login(now, after), false, now);
            assert_eq!(renewed, open, "from {before:?} to {after:?}");
        }
        // A parked 3p session is not renewed when only Gemini has room while 3p is still full.
        let tp_refusal = Refusal {
            at: refused,
            until: end,
            usage: login(refused - 60, (2_000, 10_000)).usage,
        };
        assert!(!tp_refusal.renewed(&login(now, (2_000, 10_000)), true, now));
    }

    // [limit.wait] A login with room can have used up the week of the session's own model.
    #[test]
    fn an_early_reset_of_the_sessions_own_model_wakes_it() {
        let now = 1_800_000_000;
        let mut runner = runner();
        runner.config.provider = ProviderKind::Claude;
        let opus = vapor_proto::dispatch::Started::new(vapor_proto::home::Family::Opus, None);
        runner.config.started = Some(("/home".into(), opus));
        let mut current = account("claude:a");
        current.provider = ProviderKind::Claude;
        let pool = |used, reset| {
            let mut other = account("claude:b");
            other.provider = ProviderKind::Claude;
            let week = QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: Some(reset),
                window_secs: 604_800,
            };
            other.usage = Some(UsageSnapshot {
                observed_at_secs: now,
                groups: vec![vapor_proto::QuotaGroup {
                    name: "opus".into(),
                    models: vec!["opus".into()],
                    five_hour: None,
                    weekly: Some(week),
                }],
                ..Default::default()
            });
            Snapshot {
                accounts: vec![other],
                at: now,
                same_client: false,
                ..Default::default()
            }
        };
        let full = pool(10_000, now + 300_000);
        let mut watch = Watch::new(&runner, &current, false, &full);
        let (tx, rx) = mpsc::channel();
        tx.send(pool(0, now + 604_800)).unwrap();
        watch.pending = Some(rx);
        assert!(watch.changed(Instant::now(), &runner, &current));
    }

    // [limit.wait] Vapor reads a login every few minutes, so at a refusal its reading often
    // still shows room.
    #[test]
    fn a_login_whose_reading_lagged_at_the_refusal_is_back_after_its_reset() {
        let now = 1_800_000_000;
        let (refused, reset) = (now - 900, now - 120);
        let window = |used, resets_at_secs, window_secs| {
            Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: Some(resets_at_secs),
                window_secs,
            })
        };
        let reading = |at, used, reset| UsageSnapshot {
            observed_at_secs: at,
            five_hour: window(used, reset, 18_000),
            weekly: window(4_100, now + 300_000, 604_800),
            ..Default::default()
        };
        let runner = runner();
        let mut login = account("claude:b");
        login.provider = ProviderKind::Claude;
        login.usage = Some(reading(refused - 170, 9_300, reset));
        runner.note_limited(&login, refused);
        let limited = |login: &AccountRecord, at| {
            let pool = Snapshot {
                accounts: vec![login.clone()],
                at,
                ..Default::default()
            };
            !pool.still_limited(&runner).is_empty()
        };
        // The next reading agrees with the client and names the end.
        login.usage = Some(reading(refused + 10, 10_000, reset));
        assert!(limited(&login, refused + 11));
        // The five hours after that end are new, and Vapor has read them.
        login.usage = Some(reading(reset + 60, 0, reset + 18_000));
        assert!(
            !limited(&login, now),
            "a login with room stays off the list"
        );
    }

    // [limit.wait] The shared limit ends long before the full week of one Claude model. The other
    // models have room again, and a session on the full one is kept away by that model's meter.
    #[test]
    fn a_full_week_of_one_model_keeps_no_login_out() {
        let mut runner = runner();
        runner.config.provider = ProviderKind::Claude;
        let now = 1_800_000_000;
        let refused = now - 4 * 3_600;
        let monday = now + 3 * 86_400;
        let window = |used, end, span| {
            Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: Some(end),
                window_secs: span,
            })
        };
        let reading = |at, five_hours, end| UsageSnapshot {
            observed_at_secs: at,
            five_hour: window(five_hours, end, 18_000),
            weekly: window(4_000, monday, 604_800),
            groups: vec![vapor_proto::QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: window(10_000, monday, 604_800),
            }],
            ..Default::default()
        };
        let mut login = account("claude:b");
        login.provider = ProviderKind::Claude;
        login.usage = Some(reading(refused - 60, 10_000, now - 3_600));
        runner.note_limited(&login, refused);
        // The daemon's last reading is from before the refusal. The end alone opens the login.
        let pool = |at| Snapshot {
            accounts: vec![login.clone()],
            at,
            ..Default::default()
        };
        assert_eq!(pool(now - 3_601).still_limited(&runner), [login.id.clone()]);
        assert!(pool(now).still_limited(&runner).is_empty());
    }

    // [limit.wait] A wrapper that updates itself hands over only when it expects each limit to
    // end. An hour later the readings know better: this login has room.
    #[test]
    fn a_login_with_room_is_back_soon_after_an_update() {
        let now = now_secs();
        let days = now + 3 * 86_400;
        let window = |used, end, span| {
            Some(QuotaWindow {
                used: BasisPoints(used),
                resets_at_secs: end,
                window_secs: span,
            })
        };
        let open = [
            // 0.7.85 takes the end of a single model's week for the end of the login's limit.
            (100, 10_000),
            // A free reset shortly before the update. Claude keeps the day on which the week ends.
            (100, 100),
            // This one is still full.
            (10_000, 100),
        ]
        .map(|(week, fable)| {
            let runner = runner();
            // What 0.7.85 writes, without a terminal behind it.
            let handed: handover::Handover = serde_json::from_value(serde_json::json!({
                "protocol": 1, "from_version": "0.7.85", "session_id": "s1",
                "master_fd": -1, "child_pid": 1,
                "lease": {
                    "token": 1, "session_id": "s1", "host_id": "here", "account_id": "claude:a",
                    "provider": "claude", "tier": "frontier",
                    "acquired_at_secs": now, "expires_at_secs": now + 60,
                },
                "account_id": "claude:a", "swap_epoch": 1,
                "client": {
                    "provider": "claude", "program": "claude", "cwd": "/work", "home": null,
                    "started_at_ms": 1, "explicit_id": null, "native_id": null, "collect": false,
                    "index_metadata": false, "modes": [], "review_route": "native",
                    "resumed": null, "forks": false,
                },
                "host": {"attrs": null, "modes": null},
                "reports": {"wrapper": null, "session_token": null, "enrollment": null},
                "access_key": null,
                "limited": {"claude:b": days},
            }))
            .unwrap();
            let no_terminal = runner.adopt_handed(&handed).err().unwrap();
            assert!(no_terminal.contains("not a terminal"), "{no_terminal}");

            let mut login = account("claude:b");
            login.provider = ProviderKind::Claude;
            login.usage = Some(UsageSnapshot {
                observed_at_secs: now + 3_540,
                five_hour: window(0, None, 18_000),
                weekly: window(week, Some(days), 604_800),
                groups: vec![vapor_proto::QuotaGroup {
                    name: "fable".into(),
                    models: vec!["fable".into()],
                    five_hour: None,
                    weekly: window(fable, Some(days), 604_800),
                }],
                ..Default::default()
            });
            let pool = Snapshot {
                accounts: vec![login],
                at: now + 3_600,
                ..Default::default()
            };
            pool.still_limited(&runner).is_empty()
        });
        assert_eq!(open, [true, true, false]);
    }

    // [limit.wait] A login with room can have used up the week of the session's own model. The
    // week of another model says nothing about it.
    #[test]
    fn a_parked_session_waits_for_its_own_model_only() {
        let mut runner = runner();
        runner.config.provider = ProviderKind::Claude;
        let opus = vapor_proto::dispatch::Started::new(vapor_proto::home::Family::Opus, None);
        runner.config.started = Some(("/home".into(), opus));
        let mut current = account("claude:a");
        current.provider = ProviderKind::Claude;
        for (model, known) in [("opus", true), ("fable", false)] {
            let now = now_secs();
            let mut other = account("claude:b");
            other.provider = ProviderKind::Claude;
            other.usage = Some(UsageSnapshot {
                observed_at_secs: now,
                groups: vec![vapor_proto::QuotaGroup {
                    name: model.into(),
                    models: vec![model.into()],
                    five_hour: None,
                    weekly: Some(QuotaWindow {
                        used: BasisPoints::FULL,
                        resets_at_secs: Some(now + 7_200),
                        window_secs: 604_800,
                    }),
                }],
                ..Default::default()
            });
            let before = Snapshot {
                accounts: vec![other],
                at: now,
                ..Default::default()
            };
            let wait = runner
                .park_at_limit(&current, false, 1, &before)
                .waits
                .at_most;
            let unknown = runner.config.pace.rewalk_unknown;
            assert_eq!(wait > unknown, known, "{model}: {wait:?}");
        }
    }

    // [limit.wait] Claude confirmed a free reset before it showed the new numbers.
    #[test]
    fn only_a_fresh_claude_reset_can_end_the_wait_without_meters() {
        for provider in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            let mut own = account("own");
            own.provider = provider;
            let mut runner = runner();
            runner.config.provider = provider;
            runner
                .own_wait
                .replace(Some(own_login::OwnWait::new(&own, 100, None, 0)));
            let returned =
                |login: &AccountRecord| runner.own_login_returned(std::slice::from_ref(login), 102);
            assert!(!returned(&own));
            for at in [100, 103, 101] {
                own.usage = Some(UsageSnapshot {
                    observed_at_secs: at,
                    ..Default::default()
                });
                own.readiness = AccountReadiness::Limited {
                    reason: "weekly limit".into(),
                    resets_at_secs: Some(500),
                };
                assert!(!returned(&own));
                own.readiness = AccountReadiness::Ready;
                let ready = provider == ProviderKind::Claude && at == 101;
                assert_eq!(returned(&own), ready, "{provider:?} at {at}");
                assert_eq!(runner.own_ready(Instant::now()), ready);
            }
        }
    }

    #[test]
    fn own_reset_is_visible_even_when_the_other_logins_are_not() {
        // [limit.wait] The watch must still sample the running login.
        for provider in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            let mut current = account("own");
            current.provider = provider;
            let mut spare = account("spare");
            spare.provider = provider;
            let mut reserve = account("reserve");
            reserve.provider = provider;
            reserve.facets.insert("mission_reserve".into(), true.into());
            for own_only in [true, false] {
                let mut runner = runner();
                runner.config.provider = provider;
                runner
                    .own_wait
                    .replace(Some(own_login::OwnWait::new(&current, 100, None, 0)));
                let before = Snapshot {
                    own_only,
                    ..Default::default()
                };
                let mut watch = Watch::new(&runner, &current, false, &before);
                let mut fresh = current.clone();
                fresh.usage = Some(UsageSnapshot {
                    observed_at_secs: 101,
                    five_hour: Some(QuotaWindow {
                        used: BasisPoints(600),
                        resets_at_secs: Some(18_101),
                        window_secs: 18_000,
                    }),
                    ..Default::default()
                });
                let (tx, rx) = mpsc::channel();
                tx.send(Snapshot {
                    accounts: vec![fresh, spare.clone(), reserve.clone()],
                    at: 101,
                    ..Default::default()
                })
                .unwrap();
                watch.pending = Some(rx);
                // The session goes on here, so it has no reason to look at the others.
                assert!(!watch.changed(Instant::now(), &runner, &current));
                assert_eq!((&watch.answer.step, watch.reserve), (&Step::Stay, false));
                assert!(runner.own_ready(Instant::now()), "{provider:?}");
            }
        }
    }

    // [limit.wait] [usage.same-files]
    #[test]
    fn a_session_beside_a_separate_login_waits_for_its_own() {
        let runner = runner();
        let now = now_secs();
        let [mut work, home, other] = ["a", "b", "c"].map(account);
        work.set_sharing(vapor_proto::Sharing::Separate);
        let mut pool = Snapshot {
            accounts: vec![work, home, other],
            at: now,
            ..Default::default()
        };
        let goes = |pool: &Snapshot, from: &str| {
            let from = AccountId(from.into());
            let question = runner.question(&from, ProviderKind::Codex, pool, false);
            question.answer(|_| false, false).step
        };
        let c = AccountId("c".into());
        assert_eq!(goes(&pool, "a"), Step::Wait(None));
        assert_eq!(goes(&pool, "b"), Step::Move(c.clone()));
        // It also waits only for the end of a limit where it can go.
        pool.accounts[2].readiness = AccountReadiness::Limited {
            resets_at_secs: Some(now + 90),
            reason: "weekly".into(),
        };
        assert_eq!(goes(&pool, "a"), Step::Wait(None));
        assert_eq!(goes(&pool, "b"), Step::Wait(Some((c, now + 90))));
    }

    #[test]
    fn only_a_usable_alternative_can_wake_a_parked_session() {
        let account = |id: &str| {
            let mut login = account(id);
            login.usage = Some(UsageSnapshot {
                weekly: Some(QuotaWindow {
                    used: BasisPoints(0),
                    resets_at_secs: None,
                    window_secs: 604_800,
                }),
                ..Default::default()
            });
            login
        };
        let mut runner = runner();
        let current = account("a");
        let mut other = account("b");
        other.provider = ProviderKind::Claude;
        let mut pinned = account("c");
        pinned.pinned_host = Some(vapor_proto::HostId("other-host".into()));
        let mut text_only = account("d");
        text_only.supports_images = false;
        let mut signed_out = account("e");
        signed_out.readiness = AccountReadiness::SignedOut;
        let refused = account("f");
        runner.note_limited(&refused, now_secs());
        let pool = Snapshot {
            accounts: vec![
                current.clone(),
                other,
                pinned,
                text_only,
                signed_out,
                refused,
            ],
            at: now_secs(),
            same_client: false,
            ..Default::default()
        };
        let goes = |runner: &PtySessionRunner<_>, images| {
            let question = runner.question(&current.id, current.provider, &pool, images);
            question.answer(|_| false, false).step
        };
        let to = |id: &str| Step::Move(AccountId(id.into()));
        assert!(matches!(goes(&runner, true), Step::Wait(_)));
        assert_eq!(goes(&runner, false), to("d"));
        runner.config.allow_cross_provider = true;
        assert_eq!(goes(&runner, true), to("b"));
    }

    // [limit.other-client] On Linux an imported login can be pinned to the machine by its name.
    #[test]
    fn a_login_pinned_to_this_machine_by_its_name_wakes_a_parked_session() {
        let mut runner = runner();
        runner.config.allow_cross_provider = true;
        runner.config.host_id = vapor_proto::HostId("local".into());
        let pool = LocalPoolStore::in_memory();
        let named = |id: &str, host: String| {
            let mut login = account(id);
            login.provider = ProviderKind::Antigravity;
            login.pinned_host = Some(vapor_proto::HostId(host));
            login
        };
        let here = named("agy:here", vapor_providers::host_identity::local_hostname());
        for login in [&here, &named("agy:there", "another-machine".into())] {
            pool.upsert_account(login.clone()).unwrap();
        }
        let sample = Snapshot::read(&pool, None, false, None).unwrap();
        let question = runner.question(&AccountId("a".into()), ProviderKind::Codex, &sample, false);
        assert_eq!(
            question.answer(|_| false, false).step,
            Step::Move(here.id.clone())
        );
        assert_eq!(
            question.answer(|id| *id == here.id, false).step,
            Step::Wait(None)
        );
    }

    // [missions.reserve] [limit.wait]
    #[test]
    fn the_offer_tracks_usable_reserves_and_wakes_when_the_reserve_is_released() {
        let mut runner = runner();
        runner.config.allow_cross_provider = true;
        let mut other = account("claude:b");
        other.provider = ProviderKind::Claude;
        other.facets.insert("mission_reserve".into(), true.into());
        other.usage = Some(UsageSnapshot {
            observed_at_secs: 100,
            five_hour: Some(QuotaWindow {
                used: BasisPoints(9_500),
                resets_at_secs: Some(18_000),
                window_secs: 18_000,
            }),
            ..Default::default()
        });
        let poll = |runner: &PtySessionRunner<LocalPoolStore>,
                    watch: &mut Watch,
                    current: &AccountRecord,
                    row: &AccountRecord,
                    same_client| {
            let (tx, rx) = mpsc::channel();
            tx.send(Snapshot {
                at: 100,
                accounts: vec![row.clone()],
                same_client,
                ..Default::default()
            })
            .unwrap();
            watch.pending = Some(rx);
            watch.changed(Instant::now(), runner, current)
        };
        let codex = account("codex:a");
        let mut watch = Watch::new(&runner, &codex, true, &Snapshot::default());
        assert!(!poll(&runner, &mut watch, &codex, &other, true));
        assert!(!watch.reserve);
        assert!(!poll(&runner, &mut watch, &codex, &other, false));
        assert!(watch.reserve);

        runner.config.provider = ProviderKind::Claude;
        let mut current = account("claude:a");
        current.provider = ProviderKind::Claude;
        let mut watch = Watch::new(&runner, &current, true, &Snapshot::default());
        let poll =
            |watch: &mut Watch, row: &AccountRecord| poll(&runner, watch, &current, row, false);
        other.supports_images = false;
        assert!(!poll(&mut watch, &other));
        assert!(!watch.reserve);
        other.supports_images = true;
        other
            .usage
            .as_mut()
            .unwrap()
            .groups
            .push(vapor_proto::QuotaGroup {
                name: "opus".into(),
                models: vec!["opus".into()],
                five_hour: None,
                weekly: Some(QuotaWindow {
                    used: BasisPoints::FULL,
                    resets_at_secs: Some(60_000),
                    window_secs: 604_800,
                }),
            });
        watch.limited_models = vec!["opus".into()];
        assert!(!poll(&mut watch, &other));
        assert!(!watch.reserve);
        watch.limited_models = vec!["sonnet".into()];
        assert!(!poll(&mut watch, &other));
        assert!(watch.reserve);
        other.readiness = AccountReadiness::SignedOut;
        assert!(!poll(&mut watch, &other));
        assert!(!watch.reserve);
        other.readiness = AccountReadiness::Ready;
        assert!(!poll(&mut watch, &other));
        assert!(watch.reserve);
        let (tx, rx) = mpsc::channel();
        drop(tx);
        watch.pending = Some(rx);
        assert!(!watch.changed(Instant::now(), &runner, &current));
        assert!(!watch.reserve);
        assert!(!poll(&mut watch, &other));
        assert!(watch.reserve);

        other.facets.clear();
        assert!(poll(&mut watch, &other));
        assert!(!watch.reserve);
    }

    #[test]
    fn allowing_another_client_wakes_a_parked_session_without_a_login_change() {
        let home = tempfile::tempdir().unwrap();
        let path = crate::daemon::default_state_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let save = |allow| {
            let policy = vapor_core::contracts::RoutingPolicy {
                allow_cross_provider: allow,
                ..Default::default()
            };
            std::fs::write(&path, serde_json::json!({"policy": policy}).to_string()).unwrap();
        };
        let mut runner = runner();
        runner.config.provider = ProviderKind::Claude;
        runner.config.allow_cross_provider = true;
        let saved = home.path().join(vapor_proto::settings::Saved::FILE);
        let reader = settings::Reader::start(
            &runner.config,
            Permissions::default(),
            true,
            Some(home.path().to_owned()),
            |_| None,
        )
        .unwrap();
        let initial = reader.request().blocking_recv().unwrap().0;
        runner.config.use_settings(reader, initial);
        runner.config.started = Some((
            home.path().into(),
            vapor_proto::dispatch::Started::new(vapor_proto::home::Family::Opus, None),
        ));
        let mut current = account("claude:a");
        current.provider = ProviderKind::Claude;
        runner.transport.upsert_account(current.clone()).unwrap();
        runner.transport.upsert_account(account("codex:b")).unwrap();
        save(false);
        let mut before = Snapshot::default();
        let request = AcquireLeaseRequest {
            session_id: runner.config.session_id.clone(),
            host_id: runner.config.host_id.clone(),
            provider: current.provider,
            tier: runner.config.tier,
            exclude_accounts: vec![current.id.clone()],
            allow_cross_provider: true,
            allow_model_fallback: false,
            has_queued_images: false,
            ttl_secs: 300,
        };
        runner
            .sample_for_lease(&request, false, &mut before)
            .unwrap();
        let mut watch = runner.park_at_limit(&current, false, 1, &before).watch;
        let goes = |watch: &Watch| match &watch.answer.step {
            Step::Move(to) => Some(to.0.clone()),
            _ => None,
        };
        assert_eq!(goes(&watch), None);
        let poll = |watch: &mut Watch| {
            // Wait for the worker's answer without sleeping or racing the next tick.
            let reader = &runner.config.settings.as_ref().unwrap().0;
            let settings = reader.request().blocking_recv().unwrap().0;
            let waking = watch.own_only && settings.switch_logins;
            let at = Instant::now();
            watch.switching(settings.switch_logins, at);
            if waking {
                assert_eq!(watch.next, at);
            }
            let now = watch.next;
            assert!(!watch.changed(now, &runner, &current));
            let sample = watch.pending.take().unwrap().recv().unwrap();
            let (tx, rx) = mpsc::channel();
            tx.send(sample).unwrap();
            watch.pending = Some(rx);
            watch.changed(now, &runner, &current)
        };
        assert!(!poll(&mut watch));
        std::fs::write(&path, b"{").unwrap();
        assert!(!poll(&mut watch), "a failed read preserves the last policy");
        save(true);
        assert!(poll(&mut watch));
        assert_eq!(goes(&watch).as_deref(), Some("codex:b"));
        // [settings.now] A mission follows both settings, including while parked.
        std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
        std::fs::write(&saved, r#"{"switch-logins":false}"#).unwrap();
        let mut spare = account("claude:b");
        spare.provider = current.provider;
        runner.transport.upsert_account(spare.clone()).unwrap();
        assert!(!poll(&mut watch));
        assert_eq!(goes(&watch), None);
        std::fs::remove_file(&saved).unwrap();
        std::fs::create_dir(&saved).unwrap();
        assert!(
            !poll(&mut watch),
            "keep the last good value on a read failure"
        );
        std::fs::remove_dir(&saved).unwrap();
        std::fs::write(&saved, r#"{"switch-logins":true}"#).unwrap();
        assert!(poll(&mut watch));
        assert_eq!(goes(&watch), Some(spare.id.0.clone()));
        // Once it has tried that one in vain, only the other client is left.
        watch.out.insert(spare.id.clone(), (0, 0));
        assert!(poll(&mut watch));
        assert_eq!(goes(&watch).as_deref(), Some("codex:b"));
        save(false);
        assert!(!poll(&mut watch));
        assert!(runner.transport.snapshot().unwrap().leases.is_empty());
    }

    #[test]
    fn a_login_that_was_tried_in_vain_gets_another_try_only_when_something_changed() {
        let runner = runner();
        let a = account("a");
        let pool = |readiness: AccountReadiness, sessions: (u32, u32)| {
            let mut b = account("b");
            b.readiness = readiness;
            (b.active_sessions, b.active_frontier_sessions) = sessions;
            Snapshot {
                accounts: vec![b],
                at: 100,
                ..Default::default()
            }
        };
        let ready = |sessions| pool(AccountReadiness::Ready, sessions);
        let tried = || {
            let before = Snapshot {
                out: vec![a.id.clone(), AccountId("b".into())],
                ..ready((2, 1))
            };
            Watch::new(&runner, &a, false, &before)
        };
        let poll = |watch: &mut Watch, sample| {
            let (tx, rx) = mpsc::channel();
            tx.send(sample).unwrap();
            watch.pending = Some(rx);
            watch.changed(Instant::now(), &runner, &a)
        };
        let mut watch = tried();
        assert!(!poll(&mut watch, ready((2, 1))));
        assert!(!poll(&mut watch, ready((3, 2))));
        assert!(!poll(&mut watch, ready((2, 1))));
        assert!(poll(&mut watch, ready((2, 0))));
        assert!(poll(&mut tried(), ready((1, 1))));
        // It was away in between.
        for away in [
            pool(AccountReadiness::SignedOut, (2, 1)),
            Snapshot::default(),
        ] {
            let mut watch = tried();
            assert!(!poll(&mut watch, away));
            assert!(poll(&mut watch, ready((2, 1))));
        }
    }

    // [limit.wait] A free reset that comes up while the session waits ends the wait.
    #[test]
    fn a_waiting_session_claims_a_free_reset_that_comes_up() {
        use vapor_core::order::FreeReset;
        let runner = runner().with_claim_reset_callback(|_| None);
        let a = account("a");
        let now = now_secs();
        let refused = own_login::OwnWait::new(&a, now - 60, None, 0);
        runner.own_wait.replace(Some(refused));
        let pool = |reset| {
            let mut a = a.clone();
            a.usage = Some(UsageSnapshot {
                observed_at_secs: now,
                weekly: Some(QuotaWindow {
                    used: BasisPoints::FULL,
                    resets_at_secs: Some(now + 345_600),
                    window_secs: 604_800,
                }),
                ..Default::default()
            });
            let notes = vapor_providers::at_limit::Notes { at_work: 0, reset };
            notes.put_on(&mut a);
            Snapshot {
                accounts: vec![a],
                at: now,
                ..Default::default()
            }
        };
        let free = |claimed_at| {
            Some(FreeReset {
                ends: None,
                claimed_at,
            })
        };
        let mut watch = Watch::new(&runner, &a, false, &pool(None));
        let mut poll = |sample| {
            let (tx, rx) = mpsc::channel();
            tx.send(sample).unwrap();
            watch.pending = Some(rx);
            let changed = watch.changed(Instant::now(), &runner, &a);
            (changed, watch.next)
        };
        assert!(!poll(pool(None)).0);
        assert!(poll(pool(free(None))).0);
        // Vapor is claiming that one already. Its new reading is only seconds away.
        let (changed, next) = poll(pool(free(Some(now))));
        assert!(!changed);
        assert!(next <= Instant::now() + Duration::from_secs(5));
    }

    /// Whoever had room and did not take over is tried again, and each time later. A login at its
    /// limit waits for its reset.
    #[test]
    fn a_login_with_room_is_tried_again_after_ever_longer_waits() {
        use SwitchMiss::{
            Asks, Changed, CodexRefused, DidNotStart, Limited, NoAnswer, StartupFailed,
        };
        let asks = Asks(StartQuestion::Hooks, Some("codex".into()));
        let pace = Pace::default();
        let misses = |kinds: &[SwitchMiss]| -> Vec<_> {
            let named = kinds.iter().map(|kind| ("b".into(), kind.clone()));
            named.collect()
        };
        let mut retry = StartupRetry::default();
        assert_eq!(retry.after(&[], pace), None);
        assert_eq!(retry.after(&misses(&[Limited, Limited]), pace), None);
        // A client that ended by itself, a pool that did not answer, or a conversation that
        // changed gets one try at once.
        let minutes = |n: u64| Some(Duration::from_secs(n * 60));
        let ended = misses(&[Limited, StartupFailed]);
        for quick in [&ended, &misses(&[NoAnswer]), &misses(&[Limited, Changed])] {
            let mut retry = StartupRetry::default();
            assert_eq!(retry.after(quick, pace), Some(StartupRetry::QUICK));
            assert_eq!(retry.after(quick, pace), minutes(2));
        }
        for late in [
            vec![DidNotStart],
            vec![asks.clone()],
            vec![CodexRefused("why".into())],
            vec![StartupFailed, DidNotStart],
            vec![asks, StartupFailed],
        ] {
            let mut retry = StartupRetry::default();
            let waits = [1, 2, 4, 8, 16, 30, 30].map(minutes);
            assert_eq!(waits.map(|_| retry.after(&misses(&late), pace)), waits);
        }
        let mut long_ago = StartupRetry::default();
        for _ in 0..100 {
            long_ago.after(&ended, pace);
        }
        assert_eq!(long_ago.after(&ended, pace), minutes(30));
    }

    #[test]
    fn a_slow_or_failed_probe_keeps_the_last_snapshot_and_reset_timer() {
        let runner = runner();
        let a = account("a");
        let b = account("b");
        let before = Snapshot {
            out: vec![b.id.clone()],
            accounts: vec![b],
            at: now_secs(),
            same_client: false,
            ..Default::default()
        };
        let mut park = runner.park_at_limit(&a, false, 7, &before);
        assert_eq!(park.waits.at_most, runner.config.pace.rewalk_unknown);
        let deadline = park.rewalk_at;
        let now = park.watch.next;
        let (tx, rx) = mpsc::channel();
        park.watch.pending = Some(rx);
        assert!(!park.watch.changed(now, &runner, &a));
        assert!(park.watch.pending.is_some());
        drop(tx);
        assert!(!park.watch.changed(now, &runner, &a));
        assert!(park.watch.pending.is_none());
        assert!(park.watch.next > now);
        let (tx, rx) = mpsc::channel();
        park.watch.pending = Some(rx);
        tx.send(before).unwrap();
        assert!(!park.watch.changed(now, &runner, &a));
        assert_eq!(park.rewalk_at, deadline);
    }
}

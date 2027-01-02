// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A session is the same in every client: the strongest model there, the same level, and
//! Ultra as it was. What the person chose stays in the words of the client that has the model,
//! so the way back leads to the same model at the same level. Only the person changes it.

use super::running::Kept;
use super::{
    AdmissionResult, InputRouter, LivePty, MenuSelection, NextConversation, PtySessionRunner,
    ResumeConversation, RunnerConfig, SharedPtyWriter, mode,
};
use crate::autopilot::AddedAnswerer;
use portable_pty::CommandBuilder;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vapor_core::contracts::{PoolTransport, SpawnSpec};
use vapor_core::strength;
use vapor_proto::dispatch::{Launched, Started};
use vapor_proto::home::Client;
use vapor_proto::settings::Quality;
use vapor_proto::{AccountId, AccountRecord, Lease, ProviderKind, TaskRecord};
use vapor_providers::claude_running::Running;
use vapor_providers::model_cache::{self, Lists};
use vapor_providers::rex_recovery::Options;
use vapor_providers::{claude, claude_payer, claude_settings, codex};

/// The login pays for a session, and its options name the level. Claude Code would prefer what
/// the shell says about either. Returns what to tell the person.
pub(super) fn nothing_else_decides(
    cmd: &mut CommandBuilder,
    spec: &SpawnSpec,
    provider: ProviderKind,
) -> Option<&'static str> {
    if provider != ProviderKind::Claude {
        return None;
    }
    let args = spec.argv.iter().map(String::as_str);
    let options: Vec<_> = args.take_while(|arg| *arg != "--").collect();
    // Without an option the shell's level counts, and the client's record says which it was.
    let level = |arg: &&str| *arg == "--effort" || arg.starts_with("--effort=");
    if options.iter().any(level) {
        cmd.env_remove("CLAUDE_CODE_EFFORT_LEVEL");
    }
    let keys = claude_payer::left_out(|name| cmd.get_env(name).map(Into::into));
    if keys.is_empty() {
        return None;
    }
    for (name, _) in &keys {
        cmd.env_remove(name);
    }
    // If the script can't be written, the agent's commands go without the keys too.
    let file = cmd.get_env("CLAUDE_ENV_FILE").map(Into::into);
    if let Some(state) = vapor_os::paths::state_dir()
        && let Ok(vars) = claude_payer::for_commands(&keys, file, &state)
    {
        for (name, value) in vars {
            cmd.env(name, value);
        }
    }
    // A program can read what such a command prints.
    let prints = ["-p", "--print", "-h", "--help", "-v", "--version"];
    (!options.iter().any(|arg| prints.contains(arg))).then_some(claude_payer::NOTICE)
}

/// The model choice can be absent on a direct launch. Its login restrictions
/// must reach registration even then. [sessions.open]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Runs {
    pub(crate) launch: Option<Launched>,
    pub(crate) choice: Option<Started>,
    pub(crate) login_bound: bool,
}

impl Runs {
    /// The wrapper registers before its client starts. If the client never
    /// reports back, keep the stricter policy for the selected Grok login.
    pub(crate) fn pending(provider: ProviderKind) -> Self {
        Self {
            login_bound: provider == ProviderKind::Grok,
            ..Self::default()
        }
    }
}

/// Fast mode always costs credits, and a login that saved it can start on another model than the
/// session's. So the person turns it on in each session. Seen in 2.1.357: what they typed for
/// this start holds all the same. After a limit Claude Code goes on by itself, unless the person
/// switched that off.
pub(super) fn asks_first(spec: &mut SpawnSpec, provider: ProviderKind, goes_on: bool) {
    if provider != ProviderKind::Claude {
        return;
    }
    claude_settings::put(&mut spec.argv, "fastModePerSessionOptIn", true.into());
    if !goes_on {
        claude_settings::put(&mut spec.argv, "autoContinueAtUsageLimit", false.into());
    }
}

/// How long the person's keys wait at most for a client that starts once more.
const PATIENCE: Duration = Duration::from_secs(8);

/// Keeps what the person types until it is clear which client gets it.
#[derive(Clone, Default)]
struct Meanwhile(Arc<Mutex<(Vec<u8>, Option<SharedPtyWriter>)>>);

impl Meanwhile {
    fn goes_to(&self, client: SharedPtyWriter) {
        if let Ok(mut held) = self.0.lock() {
            let _ = type_into(&client, &std::mem::take(&mut held.0));
            held.1 = Some(client);
        }
    }
}

impl Write for Meanwhile {
    fn write(&mut self, keys: &[u8]) -> io::Result<usize> {
        let mut held = self.0.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
        match &held.1 {
            Some(client) => type_into(client, keys)?,
            None => held.0.extend_from_slice(keys),
        }
        Ok(keys.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn type_into(client: &SharedPtyWriter, keys: &[u8]) -> io::Result<()> {
    let mut client = client.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
    client.write_all(keys)?;
    client.flush()
}

impl RunnerConfig {
    /// Whether the person picks the conversation in Claude Code's own list.
    pub(super) fn picks_in_a_list(&self) -> bool {
        self.provider == ProviderKind::Claude
            && !claude::prints(&self.extra_args)
            && claude::opens_its_list(&self.extra_args)
    }

    /// Goes on with what the person chose for this session, as its record has it.
    pub(crate) fn take_choice(
        &mut self,
        home: PathBuf,
        task: &TaskRecord,
        saved: Option<&mut Options>,
    ) {
        let Some(chosen) = Started::of(task) else {
            return;
        };
        self.knows_the_choice = Started::is_kept_up(task);
        if self.knows_the_choice {
            if let Some(saved) = saved {
                (saved.model, saved.effort) = (None, None);
            }
        } else {
            // Up to 0.8.0 the choice didn't go along into another client.
            let runs = model_cache::client(task.provider);
            if ![runs, Client::OpenCode].contains(&chosen.family.client()) {
                return;
            }
        }
        self.started = Some((home, chosen));
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// `--continue` means the last conversation in this folder, whichever login has it, unless
    /// the person chose one. What it ran with is known by its ID. An ID that the person typed
    /// can be from before Claude Code copied the conversation for another login. It leads to the
    /// copy, and the person is told.
    pub(super) fn name_what_continues(&mut self) -> Result<Option<&'static str>, String> {
        if self.restore.is_some() {
            return Ok(None);
        }
        if self.config.provider == ProviderKind::Antigravity {
            self.name_agy_conversation()?;
            return Ok(None);
        }
        if self.config.resume.is_some() || self.config.provider != ProviderKind::Claude {
            return Ok(None);
        }
        let only = self.only_login();
        let logins = self.accounts_for_launch().unwrap_or_default();
        let logins = logins.iter().filter(|a| a.provider == ProviderKind::Claude);
        let folders: Vec<_> = logins
            .filter(|login| only.as_ref().is_none_or(|only| *only == login.id))
            .filter_map(|login| super::provider_config_dir(login, ProviderKind::Claude))
            .collect();
        let config = &mut self.config;
        let typed = claude::resumed_conversation(&config.extra_args);
        let typed = typed.filter(|_| !claude::prints(&config.extra_args));
        let Some((_, typed)) = typed else {
            claude::name_the_last(&mut config.extra_args, &folders, &config.cwd);
            return Ok(None);
        };
        let places = claude::goes_on(&folders, &typed, true);
        if places.len() > 1 {
            let open = "vapor claude --resume";
            return Err(claude::which_one(&places, open, super::now_secs()));
        }
        let place = places.iter().find(|place| place.id() != typed);
        Ok(place.map(|place| {
            claude::resume_instead(&mut config.extra_args, place.id());
            "This conversation went on under another ID, so Vapor opens that one."
        }))
    }

    // [sessions.reopen] A login can move to a private home while a closed
    // conversation stays in the shared one. Locate its database before leasing.
    // Leave --continue to the client in the chosen login.
    fn name_agy_conversation(&mut self) -> Result<(), String> {
        let id = match &self.config.resume {
            Some(resume) => resume.id.as_str(),
            None => {
                let typed = super::agy_arguments(&self.config.extra_args, |_| {});
                let Some(id) = typed.filter(|id| vapor_providers::trail::uuid(id)) else {
                    return Ok(());
                };
                id
            }
        };
        let logins = self.accounts_for_launch()?;
        if !logins.iter().any(AccountRecord::has_agy_profile) {
            return Ok(());
        }
        let home = vapor_os::paths::local_client_home().ok_or("Set HOME first.")?;
        let host = vapor_providers::host_identity::load_host_id(&home);
        let hostname = vapor_providers::host_identity::local_hostname();
        let here = model_cache::local_catalogs(&logins, host.as_ref(), &hostname);
        let only = self.only_login();
        let mut found = here
            .into_iter()
            .filter(|a| {
                a.provider == ProviderKind::Antigravity
                    && only.as_ref().is_none_or(|only| a.id == *only)
            })
            .filter_map(|login| {
                let conversation = ResumeConversation {
                    id: id.to_owned(),
                    account: login.id.clone(),
                };
                super::verified_conversation(&self.config, login, &conversation)?;
                Some((conversation, login.has_agy_profile()))
            });
        let Some((conversation, private)) = found.next() else {
            return Err(
                "Vapor couldn't find this conversation in the selected Antigravity logins.".into(),
            );
        };
        if found.next().is_some() {
            return Err("More than one Antigravity login has this conversation. Choose a login for this session.".into());
        }
        if let Some(saved) = &mut self.config.resume {
            if private && saved.account != conversation.account {
                return Err("Open the conversation on its original Antigravity login.".into());
            }
            *saved = conversation;
        } else {
            self.named.replace(Some(conversation));
        }
        Ok(())
    }

    /// The client of the model that the person chose last. In every other one, that client's
    /// own model stands in for it.
    pub(super) fn home(&self) -> ProviderKind {
        let start = self.config.started.as_ref();
        let start = start.and_then(|(_, start)| start.family.client().provider());
        self.home.get().or(start).unwrap_or(self.config.provider)
    }

    /// What the person chose for this session, wherever they did. Nothing when nobody said.
    pub(super) fn at_home(&self) -> Option<Started> {
        let home = self.home();
        let all = self.kept.borrow();
        let mut kept = all.get(&home).cloned().unwrap_or_default();
        if home == self.config.provider {
            kept = kept.or(self.typed());
        }
        let start = self.config.started.as_ref().map(|(_, start)| start);
        let start = start.filter(|start| start.family.client() == model_cache::client(home));
        let mut wish = match start {
            Some(start) => kept.wish_since(home, start),
            None => {
                // The release before this one handed over a session without what it ran at home.
                let elsewhere = || all.iter().find_map(|(kind, kept)| kept.wish(*kind));
                kept.wish(home).or_else(elsewhere)?
            }
        };
        // Only Codex has a word for this one.
        let codex = all.get(&ProviderKind::Codex);
        wish.persistent |= codex.is_some_and(Kept::stays_open);
        Some(wish)
    }

    /// The model and the level that the command line names. Those that Vapor put there for a
    /// session that opens again are what the last client ran.
    fn typed(&self) -> Kept {
        let (saved, typed) = self.config.extra_args.split_at(self.config.saved_args);
        let kind = self.config.provider;
        Kept::typed(kind, typed).or(Kept::of(kind, saved))
    }

    /// What the session runs in the client that it was opened with, for the choice of a login.
    /// Nothing for a session that was started by hand, or for a model whose limits nobody knows.
    pub(super) fn picked(&self) -> Option<Started> {
        let (_, start) = self.config.started.as_ref()?;
        let client = model_cache::client(self.config.provider);
        if start.family.client() == Client::OpenCode {
            return Some(start.clone());
        }
        let wish = self.at_home()?;
        if wish.family.client() == client {
            let kind = self.config.provider;
            let known = |model: &str| Kept::named(model).started(kind).is_some();
            let known = wish.release.as_deref().is_none_or(known);
            return known.then_some(wish);
        }
        let lists = self.lists();
        let offered = |family| {
            let any = AccountId(String::new());
            lists.offer(&any, family).map(|offer| offer.efforts)
        };
        let found = strength::counterpart(&wish, client, Quality::Best, offered)?;
        Some(found.runs)
    }

    /// What the conversation ran with that opens again. What was typed beside it is the
    /// person's newest word, so it also outlives a move before the first reply.
    pub(super) fn remember_what_it_resumes(&self) {
        if self.opens().is_none() && self.config.provider != ProviderKind::Antigravity {
            let (client, args) = (self.config.provider, &self.config.extra_args);
            let id = match client {
                ProviderKind::Claude => claude::resumed_conversation(args).map(|(_, id)| id),
                ProviderKind::Grok => vapor_providers::grok::resume_id(args),
                ProviderKind::Codex => codex::named_conversation(args).map(str::to_owned),
                ProviderKind::Antigravity => None,
            };
            let named = id.and_then(|id| self.holder_of(client, &id));
            self.named.replace(named);
        }
        if let Some(resume) = self.starts_from()
            && let Ok(login) = self.find_account(&resume.account)
        {
            self.goes_on_as_in(&login, &resume.id);
        }
    }

    /// What a conversation ran with counts for the session that opens it, beside what the person
    /// typed at this start.
    fn goes_on_as_in(&self, login: &AccountRecord, id: &str) {
        self.follow(login, id, u64::MAX);
        let kind = self.config.provider;
        let typed = &self.config.extra_args[self.config.saved_args..];
        let was = self.kept.borrow().get(&kind).cloned().unwrap_or_default();
        self.settle(kind, &was, Kept::typed(kind, typed).or(was.clone()));
    }

    /// Claude Code opens a conversation from its own list without `max` and Ultra. Says whether
    /// the one that the client names ran with more than the client was started with.
    pub(super) fn lost_in_the_list(&self, active: &LivePty) -> bool {
        let Some(id) = &active.native_id else {
            return false;
        };
        self.goes_on_as_in(&active.account, id);
        let (all, given) = (self.kept.borrow(), self.typed());
        let max = |kept: &Kept| kept.effort() == Some("max");
        let lost = all.get(&active.provider).is_some_and(|ran| {
            max(ran) && !max(&given) || ran.has_ultracode() && !given.has_ultracode()
        });
        if lost {
            // The next start looks at the answer.
            self.check_replacement_settings();
        }
        lost
    }

    /// Puts a client in view that has the same conversation open with all that it ran with. If
    /// that one doesn't get ready, the old one stays. What the person types meanwhile waits for
    /// the one that they see next. Says whether that is the new one.
    pub(super) fn opens_once_more(
        &self,
        active: &mut LivePty,
        lease: &Lease,
        router: &InputRouter,
        out: &mut impl Write,
    ) -> Result<bool, String> {
        let types_into = |client: SharedPtyWriter| {
            if let Ok(mut target) = router.target.lock() {
                *target = client;
            }
        };
        let meanwhile = Meanwhile::default();
        types_into(Arc::new(Mutex::new(Box::new(meanwhile.clone()))));
        let next = self.starts_beside(active, lease, router.selection());
        let old = next.map(|next| std::mem::replace(active, next));
        meanwhile.goes_to(Arc::clone(&active.writer));
        types_into(Arc::clone(&active.writer));
        let Some(old) = old else {
            return Ok(false);
        };
        let modes = old.modes.reset_bytes();
        old.end();
        self.keep_conversation_files();
        // Its history can end at a limit that is long over.
        if let Some((enters, _)) = &mut active.opening_history {
            *enters = router.enters();
        }
        out.write_all(&modes)
            .and_then(|()| {
                active.show_launch_notice(out);
                out.write_all(&active.modes.restore_bytes())?;
                active.paint_screen(out)
            })
            .map_err(|error| format!("failed to draw the conversation: {error}"))?;
        Ok(true)
    }

    /// A second client with the conversation of this one, once it stands at its empty prompt.
    fn starts_beside(
        &self,
        active: &LivePty,
        lease: &Lease,
        original: MenuSelection<'_>,
    ) -> Option<LivePty> {
        let account = active.account.clone();
        let picked = NextConversation::Running(ResumeConversation {
            id: active.native_id.clone()?,
            account: account.id.clone(),
        });
        self.next_conversation.replace(picked);
        // The login is known, so nobody waits for the service here.
        let known = self.launch_accounts.replace(Some(vec![account]));
        let next = self.spawn_for_lease(lease, false);
        self.launch_accounts.replace(known);
        self.next_conversation.take();
        let mut next = next.ok()?;
        let until = Instant::now() + PATIENCE;
        let admitted = self.admit_replacement(&mut next, original, || Instant::now() < until);
        if matches!(admitted, AdmissionResult::Admitted) {
            return Some(next);
        }
        next.kill_and_reap();
        self.take_back_passed_over(&mut next);
        self.pending_carries.borrow_mut().clear();
        None
    }

    /// What the client of this login runs, and what the person chose.
    pub(super) fn runs(&self, login: &AccountRecord) -> Runs {
        let mut runs = Runs {
            login_bound: self.chosen.borrow().login_bound,
            ..Runs::default()
        };
        let Some(wish) = self.at_home() else {
            return runs;
        };
        let kind = login.provider;
        let client = model_cache::client(kind);
        let used = self.used(kind);
        let model = used.model().unwrap_or_default().to_owned();
        let effort = used.level(kind);
        let less = self.kept.borrow().get(&kind).and_then(Kept::fallback);
        let own = Kept::named(&model).started(kind).map(|own| own.family);
        let changed = client != wish.family.client()
            || less.is_some()
            || wish.word().is_some() && wish.word() != effort
            || own.is_some_and(|own| own != wish.family);
        runs.launch = Some(Launched {
            client,
            model,
            effort,
            changed,
        });
        runs.choice = Some(wish);
        runs
    }

    /// Tells the daemon which client the session has now. The process is the wrapper's own: it
    /// lives for the whole session, while each switch replaces the client.
    pub(super) fn registers(&self, login: &AccountRecord, conversation: Option<&str>) {
        let runs = self.runs(login);
        self.registered.replace(runs.clone());
        if let Some(tell) = &self.on_spawn {
            tell(
                std::process::id(),
                &self.config.session_id,
                &login.id,
                login.provider,
                conversation,
                runs,
            );
        }
    }

    /// A client starts with these arguments. Answers with what answers for the folders that the
    /// person said yes to in this session. Claude Code asks about each one that its login
    /// doesn't trust.
    pub(super) fn launched(&self, kind: ProviderKind, argv: &[String]) -> Vec<AddedAnswerer> {
        let actual = Kept::of(kind, argv);
        if kind == ProviderKind::Grok
            && let Some(kept) = self.kept.borrow_mut().get_mut(&kind)
        {
            kept.grok_launched(&actual);
        }
        self.chosen.replace(actual);
        self.anew.set(!mode::opens(kind, argv));
        self.unheard.set(true);
        let mut held = self.held.borrow_mut();
        held.starts(kind, argv);
        if kind != ProviderKind::Claude {
            return Vec::new();
        }
        let agreed = held.passes(mode::folders(&self.folder.borrow(), argv));
        let (answers, pace) = (self.config.auto_approve_folder, self.config.pace);
        let one = |folder| AddedAnswerer::new(answers, vec![folder], Instant::now(), pace);
        agreed.into_iter().map(one).collect()
    }

    /// Takes in what a client's record says about the past, and what is new.
    pub(super) fn heard(&self, login: &AccountRecord, old: &Running, new: &Running) {
        let mut held = self.held.borrow_mut();
        held.recorded(login.provider, old.mode, new.mode);
        if login.provider == self.config.provider {
            let typed = mode::folders(&self.config.cwd, &self.config.extra_args);
            held.folders_said(old, new, &typed);
        } else {
            held.folders_said(old, new, &[]);
        }
        drop(held);
        // A conversation that is new since the launch has no past.
        if self.anew.replace(false) {
            self.says(login, old);
        } else if !self.config.knows_the_choice {
            let mut kept = self.kept.borrow_mut();
            kept.entry(login.provider).or_default().fill(old);
        }
        self.says(login, new);
    }

    /// The client's screen says that Ultra is on. Its record can lack every row about that.
    pub(super) fn shows_ultracode(&self, login: &AccountRecord) {
        let on = Running {
            ultracode: Some(true),
            ..Running::default()
        };
        self.says(login, &on);
    }

    fn says(&self, login: &AccountRecord, new: &Running) {
        let kind = login.provider;
        let mut was = self.kept.borrow().get(&kind).cloned().unwrap_or_default();
        // The next login may have the level that this one lacks.
        if new.effort.is_some() && self.unheard.replace(false) && !self.lists().answered(&login.id)
        {
            was.lowered(new);
        }
        let mut here = was.clone();
        here.take_in(new);
        if new.typed.is_none() && new.model.is_some() {
            here.chose_from(&was, &login.id, &self.lists());
        }
        if kind != self.home() && self.at_home().is_some() {
            here.news_stand_in(&was);
        }
        self.settle(kind, &was, here);
    }

    /// What the person picks in any client is the session's choice from then on. The level
    /// alone keeps the model, so Opus at max that went on as Astra and was set to high there
    /// comes back as Opus at high. Another model makes its client the session's home.
    fn settle(&self, kind: ProviderKind, was: &Kept, mut here: Kept) {
        let (home, wish) = (self.home(), self.at_home());
        let away = wish.clone().filter(|_| kind != home);
        let changed = away.and_then(|wish| here.changed(was, kind, wish));
        self.kept.borrow_mut().insert(kind, here);
        let stay = match changed {
            Some((_, true)) => {
                self.home.set(Some(kind));
                [kind, kind]
            }
            Some((wish, false)) => {
                self.kept.borrow_mut().entry(home).or_default().set(&wish);
                [kind, home]
            }
            None if kind == home && wish.is_some() && self.at_home() != wish => [home, home],
            None => return,
        };
        // What the person picked in the others belongs to the choice of that time.
        self.kept.borrow_mut().retain(|kind, _| stay.contains(kind));
    }

    /// Notes what the session runs on this login: its own model as far as the login has it, or
    /// what stands in for that in another client.
    pub(super) fn take_along(&self, login: &AccountRecord, lists: &Lists) {
        let Some(wish) = self.at_home() else { return };
        let kind = login.provider;
        let client = model_cache::client(kind);
        let offered = |family| lists.offer(&login.id, family).map(|offer| offer.efforts);
        let mut all = self.kept.borrow_mut();
        let kept = all.entry(kind).or_default();
        if wish.family.client() == client {
            if kind == self.config.provider {
                *kept = std::mem::take(kept).or(self.typed());
            }
            // Of a session that was started by hand, nobody knows more than that.
            if self.config.started.is_some() {
                kept.complete(kind, &login.id, &wish, lists);
            }
            // Without a model the login's own one runs. The lists don't have the models that
            // Vapor doesn't know, so it can't tell which login lacks one.
            let own = kept.started(kind).map(|own| own.family);
            if own.is_none_or(|own| offered(own).is_some()) {
                kept.fit(kind, &login.id, lists);
                return;
            }
        }
        // A level that nobody knows is no reason to go on with less.
        if let Some(found) = strength::counterpart(&wish, client, Quality::Best, offered) {
            kept.stand_for(kind, &login.id, &found.runs, lists);
        }
    }
}

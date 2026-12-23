// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session is the same in every client: the strongest model there, the same level, and
//! Ultra as it was. What it is stays in the words of the client that it was opened with, so
//! the way back leads to the same model at the same level.

use super::PtySessionRunner;
use super::running::Kept;
use portable_pty::CommandBuilder;
use vapor_core::contracts::{PoolTransport, SpawnSpec};
use vapor_core::strength;
use vapor_proto::dispatch::Started;
use vapor_proto::settings::Quality;
use vapor_proto::{AccountRecord, ProviderKind};
use vapor_providers::model_cache::{self, Lists};
use vapor_providers::{claude, claude_payer};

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

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// `--continue` means the last conversation in this folder, whichever login has it. What it
    /// ran with is known by its ID. An ID that the person typed can be from before Claude Code
    /// copied the conversation for another login. It leads to the copy, and the person is told.
    pub(super) fn name_what_continues(&mut self) -> Result<Option<&'static str>, String> {
        if self.config.provider != ProviderKind::Claude || self.opens().is_some() {
            return Ok(None);
        }
        let logins = self.accounts_for_launch().unwrap_or_default();
        let logins = logins.iter().filter(|a| a.provider == ProviderKind::Claude);
        let folders: Vec<_> = logins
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

    /// Two clients never write to one conversation. A copy that the person asks for with
    /// `--fork-session` has a file of its own, and a script means what it says.
    pub(super) fn opens_it_alone(&self) -> Result<(), String> {
        let args = &self.config.extra_args;
        let is_open = self.is_open.as_ref();
        if self.config.provider == ProviderKind::Claude
            && self.opens().is_none()
            && !claude::prints(args)
            && let Some((_, id)) = claude::resumed_conversation(args)
            && is_open.is_some_and(|is_open| is_open(&id))
        {
            return Err(format!(
                "Another session has this conversation open. Go there with \
                 `vapor sessions resume {id}`, or close that session first."
            ));
        }
        Ok(())
    }

    /// What the session last ran in its own client, else what it was started with. Nothing
    /// when nobody said.
    fn at_home(&self) -> Option<Started> {
        self.picked().or_else(|| {
            let home = self.config.provider;
            let kept = self.kept.borrow().get(&home).cloned().unwrap_or_default();
            kept.or(Kept::of(home, &self.config.extra_args)).wish(home)
        })
    }

    /// Notes what the session goes on as on this login, when it comes from another client.
    pub(super) fn take_along(&self, login: &AccountRecord, lists: &Lists) {
        let kind = login.provider;
        let wish = match self.at_home() {
            Some(_) if kind == self.config.provider => return,
            Some(wish) => Some(wish),
            // The release before this one handed over a session without what it ran at home.
            None => {
                let kept = self.kept.borrow();
                kept.iter().find_map(|(kind, kept)| kept.wish(*kind))
            }
        };
        let offer = |family| lists.offer(&login.id, family);
        // A level that nobody knows is no reason to go on with less.
        let given = wish.and_then(|wish| {
            let offered = |family| offer(family).map(|offer| offer.efforts);
            let client = model_cache::client(kind);
            let found = strength::counterpart(&wish, client, Quality::Best, offered)?;
            let mut args = offer(found.runs.family)?.args(&found.runs);
            Kept::switch_on(None, &found.runs, &mut args);
            Some(Kept::of(kind, &args))
        });
        if let Some(given) = given {
            let mut kept = self.kept.borrow_mut();
            let kept = kept.entry(kind).or_default();
            kept.stand_for(given, kind, &login.id, lists);
        }
    }
}

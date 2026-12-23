// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which logins use the instructions and tools of the person's first one. Vapor sees to that by
//! itself for a login that has nothing of its own, and asks about the others.

use super::items::name;
use crate::blocking;
use crate::claude_login::{settle, tell};
use crate::resets::{YES, item};
use crate::state::DaemonState;
use std::io;
use std::path::{Path, PathBuf};
use vapor_notify::Content;
use vapor_proto::{AccountId, AccountRecord, ProviderKind, Sharing};
use vapor_providers::claude_auth::same_folder;
use vapor_providers::model_cache::client as shown;
use vapor_providers::sharing::{self, Own};

/// What the key of the question begins with. The client follows.
const ASKED: &str = "login-files:";
/// What the key of a login's failure begins with. Its ID follows.
const FAILED: &str = "login-files-failed:";
const CLIENTS: [ProviderKind; 2] = [ProviderKind::Claude, ProviderKind::Codex];

/// The logins of a client that nobody has decided about. One is left out while a session runs
/// there, whose settings would change in the middle of its work, or while Claude Code knows
/// something there that no other login would read.
#[derive(Default)]
struct Open {
    /// The folder whose files they could use.
    from: PathBuf,
    /// Nothing changes for the person when these use them.
    alike: Vec<AccountRecord>,
    /// These have something of their own, or a folder that the person made.
    ask: Vec<(AccountRecord, Own)>,
}

/// What to write down for a login: the folder whose files it uses, or none when it keeps its own.
type Decided = (AccountId, Option<PathBuf>);

/// Brings the files of the logins in line with what was decided, and asks about the others.
pub(super) async fn look(state: &DaemonState) {
    let turn = state.usage_notes().files.lock().await;
    let here = state.clone();
    let decided = blocking::run(move || {
        let (home, logins) = known(&here)?;
        // Writing it down once more takes away the name that sessions of 0.8.1 look for.
        let earlier = logins.iter().filter(|login| login.has_earlier_sharing());
        let earlier = earlier.filter_map(|login| match login.sharing() {
            Sharing::With(from) => Some((login.id.clone(), Some(from.into()))),
            _ => None,
        });
        let mut decided: Vec<Decided> = earlier.collect();
        for client in CLIENTS {
            mend(&logins, client);
            let open = open(&logins, client, &home);
            for login in &open.alike {
                decided.extend(share(&here, login, &open.from, &logins));
            }
            let key = format!("{ASKED}{}", client.as_str());
            match question(&open, &logins, &home) {
                Some(content) => tell(&here, &key, content),
                None => settle(&here, &key),
            }
        }
        Some(decided)
    });
    write_down(state, decided.await.ok().flatten()).await;
    drop(turn);
}

/// The person answered the question about a client's logins.
pub(super) fn answered(state: &DaemonState, key: &str, action: &str) {
    let client = key.strip_prefix(ASKED);
    let Some(client) = CLIENTS.into_iter().find(|c| Some(c.as_str()) == client) else {
        return;
    };
    let (state, yes) = (state.clone(), action == YES);
    crate::spawn_background(async move {
        decide(&state, client, yes).await;
        look(&state).await;
        crate::home::touch(&state);
    });
}

async fn decide(state: &DaemonState, client: ProviderKind, yes: bool) {
    let turn = state.usage_notes().files.lock().await;
    let here = state.clone();
    let decided = blocking::run(move || {
        let (home, logins) = known(&here)?;
        let open = open(&logins, client, &home);
        let asked = open.ask.iter().map(|(login, _)| login);
        let decided: Vec<Decided> = match yes {
            true => asked
                .filter_map(|login| share(&here, login, &open.from, &logins))
                .collect(),
            false => asked.map(|login| (login.id.clone(), None)).collect(),
        };
        Some(decided)
    });
    write_down(state, decided.await.ok().flatten()).await;
    drop(turn);
}

/// The person's home, and their logins on this Mac.
fn known(state: &DaemonState) -> Option<(PathBuf, Vec<AccountRecord>)> {
    let logins = state.logins_now(DaemonState::now_secs())?;
    Some((state.clients_home()?, logins))
}

async fn write_down(state: &DaemonState, decided: Option<Vec<Decided>>) {
    for (id, from) in decided.unwrap_or_default() {
        let sharing = match from.as_deref().map(Path::to_str) {
            Some(Some(from)) => Sharing::With(from),
            Some(None) => continue,
            None => Sharing::Kept,
        };
        if let Err(error) = state.set_sharing(&id, sharing).await {
            eprintln!("vapord: could not save which files a login uses: {error}");
        }
    }
}

/// The files first. If Vapor stops before it writes that down, it finds nothing of the login's
/// own there the next time.
fn share(
    state: &DaemonState,
    login: &AccountRecord,
    from: &Path,
    logins: &[AccountRecord],
) -> Option<Decided> {
    let failure = format!("{FAILED}{}", login.id.0);
    let folder = Path::new(login.config_dir.as_deref()?);
    match sharing::share(login.provider, folder, from) {
        Ok(()) => {
            settle(state, &failure);
            Some((login.id.clone(), Some(from.to_owned())))
        }
        Err(error) => {
            tell(state, &failure, failed(login, logins, &error));
            None
        }
    }
}

fn failed(login: &AccountRecord, logins: &[AccountRecord], error: &io::Error) -> Content {
    let title = format!("{} keeps its own instructions", name(login, logins));
    let body = format!("Vapor couldn't replace them, and changed nothing: {error}");
    item(Some(&login.id), title, body, None)
}

/// A login shares from the moment it is added, and its links can come later.
fn mend(logins: &[AccountRecord], client: ProviderKind) {
    let idle = |login: &&AccountRecord| login.provider == client && login.active_sessions == 0;
    for login in logins.iter().filter(idle) {
        let (Sharing::With(from), Some(folder)) = (login.sharing(), &login.config_dir) else {
            continue;
        };
        let (from, folder) = (Path::new(from), Path::new(folder));
        if folder.is_dir()
            && from.is_dir()
            && !sharing::is_shared(folder)
            && let Err(error) = sharing::share(client, folder, from)
        {
            eprintln!("vapord: {} has no shared files: {error}", login.id.0);
        }
    }
}

fn open(logins: &[AccountRecord], client: ProviderKind, home: &Path) -> Open {
    let Some(from) = sharing::source(logins, client, home) else {
        return Open::default();
    };
    let mut open = Open {
        from,
        ..Open::default()
    };
    let undecided = |login: &&AccountRecord| {
        login.provider == client
            && login.sharing() == Sharing::Undecided
            && login.active_sessions == 0
    };
    for login in logins.iter().filter(undecided) {
        let folder = sharing::folder(login, home).filter(|folder| folder.is_dir());
        let Some(folder) = folder.filter(|folder| !same_folder(folder, &open.from)) else {
            continue;
        };
        let own = sharing::own(client, &folder, &open.from);
        if own.memory {
            continue;
        }
        if own.is_empty() && sharing::made_by_vapor(&folder, home) {
            open.alike.push(login.clone());
        } else if !sharing::own(client, &open.from, &folder).is_empty() {
            open.ask.push((login.clone(), own));
        }
    }
    // One question at a time, and the one about instructions first.
    let weight = |own: &Own| (own.instructions, !own.is_empty());
    let most = open.ask.iter().map(|(_, own)| weight(own)).max();
    open.ask.retain(|(_, own)| Some(weight(own)) == most);
    open
}

fn question(open: &Open, logins: &[AccountRecord], home: &Path) -> Option<Content> {
    let (first, own) = open.ask.first()?;
    let names = open.ask.iter().map(|(login, _)| name(login, logins));
    let names: Vec<_> = names.collect();
    let client = shown(first.provider).name();
    let (who, one) = match names.as_slice() {
        [name] => (name.clone(), true),
        [_, _] => (series(&names), false),
        _ => (format!("{} {client} logins", names.len()), false),
    };
    let uses = |login: &&AccountRecord| {
        let folder = sharing::folder(login, home);
        login.provider == first.provider
            && folder.is_some_and(|folder| same_folder(&folder, &open.from))
    };
    let giver = match (logins.iter().find(uses), open.from.strip_prefix(home)) {
        (Some(login), _) => name(login, logins),
        (None, Ok(folder)) => format!("~/{}", folder.display()),
        (None, Err(_)) => open.from.display().to_string(),
    };
    let (has, its) = match one {
        true => ("has", "its"),
        false => ("have", "their"),
    };
    let (title, moved) = match (own.instructions, own.is_empty()) {
        (true, _) => (
            format!("{who} {has} {its} own instructions. Use those of {giver}?"),
            "A session that moves there works by other rules.",
        ),
        (_, false) => (
            format!("{who} {has} {its} own settings. Use the instructions and tools of {giver}?"),
            "A session that moves there goes on with other settings and tools.",
        ),
        (_, true) => {
            let own = if one { "its own" } else { "their own" };
            (
                format!("{who} {has} no instructions of {own}. Use those of {giver}?"),
                "A session that moves there goes on without them.",
            )
        }
    };
    let mut body = moved.to_owned();
    let with_files = open.ask.iter().zip(&names);
    for ((_, own), name) in with_files.filter(|((_, own), _)| !own.names.is_empty()) {
        let files = in_short(&own.names);
        body.push_str(&format!(" {name} has its own {files}."));
    }
    if open.ask.iter().any(|(_, own)| !own.names.is_empty()) {
        body.push_str(
            " With “Use them”, Vapor puts these aside in the folder before-sharing and deletes \
             nothing.",
        );
    }
    let login = one.then_some(&first.id);
    let mut content = item(login, title, body, Some("Use them"));
    if let Some(request) = &mut content.request
        && let Some(keep) = request.actions.last_mut()
    {
        (keep.id, keep.label) = ("decline".into(), "Keep".into());
    }
    Some(content)
}

/// The files of one kind count together: “CLAUDE.md, settings.json, and 10 skills”.
fn in_short(names: &[String]) -> String {
    let mut kinds: Vec<(&str, &str, usize)> = Vec::new();
    for name in names {
        let kind = name.split('/').next().unwrap_or(name);
        match kinds.iter_mut().find(|(other, ..)| *other == kind) {
            Some((_, _, count)) => *count += 1,
            None => kinds.push((kind, name, 1)),
        }
    }
    let kinds = kinds.into_iter().map(|(kind, name, count)| match count {
        1 => name.to_owned(),
        _ => format!("{count} {kind}"),
    });
    series(&kinds.collect::<Vec<_>>())
}

fn series(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [first @ .., last] => format!("{}, and {last}", first.join(", ")),
    }
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;

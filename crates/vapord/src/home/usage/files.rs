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
use vapor_core::usage_outlook::series;
use vapor_notify::Content;
use vapor_proto::home::{Files, Uses};
use vapor_proto::{AccountId, AccountRecord, ProviderKind, Sharing};
use vapor_providers::claude_auth::same_folder;
use vapor_providers::model_cache::client as shown;
use vapor_providers::sharing::{self, Own};

/// What the key of the question begins with. The client follows.
const ASKED: &str = "login-files:";
/// What the key of a login's failure begins with. Its ID follows.
const FAILED: &str = "login-files-failed:";
const CLIENTS: [ProviderKind; 2] = [ProviderKind::Claude, ProviderKind::Codex];

/// The logins of a client that nobody has decided about.
#[derive(Default)]
struct Open {
    /// The folder whose files they could use.
    from: PathBuf,
    /// Nothing changes for the person when these use them.
    alike: Vec<AccountRecord>,
    /// These have something of their own, or a folder that the person made.
    ask: Vec<(AccountRecord, Own)>,
}

/// Asks about the logins that nobody has decided about, and brings the files of the others in
/// line with what was decided.
pub(super) async fn look(state: &DaemonState) {
    let turn = state.usage_notes().files.lock().await;
    let here = state.clone();
    let decided = blocking::run(move || {
        let (home, logins) = known(&here)?;
        let mut decided = Vec::new();
        for client in CLIENTS {
            let open = open(&logins, client, &home);
            let key = format!("{ASKED}{}", client.as_str());
            match question(&open, &logins, &home) {
                Some(content) => tell(&here, &key, content),
                None => settle(&here, &key),
            }
            decided.extend(with(open.alike, &open.from));
        }
        Some(decided)
    });
    save(state, decided.await.ok().flatten()).await;
    let here = state.clone();
    let uses = blocking::run(move || {
        let (home, logins) = known(&here)?;
        for login in &logins {
            arrange(&here, login, &logins);
        }
        let uses = |login: &AccountRecord| Some((login.id.clone(), uses(login, &logins, &home)?));
        Some(logins.iter().filter_map(uses).collect())
    });
    if let Some(uses) = uses.await.ok().flatten()
        && state.usage_notes().note_uses(uses)
    {
        crate::home::touch(state);
    }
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
        let ask = open.ask.into_iter().map(|(login, _)| login);
        Some(match yes {
            true => with(ask, &open.from),
            false => ask.map(|login| now(login, Sharing::Kept)).collect(),
        })
    });
    save(state, decided.await.ok().flatten()).await;
    drop(turn);
}

/// The person lets a login share with the others of its client, or keeps it separate. Those
/// that use its files then get their own back.
pub(super) async fn change(state: &DaemonState, id: AccountId, shares: bool) -> io::Result<()> {
    let turn = state.usage_notes().files.lock().await;
    let here = state.clone();
    let decided = blocking::run(move || {
        let (home, logins) = known(&here)?;
        let login = logins.iter().find(|login| login.id == id)?;
        let folder = sharing::folder(login, &home)?;
        if shares {
            let from = giver(login, &logins, &home)?;
            return Some(match same_folder(&folder, &from) {
                true => vec![now(login.clone(), Sharing::Undecided)],
                false => with([login.clone()], &from),
            });
        }
        let uses_it = |other: &&AccountRecord| match other.sharing() {
            Sharing::With(from) => same_folder(Path::new(from), &folder),
            _ => false,
        };
        let others = logins.iter().filter(uses_it).cloned();
        let mut all: Vec<_> = others.map(|other| now(other, Sharing::Kept)).collect();
        all.push(now(login.clone(), Sharing::Separate));
        Some(all)
    });
    let unread = || io::Error::other("the logins can't be read");
    let decided = decided.await.map_err(io::Error::other)?;
    write_down(state, decided.ok_or_else(unread)?).await?;
    drop(turn);
    look(state).await;
    crate::home::touch(state);
    Ok(())
}

/// The person's home, and their logins on this Mac.
fn known(state: &DaemonState) -> Option<(PathBuf, Vec<AccountRecord>)> {
    let logins = state.logins_now(DaemonState::now_secs())?;
    Some((state.clients_home()?, logins))
}

fn now(mut login: AccountRecord, sharing: Sharing<'_>) -> AccountRecord {
    login.set_sharing(sharing);
    login
}

fn with(logins: impl IntoIterator<Item = AccountRecord>, from: &Path) -> Vec<AccountRecord> {
    let Some(from) = from.to_str() else {
        return Vec::new();
    };
    let logins = logins.into_iter();
    logins
        .map(|login| now(login, Sharing::With(from)))
        .collect()
}

async fn save(state: &DaemonState, decided: Option<Vec<AccountRecord>>) {
    if let Err(error) = write_down(state, decided.unwrap_or_default()).await {
        eprintln!("vapord: could not save which files a login uses: {error}");
    }
}

async fn write_down(state: &DaemonState, decided: Vec<AccountRecord>) -> io::Result<()> {
    for login in decided {
        state.set_sharing(&login.id, login.sharing()).await?;
    }
    Ok(())
}

/// Makes the files of a login what its record says. That waits until no session runs there,
/// because its permission rules and hooks would change in the middle of its work.
fn arrange(state: &DaemonState, login: &AccountRecord, logins: &[AccountRecord]) {
    let (Some(folder), Some(from)) = (login.config_dir.as_deref(), login.shared_with()) else {
        return;
    };
    let (folder, from) = (Path::new(folder), Path::new(from));
    let shares = matches!(login.sharing(), Sharing::With(_));
    let failure = format!("{FAILED}{}", login.id.0);
    let done = match shares {
        _ if sharing::is_shared(folder) == shares => Ok(()),
        _ if login.active_sessions > 0 || !folder.is_dir() => return,
        true if !from.is_dir() => return,
        true => sharing::share(login.provider, folder, from),
        false => sharing::undo(login.provider, folder, from),
    };
    match done {
        Ok(()) => settle(state, &failure),
        Err(error) => tell(state, &failure, failed(login, logins, shares, &error)),
    }
}

fn failed(
    login: &AccountRecord,
    logins: &[AccountRecord],
    shares: bool,
    error: &io::Error,
) -> Content {
    let has = match shares {
        true => "keeps its own instructions",
        false => "doesn't have its own instructions back",
    };
    let title = format!("{} {has}", name(login, logins));
    let body = format!("Vapor couldn't change its files and will try again: {error}");
    item(Some(&login.id), title, body, None)
}

/// The folder with the files that this login uses or could use. Its own, when the others could
/// use those.
fn giver(login: &AccountRecord, logins: &[AccountRecord], home: &Path) -> Option<PathBuf> {
    if let Sharing::With(from) = login.sharing() {
        return Some(from.into());
    }
    // What the person said about this login before doesn't matter for what it could do.
    let rows = logins.iter().map(|other| match other.id == login.id {
        true => now(other.clone(), Sharing::Undecided),
        false => other.clone(),
    });
    sharing::source(&rows.collect::<Vec<_>>(), login.provider, home)
}

/// What the login's page says about its files.
fn uses(login: &AccountRecord, logins: &[AccountRecord], home: &Path) -> Option<Uses> {
    let folder = sharing::folder(login, home)?;
    let from = giver(login, logins, home)?;
    let files = match login.sharing() {
        Sharing::With(_) => Files::Shared,
        Sharing::Separate => Files::Separate,
        Sharing::Undecided | Sharing::Kept => Files::Own,
    };
    let first = (!same_folder(&folder, &from)).then(|| {
        let first = of_folder(login.provider, &from, logins, home);
        first.map_or_else(|| in_home(&from, home), |first| first.id.0.clone())
    });
    let mut others = logins.iter().filter(|other| other.id != login.id);
    let is_only = !others.any(|other| other.provider == login.provider);
    let changes = login.shared_with().is_some();
    (first.is_some() || !is_only).then(|| Uses {
        files,
        first,
        waits: changes && sharing::is_shared(&folder) != (files == Files::Shared),
    })
}

fn of_folder<'a>(
    client: ProviderKind,
    folder: &Path,
    logins: &'a [AccountRecord],
    home: &Path,
) -> Option<&'a AccountRecord> {
    let mut logins = logins.iter().filter(|login| login.provider == client);
    logins.find(|login| {
        let its = sharing::folder(login, home);
        its.is_some_and(|its| same_folder(&its, folder))
    })
}

fn in_home(folder: &Path, home: &Path) -> String {
    match folder.strip_prefix(home) {
        Ok(folder) => format!("~/{}", folder.display()),
        Err(_) => folder.display().to_string(),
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
    let undecided =
        |login: &&AccountRecord| login.provider == client && login.sharing() == Sharing::Undecided;
    for login in logins.iter().filter(undecided) {
        let folder = sharing::folder(login, home).filter(|folder| folder.is_dir());
        let Some(folder) = folder.filter(|folder| !same_folder(folder, &open.from)) else {
            continue;
        };
        let own = sharing::own(client, &folder, &open.from);
        // An older version forgets the answer when it saves a login, and leaves the links.
        if sharing::is_shared(&folder) || own.is_empty() && sharing::made_by_vapor(&folder, home) {
            open.alike.push(login.clone());
        } else if !sharing::own(client, &open.from, &folder).is_empty() {
            open.ask.push((login.clone(), own));
        }
    }
    // One question at a time, and the one about instructions first.
    let weight = |own: &Own| (own.instructions, !own.names.is_empty());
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
    let giver = of_folder(first.provider, &open.from, logins, home);
    let giver = giver.map_or_else(|| in_home(&open.from, home), |login| name(login, logins));
    let (has, its) = match one {
        true => ("has", "its"),
        false => ("have", "their"),
    };
    let (title, moved) = match (own.instructions, own.names.is_empty()) {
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
    if open.ask.iter().any(|(_, own)| own.memory) {
        body.push_str(&format!(
            " What {client} learned there about your projects is added to what it knows on {giver}.",
        ));
    }
    body.push_str(" The change waits until no session runs there.");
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

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;

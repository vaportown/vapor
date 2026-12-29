// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which logins use the instructions and tools of the person's first one. Vapor sees to that by
//! itself for a login that has nothing of its own, and for undecided logins with their own files
//! while automatic permission approval is on; otherwise it asks first.

use super::items::name;
use super::lock;
use crate::blocking;
use crate::claude_login::{settle, tell};
use crate::resets::{YES, item};
use crate::state::DaemonState;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use vapor_core::usage_outlook::series;
use vapor_notify::Content;
use vapor_proto::home::{Files, Uses};
use vapor_proto::settings::Setting;
use vapor_proto::{AccountId, AccountRecord, ProviderKind, Sharing};
use vapor_providers::claude_auth::same_folder;
use vapor_providers::model_cache::client as shown;
use vapor_providers::sharing::{self, Own, giver, in_home};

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
    /// Logins Vapor brings into line without asking (nothing of their own, already linked,
    /// or undecided while automatic permission approval is on).
    alike: Vec<AccountRecord>,
    /// These have something of their own, or a folder that the person made.
    ask: Vec<Asked>,
}

/// What the person was asked, because an answer is about nothing else.
#[derive(Debug)]
pub(super) struct Question {
    client: ProviderKind,
    /// The folder with the files that these logins would use.
    from: PathBuf,
    logins: Vec<AccountId>,
}

struct Asked {
    login: AccountRecord,
    has: Own,
    lacks: Own,
}

impl Asked {
    /// The largest difference comes first.
    fn weight(&self) -> (bool, bool, bool) {
        let (has, lacks) = (&self.has, &self.lacks);
        let named = |own: &Own| !own.names.is_empty();
        (has.instructions, named(has), named(lacks))
    }
}

/// Asks about the logins that nobody has decided about, and brings the files of the others in
/// line with what was decided.
pub(super) async fn look(state: &DaemonState) {
    let turn = state.usage_notes().files.lock().await;
    let here = state.clone();
    let decided = blocking::run(move || {
        let (home, mut logins) = known(&here)?;
        let auto = crate::settings::is_on(&here, Setting::ApprovePermissions);
        let mut decided = correct(&here, &mut logins, &home);
        let mut asked = Vec::new();
        for client in CLIENTS {
            let open = open(&logins, client, &home, auto);
            let key = format!("{ASKED}{}", client.as_str());
            match question(&open, &logins, &home) {
                Some(content) => {
                    tell(&here, &key, content);
                    asked.push(Question {
                        client,
                        from: open.from.clone(),
                        logins: open
                            .ask
                            .iter()
                            .map(|asked| asked.login.id.clone())
                            .collect(),
                    });
                }
                None => settle(&here, &key),
            }
            decided.extend(with(open.alike, &open.from));
        }
        *lock(&here.usage_notes().asked) = asked;
        Some(decided)
    });
    save(state, decided.await.ok().flatten()).await;
    let here = state.clone();
    let uses = blocking::run(move || {
        let (home, logins) = known(&here)?;
        for login in &logins {
            arrange(&here, login, &logins, &home);
        }
        let left = std::mem::take(&mut *lock(&here.usage_notes().left));
        let left = (left.into_iter()).filter(|login| !has_its_own(&here, login, &logins, &home));
        let left: Vec<_> = left.collect();
        lock(&here.usage_notes().left).extend(left);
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
        let asked = lock(&here.usage_notes().asked);
        let asked = asked.iter().find(|asked| asked.client == client)?;
        // The question named the files of another login. The next look asks about these.
        if sharing::source(&logins, client, &home).as_ref() != Some(&asked.from) {
            return None;
        }
        let in_it = logins.into_iter().filter(|login| {
            asked.logins.contains(&login.id) && login.sharing() == Sharing::Undecided
        });
        Some(match yes {
            true => with(in_it, &asked.from),
            false => in_it.map(|login| now(login, Sharing::Kept)).collect(),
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
            if let Err(error) = sharing::note_separate(&folder, false) {
                eprintln!("vapord: could not note that a login shares: {error}");
            }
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
        // One folder can be in Vapor twice. The other logins name the first of the two, and the
        // question names them only there.
        let named = of_folder(login.provider, &folder, &logins, &home);
        let is_named = named.is_some_and(|named| named.id == login.id);
        let others = logins.iter().filter(uses_it).filter(|_| is_named).cloned();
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
        .map(|login| named(now(login, Sharing::With(from))))
        .collect()
}

/// A session of 0.8.0 or 0.8.1 finds whose files the login uses, unless the login has to keep its
/// own settings, which that session would take away.
fn named(mut login: AccountRecord) -> AccountRecord {
    let keeps = match (login.sharing(), &login.config_dir) {
        (Sharing::With(from), Some(folder)) => {
            sharing::keeps_settings(login.provider, Path::new(folder), Path::new(from))
        }
        _ => None,
    };
    if let Some(keeps) = keeps {
        login.hide_sharing(keeps);
    }
    login
}

async fn save(state: &DaemonState, decided: Option<Vec<AccountRecord>>) {
    if let Err(error) = write_down(state, decided.unwrap_or_default()).await {
        eprintln!("vapord: could not save which files a login uses: {error}");
    }
}

async fn write_down(state: &DaemonState, decided: Vec<AccountRecord>) -> io::Result<()> {
    for login in decided {
        state.copy_sharing(&login).await?;
    }
    Ok(())
}

/// Corrects the records by what the folders say. A version before 0.8.0 forgets that a login is
/// separate, and the folder with the files that a login uses can be gone.
fn correct(state: &DaemonState, logins: &mut [AccountRecord], home: &Path) -> Vec<AccountRecord> {
    let all = logins.to_vec();
    let mut corrected = Vec::new();
    for login in logins {
        let Some(folder) = login.config_dir.clone().map(PathBuf::from) else {
            continue;
        };
        let named = named(login.clone());
        if named.hides_sharing() != login.hides_sharing() {
            *login = named;
            corrected.push(login.clone());
        }
        let sharing = match login.sharing() {
            Sharing::Undecided if sharing::is_noted_separate(&folder) => Sharing::Separate,
            // The links lead nowhere. With its own things back, the login is like a new one.
            Sharing::With(from) if folder.is_dir() && !Path::new(from).is_dir() => {
                if is_busy(state, login, &all, home) {
                    continue;
                }
                let failure = format!("{FAILED}{}", login.id.0);
                if let Err(error) = sharing::undo(login.provider, &folder, Path::new(from)) {
                    tell(state, &failure, failed(login, &all, false, &error));
                    continue;
                }
                settle(state, &failure);
                Sharing::Undecided
            }
            _ => continue,
        };
        login.set_sharing(sharing);
        corrected.push(login.clone());
    }
    corrected
}

/// Whether a session runs with the files of this login. After a sleep a session has no lease
/// for some seconds, and its process lives all the time.
fn is_busy(
    state: &DaemonState,
    login: &AccountRecord,
    logins: &[AccountRecord],
    home: &Path,
) -> bool {
    // Before the sessions are read, so that the end of one of them starts another look.
    state.usage_notes().waits.store(true, Ordering::SeqCst);
    let folder = sharing::folder(login, home);
    let has_it = |other: &&AccountRecord| {
        let its = sharing::folder(other, home);
        let its = its.filter(|_| other.provider == login.provider);
        (folder.as_ref().zip(its)).is_some_and(|(folder, its)| same_folder(folder, &its))
    };
    let tasks = state.watched_tasks().unwrap_or_default();
    let runs = |id: &AccountId| {
        let mut its = tasks
            .iter()
            .filter(|task| task.account_id.as_ref() == Some(id));
        its.any(|task| {
            let pid = task.pid;
            pid.is_some_and(|pid| vapor_os::process::is_alive(pid) != Some(false))
        })
    };
    let mut rows = logins.iter().filter(has_it).chain([login]);
    rows.any(|row| row.active_sessions > 0 || runs(&row.id))
}

/// Makes the files of a login what its record says. That waits until no session runs there,
/// because its permission rules and hooks would change in the middle of its work.
fn arrange(state: &DaemonState, login: &AccountRecord, logins: &[AccountRecord], home: &Path) {
    let Some(folder) = login.config_dir.as_deref().map(Path::new) else {
        return;
    };
    let shares = matches!(login.sharing(), Sharing::With(_));
    if let Some(from) = login.shared_with().map(Path::new) {
        let failure = format!("{FAILED}{}", login.id.0);
        let done = match shares {
            _ if sharing::is_done(login.provider, folder, from, shares) => Ok(()),
            _ if !folder.is_dir() || is_busy(state, login, logins, home) => return,
            true if !from.is_dir() => return,
            true => sharing::share(login.provider, folder, from),
            false => sharing::undo(login.provider, folder, from),
        };
        match done {
            Ok(()) => settle(state, &failure),
            Err(error) => {
                return tell(state, &failure, failed(login, logins, shares, &error));
            }
        }
    }
    // The client's usual folder is the person's own.
    if login.is_separate()
        && folder.is_dir()
        && !sharing::is_usual(login.provider, folder, home)
        && let Err(error) = sharing::note_separate(folder, true)
    {
        eprintln!("vapord: could not note that a login is separate: {error}");
    }
}

/// Whether a login that left Vapor has its own files again, or never will.
fn has_its_own(
    state: &DaemonState,
    login: &AccountRecord,
    logins: &[AccountRecord],
    home: &Path,
) -> bool {
    let (Some(folder), Some(from)) = (login.config_dir.as_deref(), login.shared_with()) else {
        return true;
    };
    let (folder, from) = (Path::new(folder), Path::new(from));
    let is_back = of_folder(login.provider, folder, logins, home).is_some();
    let give_back = || {
        !is_busy(state, login, logins, home) && sharing::undo(login.provider, folder, from).is_ok()
    };
    is_back || !folder.is_dir() || give_back()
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
    let is_done = |from: &str| {
        let shares = files == Files::Shared;
        sharing::is_done(login.provider, &folder, Path::new(from), shares)
    };
    // [usage.same-files] A separate login can resume guidance even after the
    // last other login of this client has gone.
    (first.is_some() || !is_only || files == Files::Separate).then(|| Uses {
        files,
        first,
        waits: login.shared_with().is_some_and(|from| !is_done(from)),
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

fn open(logins: &[AccountRecord], client: ProviderKind, home: &Path, auto: bool) -> Open {
    let from = sharing::source(logins, client, home).filter(|from| from.is_dir());
    let Some(from) = from else {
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
        let has = sharing::own(client, &folder, &open.from);
        let login = login.clone();
        // An older version forgets the answer when it saves a login, and leaves the links.
        if sharing::is_shared(&folder) || has.is_empty() && sharing::made_by_vapor(&folder, home) {
            open.alike.push(login);
            continue;
        }
        let lacks = sharing::lacks(client, &folder, &open.from);
        if !lacks.is_empty() {
            // With automatic approvals on, bring undecided logins into line safely: Vapor moves
            // existing files into `before-sharing`, merges project memory, deletes nothing, and
            // waits until no session runs there. Logins explicitly kept or separate are skipped.
            if auto {
                open.alike.push(login);
            } else {
                open.ask.push(Asked { login, has, lacks });
            }
        }
    }
    // One question at a time.
    let most = open.ask.iter().map(Asked::weight).max();
    open.ask.retain(|asked| Some(asked.weight()) == most);
    open
}

fn question(open: &Open, logins: &[AccountRecord], home: &Path) -> Option<Content> {
    let first = open.ask.first()?;
    let names = open.ask.iter().map(|asked| name(&asked.login, logins));
    let names: Vec<_> = names.collect();
    let client = shown(first.login.provider).name();
    let (who, one) = match names.as_slice() {
        [name] => (name.clone(), true),
        [_, _] => (series(&names), false),
        _ => (format!("{} {client} logins", names.len()), false),
    };
    let giver = of_folder(first.login.provider, &open.from, logins, home);
    let giver = giver.map_or_else(|| in_home(&open.from, home), |login| name(login, logins));
    let (has_its, lacks) = match one {
        true => ("has its", "lacks"),
        false => ("have their", "lack"),
    };
    let (title, moved) = match first.weight() {
        (true, ..) => (
            format!("{who} {has_its} own instructions. Use those of {giver}?"),
            "A session that moves there works by other rules.".to_owned(),
        ),
        (_, true, _) => (
            format!("{who} {has_its} own settings. Use the instructions and tools of {giver}?"),
            "A session that moves there goes on with other settings and tools.".to_owned(),
        ),
        (.., true) => (
            format!("{who} {lacks} instructions and tools of {giver}. Use them there?"),
            "A session that moves there goes on without them.".to_owned(),
        ),
        _ => (
            format!("{who} {has_its} own memory. Use that of {giver}?"),
            format!(
                "A session that moves there doesn't know what {client} learned about your \
                 projects on {giver}."
            ),
        ),
    };
    let mut body = moved;
    for (asked, name) in open.ask.iter().zip(&names) {
        let (has, lacks) = (asked.has.in_short(), asked.lacks.in_short());
        if !has.is_empty() {
            body.push_str(&format!(" {name} has its own {has}."));
        } else if !lacks.is_empty() {
            body.push_str(&format!(" {name} lacks {lacks}."));
        }
    }
    if open.ask.iter().any(|asked| !asked.has.names.is_empty()) {
        body.push_str(
            " With “Use them”, Vapor puts these aside in the folder before-sharing and deletes \
             nothing.",
        );
    }
    if open.ask.iter().any(|asked| asked.has.memory) {
        body.push_str(&format!(
            " What {client} learned there about your projects is added to what it knows on {giver}.",
        ));
    }
    body.push_str(" The change waits until no session runs there.");
    body.push_str(" “Keep” leaves automatic switches and shared guidance on.");
    let login = one.then_some(&first.login.id);
    let mut content = item(login, title, body, Some("Use them"));
    if let Some(request) = &mut content.request
        && let Some(keep) = request.actions.last_mut()
    {
        (keep.id, keep.label) = ("decline".into(), "Keep".into());
    }
    Some(content)
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;

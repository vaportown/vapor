// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a link can't carry into another login goes along with each start of its client: the
//! person's servers, the project's memory, where the plugins are, and which hooks they trust.
//! Where Codex keeps its record of conversations stays as the login had it.

use std::collections::BTreeMap;

use serde::de::IgnoredAny;
use vapor_core::SpawnSpec;

use super::*;
use crate::{claude, claude_settings};

const HOOK_TRUST: &str = "hooks.state=";
const RECORD: &str = "sqlite_home=";
/// Claude Code calls it a cache, but it is the whole folder with the plugins.
const PLUGIN_FOLDER: &str = "CLAUDE_CODE_PLUGIN_CACHE_DIR";
const MEMORY: &str = "autoMemoryDirectory";

/// Prepares the start of a client on a login that shares. A problem here never stops the start.
pub fn apply(account: &AccountRecord, spec: &mut SpawnSpec) {
    let (Sharing::With(from), Some(folder)) = (account.sharing(), account.config_dir.as_deref())
    else {
        return;
    };
    let login = Login::new(account.provider, Path::new(folder), Path::new(from));
    if login.is_same() || !login.from.is_dir() || !is_shared(login.folder) {
        return;
    }
    let _ = refresh(login.client, login.folder, login.from);
    if login.client == ProviderKind::Claude {
        share_plugins(&login, spec);
    }
    // Another program that starts the client can refuse its options.
    if !crate::primer::runs_client(login.client, &spec.program) {
        return;
    }
    let options = &spec.argv[..crate::primer::options_end(&spec.argv)];
    let words: Vec<String> = match login.client {
        ProviderKind::Claude => {
            let cwd = Path::new(&spec.cwd);
            let company = servers::COMPANY.map(Path::new);
            let servers = servers::option(&login, options, project(cwd).as_deref(), &company);
            if let Some(memory) = memory(&login, cwd) {
                claude_settings::put(&mut spec.argv, MEMORY, memory.into());
            }
            servers.into_iter().collect()
        }
        _ => {
            let settings = [trusted_hooks(&login), own_record(&login)].into_iter();
            let settings = settings.flatten();
            settings.flat_map(|set| ["-c".into(), set]).collect()
        }
    };
    // In front, so that the person's own options win.
    spec.argv.splice(0..0, words);
}

/// How many words at the start of `options` are from [`apply`]. They don't change who pays.
pub(crate) fn added_words(client: ProviderKind, options: &[String]) -> usize {
    match (client, options) {
        (ProviderKind::Claude, [word, ..]) if servers::is_option(word) => 1,
        (ProviderKind::Codex, [option, value, ..]) if option == "-c" && is_added(value) => 2,
        _ => 0,
    }
}

/// Whether this is a setting of Codex that [`apply`] adds.
pub(crate) fn is_added(setting: &str) -> bool {
    setting.starts_with(HOOK_TRUST) || setting.starts_with(RECORD)
}

/// The settings say which plugins are on, so the plugins come from the same login.
fn share_plugins(login: &Login, spec: &mut SpawnSpec) {
    let settings = Path::new("settings.json");
    let is_set = std::env::var_os(PLUGIN_FOLDER).is_some()
        || spec.env.iter().any(|(name, _)| name == PLUGIN_FOLDER);
    let shares_settings = login.is_ours(settings) || login.leads_there(settings);
    if !is_set
        && shares_settings
        && let Some(plugins) = login.from.join(PLUGINS).to_str()
    {
        spec.env.push((PLUGIN_FOLDER.into(), plugins.into()));
    }
}

/// Where Claude Code keeps what it learned about the project of `cwd` in the first login. A link
/// can't do this: there Claude Code asks before each file that it writes.
pub(super) fn memory(login: &Login, cwd: &Path) -> Option<String> {
    let has_place = |file: PathBuf| match fs::read(file) {
        Ok(text) => serde_json::from_slice::<BTreeMap<String, IgnoredAny>>(&text)
            .ok()
            .is_none_or(|settings| settings.contains_key(MEMORY)),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    };
    // The person can choose the place, for all projects or for this one.
    let mut files = claude_settings::files(Some(login.from.to_owned()), cwd);
    files.push(login.folder.join("settings.json"));
    if files.into_iter().any(has_place) {
        return None;
    }
    let project = claude::slug_for_cwd(project(cwd)?.to_str()?);
    let memory = login.from.join("projects").join(project).join("memory");
    memory.to_str().map(str::to_owned)
}

/// The folder that stands for a project in Claude Code: the main folder of its repository, so
/// that all worktrees have the same memory and servers. Without a repository it is the folder
/// itself.
fn project(cwd: &Path) -> Option<PathBuf> {
    let cwd = cwd.canonicalize().ok()?;
    let top = cwd.ancestors().find(|folder| folder.join(".git").exists());
    let Some(top) = top else {
        return Some(cwd);
    };
    Some(main_folder(top).unwrap_or(top.to_owned()))
}

/// The main folder of the repository, if this one is a worktree of it.
fn main_folder(worktree: &Path) -> Option<PathBuf> {
    let link = worktree.join(".git");
    let text = fs::read_to_string(&link).ok()?;
    let own = worktree.join(text.trim().strip_prefix("gitdir:")?.trim());
    let named_in = |file: &str| {
        let path = fs::read_to_string(own.join(file)).ok()?;
        own.join(path.trim()).canonicalize().ok()
    };
    // Somebody can copy a worktree. The copy names the same repository, which doesn't know it.
    if named_in("gitdir")? != link {
        return None;
    }
    let shared = named_in("commondir")?;
    match shared.ends_with(".git") {
        true => shared.parent().map(Path::to_owned),
        // A repository that has only worktrees.
        false => Some(shared),
    }
}

/// The setting that says for this login which hooks the person trusts in the first one. Codex
/// writes that down for each path, and in another login the same file has another path. It
/// compares the hook with what the person saw, so this never makes it trust a changed one.
fn trusted_hooks(login: &Login) -> Option<String> {
    let read = |folder: &Path| fs::read_to_string(folder.join("config.toml")).ok();
    let hooks = |text: String| -> Option<BTreeMap<String, String>> {
        let settings = Document::parse(text).ok()?;
        let hooks = settings.get("hooks")?.as_table_like()?;
        let hooks = hooks.get("state")?.as_table_like()?;
        let states = hooks
            .iter()
            .map(|(hook, state)| (hook.to_owned(), written(state)));
        Some(states.collect())
    };
    let own = read(login.folder).and_then(hooks).unwrap_or_default();
    let theirs = read(login.from).and_then(hooks)?;
    // Codex follows links when it reads the folder's name from the environment, and not when it
    // finds the usual folder by itself.
    let folder = login.folder.canonicalize().ok()?;
    let from = login.from.canonicalize().ok()?;
    let mut trusted = Vec::new();
    for (hook, state) in &theirs {
        let place = [login.from, &from].into_iter().find_map(|from| {
            let place = hook.strip_prefix(from.to_str()?)?;
            place.starts_with('/').then_some(place)
        });
        let Some(place) = place else { continue };
        let hook = format!("{}{place}", folder.to_str()?);
        // The person answered here, perhaps after the hook changed.
        if !own.contains_key(&hook) {
            trusted.push(format!("{}={state}", quoted(&hook)));
        }
    }
    (!trusted.is_empty()).then(|| format!("{HOOK_TRUST}{{{}}}", trusted.join(",")))
}

/// The setting that keeps Codex's record of conversations where the login's own settings had it.
/// Those are aside while the login uses the ones of the first.
fn own_record(login: &Login) -> Option<String> {
    let named = |folder: &Path| record(&fs::read_to_string(folder.join("config.toml")).ok()?);
    if named(login.folder).is_some() {
        return None;
    }
    let place = named(&login.folder.join(BEFORE))?;
    let place = match place.strip_prefix("~") {
        Ok(below) => vapor_os::paths::local_client_home()?.join(below),
        Err(_) => login.folder.join(place),
    };
    Some(format!("{RECORD}{}", quoted(place.to_str()?)))
}

/// What Codex wrote down for a hook, on one line.
fn written(state: &Item) -> String {
    let fields = state
        .as_table_like()
        .into_iter()
        .flat_map(|state| state.iter());
    let fields = fields.filter_map(|(name, value)| {
        let value = match value.as_bool() {
            Some(value) => value.to_string(),
            None => quoted(value.as_str()?),
        };
        Some(format!("{}={value}", quoted(name)))
    });
    format!("{{{}}}", fields.collect::<Vec<_>>().join(","))
}

/// A string for TOML, which reads the ones of JSON.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

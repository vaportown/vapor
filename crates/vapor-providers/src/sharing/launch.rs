// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a link can't carry into another login goes along with each start of its client: the
//! person's servers, where the plugins are, and which hooks they trust.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::IgnoredAny;
use vapor_core::SpawnSpec;

use super::*;

/// With the file in the same word. Claude Code takes each word after a separate option as one
/// more file, also the person's prompt.
const SERVERS: &str = "--mcp-config=";
const HOOK_TRUST: &str = "hooks.state=";
/// Claude Code calls it a cache, but it is the whole folder with the plugins.
const PLUGIN_FOLDER: &str = "CLAUDE_CODE_PLUGIN_CACHE_DIR";

/// Where a company says what Claude Code may do: on a Mac, on Linux, and through the management
/// of the Mac.
const COMPANY: [&str; 3] = [
    "/Library/Application Support/ClaudeCode",
    "/etc/claude-code",
    "/Library/Managed Preferences",
];
/// With this, Claude Code ends at the option for servers.
const NO_SERVERS: &[u8] = b"disableSideloadFlags";

/// Prepares the start of a client on a login that shares. A problem here never stops the start.
pub fn apply(account: &AccountRecord, spec: &mut SpawnSpec) {
    let (Sharing::With(from), Some(folder)) = (account.sharing(), account.config_dir.as_deref())
    else {
        return;
    };
    let login = Login::new(account.provider, Path::new(folder), Path::new(from));
    if login.is_same() || !login.from.is_dir() || !login.shares() {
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
            let servers = servers(&login, options, &COMPANY.map(Path::new));
            servers.into_iter().collect()
        }
        _ => {
            let trusted = trusted_hooks(&login).into_iter();
            trusted.flat_map(|trusted| ["-c".into(), trusted]).collect()
        }
    };
    // In front, so that the person's own options win.
    spec.argv.splice(0..0, words);
}

/// How many words at the start of `options` are from [`apply`]. They don't change who pays.
pub(crate) fn added_words(client: ProviderKind, options: &[String]) -> usize {
    match (client, options) {
        (ProviderKind::Claude, [word, ..])
            if (word.strip_prefix(SERVERS)).is_some_and(|file| file.ends_with("/.claude.json")) =>
        {
            1
        }
        (ProviderKind::Codex, [option, value, ..]) if option == "-c" && is_trust(value) => 2,
        _ => 0,
    }
}

/// Whether this setting of Codex says which hooks the person trusts.
pub(crate) fn is_trust(setting: &str) -> bool {
    setting.starts_with(HOOK_TRUST)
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

/// The option that names the file with the servers that the person added to the first login.
/// Vapor only passes the path, because a server's settings can hold a key. The same file also
/// names the account, so a link to it can't do this.
fn servers(login: &Login, options: &[String], company: &[&Path]) -> Option<String> {
    #[derive(Deserialize)]
    struct Settings {
        #[serde(rename = "mcpServers")]
        servers: BTreeMap<String, IgnoredAny>,
    }
    let left_out = ["--bare", "--safe-mode", "--strict-mcp-config"];
    if options.iter().any(|word| left_out.contains(&word.as_str())) || may_end(login, company) {
        return None;
    }
    let file = crate::claude_auth::settings_file(login.from);
    // Claude Code doesn't start if the file names no servers.
    let reader = io::BufReader::new(File::open(&file).ok()?);
    let settings: Settings = serde_json::from_reader(reader).ok()?;
    (!settings.servers.is_empty()).then_some(format!("{SERVERS}{}", file.to_str()?))
}

/// Whether a company's settings can make Claude Code end at the option for servers.
pub(super) fn may_end(login: &Login, company: &[&Path]) -> bool {
    let below = |folder: &Path| -> Vec<_> {
        let names = names(folder).into_iter();
        names.map(|name| folder.join(name)).collect()
    };
    let mut files = vec![login.folder.join("remote-settings.json")];
    for place in company {
        let here = below(place);
        // `managed-settings.d`, and one folder for each user of the Mac.
        files.extend(here.iter().flat_map(|folder| below(folder)));
        files.extend(here);
    }
    files.iter().any(|file| {
        if file.ends_with("managed-mcp.json") {
            return true;
        }
        let says = file.ends_with("remote-settings.json")
            || file.ends_with("managed-settings.json")
            || file.ends_with("com.anthropic.claudecode.plist")
            || (file.parent()).is_some_and(|folder| folder.ends_with("managed-settings.d"));
        says && match fs::read(file) {
            Ok(text) => (text.windows(NO_SERVERS.len())).any(|part| part == NO_SERVERS),
            Err(e) => e.kind() != io::ErrorKind::NotFound,
        }
    })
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

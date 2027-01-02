// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Invoke the locally installed Trail or ask the daemon for a read-only route forecast.
use crate::VaporClient;
use std::time::Duration;
use vapor_proto::ProviderKind;

pub async fn run(args: Vec<String>) -> Result<i32, String> {
    if args.first().is_some_and(|s| s == "advise") {
        let usage = "vapor trail advise --provider <codex|claude|agy|grok> --fuel <amount> [--model <exact-id>]";
        if crate::command::asks_for_help(&args) {
            println!("{usage}");
            return Ok(0);
        }
        let mut provider = None;
        let mut fuel = None;
        let mut model = None;
        for pair in args[1..].chunks(2) {
            let [name, value] = pair else {
                return Err(usage.to_owned());
            };
            match name.as_str() {
                "--provider" if provider.is_none() => {
                    provider = Some(match value.as_str() {
                        "openai" | "codex" => ProviderKind::Codex,
                        "anthropic" | "claude" => ProviderKind::Claude,
                        "google" | "antigravity" | "agy" => ProviderKind::Antigravity,
                        "xai" | "grok" => ProviderKind::Grok,
                        _ => return Err(usage.to_owned()),
                    })
                }
                "--model" if model.is_none() && vapor_providers::trail::model_id(value) => {
                    model = Some(value.as_str())
                }
                "--fuel" if fuel.is_none() => {
                    fuel = Some(
                        value
                            .parse::<f64>()
                            .ok()
                            .filter(|x| x.is_finite() && *x > 0.0)
                            .ok_or(usage)?,
                    )
                }
                _ => return Err(usage.to_owned()),
            }
        }
        let advice = VaporClient::from_env()?
            .trail_advice(provider.ok_or(usage)?, fuel.ok_or(usage)?, model)
            .await?;
        println!(
            "{}",
            serde_json::to_string_pretty(&advice).map_err(|e| e.to_string())?
        );
        return Ok(0);
    }
    let mut args = args;
    if !crate::command::asks_for_help(&args)
        && let Some((slot, flag, id)) = approvals_session(&args)
    {
        // vapord is asked only about an id it could have named, and for at most 2 s: a
        // busy or missing vapord leaves the prefix rule below, and Trail still runs.
        let record = if names_a_wrapper(&id) {
            None
        } else {
            match VaporClient::from_env() {
                Ok(client) => tokio::time::timeout(Duration::from_secs(2), client.get_task(&id))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|task| task.session_id.map(|s| s.0)),
                Err(_) => None,
            }
        };
        if let Some(wrapper) = trail_session_for(&id, record) {
            args[slot] = format!("{flag}{wrapper}");
        }
    }
    let report = if is_wait_report(&args) {
        None
    } else {
        crate::telemetry::start_trail()
    };
    let result = launch(args);
    if let Some(finish) = report {
        finish(crate::telemetry::client_result(&result));
    }
    result
}

fn launch(args: Vec<String>) -> Result<i32, String> {
    let path = vapor_providers::trail::executable_path().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(path);
    // Unix replaces this process. Count the launch request, never infer completion.
    cmd.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(format!("cannot launch Vapor Trail: {}", cmd.exec()))
    }
    #[cfg(not(unix))]
    {
        cmd.status()
            .map(|s| s.code().unwrap_or(1))
            .map_err(|e| e.to_string())
    }
}

/// The prefix vapord puts before a terminal session's wrapper id to name its session record.
const SESSION_RECORD_PREFIX: &str = "session-";

/// The standalone reader accepts a database override before its subcommand. Inspect
/// only those positions so a database name or another command's argument cannot
/// select the passive startup path. Clap also accepts the unambiguous `--d` prefix.
pub(crate) fn is_wait_report(mut args: &[String]) -> bool {
    while let [arg, rest @ ..] = args {
        match arg.as_str() {
            "--db" | "--d" => {
                let Some((_, remaining)) = rest.split_first() else {
                    return false;
                };
                args = remaining;
            }
            arg if arg.starts_with("--db=") || arg.starts_with("--d=") => args = rest,
            command => return command == "session-waits",
        }
    }
    false
}

/// Where `vapor trail approvals` was given a session: the argument's index, the text
/// before the id in it (`--session=` or none), and the id. Only Trail's `approvals`
/// subcommand counts, after any `--db <path>` before it.
fn approvals_session(args: &[String]) -> Option<(usize, &'static str, String)> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "--db" => i += 2,
            a if a.starts_with("--db=") => i += 1,
            _ => break,
        }
    }
    if args.get(i).map(String::as_str) != Some("approvals") {
        return None;
    }
    let mut j = i + 1;
    while let Some(arg) = args.get(j) {
        if arg == "--session" {
            return args.get(j + 1).map(|id| (j + 1, "", id.clone()));
        }
        if let Some(id) = arg.strip_prefix("--session=") {
            return Some((j, "--session=", id.to_string()));
        }
        j += 1;
    }
    None
}

/// Whether an id is already one Trail files approvals under: a terminal wrapper's
/// (`vapor-…`) or a Mission run's, which its wrapper uses as its own.
fn names_a_wrapper(id: &str) -> bool {
    id.starts_with("vapor-") || id.starts_with("mission-")
}

/// The wrapper id Trail files a session's approvals under, when it differs from the id
/// given. `vapor sessions` shows vapord's session record (`session-vapor-…`, `task-…`),
/// while each approval carries the id of the wrapper that asked (`vapor-…`). `record` is
/// the wrapper vapord holds for that record, or `None` when vapord had no record or did
/// not answer.
fn trail_session_for(id: &str, record: Option<Option<String>>) -> Option<String> {
    if names_a_wrapper(id) {
        return None;
    }
    match record {
        Some(wrapper) => wrapper,
        // vapord forgets a session record some time after its session ends, and may not be
        // running at all; the record's id is still its wrapper's id behind the prefix.
        None => id.strip_prefix(SESSION_RECORD_PREFIX).map(str::to_string),
    }
}

/// All paths here come from the wrapper's own child and are confined to the
/// provider profile. Directory-wide modification time cannot identify a writer.
#[derive(Clone)]
pub(crate) struct NativeSource {
    pub pid: u32,
    pub profile: std::path::PathBuf,
    pub bin: String,
    pub cwd: String,
    pub profile_key: String,
    pub kind: ProviderKind,
    pub explicit_id: Option<String>,
    /// After a tab change the launch id stops identifying the live request.
    pub request_after_ms: Option<u64>,
}

impl NativeSource {
    fn live_payer(&self, now: u64) -> Option<String> {
        let cwd = std::path::Path::new(&self.cwd);
        let subject = match self.kind {
            ProviderKind::Codex => {
                let reading = vapor_providers::codex_rpc::probe_codex_child_usage(
                    &self.bin,
                    &self.profile,
                    cwd,
                    now,
                )
                .ok()?;
                vapor_providers::trail::codex_subject(&reading)?
            }
            ProviderKind::Claude => {
                if !claude_billing_settings_clear(&self.profile, cwd) {
                    return None;
                }
                let mut command = std::process::Command::new(&self.bin);
                vapor_providers::claude_auth::use_folder(&mut command, &self.bin, &self.profile);
                command.args(["auth", "status", "--json"]).current_dir(cwd);
                let deadline = std::time::Instant::now() + Duration::from_secs(4);
                let output = vapor_os::command_output::capture(&mut command, 65536, || {
                    std::time::Instant::now() >= deadline
                })
                .ok()?;
                if !output.status.success() || output.stdout.len() > 65536 {
                    return None;
                }
                let auth: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
                if auth["apiProvider"] != "firstParty" {
                    return None;
                }
                vapor_providers::trail::claude_subject(&auth, &self.profile)?
            }
            ProviderKind::Grok => {
                // whoami binds both user and team. The probe already hashes
                // this subject using Trail's xAI account key. [usage.login]
                vapor_providers::grok::subscription_profile(&self.profile).ok()?;
                let cli = vapor_providers::grok::verified_program(&self.bin).ok()?;
                return Some(
                    vapor_providers::grok::whoami(&cli, &self.profile, Duration::from_secs(8))
                        .ok()??
                        .key,
                );
            }
            ProviderKind::Antigravity => return None,
        };
        Some(vapor_providers::trail::account_key(self.kind, &subject))
    }

    /// The unique primary conversation UUID currently open by this
    /// child, without requiring first-party subscription billing checks (so `codex resume`
    /// and non-default profiles still detect `/new` conversation switches).
    pub(crate) fn conversation_id(&self) -> Option<String> {
        if self.kind == ProviderKind::Claude {
            return None;
        }
        self.open_source(false).map(|(id, _)| id)
    }

    pub(crate) fn receipt_source(&self) -> Option<(String, std::path::PathBuf)> {
        self.open_source(true)
    }

    fn open_source(&self, for_receipt: bool) -> Option<(String, std::path::PathBuf)> {
        #[cfg(test)]
        use tests::writable_files;
        #[cfg(not(test))]
        use vapor_os::process::writable_files;
        use vapor_providers::trail::uuid;
        if self.kind == ProviderKind::Claude
            && let Some(id) = &self.explicit_id
        {
            if !uuid(id) {
                return None;
            }
            // The UUID was passed to this exact child. Claude may create the project
            // directory and transcript only on the first turn. Reserve no account binding
            // until the file materializes at this exact, unredirected location.
            let mut path = self.profile.canonicalize().ok()?;
            let usual = vapor_providers::claude::slug_for_cwd(&self.cwd);
            let there = vapor_providers::claude::conversation_path(&path, &usual, id).is_file();
            for component in [
                "projects".to_owned(),
                if there {
                    usual
                } else {
                    vapor_providers::claude::project_of(&path, id, &usual)
                },
                format!("{id}.jsonl"),
            ] {
                path.push(component);
                match path.symlink_metadata() {
                    Ok(metadata) if metadata.is_symlink() => return None,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
            return Some((id.clone(), path));
        }
        let files = writable_files(self.pid)?;
        if self.kind == ProviderKind::Antigravity {
            let profile = self.profile.canonicalize().ok()?;
            if let Some(id) = antigravity_presence(&profile, &files) {
                let log = format!("brain/{id}/.system_generated/logs/transcript.jsonl");
                return Some((id, profile.join(log)));
            }
        }
        let root = match self.kind {
            ProviderKind::Claude => self
                .profile
                .join("projects")
                .join(vapor_providers::claude::slug_for_cwd(&self.cwd)),
            ProviderKind::Codex => self.profile.join("sessions"),
            ProviderKind::Grok => {
                let (id, path) = vapor_providers::grok::current(
                    &self.profile,
                    &self.cwd,
                    &files,
                    self.request_after_ms,
                )?;
                // Rex checkpoints follow a confirmed tab change from the wrapper.
                if for_receipt && self.explicit_id.as_ref() != Some(&id) {
                    return None;
                }
                return Some((id, path));
            }
            ProviderKind::Antigravity => self.profile.join("brain"),
        }
        .canonicalize()
        .ok()?;

        let mut matches = std::collections::BTreeSet::new();
        for path in files {
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
                || !std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
            {
                continue;
            }
            let Ok(path) = path.canonicalize() else {
                continue;
            };
            if !path.starts_with(&root) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|p| p.to_str()) else {
                continue;
            };
            let id = match self.kind {
                ProviderKind::Codex => vapor_providers::codex::conversation_of(&path),
                ProviderKind::Claude if path.parent() == Some(root.as_path()) => Some(stem),
                ProviderKind::Antigravity if stem == "transcript" => {
                    antigravity_transcript_id(&root, &path)
                }
                _ => None,
            };
            if let Some(id) = id.filter(|s| uuid(s)) {
                if self.kind == ProviderKind::Codex
                    && !codex_rollout_matches(&path, id, for_receipt)
                {
                    continue;
                }
                matches.insert((id.to_owned(), path));
            }
        }
        if self.kind == ProviderKind::Codex {
            let open = matches.iter().map(|(_, path)| path.clone());
            let seen = vapor_providers::codex::on_the_screen(open)?;
            matches.retain(|(_, path)| *path == seen);
        }
        (matches.len() == 1).then(|| matches.pop_first()).flatten()
    }
}

/// Antigravity can keep several databases open, and it opens its transcript only while it
/// works. Its own writable presence lock names the foreground conversation all the time.
pub(crate) fn antigravity_presence(
    profile: &std::path::Path,
    files: &[std::path::PathBuf],
) -> Option<String> {
    let dir = profile.join("presence");
    let mut ids = files
        .iter()
        .filter(|p| p.parent() == Some(&dir) && p.extension().is_some_and(|e| e == "lock"))
        .filter_map(|p| p.file_stem()?.to_str())
        .filter(|id| vapor_providers::trail::uuid(id));
    let first = ids.next()?;
    ids.all(|id| id == first).then(|| first.to_owned())
}

/// Both paths are canonical. A transcript in another profile, a nested
/// directory, or a different stream cannot identify this conversation.
pub(crate) fn antigravity_transcript_id<'a>(
    brain: &std::path::Path,
    path: &'a std::path::Path,
) -> Option<&'a str> {
    let mut parts = path.strip_prefix(brain).ok()?.iter();
    let id = parts.next()?.to_str()?;
    (vapor_providers::trail::uuid(id)
        && parts.eq([".system_generated", "logs", "transcript.jsonl"].map(std::ffi::OsStr::new)))
    .then_some(id)
}

pub(crate) fn codex_subscription_rollout(path: &std::path::Path, id: &str) -> bool {
    codex_rollout_matches(path, id, true)
}

fn codex_rollout_matches(path: &std::path::Path, id: &str, require_openai_provider: bool) -> bool {
    use std::io::{BufRead, BufReader, Read};
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut line = Vec::new();
    if BufReader::new(file)
        .take(512 * 1024)
        .read_until(b'\n', &mut line)
        .is_err()
    {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) else {
        return false;
    };
    vapor_providers::conversation::is_primary_codex_record(&value)
        && value["payload"]["id"] == id
        && (!require_openai_provider || value["payload"]["model_provider"] == "openai")
}

type Receipt = (String, std::path::PathBuf);
struct Observation {
    receipt: Receipt,
    meter_at: u64,
    token: vapor_proto::LeaseToken,
    seen: f64,
    since: f64,
    account: String,
}

impl Observation {
    fn advance(&mut self, previous: Option<Self>) -> Option<(f64, f64)> {
        let old = previous?;
        if self.token != old.token
            || self.account != old.account
            || self.receipt != old.receipt
            || self.seen <= old.seen
            || self.seen - old.seen > 120.0
            || self.meter_at < old.meter_at
        {
            return None;
        }
        self.since = old.since;
        let until = self.seen.min(self.meter_at as f64);
        (self.meter_at > old.meter_at && until > old.since).then_some((old.since, until))
    }
}

/// Keep the local index current for the verified writer even when metering is
/// unavailable. Only a file identity survives between observations.
#[derive(Default)]
pub(crate) struct MetadataIndex {
    last: Option<SourceVersion>,
}

#[derive(PartialEq, Eq)]
struct SourceVersion {
    path: std::path::PathBuf,
    transcript: FileVersion,
    // Grok can update the receipt after it saves the last response.
    meter: Option<FileVersion>,
}

/// Device and inode, size, and the time of the last change. A file that has the same ones
/// as before still has the same bytes.
type FileVersion = ((u64, u64), u64, Option<(i64, i64)>);

/// The version of a regular file of at most 128 MiB that no link below the profile leads to.
fn file_version(profile: &std::path::Path, path: &std::path::Path) -> Option<FileVersion> {
    use vapor_os::private_file::{file_change_time, file_identity, open_regular_below};
    let file = open_regular_below(profile, path.strip_prefix(profile).ok()?).ok()?;
    let meta = file.metadata().ok()?;
    let version = (file_identity(&meta)?, meta.len(), file_change_time(&meta));
    (meta.len() <= 128 * 1024 * 1024).then_some(version)
}

impl MetadataIndex {
    pub(crate) fn observe(&mut self, source: &NativeSource) -> Option<String> {
        let Ok(helper) = vapor_providers::trail::executable_path() else {
            return source.conversation_id();
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        self.observe_helper(source, &helper, || std::time::Instant::now() >= deadline)
    }

    fn observe_helper(
        &mut self,
        source: &NativeSource,
        helper: &std::path::Path,
        expired: impl FnMut() -> bool,
    ) -> Option<String> {
        self.observe_with(source, helper, |mut cmd| {
            // The sampler runs off the PTY and lease renewal threads. A busy
            // index can miss this wake, but must leave the next one eligible.
            vapor_os::command_output::status(&mut cmd, expired).is_ok_and(|status| status.success())
        })
    }

    fn observe_with(
        &mut self,
        source: &NativeSource,
        helper: &std::path::Path,
        run: impl FnOnce(std::process::Command) -> bool,
    ) -> Option<String> {
        let (id, path) = source.open_source(false)?;
        if source.profile_key.is_empty() {
            // A newly created Codex profile can still identify its own writer
            // for conversation switching, even without a launch-time identity.
            return (source.kind == ProviderKind::Codex).then_some(id);
        }
        // Never widen a missing file into a directory scan, follow a redirect,
        // or attribute a transcript in a replacement profile to this child.
        let profile = source.profile.canonicalize().ok()?;
        if !path.starts_with(&profile)
            || vapor_providers::trail::profile_key(&profile).as_ref() != Some(&source.profile_key)
        {
            return None;
        }
        let Some(version) = file_version(&profile, &path) else {
            return Some(id);
        };
        let meter = if source.kind == ProviderKind::Grok {
            file_version(&profile, &vapor_providers::grok::usage_path(&path))
        } else {
            None
        };
        let current = SourceVersion {
            path,
            transcript: version,
            meter,
        };
        if self.last.as_ref() != Some(&current) {
            let mut cmd = Tracker::command(helper);
            cmd.args(["sync", &format!("--{}", source.kind.command())])
                .arg(&current.path);
            if run(cmd) {
                self.last = Some(current);
            }
        }
        Some(id)
    }
}

pub(crate) struct Tracker {
    previous: Option<Observation>,
    native_conversation: Option<String>,
    first_payer: Option<(vapor_proto::LeaseToken, String, bool)>,
    executable: std::path::PathBuf,
}

impl Tracker {
    /// None without the program that keeps the record.
    pub fn new() -> Option<Self> {
        Some(Self {
            previous: None,
            native_conversation: None,
            first_payer: None,
            executable: vapor_providers::trail::executable_path().ok()?,
        })
    }

    pub fn take_native_conversation(&mut self) -> Option<String> {
        self.native_conversation.take()
    }

    /// Observe both ends. Nothing before the first sample, after a swap, or on a
    /// shared server whose transcript writer we cannot identify is assigned.
    pub fn sample<T: vapor_core::PoolTransport>(
        &mut self,
        transport: &T,
        token: vapor_proto::LeaseToken,
        session: &vapor_proto::SessionId,
        source: &NativeSource,
    ) {
        self.native_conversation = None;
        let previous = self.previous.take();
        let Some(binding) = transport.trail_binding(token) else {
            return;
        };
        if binding.profile_key != source.profile_key
            || vapor_providers::trail::profile_key(&source.profile).as_ref()
                != Some(&source.profile_key)
            || binding.provider != source.kind
            || &binding.session_id != session
            || binding.account.len() != 64
            || !binding.account.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return;
        }
        let Some(receipt) = source.receipt_source() else {
            return;
        };
        // The child owns the unique writable transcript in this lease's profile.
        // Knowing which conversation to open needs no cost or funding inference.
        self.native_conversation = Some(receipt.0.clone());
        let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
            return;
        };
        let now = now.as_secs_f64();
        if (binding.acquired_at as f64) > now || (binding.observed_at as f64) > now {
            return;
        }
        if self
            .first_payer
            .as_ref()
            .is_none_or(|(old, _, _)| *old != token)
        {
            self.first_payer = Some((token, binding.account.clone(), false));
        }
        let (_, first, changed) = self
            .first_payer
            .as_mut()
            .expect("lease has an initial payer");
        *changed |= first != &binding.account;
        if *changed {
            return;
        }
        // Recheck the child's own profile and working directory at each boundary. The
        // daemon deliberately uses isolated, first-party probe options which can differ.
        if previous
            .as_ref()
            .is_none_or(|old| old.token != token || old.meter_at != binding.observed_at)
        {
            match source.live_payer(now as u64) {
                Some(key) if &key == first => {}
                Some(_) => {
                    *changed = true;
                    return;
                }
                None => return,
            }
        }
        let mut next = Observation {
            token,
            account: binding.account.clone(),
            receipt: receipt.clone(),
            since: now,
            seen: now,
            meter_at: binding.observed_at,
        };
        let interval = next.advance(previous);
        self.previous = Some(next);
        let Some((from, until)) = interval else {
            return;
        };
        let key = binding.account;
        let (id, path) = receipt;
        if !path.is_file() {
            return;
        }
        let ok = Self::command(&self.executable)
            .args([
                "bind-window",
                "--account",
                &key,
                "--provider",
                vapor_providers::trail::provider(source.kind),
                "--session",
                &id,
                "--from",
                &from.to_string(),
                "--until",
                &until.to_string(),
            ])
            .status()
            .is_ok_and(|s| s.success());
        if ok && let Some(last) = &mut self.previous {
            last.since = until;
        }
    }

    fn command(executable: &std::path::Path) -> std::process::Command {
        use std::process::Stdio;
        let mut command = std::process::Command::new(executable);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }
}

/// A first-party login can coexist with a higher-precedence API helper in settings.
/// Inspect only routing keys. Values and project content never leave the process.
fn claude_billing_settings_clear(profile: &std::path::Path, cwd: &std::path::Path) -> bool {
    use std::{fs, path::PathBuf};
    let mut files = vec![
        profile.join("settings.json"),
        profile.join("settings.local.json"),
    ];
    for dir in cwd.ancestors() {
        files.push(dir.join(".claude/settings.json"));
        files.push(dir.join(".claude/settings.local.json"));
    }
    let managed = if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/ClaudeCode")
    } else {
        PathBuf::from("/etc/claude-code")
    };
    files.push(managed.join("managed-settings.json"));
    match fs::read_dir(managed.join("managed-settings.d")) {
        Ok(items) => {
            for item in items {
                let Ok(item) = item else { return false };
                if item.path().extension().is_some_and(|x| x == "json") {
                    files.push(item.path());
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    if cfg!(target_os = "macos")
        && PathBuf::from("/Library/Managed Preferences/com.anthropic.claudecode.plist").exists()
    {
        return false;
    }
    files.iter().all(|file| {
        use std::io::Read;
        let handle = match fs::File::open(file) {
            Ok(f) => f,
            Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
        };
        let mut text = Vec::new();
        if handle.take(1024 * 1024 + 1).read_to_end(&mut text).is_err() || text.len() > 1024 * 1024
        {
            return false;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&text) else {
            return false;
        };
        v.is_object()
            && v.get("apiKeyHelper").is_none()
            && !v
                .get("env")
                .and_then(|x| x.as_object())
                .is_some_and(|env| claude_billing_env().any(|name| env.contains_key(name)))
    })
}

fn claude_billing_env() -> impl Iterator<Item = &'static str> {
    vapor_providers::claude_payer::account_variables().chain([
        "CLAUDE_CONFIG_DIR_OVERRIDE",
        "CLAUDE_CODE_MANAGED_SETTINGS_PATH",
    ])
}

/// Strips Vapor's own launch arguments (primer, ephemeral Claude approval hook
/// settings, and the permission mode) so subscription metering and Claude
/// conversation-ID assignment evaluate the underlying client launch options.
pub(crate) fn launch_options_without_vapor_flags(kind: ProviderKind, argv: &[String]) -> Vec<&str> {
    // A queued prompt follows "--". It can contain arbitrary prose. The primer is the
    // same in every launch, so it does not change what the launch is billed as.
    let mut options = vapor_providers::primer::launch_options(kind, argv);
    // Vapor's ephemeral approval hook flags do not change billing.
    if kind == ProviderKind::Claude {
        let mut stripped = Vec::with_capacity(options.len());
        let mut i = 0;
        while i < options.len() {
            if options[i] == "--settings"
                && options.get(i + 1).is_some_and(|raw| {
                    vapor_providers::approval_hook::is_vapor_claude_settings(raw)
                })
            {
                i += 2;
                continue;
            }
            if let Some(raw) = options[i].strip_prefix("--settings=")
                && vapor_providers::approval_hook::is_vapor_claude_settings(raw)
            {
                i += 1;
                continue;
            }
            stripped.push(options[i]);
            i += 1;
        }
        options = stripped;
    }
    // Who pays for a session doesn't depend on its folders or its permission mode.
    options.retain(|word| !word.starts_with(vapor_providers::mode::ADD_FOLDER));
    for place in vapor_providers::mode::places(kind, &options)
        .into_iter()
        .rev()
    {
        options.drain(place);
    }
    options
}

/// Custom billing routes, including API or cloud sessions, cannot use the enrollment's
/// subscription evidence. Only instrument the ordinary local interactive form.
pub(crate) fn local_subscription(spec: &vapor_core::SpawnSpec, kind: ProviderKind) -> bool {
    if !vapor_providers::mission_routing::metered_program(kind, std::path::Path::new(&spec.program))
    {
        return false;
    }
    let markers: Vec<&str> = match kind {
        ProviderKind::Claude => claude_billing_env().collect(),
        ProviderKind::Codex => vec![
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "OPENAI_BASE_URL",
            "CODEX_REMOTE_APP_SERVER_URL",
        ],
        ProviderKind::Grok => return vapor_providers::grok::local_subscription(spec),
        ProviderKind::Antigravity => return false,
    };
    let pays = |k: &str| {
        std::env::var_os(k).is_some() && !vapor_providers::claude_payer::is_left_out(k)
            || spec.env.iter().any(|(name, _)| name == k)
    };
    if markers.iter().any(|k| pays(k)) {
        return false;
    }
    let options = launch_options_without_vapor_flags(kind, &spec.argv);
    let mut args = options.iter().copied();
    if vapor_providers::mission_routing::metered_options(kind, args.clone()) {
        return true;
    }
    while let Some(arg) = args.next() {
        match arg {
            "--model" | "-m" if args.next().is_some() => {}
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `vapor sessions` shows `session-vapor-…` while Trail files each approval under the
    /// wrapper's own id, `vapor-…`, so `vapor trail approvals --session` with the id the
    /// person sees found nothing. Either form now finds the same records.
    #[test]
    fn approvals_take_the_session_id_the_person_sees_or_the_wrappers() {
        let args = |list: &[&str]| -> Vec<String> { list.iter().map(|a| (*a).into()).collect() };
        // Where the session is given.
        assert_eq!(
            approvals_session(&args(&["approvals", "--session", "session-vapor-1-2"])),
            Some((2, "", "session-vapor-1-2".into()))
        );
        assert_eq!(
            approvals_session(&args(&[
                "--db",
                "/d",
                "approvals",
                "--all",
                "--session=task-1"
            ])),
            Some((4, "--session=", "task-1".into()))
        );
        for list in [
            &["approvals"][..],
            &["approvals", "--all"][..],
            &["approvals", "--session"][..],
            &["status", "--session", "session-vapor-1-2"][..],
            &[
                "bind-window",
                "--account",
                "approvals",
                "--session",
                "session-vapor-1-2",
            ][..],
        ] {
            assert_eq!(approvals_session(&args(list)), None, "{list:?}");
        }

        // A record vapord holds maps to its wrapper's id; one with no wrapper stays.
        let wrapper = |w: &str| Some(Some(w.to_string()));
        assert_eq!(
            trail_session_for(
                "session-vapor-3677-1796790683",
                wrapper("vapor-3677-1796790683")
            ),
            Some("vapor-3677-1796790683".into())
        );
        assert_eq!(
            trail_session_for("task-1796784987-2", wrapper("vapor-4811-1796790713")),
            Some("vapor-4811-1796790713".into())
        );
        assert_eq!(trail_session_for("task-1796784398-1", Some(None)), None);
        // A record vapord has since removed, or vapord not answering: the prefix vapord
        // adds to a terminal session's id goes.
        assert_eq!(
            trail_session_for("session-vapor-1-2", None),
            Some("vapor-1-2".into())
        );
        assert_eq!(trail_session_for("task-1-2", None), None);
        // Wrapper and Mission run ids go as given, without asking vapord.
        for id in ["vapor-3677-1796790683", "mission-307fffd4"] {
            assert!(names_a_wrapper(id));
            assert_eq!(trail_session_for(id, None), None);
        }
    }

    fn sample(token: u64, seen: f64, meter_at: u64) -> Observation {
        Observation {
            token: vapor_proto::LeaseToken(token),
            account: "a".to_string(),
            receipt: ("id".to_string(), "/synthetic/file".into()),
            since: seen,
            seen,
            meter_at,
        }
    }

    #[test]
    fn bracket_only_same_receipt_on_unbroken_lease_with_new_account_evidence() {
        let first = sample(1, 101.1, 99);
        let mut same = sample(1, 115.0, 99);
        assert_eq!(same.advance(Some(first)), None);
        let mut refresh = sample(1, 125.0, 122);
        assert_eq!(refresh.advance(Some(same)), Some((101.1, 122.0)));
        let mut rotated = sample(2, 131.0, 129);
        assert_eq!(rotated.advance(Some(refresh)), None);
        let mut resumed = sample(2, 500.0, 495);
        assert_eq!(resumed.advance(Some(rotated)), None);
        let mut next = sample(2, 505.0, 503);
        next.account = "b".into();
        assert_eq!(next.advance(Some(resumed)), None);
    }

    #[test]
    fn project_billing_helper_disables_subscription_attribution() {
        let profile = std::env::temp_dir().join(format!(
            "vapor-trail-project-settings-{}",
            std::process::id()
        ));
        let project = profile.join("workspace");
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::write(
            project.join(".claude/settings.local.json"),
            br#"{"apiKeyHelper":"fixture"}"#,
        )
        .unwrap();
        assert!(!claude_billing_settings_clear(&profile, &project));
        std::fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn generated_claude_session_can_be_observed_before_its_first_turn() {
        let id = vapor_providers::trail::new_claude_id(&[]).unwrap();
        let profile = std::env::temp_dir().join(format!("vapor-trail-before-turn-{id}"));
        std::fs::create_dir(&profile).unwrap();
        let source = NativeSource {
            kind: ProviderKind::Claude,
            bin: "claude".into(),
            cwd: "/workspace".into(),
            explicit_id: Some(id.clone()),
            request_after_ms: None,
            pid: std::process::id(),
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile: profile.clone(),
        };
        let expected = profile
            .canonicalize()
            .unwrap()
            .join("projects/-workspace")
            .join(format!("{id}.jsonl"));
        assert_eq!(source.receipt_source(), Some((id, expected)));
        std::fs::remove_dir(&profile).unwrap();
    }

    // Other tests open and close files on the same test runner. A changing
    // writer set must fail closed, so observe an isolated client process.
    // Each acknowledgement follows the corresponding descriptor change.
    fn open_rollout(path: &std::path::Path) -> std::process::Child {
        start_rollout(std::process::Command::new("/bin/sh"), path)
    }

    fn start_rollout(
        mut shell: std::process::Command,
        path: &std::path::Path,
    ) -> std::process::Child {
        use std::io::Read;
        use std::process::Stdio;

        vapor_test_support::inherit_only_stdio(&mut shell);
        let mut child = shell
            .env_clear()
            .args([
                "-ec",
                r#"exec 3>>"$1"; printf .; read -r line || exit 0
                   exec 3>&-; printf .; read -r line || exit 0"#,
                "fixture",
            ])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
        child
    }

    #[test]
    fn rollout_fixture_excludes_inherited_writers() {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("rollout.jsonl");
        let other = std::fs::File::create(root.join("other.jsonl")).unwrap();
        let mut shell = std::process::Command::new("/bin/sh");
        // SAFETY: duplicate a writer in the child only. fcntl is async-signal-safe.
        // F_DUPFD models an unrelated writer without close-on-exec.
        unsafe {
            shell.pre_exec(move || {
                if libc::fcntl(other.as_raw_fd(), libc::F_DUPFD, 10) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = start_rollout(shell, &path);
        let writers = vapor_os::process::writable_files(child.id());
        assert!(child.wait().unwrap().success());
        let mut writers = writers.unwrap();
        writers.retain(|p| p.starts_with(&root));
        assert_eq!(writers, [path]);
    }

    // Keep the rollout and metadata checks. Replace only the OS answer for
    // this PID on the test thread, restoring it even when an assertion fails.
    type WriterReply = (u32, Vec<std::path::PathBuf>);
    thread_local! {
        static WRITER: std::cell::RefCell<Option<WriterReply>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn writable_files(pid: u32) -> Option<Vec<std::path::PathBuf>> {
        if let Some((owner, paths)) = WRITER.with_borrow(Clone::clone)
            && pid == owner
        {
            return Some(paths);
        }
        vapor_os::process::writable_files(pid)
    }

    struct RestoreWriter(Option<WriterReply>);

    impl Drop for RestoreWriter {
        fn drop(&mut self) {
            WRITER.set(self.0.take());
        }
    }

    fn writer_for(pid: u32, paths: &[std::path::PathBuf]) -> RestoreWriter {
        RestoreWriter(WRITER.replace(Some((pid, paths.to_vec()))))
    }

    // [sessions.open] Detecting a new tab and authorizing a Rex checkpoint
    // are separate decisions. A launch UUID alone proves neither one.
    #[test]
    fn grok_recovery_waits_for_the_wrapper_to_confirm_its_writing_tab() {
        use vapor_test_support::grok;
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().canonicalize().unwrap();
        let id = "0193e4e8-7cf5-4e92-814d-24141ff066bd";
        let path = grok::snapshot(&profile, &profile, id, 1, &[grok::request("Check")]);
        let mut source = NativeSource {
            pid: 123,
            bin: "grok".into(),
            cwd: profile.to_string_lossy().into_owned(),
            explicit_id: Some(grok::ASK.into()),
            request_after_ms: None,
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile: profile.clone(),
            kind: ProviderKind::Grok,
        };
        let lease = profile.join(format!("agent-host/session-leases/{id}.lock"));
        let _writer = writer_for(source.pid, &[lease]);
        assert_eq!(source.conversation_id().as_deref(), Some(id));
        assert!(source.receipt_source().is_none());
        source.explicit_id = Some(id.into());
        assert_eq!(source.receipt_source(), Some((id.into(), path.clone())));
        let mut index = MetadataIndex::default();
        let helper = std::path::Path::new("/fixture/trail");
        let calls = std::cell::Cell::new(0);
        let mut tick = || {
            assert_eq!(
                index
                    .observe_with(&source, helper, |command| {
                        assert_eq!(
                            command.get_args().collect::<Vec<_>>(),
                            ["sync", "--grok", path.to_str().unwrap()]
                        );
                        calls.set(calls.get() + 1);
                        true
                    })
                    .as_deref(),
                Some(id)
            );
        };
        tick();
        tick();
        assert_eq!(calls.get(), 1);
        grok::finish(&path, id, grok::ASK, 1, 20);
        tick();
        tick();
        assert_eq!(calls.get(), 2);
        grok::finish(&path, id, grok::ASK, 1, 100);
        tick();
        assert_eq!(calls.get(), 3);
        source.request_after_ms = Some(5);
        assert!(source.conversation_id().is_none());
        source.request_after_ms = None;
        let _gone = writer_for(source.pid, &[]);
        assert!(source.receipt_source().is_none());
    }

    /// `/cd` and a worktree move the file of a conversation to the project of another folder.
    #[test]
    fn a_claude_session_keeps_its_conversation_in_another_folder() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        let id = "00000000-0000-4000-8000-000000000001";
        let source = NativeSource {
            pid: 0,
            bin: "fixture".into(),
            cwd: "/sample".into(),
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile: profile.clone(),
            kind: ProviderKind::Claude,
            explicit_id: Some(id.to_owned()),
            request_after_ms: None,
        };
        let file = |cwd| vapor_providers::claude::conversation_path(&profile, cwd, id);
        let found = |cwd| Some((id.to_owned(), file(cwd)));
        assert_eq!(source.receipt_source(), found("/sample"));
        std::fs::create_dir_all(file("/moved").parent().unwrap()).unwrap();
        std::fs::write(file("/moved"), "{}\n").unwrap();
        assert_eq!(source.receipt_source(), found("/moved"));
    }

    /// After `/new` Codex keeps the conversation from before open.
    #[test]
    fn a_codex_session_is_the_conversation_that_the_person_went_on_in() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        std::fs::create_dir_all(profile.join("sessions")).unwrap();
        let ids = [
            "00000000-0000-4000-8000-000000000002",
            "00000000-0000-4000-8000-000000000001",
        ];
        let open = [("10", ids[0]), ("11", ids[1])].map(|(hour, id)| {
            let file = format!("sessions/rollout-2026-12-22T{hour}-00-00-{id}.jsonl");
            let meta = serde_json::json!({
                "timestamp": format!("2026-12-22T{hour}:00:00.000Z"),
                "type": "session_meta",
                "payload": {"id": id, "model_provider": "openai", "source": "cli"},
            });
            std::fs::write(profile.join(&file), meta.to_string()).unwrap();
            profile.join(file)
        });
        let source = NativeSource {
            pid: 0,
            bin: "fixture".into(),
            cwd: "/sample".into(),
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile,
            kind: ProviderKind::Codex,
            explicit_id: None,
            request_after_ms: None,
        };
        for (open, id) in [(&open[..1], ids[0]), (&open[..], ids[1])] {
            let _writer = writer_for(0, open);
            assert_eq!(source.conversation_id().as_deref(), Some(id));
        }
    }

    #[test]
    fn metadata_reads_only_the_owned_writer_without_a_billing_observation() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        let id = "00000000-0000-4000-8000-000000000001";
        for (kind, flag, path) in [
            (
                ProviderKind::Codex,
                "--codex",
                profile.join(format!("sessions/rollout-2026-12-22T10-00-00-{id}.jsonl")),
            ),
            (
                ProviderKind::Claude,
                "--claude",
                profile
                    .join("projects")
                    .join(vapor_providers::claude::slug_for_cwd("/sample"))
                    .join(format!("{id}.jsonl")),
            ),
            (
                ProviderKind::Antigravity,
                "--agy",
                profile.join(format!(
                    "brain/{id}/.system_generated/logs/transcript.jsonl"
                )),
            ),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut file = std::fs::File::create(&path).unwrap();
            writeln!(file, "{}", serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":"/sample","model_provider":"fixture"}})).unwrap();
            let _writer = writer_for(0, std::slice::from_ref(&path));
            let mut src = NativeSource {
                pid: 0,
                profile: profile.clone(),
                bin: "fixture".into(),
                cwd: "/sample".into(),
                profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
                kind,
                explicit_id: (kind == ProviderKind::Claude).then(|| id.to_owned()),
                request_after_ms: None,
            };
            let mut seen = MetadataIndex::default();
            let calls = std::cell::Cell::new(0);
            let inspect = |cmd: std::process::Command| {
                assert_eq!(
                    cmd.get_args().collect::<Vec<_>>(),
                    [
                        std::ffi::OsStr::new("sync"),
                        std::ffi::OsStr::new(flag),
                        path.as_os_str(),
                    ]
                );
                calls.set(calls.get() + 1);
                true
            };
            let helper = std::path::Path::new("synthetic-trail");
            if kind == ProviderKind::Codex {
                assert!(src.receipt_source().is_none());
            }
            for _ in 0..2 {
                assert_eq!(
                    seen.observe_with(&src, helper, inspect).as_deref(),
                    Some(id)
                );
            }
            assert_eq!(calls.get(), 1);
            writeln!(file, "{{}}").unwrap();
            seen.observe_with(&src, helper, |_| false);
            seen.observe_with(&src, helper, inspect);
            assert_eq!(calls.get(), 2);
            // The same bytes at a link, or in another file, are another version.
            let version = || file_version(&profile, &path);
            let (first, aside) = (version(), path.with_extension("aside"));
            std::fs::rename(&path, &aside).unwrap();
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&aside, &path).unwrap();
                assert!(version().is_none());
                std::fs::remove_file(&path).unwrap();
            }
            std::fs::write(&path, std::fs::read(&aside).unwrap()).unwrap();
            assert_ne!(version(), first);
            std::fs::rename(&aside, &path).unwrap();
            src.profile_key = "replacement".into();
            writeln!(file, "{{}}").unwrap();
            assert!(seen.observe_with(&src, helper, inspect).is_none());
            src.profile_key.clear();
            assert_eq!(
                seen.observe_with(&src, helper, inspect).as_deref(),
                (kind == ProviderKind::Codex).then_some(id)
            );
            assert_eq!(calls.get(), 2);
        }
    }

    /// After the person went back to an earlier prompt, the file has an ID of its own, too.
    #[test]
    fn a_codex_conversation_keeps_its_id_in_a_later_file() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        let id = "00000000-0000-4000-8000-000000000001";
        let own = "00000000-0000-4000-8000-000000000002";
        let sessions = profile.join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let path = sessions.join(format!("rollout-2026-12-22T10-00-00-{id}_{own}.jsonl"));
        let meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":"/repo","model_provider":"openai"}});
        std::fs::write(&path, meta.to_string()).unwrap();
        let _writer = writer_for(0, std::slice::from_ref(&path));
        let source = NativeSource {
            kind: ProviderKind::Codex,
            bin: "codex".into(),
            cwd: "/repo".into(),
            explicit_id: None,
            request_after_ms: None,
            pid: 0,
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile,
        };
        assert_eq!(source.receipt_source(), Some((id.to_owned(), path)));
    }

    #[test]
    fn antigravity_may_open_many_databases_but_must_own_one_presence_lock() {
        const ID: &str = "12345678-aaaa-4bbb-8ccc-0123456789ab";
        let root = std::path::Path::new("/local");
        let mut files = vec![
            root.join(format!("conversations/{ID}.db")),
            root.join(format!("unrelated/{ID}.lock")),
            root.join("presence/not-an-id.lock"),
        ];
        assert!(antigravity_presence(root, &files).is_none());
        let held = root.join(format!("presence/{ID}.lock"));
        files.extend([held.clone(), held]);
        assert_eq!(antigravity_presence(root, &files).as_deref(), Some(ID));
        files.push(root.join("presence/12345678-aaaa-4bbb-8ccc-0123456789ac.lock"));
        assert!(antigravity_presence(root, &files).is_none());
    }

    #[test]
    fn an_idle_antigravity_client_names_its_conversation() {
        let id = "12345678-aaaa-4bbb-8ccc-0123456789ab";
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        let _lock = writer_for(0, &[profile.join(format!("presence/{id}.lock"))]);
        let source = NativeSource {
            pid: 0,
            bin: "fixture".into(),
            cwd: "/sample".into(),
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile,
            kind: ProviderKind::Antigravity,
            explicit_id: None,
            request_after_ms: None,
        };
        assert_eq!(source.conversation_id().as_deref(), Some(id));
        // Its transcript doesn't exist before the first turn.
        let helper = std::path::Path::new("synthetic-trail");
        let seen = MetadataIndex::default().observe_with(&source, helper, |_| unreachable!());
        assert_eq!(seen.as_deref(), Some(id));
    }

    /// A lease's payer is fixed at its first verified sample. A different payer under the
    /// same lease stops attribution for that lease, even if the first payer returns.
    #[test]
    fn a_payer_change_under_one_lease_stops_attribution_for_that_lease() {
        use std::sync::Mutex;
        use vapor_proto::{
            AccountRecord, AcquireLeaseRequest, Lease, LeaseToken, SessionId, TrailLeaseBinding,
        };

        struct Probe(Mutex<TrailLeaseBinding>);
        impl vapor_core::PoolTransport for Probe {
            fn acquire_lease(&self, _: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
                unreachable!()
            }
            fn renew_lease(&self, _: LeaseToken, _: u64) -> Result<bool, String> {
                unreachable!()
            }
            fn release_lease(&self, _: LeaseToken) -> Result<(), String> {
                unreachable!()
            }
            fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
                unreachable!()
            }
            fn trail_binding(&self, _: LeaseToken) -> Option<TrailLeaseBinding> {
                Some(self.0.lock().unwrap().clone())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().canonicalize().unwrap();
        // The client is signed in with the first payer's login all the time.
        let auth = serde_json::json!({
            "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
            "orgId": "org-fixture", "email": "first@example.com",
        });
        let client = profile.join("client");
        vapor_test_support::write_ready_script(
            &client,
            &format!("#!/bin/sh\necho '{auth}'\n"),
            0o755,
        );
        let subject = vapor_providers::trail::claude_subject(&auth, &profile).unwrap();
        let first = vapor_providers::trail::account_key(ProviderKind::Claude, &subject);
        let source = NativeSource {
            kind: ProviderKind::Claude,
            bin: client.to_string_lossy().into_owned(),
            cwd: "/".into(),
            explicit_id: vapor_providers::trail::new_claude_id(&[]),
            request_after_ms: None,
            pid: 0,
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile,
        };
        let session = SessionId("test".into());
        let binding = |account: String| TrailLeaseBinding {
            provider: source.kind,
            session_id: session.clone(),
            profile_key: source.profile_key.clone(),
            daemon_host: vapor_proto::HostId("example".into()),
            account,
            acquired_at: 10,
            observed_at: 11,
        };
        let transport = Probe(Mutex::new(binding(first.clone())));
        let mut tracker = Tracker {
            native_conversation: None,
            previous: None,
            first_payer: None,
            executable: "/usr/bin/true".into(),
        };
        let mut attributed = |lease| {
            tracker.sample(&transport, LeaseToken(lease), &session, &source);
            tracker.previous.is_some()
        };
        assert!(attributed(1));
        *transport.0.lock().unwrap() = binding("b".repeat(64));
        assert!(!attributed(1));
        *transport.0.lock().unwrap() = binding(first);
        assert!(
            !attributed(1),
            "nothing after the payer changed under the lease"
        );
        assert!(attributed(2), "a new lease starts over");
    }

    #[test]
    fn uniquely_open_native_writer_identifies_the_wrapped_codex_session() {
        use std::io::{Read, Write};
        let id = vapor_providers::trail::new_claude_id(&[]).unwrap();
        let profile = std::env::temp_dir().join(format!("vapor-trail-writer-{id}"));
        let sessions = profile.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join(format!("rollout-2026-12-22T10-00-00-{id}.jsonl"));
        let mut writer = std::fs::File::create(&path).unwrap();
        writeln!(
            writer,
            "{}",
            serde_json::json!({"type":"session_meta","payload":{"id":id,"model_provider":"openai"}})
        )
        .unwrap();
        drop(writer);
        let mut client = open_rollout(&path);
        let source = NativeSource {
            kind: ProviderKind::Codex,
            bin: "codex".into(),
            cwd: "/".into(),
            explicit_id: None,
            request_after_ms: None,
            pid: client.id(),
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile: profile.clone(),
        };
        assert_eq!(
            source.receipt_source(),
            Some((id, path.canonicalize().unwrap()))
        );
        client
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"close\n")
            .unwrap();
        client
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut [0])
            .unwrap();
        assert!(source.receipt_source().is_none());
        assert!(client.wait().unwrap().success());
        std::fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn native_codex_source_cannot_name_a_worker_or_side_chat() {
        // A side chat may be the only rollout with an open writer while the
        // primary editor is idle. The lease belongs to the primary session.
        let id = vapor_providers::trail::new_claude_id(&[]).unwrap();
        let profile = std::env::temp_dir().join(format!("vapor-trail-child-{id}"));
        let sessions = profile.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join(format!("rollout-2026-12-22T10-00-00-{id}.jsonl"));
        let mut client = open_rollout(&path);
        let source = NativeSource {
            kind: ProviderKind::Codex,
            bin: "codex".into(),
            cwd: "/repo".into(),
            explicit_id: None,
            request_after_ms: None,
            pid: client.id(),
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            profile: profile.clone(),
        };
        let mut observations = Vec::new();
        for (thread, cwd) in [
            ("subagent", "/repo"),
            ("tui_side_chat", "/repo"),
            ("user", "/another"),
            ("user", "/repo"),
        ] {
            std::fs::write(
                &path,
                serde_json::json!({"type":"session_meta",
                "payload":{"id":id, "model_provider":"openai","source":"cli",
                "thread_source":thread,"cwd":cwd}})
                .to_string(),
            )
            .unwrap();
            observations.push(source.receipt_source().is_some());
        }
        assert!(client.wait().unwrap().success());
        std::fs::remove_dir_all(profile).unwrap();
        // `codex --cd`, `--worktree`, and `resume` work in another folder.
        assert_eq!(observations, [false, false, true, true]);
    }

    #[test]
    fn verify_native_codex_rollout_identity_and_billing_route() {
        use std::io::Write;
        let id = "8842a3a5-b05f-49eb-82c5-afc979c92bd0";
        let path = std::env::temp_dir().join(format!(
            "vapor-trail-test-{}-{}.jsonl",
            std::process::id(),
            id
        ));
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        writeln!(
            f,
            "{}",
            serde_json::json!({"type":"session_meta","payload":{"id":id,"model_provider":"custom"}})
        )
        .unwrap();
        assert!(!codex_subscription_rollout(&path, id));
        std::fs::write(&path, serde_json::json!({"type":"session_meta","payload":{"id":id,"model_provider":"openai"}}).to_string()).unwrap();
        assert!(codex_subscription_rollout(&path, id));
        assert!(!codex_subscription_rollout(&path, "another-id"));
        drop(f);
        std::fs::remove_file(&path).unwrap();
    }

    // [missions.fuel] Track only a launch with the same safe subscription options.
    #[test]
    fn grok_binds_only_the_verified_session_and_release() {
        use vapor_core::ProviderAdapter;
        use vapor_providers::grok;
        let root = tempfile::tempdir().unwrap();
        let account = vapor_providers::import::signed_in(
            ProviderKind::Grok,
            Some(root.path()),
            "me@example.org",
            Some(&"a".repeat(64)),
        );
        for model in ["grok-4.7", "grok-5-beta"] {
            let mut spec = grok::GrokAdapter
                .build_spawn_spec(
                    &account,
                    "/project",
                    Some(model),
                    &[
                        "--effort".into(),
                        "high".into(),
                        "--".into(),
                        "--model other".into(),
                    ],
                )
                .unwrap();
            spec.program = "grok".into();
            assert!(local_subscription(&spec, ProviderKind::Grok));
            let settings = root.path().join("config.toml");
            std::fs::write(
                &settings,
                format!("[model.'{model}']\nbase_url='https://example.invalid'"),
            )
            .unwrap();
            assert!(!local_subscription(&spec, ProviderKind::Grok));
            std::fs::remove_file(settings).unwrap();
            let mut alternate = spec.clone();
            alternate
                .env
                .push(("GROK_API_KEY".into(), "fixture".into()));
            assert!(!local_subscription(&alternate, ProviderKind::Grok));
            spec.argv.insert(0, "--model=other".into());
            assert!(!local_subscription(&spec, ProviderKind::Grok));
        }
    }

    #[test]
    fn native_codex_review_preserves_subscription_evidence() {
        let kind = ProviderKind::Codex;
        for (model_args, effort) in [
            (&[][..], &[][..]),
            (
                &["--model", "gpt-6.2-astra"][..],
                &["-c", r#"model_reasoning_effort="ultra""#][..],
            ),
        ] {
            let spec = |options: &[&str]| vapor_core::SpawnSpec {
                program: "codex".into(),
                argv: model_args
                    .iter()
                    .chain(options)
                    .chain(effort)
                    .map(|arg| (*arg).into())
                    .collect(),
                env: vec![],
                cwd: "/fixture".into(),
                initial_prompt_via_queue: true,
            };
            let reviewed = spec(&vapor_providers::mode::CODEX_AUTO_REVIEW_ARGS);
            assert_eq!(
                local_subscription(&reviewed, kind),
                local_subscription(&spec(&[]), kind)
            );

            let mut custom_billing = reviewed;
            custom_billing
                .argv
                .extend(["-c".into(), r#"model_provider="other""#.into()]);
            assert!(!local_subscription(&custom_billing, kind));
        }
    }

    #[test]
    fn native_claude_review_preserves_subscription_evidence() {
        let kind = ProviderKind::Claude;
        let spec = |argv: &[&str]| vapor_core::SpawnSpec {
            program: "claude".into(),
            argv: argv.iter().map(|arg| (*arg).into()).collect(),
            env: Vec::new(),
            cwd: "/".into(),
            initial_prompt_via_queue: true,
        };
        let settings = r#"{"skipWorkflowUsageWarning":true}"#;
        for (plain, reviewed) in [
            (spec(&[]), spec(&["--permission-mode", "auto"])),
            (spec(&[]), spec(&["--permission-mode", "plan"])),
            (spec(&[]), spec(&["--add-dir=/work/library"])),
            (spec(&[]), spec(&["--dangerously-skip-permissions"])),
            (
                spec(&[
                    "--model",
                    "claude-fable-20-1",
                    "--effort",
                    "max",
                    "--settings",
                    settings,
                ]),
                spec(&[
                    "--permission-mode",
                    "auto",
                    "--model",
                    "claude-fable-20-1",
                    "--effort",
                    "max",
                    "--settings",
                    settings,
                ]),
            ),
            (
                spec(&[
                    "--model",
                    "claude-fable-20-1",
                    "--effort",
                    "max",
                    "--settings",
                    settings,
                ]),
                spec(&[
                    "--model",
                    "claude-fable-20-1",
                    "--permission-mode",
                    "auto",
                    "--effort",
                    "max",
                    "--settings",
                    settings,
                ]),
            ),
        ] {
            assert_eq!(
                local_subscription(&reviewed, kind),
                local_subscription(&plain, kind),
                "{:?}",
                reviewed.argv
            );
        }
    }

    /// The primer does not change what a launch is billed as, for the launch shapes
    /// Vapor's routing chooses. Neither does turning off Codex's question about updates.
    #[test]
    fn the_primer_leaves_metering_as_it_was() {
        let launches: [(ProviderKind, &str, &[&str]); 6] = [
            (ProviderKind::Claude, "claude", &["--model", "m"]),
            (
                ProviderKind::Claude,
                "claude",
                &["--model", "m", "--effort", "high"],
            ),
            (
                ProviderKind::Codex,
                "codex",
                &["--model", "m", "-c", "model_reasoning_effort=\"high\""],
            ),
            (
                ProviderKind::Codex,
                "codex",
                &["--model", "m", "--", "-c not an option"],
            ),
            (ProviderKind::Codex, "codex", &[]),
            (ProviderKind::Codex, "codex", &["-m", "gpt-6.3-astra"]),
        ];
        let home = tempfile::tempdir().unwrap();
        for (kind, program, argv) in launches {
            let plain = vapor_core::SpawnSpec {
                program: program.into(),
                argv: argv.iter().map(|s| s.to_string()).collect(),
                env: vec![("CODEX_HOME".into(), "/nonexistent-vapor-test".into())],
                cwd: "/".into(),
                initial_prompt_via_queue: true,
            };
            let mut primed = plain.clone();
            if kind == ProviderKind::Codex {
                let words = vapor_providers::codex::NO_UPDATE_QUESTION;
                primed.argv.splice(0..0, words.map(str::to_owned));
                let declined = ["-c", r#"notice.model_migrations={"a"="b"}"#];
                primed.argv.splice(0..0, declined.map(str::to_owned));
            }
            vapor_providers::primer::apply(kind, &mut primed, Some(home.path()));
            assert_ne!(primed.argv, plain.argv, "{argv:?} got the primer");
            assert_eq!(
                local_subscription(&primed, kind),
                local_subscription(&plain, kind),
                "{argv:?}"
            );
            assert_eq!(
                vapor_providers::primer::launch_options(kind, &primed.argv),
                vapor_providers::primer::launch_options(kind, &plain.argv)
            );
        }
    }

    #[test]
    fn metadata_observe_timeout_leaves_no_zombie_without_tokio_runtime() {
        use std::io::Write;

        let root = tempfile::tempdir().unwrap();
        let profile = root.path().canonicalize().unwrap();
        let id = "00000000-0000-4000-8000-000000000001";
        let path = profile
            .join("projects")
            .join(vapor_providers::claude::slug_for_cwd("/sample"))
            .join(format!("{id}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "{{}}").unwrap();

        let pid_tmp = profile.join("helper.pid.tmp");
        let pid_file = profile.join("helper.pid");
        let helper = profile.join("synthetic-trail");
        let script = format!(
            "#!/bin/sh\necho $$ > '{}' && mv '{}' '{}'\nexec sleep 60\n",
            pid_tmp.display(),
            pid_tmp.display(),
            pid_file.display(),
        );
        vapor_test_support::write_ready_script(&helper, &script, 0o755);

        let source = NativeSource {
            pid: 0,
            profile: profile.clone(),
            bin: "fixture".into(),
            cwd: "/sample".into(),
            profile_key: vapor_providers::trail::profile_key(&profile).unwrap(),
            kind: ProviderKind::Claude,
            explicit_id: Some(id.to_owned()),
            request_after_ms: None,
        };

        let helper_path = helper.clone();
        let pid_check = pid_file.clone();
        let (seen, remained_eligible, child_pid) = std::thread::spawn(move || {
            let mut index = MetadataIndex::default();
            let safety_deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut recorded_pid = None;
            let seen = index.observe_helper(&source, &helper_path, || {
                if let Ok(text) = std::fs::read_to_string(&pid_check)
                    && let Ok(pid) = text.trim().parse::<u32>()
                {
                    recorded_pid = Some(pid);
                    return true;
                }
                std::time::Instant::now() >= safety_deadline
            });
            (seen, index.last.is_none(), recorded_pid)
        })
        .join()
        .unwrap();

        assert_eq!(seen.as_deref(), Some(id));
        assert!(remained_eligible);
        let pid = child_pid.expect("synthetic helper wrote its pid before timeout");
        assert_eq!(
            vapor_os::process::is_alive(pid),
            Some(false),
            "timed-out trail helper pid {pid} remained alive or zombie after observe returned"
        );
    }
}

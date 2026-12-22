// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Desktop projection process. The daemon ships this executable beside vapord so the
//! TypeScript compiler and JS interpreter stay outside the latency-sensitive daemon.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::Stdio;
use std::time::Duration;
use vapor_proto::ViewNode;
use vapor_store::{RegisteredPluginRecord, VaporStore};

mod session_cache;
pub use session_cache::{SessionHints, SessionSlotCache};

static LOCAL_SOURCES: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub(crate) fn local_directory() -> Option<&'static std::path::PathBuf> {
    LOCAL_SOURCES.get()
}

pub fn set_local_directory(path: std::path::PathBuf) {
    let _ = LOCAL_SOURCES.set(path);
}

#[derive(Serialize, Deserialize)]
pub struct RenderRequest {
    pub action: RenderAction,
    pub plugins: Vec<RegisteredPluginRecord>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderAction {
    SessionSlots {
        slots: Vec<String>,
        rows: Vec<(String, Value)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reuse: Option<SessionHints>,
    },
    Page {
        page: String,
        state: Value,
    },
    WorkspacePage {
        id: String,
        owner: Option<String>,
        forum: Option<Box<vapor_proto::ForumSnapshot>>,
    },
    Icon {
        seed: String,
        #[serde(default)]
        size_px: Option<u32>,
        #[serde(default)]
        accent_hex: Option<String>,
    },
    Slots {
        slot: String,
        rows: Vec<(Value, ViewNode)>,
    },
    WorkspacePages,
    Name {
        context: Value,
        #[serde(default)]
        established: bool,
    },
}
pub fn session_slots(
    db: &VaporStore,
    slots: Vec<String>,
    rows: Vec<(String, Value)>,
) -> Result<Value, String> {
    invoke(
        db,
        RenderAction::SessionSlots {
            slots,
            rows,
            reuse: None,
        },
    )
}

pub fn workspace_pages(db: &VaporStore) -> Result<Vec<vapor_proto::WorkspacePage>, String> {
    serde_json::from_value(invoke(db, RenderAction::WorkspacePages)?).map_err(|e| e.to_string())
}

#[derive(Serialize, Deserialize)]
pub enum WorkspacePageLookup {
    Missing,
    OwnerChanged,
    Found(ViewNode),
}

// The host evaluates plugins into typed nodes before writing JSON. HTTP callers
// need the lookup envelope but can forward its already validated node directly.
#[derive(Deserialize)]
pub(crate) enum ProjectedPage {
    Missing,
    OwnerChanged,
    Found(Value),
}

pub fn workspace_page(
    db: &VaporStore,
    id: String,
    owner: Option<String>,
    project: &str,
) -> Result<WorkspacePageLookup, String> {
    workspace_page_result(db, id, owner, project)
}

pub(crate) fn workspace_page_result<T: serde::de::DeserializeOwned>(
    db: &VaporStore,
    id: String,
    owner: Option<String>,
    project: &str,
) -> Result<T, String> {
    let forum = if id == "forum" && owner.is_some() {
        Some(Box::new(db.forum_snapshot(project)?))
    } else {
        None
    };
    serde_json::from_value(invoke(
        db,
        RenderAction::WorkspacePage { id, owner, forum },
    )?)
    .map_err(|e| e.to_string())
}

pub fn plugin_page(db: &VaporStore, page: &str, state: Value) -> Result<ViewNode, String> {
    serde_json::from_value(plugin_page_json(db, page, state)?).map_err(|e| e.to_string())
}

pub(crate) fn plugin_page_json(db: &VaporStore, page: &str, state: Value) -> Result<Value, String> {
    invoke(
        db,
        RenderAction::Page {
            page: page.into(),
            state,
        },
    )
}
pub fn plugin_slots(
    db: &VaporStore,
    slot: &str,
    rows: Vec<(Value, ViewNode)>,
) -> Result<Vec<ViewNode>, String> {
    plugin_slot_values(db, slot, rows)?
        .into_iter()
        .map(|node| serde_json::from_value(node).map_err(|e| e.to_string()))
        .collect()
}

pub(crate) fn plugin_slot_values(
    db: &VaporStore,
    slot: &str,
    rows: Vec<(Value, ViewNode)>,
) -> Result<Vec<Value>, String> {
    let count = rows.len();
    if count > 128 {
        return Err("maximum 128 rows per projection".into());
    }
    let value = invoke(
        db,
        RenderAction::Slots {
            slot: slot.into(),
            rows,
        },
    )?;
    match value {
        Value::Array(nodes) if nodes.len() == count => Ok(nodes),
        _ => Err("plugin host returned an invalid slot batch".into()),
    }
}
pub fn plugin_name(
    _db: &VaporStore,
    _context: Value,
    _established: bool,
) -> Result<Option<vapor_proto::NameTaskOutput>, String> {
    // No title, so the daemon names the session with its own rules. The art
    // entry, though empty, keeps it from asking the helper for an icon.
    Ok(Some(vapor_proto::NameTaskOutput {
        facets: [("session-art".to_owned(), serde_json::json!({}))].into(),
        ..Default::default()
    }))
}

/// How the helper starts each line about a `name_task` plugin it could not run.
pub const NAME_FAILURE_PREFIX: &str = "name_task plugin ";

/// The helper's line about a `name_task` plugin stopped by `cause`. The plugin id is the
/// one part a plugin chooses, so it goes through [`log_safe`]: a line break in an id
/// cannot start a second line.
pub fn name_failure_line(plugin: &str, cause: &str) -> String {
    format!(
        "{NAME_FAILURE_PREFIX}{} stopped by {cause}",
        log_safe(plugin)
    )
}

/// `text` for one log line: at most 128 characters kept, and every control character,
/// Unicode format character (bidirectional embeddings, overrides and isolates, zero-width
/// characters), and separator other than the ASCII space escaped (`\n`, `\u{202e}`), so
/// none can split the line or change how it reads. Letters and marks in any script are
/// kept as written.
pub fn log_safe(text: &str) -> String {
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if i == 128 {
            out.push_str("...");
            break;
        }
        if c != ' ' && (c.is_control() || is_format_or_separator(c)) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// The Unicode format characters (general category Cf) and the separators (Zs, Zl, Zp).
fn is_format_or_separator(c: char) -> bool {
    matches!(
        c,
        '\u{a0}'
            | '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{1680}'
            | '\u{180e}'
            | '\u{2000}'..='\u{200f}'
            | '\u{2028}'..='\u{202f}'
            | '\u{205f}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{3000}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// The daemon's warnings for the helper's lines about `name_task` plugins it could not
/// run: the plugin and the limit that stopped it.
pub fn name_failures(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter(|line| line.starts_with(NAME_FAILURE_PREFIX))
        .map(|line| format!("vapord: warning: {line}"))
        .collect()
}

pub(crate) fn name_fallback_message(established: bool) -> &'static str {
    if established {
        "keeping the existing session name"
    } else {
        "using the built-in namer for the first name"
    }
}

/// Warn once per failure and naming outcome.
pub(crate) fn warn_name_fallback(cause: &str, established: bool) -> Option<String> {
    warn_once(format!(
        "vapord: warning: the name_task plugins could not run ({}). {}",
        log_safe(cause),
        name_fallback_message(established)
    ))
}

/// Distinct warning lines remembered; past this, one line says the rest are suppressed.
const WARNING_CAP: usize = 256;

#[derive(Default)]
struct Warnings {
    seen: std::collections::BTreeSet<String>,
    full: bool,
}

impl Warnings {
    /// What to print for `line`: the line the first time, nothing on a repeat, and once
    /// the set is full, one line saying further warnings are suppressed, then nothing.
    fn note(&mut self, line: String) -> Option<String> {
        if self.seen.contains(&line) {
            return None;
        }
        if self.seen.len() >= WARNING_CAP {
            if self.full {
                return None;
            }
            self.full = true;
            return Some(format!(
                "vapord: warning: {WARNING_CAP} different warnings seen; further warnings suppressed"
            ));
        }
        self.seen.insert(line.clone());
        Some(line)
    }
}

/// Prints `line` to stderr the first time this process sees it, and returns what it
/// printed. A warning about a cause that repeats on every rename is printed once.
pub(crate) fn warn_once(line: String) -> Option<String> {
    static SEEN: std::sync::Mutex<Warnings> = std::sync::Mutex::new(Warnings {
        seen: std::collections::BTreeSet::new(),
        full: false,
    });
    let printed = SEEN.lock().unwrap_or_else(|e| e.into_inner()).note(line);
    if let Some(line) = &printed {
        eprintln!("{line}");
    }
    printed
}

/// A naming plugin's answer, less any facet in the daemon's own `vapor.` namespace
/// (`vapor.trigger`, `vapor.mission`, `vapor.routing`): those say what started a
/// session and how it is counted, which only the daemon writes.
fn name_answer(value: Value) -> Result<Option<vapor_proto::NameTaskOutput>, String> {
    let mut answer: Option<vapor_proto::NameTaskOutput> =
        serde_json::from_value(value).map_err(|e| e.to_string())?;
    if let Some(answer) = &mut answer {
        answer.facets.retain(|key, _| !key.starts_with("vapor."));
    }
    Ok(answer)
}

pub(crate) struct GeneratedArt {
    pub data: Vec<u8>,
    pub facet: Value,
}
impl GeneratedArt {
    pub fn store(mut self, db: &VaporStore, previous: Option<&Value>) -> Result<Value, String> {
        use sha2::{Digest, Sha256};
        let previous_sha = previous.and_then(|facet| facet.get("icon_sha256")?.as_str());
        let same = previous_sha.filter(|sha| *sha == format!("{:x}", Sha256::digest(&self.data)));
        let sha = match same {
            Some(sha) if db.get_blob(sha)?.is_some() => sha.to_owned(),
            _ => db.put_blob("image/png", &self.data, crate::DaemonState::now_secs())?,
        };
        self.facet["icon_sha256"] = Value::String(sha);
        Ok(self.facet)
    }
}
pub fn procedural_icon(db: &VaporStore, seed: String) -> Result<Value, String> {
    generate_procedural_art(db, seed, 128, None)?.store(db, None)
}
pub(crate) fn generate_procedural_art(
    db: &VaporStore,
    seed: String,
    size_px: u32,
    accent_hex: Option<String>,
) -> Result<GeneratedArt, String> {
    use base64::Engine;
    let mut icon = invoke(
        db,
        RenderAction::Icon {
            seed,
            size_px: Some(size_px),
            accent_hex,
        },
    )?;
    let encoded = icon
        .as_object_mut()
        .and_then(|obj| obj.remove("png"))
        .ok_or("missing procedural PNG")?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_str().ok_or("malformed PNG")?)
        .map_err(|e| e.to_string())?;
    Ok(GeneratedArt { data, facet: icon })
}

fn accepts_slot(plugin: &RegisteredPluginRecord, scopes: &[&str]) -> bool {
    plugin.enabled
        && !scopes.is_empty()
        && plugin
            .approved_permissions
            .ui_slots
            .iter()
            .any(|slot| slot == "*" || scopes.contains(&slot.as_str()))
}

/// A person can replace the embedded namer by ejecting it or granting
/// another extension its slot. Check both before skipping a name event.
pub(crate) fn has_name_extension(db: &VaporStore) -> bool {
    local_directory().is_some_and(|dir| dir.join("bonsai-namer/plugin.ts").is_file())
        || db.list_registered_plugins().is_ok_and(|plugins| {
            plugins
                .iter()
                .any(|plugin| accepts_slot(plugin, &["name_task"]))
        })
}

fn invoke(db: &VaporStore, action: RenderAction) -> Result<Value, String> {
    invoke_reporting(db, action).map(|(value, _)| value)
}

/// [`invoke`], with what the helper wrote to stderr.
fn invoke_reporting(db: &VaporStore, action: RenderAction) -> Result<(Value, String), String> {
    let background = matches!(
        &action,
        RenderAction::Name { .. } | RenderAction::Icon { .. }
    );
    let scopes: Vec<&str> = match &action {
        RenderAction::Icon { .. } => vec![],
        RenderAction::Name { .. } => vec!["name_task"],
        RenderAction::WorkspacePages
        | RenderAction::WorkspacePage { .. }
        | RenderAction::Page { .. } => vec!["workspace.pages"],
        RenderAction::Slots { slot, .. } => vec![slot.as_str()],
        RenderAction::SessionSlots { slots, .. } => slots.iter().map(String::as_str).collect(),
    };
    let plugins = db
        .list_registered_plugins()?
        .into_iter()
        .filter(|p| accepts_slot(p, &scopes))
        .collect();
    let mut request = RenderRequest { action, plugins };
    let mut input = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    // Optional hints must never displace a valid request at the size limit.
    if input.len() > 4 * 1024 * 1024
        && let RenderAction::SessionSlots { reuse, .. } = &mut request.action
        && reuse.take().is_some()
    {
        input = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    }
    drop(request);
    if input.len() > 4 * 1024 * 1024 {
        return Err("projection input exceeds 4 MiB".into());
    }
    let (stdout, stderr) = wait_for_render(async move {
        static UI_HOSTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
        static BACKGROUND_HOSTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let _permit = if background {
            tokio::time::timeout(Duration::from_secs(5), BACKGROUND_HOSTS.acquire())
                .await
                .map_err(|_| "background plugin queue busy")?
                .map_err(|_| "background plugin queue closed")?
        } else {
            UI_HOSTS.try_acquire().map_err(|_| "plugin hosts busy")?
        };
        run_helper_reporting(None, &input, Duration::from_secs(3), LOCAL_SOURCES.get()).await
    })?;
    Ok((
        serde_json::from_str(&stdout).map_err(|e| e.to_string())?,
        stderr,
    ))
}

type RenderOutput = Result<(String, String), String>;

/// The blocking caller can outlive Tokio's I/O and timer drivers. Give the
/// runtime ownership of the child and its timeout so shutdown drops both
/// together. The caller only polls the join handle.
fn wait_for_render(work: impl Future<Output = RenderOutput> + Send + 'static) -> RenderOutput {
    let runtime = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
    match runtime.block_on(crate::spawn_background(work)) {
        Ok(result) => result,
        Err(error) if error.is_cancelled() => Err("plugin host stopped during shutdown".into()),
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

static PROTECTED: std::sync::OnceLock<Vec<std::path::PathBuf>> = std::sync::OnceLock::new();

/// Records the folders no sandboxed helper may take as its root or hold: the daemon's
/// home folder and every folder it keeps files in. Set once, at startup.
pub fn set_protected_folders(folders: Vec<std::path::PathBuf>) {
    let _ = PROTECTED.set(folders);
}

/// The daemon's own folders for `home`, with the state file, socket, plugins folder and
/// database it was started with: what `--native-helper` is told to protect. A relative
/// state, socket, plugins or database path is resolved against `working`, the daemon's
/// working folder at startup, so the folder it names is protected rather than dropped;
/// with no working folder it is left out. A home that is not absolute names nothing.
pub fn daemon_folders(
    home: &std::path::Path,
    working: Option<&std::path::Path>,
    state: Option<&std::path::Path>,
    socket: Option<&std::path::Path>,
    plugins: &std::path::Path,
    database: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
    let resolve = |path: &std::path::Path| {
        if path.is_absolute() {
            Some(path.to_path_buf())
        } else {
            working.map(|w| w.join(path))
        }
    };
    let parent = |file: Option<&std::path::Path>| {
        file.and_then(resolve)
            .and_then(|f| f.parent().map(std::path::Path::to_path_buf))
    };
    let mut folders = Vec::new();
    if home.is_absolute() {
        folders.extend([
            home.to_path_buf(),
            home.join(".config/vapor"),
            home.join(".local/share/vapor"),
            home.join(".local/state/vapor"),
            home.join(".cache/vapor"),
        ]);
    }
    folders.extend(resolve(plugins));
    folders.extend(parent(state));
    folders.extend(parent(socket));
    folders.extend(parent(database));
    folders.retain(|f| f.is_absolute() && f.parent().is_some());
    let mut seen = std::collections::HashSet::new();
    folders.retain(|f| seen.insert(f.clone()));
    folders
}

/// `vapor-plugin-host --native-helper` with the daemon's folders to protect, as
/// arguments the daemon builds before the policy, which neither a plugin's manifest
/// nor its environment can reach. A daemon that was not started through `vapord`'s
/// command line (tests, embedding) protects its home folder's standard folders.
pub(crate) fn native_helper_command() -> Result<tokio::process::Command, String> {
    let mut cmd = helper_command()?;
    cmd.arg("--native-helper");
    let fallback;
    let folders = match PROTECTED.get() {
        Some(folders) => folders,
        None => {
            let home = crate::state::default_home_dir();
            fallback = daemon_folders(
                &home,
                None,
                None,
                None,
                &crate::plugins::default_plugins_dir(&home),
                None,
            );
            &fallback
        }
    };
    for folder in folders {
        cmd.arg("--protect").arg(folder);
    }
    Ok(cmd)
}

pub(crate) fn helper_command() -> Result<tokio::process::Command, String> {
    let exe = vapor_os::update::running_program().map_err(|e| e.to_string())?;
    let mut dir = exe.parent().ok_or("unknown installation directory")?;
    if cfg!(debug_assertions) && dir.ends_with("deps") {
        dir = dir.parent().ok_or("missing debug directory")?;
    }
    let path = dir.join("vapor-plugin-host");
    let mut cmd = tokio::process::Command::new(path);
    cmd.env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(cmd)
}

pub(crate) async fn run_helper(
    mode: Option<&str>,
    input: &str,
    timeout: Duration,
    local_sources: Option<&std::path::PathBuf>,
) -> Result<String, String> {
    run_helper_reporting(mode, input, timeout, local_sources)
        .await
        .map(|(stdout, _)| stdout)
}

/// [`run_helper`], with what the helper wrote to stderr.
pub(crate) async fn run_helper_reporting(
    mode: Option<&str>,
    input: &str,
    timeout: Duration,
    local_sources: Option<&std::path::PathBuf>,
) -> Result<(String, String), String> {
    let mut cmd = helper_command()?;
    if let Some(dir) = local_sources {
        cmd.env("VAPOR_LOCAL_PLUGIN_DIR", dir);
    }
    if let Some(mode) = mode {
        cmd.arg(mode);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let output = crate::plugins::collect_bounded_output(
        &mut child,
        input,
        tokio::time::Instant::now() + timeout,
        "vapor-plugin-host",
        if mode == Some("--sync-exchange") {
            9 * 1024 * 1024
        } else {
            1024 * 1024
        },
    )
    .await?;
    if !output.status.success() {
        return Err("workspace helper exited unsuccessfully".into());
    }
    Ok((output.stdout, output.stderr))
}

#[cfg(test)]
mod art_tests {
    use super::*;

    // A blocking worker may outlive the clock that drives the helper's timeout.
    #[test]
    fn shutdown_cancels_a_pending_render_without_panicking_the_worker() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let handle = runtime.handle().clone();
        let (started, pending) = tokio::sync::oneshot::channel();
        let worker = std::thread::spawn(move || {
            let _guard = handle.enter();
            wait_for_render(async move {
                let mut timer = std::pin::pin!(tokio::time::timeout(
                    Duration::from_secs(3),
                    std::future::pending::<()>(),
                ));
                assert!(futures_util::poll!(&mut timer).is_pending());
                started.send(()).unwrap();
                let _ = timer.await;
                Ok((String::new(), String::new()))
            })
        });
        runtime.block_on(pending).unwrap();
        drop(runtime);
        assert!(worker.join().unwrap().is_err());
    }

    #[test]
    fn a_late_render_cannot_start_a_helper_after_shutdown() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let handle = runtime.handle().clone();
        drop(runtime);
        let _guard = handle.enter();
        let result = wait_for_render(async { panic!("late render started") });
        assert!(result.is_err());
    }

    // A namer the helper could not run is logged once per plugin and cause, naming the
    // limit, so a fallback to the built-in title shows up in a failure log.
    #[test]
    fn a_namer_the_helper_could_not_run_is_logged_once() {
        let stderr = format!(
            "{}\nother output\n",
            name_failure_line("local/test-namer", "the step or CPU-time budget")
        );
        let lines = name_failures(&stderr);
        assert_eq!(
            lines,
            vec![
                "vapord: warning: name_task plugin local/test-namer stopped by the step or CPU-time budget"
                    .to_string()
            ]
        );
        assert_eq!(warn_once(lines[0].clone()), Some(lines[0].clone()));
        assert_eq!(warn_once(lines[0].clone()), None, "a repeat is not printed");
    }

    // A plugin id cannot start a second log line or make one unbounded.
    #[test]
    fn a_plugin_id_is_escaped_and_cut_in_a_warning() {
        let line = name_failure_line(
            "demo/x\nname_task plugin forged stopped by the memory cap",
            "a script error",
        );
        assert_eq!(name_failures(&line).len(), 1, "{line}");
        assert!(line.starts_with("name_task plugin demo/x\\nname_task plugin forged"));
        let flipped = name_failure_line("demo/\u{202e}gnimaner\u{200b}", "the memory cap");
        assert!(
            flipped.starts_with("name_task plugin demo/\\u{202e}gnimaner\\u{200b} stopped"),
            "{flipped}"
        );
        let spaced = name_failure_line("a\u{2066}b\u{2029}c\u{a0}d\u{85}e", "the memory cap");
        assert!(
            spaced.starts_with("name_task plugin a\\u{2066}b\\u{2029}c\\u{a0}d\\u{85}e stopped"),
            "{spaced}"
        );
        // Letters and marks in any script read as written.
        let named = name_failure_line("local/日本語-café-नमस्ते", "the memory cap");
        assert!(
            named.starts_with("name_task plugin local/日本語-café-नमस्ते stopped"),
            "{named}"
        );
        let long = name_failure_line(&"a".repeat(1000), "the memory cap");
        assert!(long.contains(&format!("{}... stopped by the memory cap", "a".repeat(128))));
        assert!(long.len() < 200);
    }

    // The fallback warning from `state.rs` is printed once, with its cause made safe.
    #[test]
    fn a_naming_failure_reports_the_correct_fallback_once() {
        for (established, expected) in [
            (false, "using the built-in namer for the first name"),
            (true, "keeping the existing session name"),
        ] {
            let printed = warn_name_fallback("helper\nexited", established);
            assert_eq!(
                printed.unwrap(),
                format!(
                    "vapord: warning: the name_task plugins could not run (helper\\nexited). {expected}"
                )
            );
            assert_eq!(warn_name_fallback("helper\nexited", established), None);
        }
    }

    #[test]
    fn warnings_past_the_cap_are_suppressed_with_one_line() {
        let mut warnings = Warnings::default();
        for i in 0..WARNING_CAP {
            assert_eq!(warnings.note(format!("w{i}")), Some(format!("w{i}")));
        }
        assert_eq!(warnings.note("w0".into()), None);
        let suppressed = warnings.note("new".into()).unwrap();
        assert!(
            suppressed.ends_with("further warnings suppressed"),
            "{suppressed}"
        );
        assert_eq!(warnings.note("newer".into()), None);
        assert_eq!(warnings.seen.len(), WARNING_CAP);
    }

    #[test]
    fn refreshing_art_metadata_reuses_the_tasks_existing_blob_reference() {
        let db = VaporStore::open_in_memory("art").unwrap();
        let art = |label| GeneratedArt {
            data: b"identical content".to_vec(),
            facet: serde_json::json!({"fallback_glyph":label}),
        };
        let first = art("A").store(&db, None).unwrap();
        let second = art("B").store(&db, Some(&first)).unwrap();
        assert_eq!(second["fallback_glyph"], "B");
        assert_eq!(second["icon_sha256"], first["icon_sha256"]);
        let blob = db
            .get_blob(first["icon_sha256"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(blob.ref_count, 1);
    }

    // A naming plugin may write its own facets, never the daemon's: a forged
    // `vapor.trigger` would make a session count against a trigger, or lead its
    // events back to a firing that never started it.
    #[test]
    fn a_naming_answer_never_carries_the_daemons_own_facets() {
        let answer = name_answer(serde_json::json!({
            "title": "Review",
            "facets": {
                "vapor.trigger": {"trigger": "t", "firing": "f", "cause": 1, "depth": 0},
                "vapor.mission": {"id": "m"},
                "vapor.routing": {"tier": "x"},
                "session-art": {"fallback_glyph": "R"},
            }
        }))
        .unwrap()
        .unwrap();
        assert_eq!(answer.title.as_deref(), Some("Review"));
        assert_eq!(
            answer.facets.keys().collect::<Vec<_>>(),
            vec!["session-art"]
        );
    }
}

#[cfg(test)]
mod protected_folder_tests {
    use super::daemon_folders;
    use std::path::{Path, PathBuf};

    #[test]
    fn the_daemon_protects_its_home_its_folders_and_a_state_file_elsewhere() {
        let folders = daemon_folders(
            Path::new("/home/user"),
            Some(Path::new("/work")),
            Some(Path::new("/srv/vapor-state/pool.json")),
            Some(Path::new("/run/vapor/vapord.sock")),
            Path::new("/home/user/.config/vapor/plugins"),
            Some(Path::new("/srv/vapor-state/vapor.db")),
        );
        let expect = [
            "/home/user",
            "/home/user/.config/vapor",
            "/home/user/.local/share/vapor",
            "/home/user/.local/state/vapor",
            "/home/user/.cache/vapor",
            "/home/user/.config/vapor/plugins",
            "/srv/vapor-state",
            "/run/vapor",
        ];
        assert_eq!(folders, expect.map(PathBuf::from));
        // A home that is not absolute (no HOME at all) names nothing relative.
        let folders = daemon_folders(
            Path::new("."),
            None,
            Some(Path::new("pool.json")),
            None,
            Path::new("./plugins"),
            None,
        );
        assert!(folders.is_empty(), "{folders:?}");
    }

    /// `vapord --state pool.json`: the state file's folder is the working folder, and
    /// it is protected, not passed as an empty argument that would refuse every helper.
    #[test]
    fn a_relative_state_file_protects_the_working_folder_and_plugins_still_run() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let working = base.join("work");
        let package = base.join("package");
        std::fs::create_dir_all(working.join("run")).unwrap();
        std::fs::create_dir_all(&package).unwrap();
        let folders = daemon_folders(
            &base.join("home"),
            Some(&working),
            Some(Path::new("pool.json")),
            Some(Path::new("run/vapord.sock")),
            Path::new("plugins"),
            Some(Path::new("pool.db")),
        );
        assert!(
            folders
                .iter()
                .all(|f| f.is_absolute() && !f.as_os_str().is_empty()),
            "{folders:?}"
        );
        assert!(folders.contains(&working), "{folders:?}");
        assert!(folders.contains(&working.join("run")), "{folders:?}");
        assert!(folders.contains(&working.join("plugins")), "{folders:?}");
        use vapor_os::sandbox::{Confinement, Profile};
        // The helper accepts the list: a plugin's own folder runs.
        Confinement::new(Profile::NoNetwork, &package, None, &folders).unwrap();
        // And the working folder holding the state file cannot be a root.
        let refused = Confinement::new(Profile::NoNetwork, &working, None, &folders).unwrap_err();
        assert!(
            refused.contains("holds the home or Vapor state folder"),
            "{refused}"
        );
        // With no working folder a relative path is left out, never passed relative.
        let folders = daemon_folders(
            &base.join("home"),
            None,
            Some(Path::new("pool.json")),
            None,
            Path::new("plugins"),
            None,
        );
        assert!(folders.iter().all(|f| f.is_absolute()), "{folders:?}");
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;
    use vapor_core::{NameSignals, builtin_session_name};

    // This test has no async runtime, so any attempt to start the helper fails,
    // as it does when the helper file is missing.
    #[test]
    fn sessions_are_named_from_the_prompt_and_terminal_title_without_the_helper() {
        let db = VaporStore::open_in_memory("titles").unwrap();
        let cwd = "/Users/dev/src/vapor";
        for (prompt, terminal_title, expected) in [
            (
                "Fix the router lint",
                Some("Router lint cleanup"),
                Some("Router lint cleanup"),
            ),
            (
                "@vapor  Fix   the router\nRun the tests.",
                None,
                Some("Fix the router"),
            ),
            (
                "Fix the router",
                Some("Claude Code"),
                Some("Fix the router"),
            ),
            (
                "Fix the router",
                Some("\u{2839} vapor"),
                Some("Fix the router"),
            ),
            (
                "one two three four five six seven eight nine ten eleven twelve thirteen",
                None,
                Some("one two three four five six seven eight nine ten eleven twelve"),
            ),
            ("", Some("\u{25d0} Ok reply"), Some("Ok reply")),
            ("vapor", None, None),
        ] {
            let signals = NameSignals {
                prompt: prompt.into(),
                terminal_title: terminal_title.map(Into::into),
                cwd: cwd.into(),
                ..NameSignals::default()
            };
            let answer = plugin_name(&db, Value::Null, false).unwrap().unwrap();
            assert!(answer.facets.contains_key("session-art"));
            let title = answer.title.or_else(|| builtin_session_name(&signals));
            assert_eq!(title.as_deref(), expected, "{prompt:?} {terminal_title:?}");
        }
    }
}

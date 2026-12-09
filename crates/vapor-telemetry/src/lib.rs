// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor's usage telemetry for the CLI and the daemon.
//!
//! Telemetry is on by default in official release builds and sends nothing until the
//! first-run notice has been shown. The consent file (C1) is shared with every Vapor
//! app; any one override in [`policy::Override`] turns it off. Events (C2) are recorded
//! to a local spool ([`spool`]) and vapord sends them to `https://vapor.town/t/batch`;
//! the CLI never waits on the network.
//!
//! Hooks for other features:
//! - [`update_checked`] and [`update_applied`] record the self-update events.
//! - [`global`] gives this process's [`Recorder`] once [`init`] has run.

pub mod build;
pub mod consent;
pub mod event;
pub mod fsutil;
pub mod panic;
pub mod policy;
pub mod scrub;
pub mod spool;
pub mod state;
pub mod time;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

pub use consent::{Consent, Loaded};
pub use event::{App, Context, Event, ExitClass, Harness, UpdateCheckResult, UpdateMethod};
pub use policy::{Off, Override, State};

/// Where the privacy notice lives.
pub const PRIVACY_URL: &str = "https://vapor.town/privacy";
/// Where events go unless [`URL_ENV`] says otherwise.
pub const DEFAULT_BASE_URL: &str = "https://vapor.town";
/// Replaces the base URL events are sent to (tests and staging).
pub const URL_ENV: &str = "VAPOR_TELEMETRY_URL";
/// Prints each event to stderr and sends nothing.
pub const DEBUG_ENV: &str = "VAPOR_TELEMETRY_DEBUG";

/// The first-run notice, shown once on the first interactive run.
pub fn notice_text() -> String {
    format!(
        "Turn off usage data for every Vapor app on this machine: vapor telemetry disable\n\
Vapor collects usage data to fix bugs and decide what to build: the commands you run \
and how they end, the app version, your OS, and crash reports with paths, emails, and \
tokens removed. It never collects prompts, terminal output, file or project names. \
Events carry a random install id, or your vapor.town user id when you are signed in.\n\
DO_NOT_TRACK=1 and VAPOR_TELEMETRY_DISABLED=1 only affect processes that inherit them, \
not a daemon already running.\nDetails: {PRIVACY_URL}"
    )
}

/// The base URL events are sent to: [`URL_ENV`] when set, else [`DEFAULT_BASE_URL`].
pub fn base_url() -> String {
    std::env::var(URL_ENV)
        .ok()
        .map(|u| u.trim().trim_end_matches('/').to_owned())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned())
}

/// The files telemetry reads and writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// The shared consent file (C1).
    pub consent: PathBuf,
    /// The spool and `state.json`.
    pub state_dir: PathBuf,
    /// `cloud.json`, read for the vapor.town user id.
    pub cloud: PathBuf,
}

impl Paths {
    /// This process's paths, from `HOME` (and `XDG_CONFIG_HOME` on Linux).
    pub fn current() -> Option<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())?;
        Some(Self {
            consent: consent::path(&|k| std::env::var(k).ok(), Some(&home))?,
            state_dir: vapor_os::paths::state_dir()?.join("telemetry"),
            cloud: home.join(".config").join("vapor").join("cloud.json"),
        })
    }
}

/// The overrides in force for this process. `all` also asks the macOS preference when
/// another override already applies (for `vapor telemetry status`).
pub fn process_overrides(all: bool) -> Vec<Override> {
    policy::overrides(
        &|k| std::env::var(k).ok(),
        build::official(),
        &|| vapor_os::host::preference_is_true("town.vapor", "DisableTelemetry") == Some(true),
        all,
    )
}

/// The vapor.town user id `cloud.json` holds, when it holds a well-formed one.
pub fn read_user_id(cloud: &Path) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(cloud).ok()?).ok()?;
    let id = value
        .get("user_id")
        .or_else(|| value.get("userId"))?
        .as_str()?;
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'));
    ok.then(|| id.to_owned())
}

/// The user id `cloud.json` holds, unless vapor.town rejected that user's device.
fn current_user(paths: &Paths) -> Option<String> {
    let user = read_user_id(&paths.cloud)?;
    (state::LocalState::load_rejected(&paths.state_dir).as_deref() != Some(user.as_str()))
        .then_some(user)
}

struct Inner {
    user_id: Option<String>,
    command: Option<(&'static str, Instant)>,
    consent: Loaded,
    state: State,
}

/// Records events for one app, following the consent file and overrides.
pub struct Recorder {
    panicked: AtomicBool,
    debug: bool,
    context: Context,
    overrides: Vec<Override>,
    inner: Mutex<Inner>,
    paths: Paths,
}

impl Recorder {
    /// A recorder for `context`. With no override in force a missing consent file is
    /// created; with one, nothing is written.
    pub fn new(context: Context, paths: Paths, overrides: Vec<Override>, debug: bool) -> Self {
        let consent = if overrides.is_empty() {
            consent::load_or_create(&paths.consent)
        } else {
            consent::load(&paths.consent)
        };
        let user_id = current_user(&paths);
        let remote = state::LocalState::load_remote(&paths.state_dir);
        let state = policy::decide(
            &overrides,
            &consent,
            state::remote_enabled(remote.as_ref(), time::now_secs()),
        );
        Self {
            context,
            paths,
            overrides,
            debug,
            panicked: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                consent,
                user_id,
                state,
                command: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn app(&self) -> App {
        self.context.app
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn state(&self) -> State {
        self.lock().state
    }

    /// Whether `VAPOR_TELEMETRY_DEBUG` is set: events are printed, none recorded or sent.
    pub fn debug(&self) -> bool {
        self.debug
    }

    /// Whether the main thread's panic already recorded this run's `command_run`.
    pub fn command_panicked(&self) -> bool {
        self.panicked.load(Ordering::SeqCst)
    }

    fn decide(&self, consent: &Loaded) -> State {
        let remote = state::LocalState::load_remote(&self.paths.state_dir);
        policy::decide(
            &self.overrides,
            consent,
            state::remote_enabled(remote.as_ref(), time::now_secs()),
        )
    }

    /// Holds the lock shared with every consent writer while `state.json` changes.
    fn state_lock(&self) -> Option<std::fs::File> {
        consent::lock(&self.paths.consent).ok()
    }

    /// Whether this run should show the first-run notice before anything is recorded.
    pub fn notice_pending(&self) -> bool {
        self.state() == State::AwaitingNotice
    }

    /// Reads the consent file, `cloud.json`, and the remote answer again (the daemon
    /// does this before each send, as the CLI may have changed them).
    pub fn refresh(&self) {
        let mut inner = self.lock();
        inner.consent = consent::load(&self.paths.consent);
        inner.user_id = current_user(&self.paths);
        inner.state = self.decide(&inner.consent);
    }

    fn install_id(inner: &Inner) -> Option<&str> {
        match &inner.consent {
            Loaded::Found(c) => Some(c.install_id.as_str()),
            _ => None,
        }
    }

    fn emit(&self, inner: &Inner, event: &Event, distinct_id: &str, identified: bool) {
        if !self.debug && inner.state != State::On {
            return;
        }
        let envelope = event::envelope(
            &self.context,
            event,
            distinct_id,
            identified,
            &fsutil::uuid_v4(),
            &time::rfc3339(time::now_secs()),
        );
        if self.debug {
            eprintln!("vapor telemetry (debug, not sent): {envelope}");
            return;
        }
        let _ = spool::append(&self.paths.state_dir, &envelope);
    }

    fn emit_as_current(&self, inner: &Inner, event: &Event) {
        match &inner.user_id {
            Some(user) => self.emit(inner, event, user, true),
            None => {
                let id = Self::install_id(inner).unwrap_or("unknown").to_owned();
                self.emit(inner, event, &id, false);
            }
        }
    }

    /// Records `event` under the signed-in user id, or the install id.
    pub fn record(&self, event: Event) {
        let inner = self.lock();
        self.emit_as_current(&inner, &event);
    }

    /// Shows nothing itself: marks the notice shown in the consent file and records
    /// `install_first_run`. Call after printing [`notice_text`].
    pub fn mark_notice_shown(&self) -> std::io::Result<()> {
        let mut inner = self.lock();
        if inner.state != State::AwaitingNotice {
            return Ok(());
        }
        // Another process may have changed the file since this one started: the
        // notice is marked only while the file on disk is still enabled and unshown.
        let (after, marked) = consent::mark_notice_shown(&self.paths.consent)?;
        inner.consent = after.map_or(Loaded::Missing, Loaded::Found);
        inner.state = self.decide(&inner.consent);
        if marked && inner.state == State::On {
            self.emit_as_current(&inner, &Event::InstallFirstRun);
        }
        Ok(())
    }

    /// Records `app_daily_active` when this app has not yet today (UTC).
    pub fn daily_active(&self) {
        let inner = self.lock();
        if inner.state != State::On {
            return;
        }
        let Some(install) = Self::install_id(&inner) else {
            return;
        };
        let Some(_lock) = self.state_lock() else {
            return;
        };
        let mut local = state::LocalState::load(&self.paths.state_dir, install);
        let today = time::utc_day(time::now_secs());
        let app = self.context.app.as_str();
        if local.daily.get(app) == Some(&today) {
            return;
        }
        local.daily.insert(app.to_owned(), today);
        if local.save(&self.paths.state_dir).is_ok() {
            self.emit_as_current(&inner, &Event::AppDailyActive);
        }
    }

    /// After a sign-in: links the install id to the vapor.town user id once
    /// (`$identify`), then records `account_signed_in` under the user id.
    pub fn signed_in(&self) {
        let mut inner = self.lock();
        // A new sign-in, even to the same account, ends an earlier rejection.
        if state::LocalState::load_rejected(&self.paths.state_dir).is_some()
            && let Some(install) = Self::install_id(&inner)
            && let Some(_lock) = self.state_lock()
        {
            let mut local = state::LocalState::load(&self.paths.state_dir, install);
            local.rejected_user = None;
            let _ = local.save(&self.paths.state_dir);
        }
        inner.user_id = current_user(&self.paths);
        if inner.state != State::On && !self.debug {
            return;
        }
        let install = Self::install_id(&inner).unwrap_or("unknown").to_owned();
        if let Some(user) = inner.user_id.clone() {
            let _lock = self.state_lock();
            let mut local = state::LocalState::load(&self.paths.state_dir, &install);
            if local.identified.as_deref() != Some(user.as_str()) {
                self.emit(
                    &inner,
                    &Event::Identify {
                        anon_distinct_id: install.clone(),
                    },
                    &user,
                    true,
                );
                local.identified = Some(user);
                let _ = local.save(&self.paths.state_dir);
            }
        }
        self.emit_as_current(&inner, &Event::AccountSignedIn);
    }

    /// After a sign-out: records `account_signed_out` under `user` (the id signed in
    /// before), then starts a new anonymous install id. The rotation is a privacy step,
    /// not a send, so it happens under overrides too; a missing consent file is never
    /// created.
    pub fn signed_out(&self, user: Option<&str>) {
        let mut inner = self.lock();
        match user {
            Some(user) => self.emit(&inner, &Event::AccountSignedOut, user, true),
            None => self.emit_as_current(&inner, &Event::AccountSignedOut),
        }
        inner.user_id = None;
        self.rotate_install_id(&mut inner);
    }

    fn rotate_install_id(&self, inner: &mut Inner) {
        // Taking the consent lock creates its directory and lock file, so a missing
        // consent file is left alone before the lock is taken.
        if self.paths.consent.exists()
            && let Ok(Some(consent)) = consent::rotate_existing(&self.paths.consent)
        {
            inner.consent = Loaded::Found(consent);
            inner.state = self.decide(&inner.consent);
        }
    }

    /// After vapor.town rejects this device (a 401, a revoked device, or the account
    /// deleted from the web or iOS): forgets the telemetry identity. Events queued under
    /// the user id are dropped, the install id starts over, and nothing links to the
    /// user again until a new sign-in, even while `cloud.json` still names it. Records
    /// nothing; repeated rejections of the same user change nothing more.
    pub fn device_rejected(&self) {
        let mut inner = self.lock();
        let identified = Self::install_id(&inner)
            .and_then(|install| state::LocalState::load(&self.paths.state_dir, install).identified);
        let Some(user) = current_user(&self.paths)
            .or_else(|| inner.user_id.clone())
            .or(identified)
        else {
            return;
        };
        inner.user_id = None;
        spool::clear(&self.paths.state_dir);
        self.rotate_install_id(&mut inner);
        // The marker lives next to the consent file's state; with no consent file
        // (an override in force) nothing is written.
        if let Some(install) = Self::install_id(&inner)
            && let Some(_lock) = self.state_lock()
        {
            let mut local = state::LocalState::load(&self.paths.state_dir, install);
            local.rejected_user = Some(user);
            let _ = local.save(&self.paths.state_dir);
        }
    }

    /// Notes the CLI command this process runs, so a panic can record it.
    pub fn set_command(&self, command: &'static str) {
        self.lock().command = Some((command, Instant::now()));
    }

    /// Records a panic as `$exception` (and the command it ended as a `panic`). Never
    /// blocks: when the recorder is busy the panic goes unrecorded.
    pub fn record_panic(&self, info: &std::panic::PanicHookInfo<'_>) {
        let Ok(inner) = self.inner.try_lock() else {
            return;
        };
        if !self.debug && inner.state != State::On {
            return;
        }
        let message = panic::payload_message(info.payload());
        // `command_run` ends the run once, from the main thread's panic; a panic on a
        // worker thread leaves the command to finish and record itself.
        let ends_run = std::thread::current().name() == Some("main")
            && !self.panicked.swap(true, Ordering::SeqCst);
        let location = info.location().map(|l| (l.file(), l.line()));
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let props = panic::exception(message, location, &backtrace, false);
        self.emit_as_current(&inner, &Event::Exception(props));
        if let Some((command, started)) = inner.command.filter(|_| ends_run) {
            self.emit_as_current(
                &inner,
                &Event::CommandRun {
                    command,
                    exit_class: ExitClass::Panic,
                    duration: started.elapsed(),
                },
            );
        }
    }

    /// Whether vapord should ask `/t/config` again: telemetry is on and the stored
    /// answer is missing or a day old.
    pub fn remote_config_due(&self) -> bool {
        if self.state() != State::On {
            return false;
        }
        state::LocalState::load_remote(&self.paths.state_dir).is_none_or(|r| {
            time::now_secs().saturating_sub(r.checked_at) >= state::REMOTE_CONFIG_TTL_SECS
        })
    }

    /// Stores a `/t/config` answer (`None` when the body did not parse: nothing
    /// changes) and applies it.
    pub fn store_remote_config(&self, body: &[u8]) {
        let Some(remote) = state::parse_remote(body, time::now_secs()) else {
            return;
        };
        let install = {
            let inner = self.lock();
            Self::install_id(&inner).map(str::to_owned)
        };
        if let Some(install) = install {
            let _lock = self.state_lock();
            let mut local = state::LocalState::load(&self.paths.state_dir, &install);
            local.remote = Some(remote);
            let _ = local.save(&self.paths.state_dir);
        }
        self.refresh();
    }

    /// Takes the spool as `/t/batch` bodies. When telemetry is off, or this install
    /// falls outside the remote sample, the spool is emptied and nothing is returned.
    pub fn take_batches(&self) -> Vec<Vec<u8>> {
        let (state, salt) = {
            let inner = self.lock();
            let salt = match &inner.consent {
                Loaded::Found(c) => c.salt.clone(),
                _ => String::new(),
            };
            (inner.state, salt)
        };
        if state != State::On {
            spool::clear(&self.paths.state_dir);
            return Vec::new();
        }
        let rate =
            state::LocalState::load_remote(&self.paths.state_dir).map_or(1.0, |r| r.sample_rate);
        if rate < 1.0 {
            let digest = fsutil::salted_sha256(&salt, "sample");
            let bucket = u16::from_str_radix(&digest[..4], 16).unwrap_or(0);
            if f64::from(bucket) / 65_536.0 >= rate {
                spool::clear(&self.paths.state_dir);
                return Vec::new();
            }
        }
        spool::batches(spool::take(&self.paths.state_dir))
    }
}

static GLOBAL: OnceLock<Recorder> = OnceLock::new();

/// Sets up this process's recorder for `app`. Safe to call more than once; the first
/// call wins. `None` when there is no home folder.
pub fn init(app: App) -> Option<&'static Recorder> {
    if let Some(r) = GLOBAL.get() {
        return Some(r);
    }
    let paths = Paths::current()?;
    let debug = policy::truthy(std::env::var(DEBUG_ENV).ok().as_deref());
    let recorder = Recorder::new(
        Context::current(app),
        paths,
        process_overrides(false),
        debug,
    );
    Some(GLOBAL.get_or_init(|| recorder))
}

/// This process's recorder, once [`init`] has run.
pub fn global() -> Option<&'static Recorder> {
    GLOBAL.get()
}

/// Chains a panic hook that runs `before` (the CLI restores the terminal there), then
/// records the panic, then runs the hook that was installed before.
pub fn install_panic_hook(before: fn()) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before();
        if let Some(recorder) = global() {
            recorder.record_panic(info);
        }
        previous(info);
    }));
}

/// Records `update_checked` for this process's app. For the self-update feature.
pub fn update_checked(result: UpdateCheckResult) {
    if let Some(recorder) = global() {
        recorder.record(Event::UpdateChecked(result));
    }
}

/// Records `update_applied` for this process's app. Strings that are not versions are
/// sent as `unknown`. For the self-update feature.
pub fn update_applied(from_version: &str, to_version: &str, method: UpdateMethod) {
    if let Some(recorder) = global() {
        recorder.record(Event::UpdateApplied {
            from_version: from_version.to_owned(),
            to_version: to_version.to_owned(),
            method,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vapor-telemetry-rec-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn paths(dir: &Path) -> Paths {
        Paths {
            consent: dir.join("config/telemetry.json"),
            state_dir: dir.join("state"),
            cloud: dir.join("config/cloud.json"),
        }
    }

    fn context() -> Context {
        Context {
            app: App::Cli,
            app_version: "0.7.9",
            build: "local",
            channel: "stable",
            os: "macos",
            os_version: "15.2".into(),
            arch: "aarch64",
            install_method: "script",
        }
    }

    fn queued(dir: &Path) -> Vec<serde_json::Value> {
        spool::take(&dir.join("state"))
    }

    #[test]
    fn nothing_is_recorded_until_the_notice_is_shown() {
        let dir = temp("notice");
        let r = Recorder::new(context(), paths(&dir), vec![], false);
        assert_eq!(r.state(), State::AwaitingNotice);
        r.record(Event::AppDailyActive);
        assert!(queued(&dir).is_empty());
        r.mark_notice_shown().unwrap();
        assert_eq!(r.state(), State::On);
        r.set_command("doctor");
        r.record(Event::CommandRun {
            command: "doctor",
            exit_class: ExitClass::Ok,
            duration: Duration::from_millis(5),
        });
        let events = queued(&dir);
        let names: Vec<_> = events.iter().map(|e| e["event"].clone()).collect();
        assert_eq!(names, ["install_first_run", "command_run"]);
        // A later process sees the notice as shown.
        let again = Recorder::new(context(), paths(&dir), vec![], false);
        assert_eq!(again.state(), State::On);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_disable_from_another_process_survives_a_late_notice() {
        let dir = temp("late-notice");
        let p = paths(&dir);
        let first = Recorder::new(context(), p.clone(), vec![], false);
        assert_eq!(first.state(), State::AwaitingNotice);
        // A second process turns telemetry off while the first session runs.
        consent::disable(&p.consent).unwrap();
        first.mark_notice_shown().unwrap();
        match consent::load(&p.consent) {
            Loaded::Found(c) => assert!(!c.enabled && c.notice_shown_at.is_none()),
            other => panic!("{other:?}"),
        }
        assert_eq!(first.state(), State::Off(Off::Disabled));
        first.record(Event::AppDailyActive);
        assert!(queued(&dir).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unreadable_consent_file_is_off_and_left_alone() {
        let dir = temp("unreadable");
        let p = paths(&dir);
        std::fs::create_dir_all(p.consent.parent().unwrap()).unwrap();
        std::fs::write(&p.consent, b"{\"schema\":1}").unwrap();
        let r = Recorder::new(context(), p.clone(), vec![], false);
        assert_eq!(r.state(), State::Off(Off::Unreadable));
        r.mark_notice_shown().unwrap();
        r.signed_out(None);
        assert_eq!(std::fs::read(&p.consent).unwrap(), b"{\"schema\":1}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_override_writes_nothing_and_records_nothing() {
        let dir = temp("override");
        let r = Recorder::new(context(), paths(&dir), vec![Override::DoNotTrack], false);
        assert_eq!(r.state(), State::Off(Off::Override(Override::DoNotTrack)));
        r.record(Event::AppDailyActive);
        assert!(!dir.join("config/telemetry.json").exists());
        assert!(!dir.join("state").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn daily_active_is_recorded_once_a_day() {
        let dir = temp("daily");
        let r = Recorder::new(context(), paths(&dir), vec![], false);
        r.mark_notice_shown().unwrap();
        r.daily_active();
        r.daily_active();
        let events = queued(&dir);
        assert_eq!(
            events
                .iter()
                .filter(|e| e["event"] == "app_daily_active")
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sign_in_identifies_once_and_sign_out_rotates_the_install_id() {
        let dir = temp("identity");
        let p = paths(&dir);
        let r = Recorder::new(context(), p.clone(), vec![], false);
        r.mark_notice_shown().unwrap();
        let before = match consent::load(&p.consent) {
            Loaded::Found(c) => c.install_id,
            other => panic!("{other:?}"),
        };
        std::fs::write(
            &p.cloud,
            br#"{"relay_url":"x","token":"t","user_id":"usr_123"}"#,
        )
        .unwrap();
        r.signed_in();
        r.signed_in();
        r.record(Event::AppDailyActive);
        r.signed_out(Some("usr_123"));
        std::fs::remove_file(&p.cloud).unwrap();
        r.record(Event::AppDailyActive);
        let events = queued(&dir);
        let summary: Vec<(String, String, bool)> = events
            .iter()
            .skip(1)
            .map(|e| {
                (
                    e["event"].as_str().unwrap().to_owned(),
                    e["distinct_id"].as_str().unwrap().to_owned(),
                    e["properties"]["$process_person_profile"]
                        .as_bool()
                        .unwrap(),
                )
            })
            .collect();
        let after = match consent::load(&p.consent) {
            Loaded::Found(c) => c.install_id,
            other => panic!("{other:?}"),
        };
        assert_ne!(before, after);
        let user = "usr_123".to_owned();
        assert_eq!(
            summary,
            vec![
                ("$identify".into(), user.clone(), true),
                ("account_signed_in".into(), user.clone(), true),
                ("account_signed_in".into(), user.clone(), true),
                ("app_daily_active".into(), user.clone(), true),
                ("account_signed_out".into(), user, true),
                ("app_daily_active".into(), after, false),
            ]
        );
        assert_eq!(
            events[1]["properties"]["$anon_distinct_id"].as_str(),
            Some(before.as_str())
        );
        let text = serde_json::to_string(&events).unwrap();
        assert!(!text.contains("\"token\""));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn install_id_of(p: &Paths) -> String {
        match consent::load(&p.consent) {
            Loaded::Found(c) => c.install_id,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sign_out_rotates_the_install_id_under_an_override() {
        let dir = temp("signout-override");
        let p = paths(&dir);
        let on = Recorder::new(context(), p.clone(), vec![], false);
        on.mark_notice_shown().unwrap();
        let before = install_id_of(&p);
        let r = Recorder::new(context(), p.clone(), vec![Override::DoNotTrack], false);
        r.signed_out(Some("usr_123"));
        assert_ne!(install_id_of(&p), before);
        assert!(
            queued(&dir)
                .iter()
                .all(|e| e["event"] != "account_signed_out")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sign_out_under_an_override_creates_no_consent_file() {
        let dir = temp("signout-override-missing");
        let r = Recorder::new(context(), paths(&dir), vec![Override::DoNotTrack], false);
        r.signed_out(Some("usr_123"));
        assert!(!dir.join("config").exists());
        assert!(!dir.join("state").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_rejected_device_forgets_the_user_until_the_next_sign_in() {
        let dir = temp("rejected");
        let p = paths(&dir);
        let r = Recorder::new(context(), p.clone(), vec![], false);
        r.mark_notice_shown().unwrap();
        std::fs::write(
            &p.cloud,
            br#"{"relay_url":"x","token":"t","user_id":"acct_gone"}"#,
        )
        .unwrap();
        r.signed_in();
        r.record(Event::AppDailyActive);
        let before = install_id_of(&p);

        // vapor.town answers 401: queued events under the user id are dropped and the
        // install id starts over, though cloud.json still names the user.
        r.device_rejected();
        let after = install_id_of(&p);
        assert_ne!(before, after);
        assert!(queued(&dir).is_empty());
        // A rejection repeated on every reconnect changes nothing more.
        r.device_rejected();
        assert_eq!(install_id_of(&p), after);

        // The daemon rereads its files before each send and stays anonymous.
        r.refresh();
        r.record(Event::AppDailyActive);
        let later = Recorder::new(context(), p.clone(), vec![], false);
        later.record(Event::AppDailyActive);
        let events = queued(&dir);
        assert_eq!(events.len(), 2);
        for e in &events {
            assert_eq!(e["distinct_id"].as_str(), Some(after.as_str()));
            assert_eq!(e["properties"]["$process_person_profile"], false);
        }
        assert!(
            !serde_json::to_string(&events)
                .unwrap()
                .contains("acct_gone")
        );

        // Signing in again, even to the same account, links it once more.
        r.signed_in();
        let events = queued(&dir);
        assert_eq!(events[0]["event"], "$identify");
        assert_eq!(events[0]["distinct_id"], "acct_gone");
        assert_eq!(
            events[0]["properties"]["$anon_distinct_id"].as_str(),
            Some(after.as_str())
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_rejection_without_a_user_or_consent_file_writes_nothing() {
        let dir = temp("rejected-none");
        let r = Recorder::new(context(), paths(&dir), vec![Override::DoNotTrack], false);
        r.device_rejected();
        assert!(!dir.join("config").exists());
        assert!(!dir.join("state").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn disabling_drops_queued_events_and_the_kill_switch_stops_sending() {
        let dir = temp("send");
        let p = paths(&dir);
        let r = Recorder::new(context(), p.clone(), vec![], false);
        r.mark_notice_shown().unwrap();
        r.record(Event::AppDailyActive);
        assert_eq!(r.take_batches().len(), 1);
        r.record(Event::AppDailyActive);
        consent::disable(&p.consent).unwrap();
        r.refresh();
        assert!(r.take_batches().is_empty());
        assert!(queued(&dir).is_empty());

        consent::update(&p.consent, consent::Mode::Existing, |c| {
            c.enabled = true;
            true
        })
        .unwrap();
        r.refresh();
        assert!(r.remote_config_due());
        r.store_remote_config(br#"{"enabled":false,"sampleRate":1.0}"#);
        assert_eq!(r.state(), State::Off(Off::KillSwitch));
        assert!(!r.remote_config_due());
        r.record(Event::AppDailyActive);
        assert!(r.take_batches().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn user_ids_must_be_opaque_identifiers() {
        let dir = temp("uid");
        std::fs::create_dir_all(&dir).unwrap();
        let cloud = dir.join("cloud.json");
        std::fs::write(&cloud, br#"{"user_id":"alice@example.com"}"#).unwrap();
        assert_eq!(read_user_id(&cloud), None);
        std::fs::write(&cloud, br#"{"userId":"u_9f8e"}"#).unwrap();
        assert_eq!(read_user_id(&cloud).as_deref(), Some("u_9f8e"));
        std::fs::write(&cloud, br#"{"relay_url":"x","token":"t"}"#).unwrap();
        assert_eq!(read_user_id(&cloud), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}

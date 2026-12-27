// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor's usage telemetry for the CLI and the daemon.
//!
//! Telemetry is on by default in official release builds and sends nothing until the
//! first-run notice has been shown. The CLI and daemon share consent (C1) when they
//! read the same file. Any [`policy::Override`] turns telemetry off for the process.
//! Events (C2) go to a local [`spool`]. The daemon sends them to `https://vapor.town/t/batch`.
//! The CLI never waits on the network.
//!
//! Hooks for other features:
//! - [`update_checked`] and [`update_applied`] record the self-update events.
//! - [`global`] gives this process's [`Recorder`] once [`init`] has run.

pub mod build;
pub mod consent;
pub mod event;
pub mod fsutil;
pub mod package;
pub mod panic;
pub mod policy;
pub mod scrub;
pub mod spool;
pub mod state;
pub mod update;
pub use vapor_os::time;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

pub use consent::{Consent, Loaded};
pub use event::{
    App, Context, DesktopFeature, Event, ExitClass, Feature, Harness, Origin, ResultCode,
    UpdateCheckResult, UpdateMethod,
};
pub use policy::{Off, Override, State};

/// Where the privacy notice lives.
pub const PRIVACY_URL: &str = "https://vapor.town/privacy";
/// Where events go unless [`URL_ENV`] says otherwise.
pub const DEFAULT_BASE_URL: &str = "https://vapor.town";
/// Replaces the base URL events are sent to (tests and staging).
pub const URL_ENV: &str = "VAPOR_TELEMETRY_URL";
/// Prints each event to stderr and sends nothing.
pub const DEBUG_ENV: &str = "VAPOR_TELEMETRY_DEBUG";

/// Usage and crash data the CLI discloses before recording begins.
pub fn notice_text() -> String {
    format!(
        "Run `vapor telemetry disable` to turn off usage data for the CLI. \
This also applies to vapord, the Mac app, and Vapor Browser when they read the same consent file.\n\
Vapor records command names, how commands started, feature and update outcomes, app version, and OS to help diagnose bugs. \
Usage events omit your prompts, terminal output, file names, and project names.\n\
Crash reports can include a relative source path or file name and line number in Vapor or a dependency. \
Vapor filters absolute paths, email addresses, and credential patterns in crash messages.\n\
Events include a random install ID.\n\
DO_NOT_TRACK=1 and VAPOR_TELEMETRY_DISABLED=1 affect only processes that inherit them.\n\
See {PRIVACY_URL}"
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
}

pub enum Change {
    Enable,
    Disable,
    Reset { force: bool },
}

impl Paths {
    fn clear_reports(&self) {
        spool::clear(&self.state_dir);
        update::clear(self);
        package::clear(self);
    }

    /// Purge queued reports and restart markers under the same lock as the
    /// preference change, before a concurrent process can append a fresh row.
    pub fn change_consent(&self, change: Change) -> std::io::Result<Consent> {
        let mode = if matches!(change, Change::Reset { force: true }) {
            consent::Mode::Force
        } else {
            consent::Mode::CreateMissing
        };
        consent::update_and_then(
            &self.consent,
            mode,
            |c| {
                match change {
                    Change::Disable => c.enabled = false,
                    Change::Enable => {
                        c.enabled = true;
                        c.rotate();
                    }
                    Change::Reset { .. } => c.rotate(),
                }
                true
            },
            || self.clear_reports(),
        )?
        .ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }

    /// This process's paths, from `HOME` (and `XDG_CONFIG_HOME` on Linux).
    pub fn current() -> Option<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())?;
        Some(Self {
            consent: consent::path(&|k| std::env::var(k).ok(), Some(&home))?,
            state_dir: vapor_os::paths::state_dir()?.join("telemetry"),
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

struct Inner {
    // A received restriction takes effect before trying to acquire the file
    // lock. A stale, readable cache cannot undo an unsuccessful policy write.
    unsaved_restriction: bool,
    command: Option<(&'static str, Origin, Instant)>,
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
    /// created. With one, the recorder writes no file and records nothing.
    pub fn new(context: Context, paths: Paths, overrides: Vec<Override>, debug: bool) -> Self {
        let consent = if overrides.is_empty() {
            consent::load_or_create(&paths.consent)
        } else {
            consent::load(&paths.consent)
        };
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
                unsaved_restriction: false,
                consent,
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

    fn decide(&self, inner: &Inner) -> State {
        let remote = state::LocalState::load_remote(&self.paths.state_dir);
        policy::decide(
            &self.overrides,
            &inner.consent,
            !inner.unsaved_restriction && state::remote_enabled(remote.as_ref(), time::now_secs()),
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

    /// Reads the consent file and the remote answer again (the daemon does this before
    /// each send, as the CLI may have changed them).
    pub fn refresh(&self) {
        let mut inner = self.lock();
        self.reload(&mut inner);
    }

    fn install_id(inner: &Inner) -> Option<&str> {
        match &inner.consent {
            Loaded::Found(c) => Some(c.install_id.as_str()),
            _ => None,
        }
    }

    fn reload(&self, inner: &mut Inner) {
        inner.consent = consent::load(&self.paths.consent);
        inner.state = self.decide(inner);
    }

    // Serialize local decisions with preference changes, never with network I/O.
    fn with_enabled<T>(&self, f: impl FnOnce(&Inner, &str) -> T) -> Option<T> {
        let mut inner = self.lock();
        if self.debug {
            return Some(f(&inner, Self::install_id(&inner).unwrap_or("unknown")));
        }
        if !self.overrides.is_empty() {
            return None;
        }
        let _lock = self.state_lock()?;
        self.reload(&mut inner);
        if inner.state != State::On {
            return None;
        }
        Some(f(&inner, Self::install_id(&inner)?))
    }

    fn emit(&self, inner: &Inner, event: &Event) {
        if !self.debug && inner.state != State::On {
            return;
        }
        let envelope = event::envelope(
            &self.context,
            event,
            Self::install_id(inner).unwrap_or("unknown"),
            &fsutil::uuid_v4(),
            &time::rfc3339(time::now_secs()),
        );
        if self.debug {
            eprintln!("vapor telemetry (debug, not sent): {envelope}");
            return;
        }
        let _ = spool::append(&self.paths.state_dir, &envelope);
    }

    /// Records `event` under the install id.
    pub fn record(&self, event: Event) {
        self.with_enabled(|inner, _| self.emit(inner, &event));
    }

    /// The returned callback can report one outcome, and only while the
    /// installation that recorded the request still permits it.
    pub fn start_feature(&self, feature: Feature) -> impl FnOnce(ResultCode) + '_ {
        let started = self.with_enabled(|inner, install| {
            self.emit(
                inner,
                &Event::FeatureUsed(feature, ResultCode::Started, None),
            );
            install.to_owned()
        });
        move |result| {
            if let Some(started) = started {
                self.with_enabled(|inner, install| {
                    if install == started {
                        self.emit(inner, &Event::FeatureUsed(feature, result, None));
                    }
                });
            }
        }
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
        inner.state = self.decide(&inner);
        if marked && inner.state == State::On {
            let id = Self::install_id(&inner).map(str::to_owned);
            drop(inner);
            self.with_enabled(|inner, current| {
                if id.as_deref() == Some(current) {
                    self.emit(inner, &Event::InstallFirstRun);
                }
            });
        }
        Ok(())
    }

    /// Records `app_daily_active` when this app has not yet today (UTC).
    pub fn daily_active(&self) {
        self.with_enabled(|inner, install| {
            if self.debug {
                self.emit(inner, &Event::AppDailyActive);
                return;
            }
            let mut local = state::LocalState::load(&self.paths.state_dir, install);
            let today = time::utc_day(time::now_secs());
            let app = self.context.app.as_str();
            if local.daily.get(app) == Some(&today) {
                return;
            }
            local.daily.insert(app.to_owned(), today);
            if local.save(&self.paths.state_dir).is_ok() {
                self.emit(inner, &Event::AppDailyActive);
            }
        });
    }

    /// Notes the CLI command this process runs, so a panic can record it.
    pub fn set_command(&self, command: &'static str, origin: Origin) {
        self.lock().command = Some((command, origin, Instant::now()));
    }

    /// Records a panic as `$exception` (and the command it ended as a `panic`). Never
    /// blocks: when the recorder is busy the panic goes unrecorded.
    pub fn record_panic(&self, info: &std::panic::PanicHookInfo<'_>) {
        let Ok(mut inner) = self.inner.try_lock() else {
            return;
        };
        // The panic hook must not wait on a lock another stack frame can hold.
        let _consent = if self.debug {
            None
        } else {
            if !self.overrides.is_empty() {
                return;
            }
            let Ok(file) = vapor_os::private_file::open(
                &consent::lock_path(&self.paths.consent),
                vapor_os::private_file::Create::OpenOrCreate,
            ) else {
                return;
            };
            if file.try_lock().is_err() {
                return;
            }
            self.reload(&mut inner);
            Some(file)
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
        self.emit(&inner, &Event::Exception(props));
        if let Some((command, origin, started)) = inner.command.filter(|_| ends_run) {
            self.emit(
                &inner,
                &Event::CommandRun {
                    command,
                    origin,
                    exit_class: ExitClass::Panic,
                    duration: started.elapsed(),
                },
            );
        }
    }

    /// Whether vapord should ask `/t/config` again: telemetry is on and the stored
    /// answer is missing or a day old.
    pub fn remote_config_due(&self) -> bool {
        let inner = self.lock();
        if self.debug
            || !matches!(&inner.consent, Loaded::Found(c) if c.enabled && c.notice_shown_at.is_some())
            || !matches!(inner.state, State::On | State::Off(Off::KillSwitch))
        {
            return false;
        }
        inner.unsaved_restriction
            || state::LocalState::load_remote(&self.paths.state_dir).is_none_or(|r| {
                time::now_secs().saturating_sub(r.checked_at) >= state::REMOTE_CONFIG_TTL_SECS
            })
    }

    /// Keep the last answer on a network or parse failure, even after its next poll is due.
    pub fn store_remote_config(&self, body: &[u8]) {
        let Some(remote) = state::parse_remote(body, time::now_secs()) else {
            return;
        };
        if self.debug || !self.overrides.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if !remote.enabled || remote.sample_rate < 1.0 {
            inner.unsaved_restriction = true;
            inner.state = policy::decide(&self.overrides, &inner.consent, false);
        }
        let Some(_lock) = self.state_lock() else {
            return;
        };
        self.reload(&mut inner);
        let Loaded::Found(c) = &inner.consent else {
            return;
        };
        if !c.enabled || c.notice_shown_at.is_none() {
            return;
        }
        let mut local = state::LocalState::load(&self.paths.state_dir, &c.install_id);
        local.remote = Some(remote);
        if local.save(&self.paths.state_dir).is_ok() {
            inner.unsaved_restriction = false;
        }
        self.reload(&mut inner);
    }

    /// spec[impl telemetry.consent.remote-off] spec[impl telemetry.consent.notice-first]
    /// Reserve one prefix without removing it. Recheck on every retry and page.
    pub fn next_batch(&self) -> Option<spool::Batch> {
        if self.debug || !self.overrides.is_empty() {
            return None;
        }
        let mut inner = self.lock();
        let _lock = self.state_lock()?;
        self.reload(&mut inner);
        let dir = &self.paths.state_dir;
        if inner.state != State::On {
            self.paths.clear_reports();
            return None;
        }
        let Loaded::Found(c) = &inner.consent else {
            return None;
        };
        let rate = state::LocalState::load_remote(dir).map_or(1.0, |r| r.sample_rate);
        if rate < 1.0 {
            let digest = fsutil::salted_sha256(&c.salt, "sample");
            let bucket = u16::from_str_radix(&digest[..4], 16).unwrap_or(0);
            if f64::from(bucket) / 65_536.0 >= rate {
                self.paths.clear_reports();
                return None;
            }
        }
        spool::next(dir, &c.install_id, time::now_secs())
            .ok()
            .flatten()
    }

    pub fn acknowledge(&self, batch: spool::Batch) -> bool {
        let Some(_lock) = self.state_lock() else {
            return false;
        };
        batch.acknowledge(&self.paths.state_dir).unwrap_or(false)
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
            method: event::AppliedBy::Updater(method),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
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
    fn telemetry_scope_in_the_notice_distinguishes_the_file_from_process_overrides() {
        let text = notice_text();
        assert!(text.contains("vapor telemetry disable"));
        assert!(text.contains("vapord") && text.contains("consent file"));
        assert!(text.contains("DO_NOT_TRACK=1") && text.contains("VAPOR_TELEMETRY_DISABLED=1"));
        assert!(!text.contains("every Vapor app"));
    }

    #[test]
    fn the_notice_accounts_for_source_locations_in_crash_reports() {
        for (location, retained) in [
            (
                "/tmp/build/crates/vapor/src/cli.rs",
                "crates/vapor/src/cli.rs",
            ),
            ("/tmp/build/vendor/src/lib.rs", "lib.rs"),
        ] {
            let event = panic::exception("panic", Some((location, 37)), "", false);
            let frame = &event["$exception_list"][0]["stacktrace"]["frames"][0];
            assert_eq!(frame["filename"], retained);
            assert_eq!(frame["lineno"], 37);
            assert!(
                !serde_json::to_string(&event)
                    .unwrap()
                    .contains("/tmp/build")
            );
        }

        let notice = notice_text().to_lowercase();
        let crash = notice
            .lines()
            .find(|line| line.contains("crash reports"))
            .unwrap();
        assert!(crash.contains("relative source path") && crash.contains("file name"));
        assert!(crash.contains("line number"));
        let usage = notice
            .lines()
            .find(|line| line.contains("usage events"))
            .unwrap();
        assert!(usage.contains("prompts") && usage.contains("terminal output"));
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
        r.set_command("doctor", Origin::Interactive);
        r.record(Event::CommandRun {
            command: "doctor",
            origin: Origin::Interactive,
            exit_class: ExitClass::Ok,
            duration: Duration::from_millis(5),
        });
        let events = queued(&dir);
        let names: Vec<_> = events.iter().map(|e| e["event"].clone()).collect();
        assert_eq!(names, ["install_first_run", "command_run"]);
        let Loaded::Found(consent) = consent::load(&paths(&dir).consent) else {
            panic!("no consent file");
        };
        assert_eq!(events[1]["distinct_id"], consent.install_id);
        // A later process sees the notice as shown.
        let again = Recorder::new(context(), paths(&dir), vec![], false);
        assert_eq!(again.state(), State::On);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_delayed_exit_cannot_cross_the_notice_reset_or_opt_out() {
        let dir = temp("delayed");
        let r = Recorder::new(context(), paths(&dir), vec![], false);
        let begin = || r.start_feature(Feature::OpencodeLaunch);
        let delayed = begin();
        r.mark_notice_shown().unwrap();
        delayed(ResultCode::Ok);
        assert_eq!(queued(&dir).len(), 1);
        for change in [Change::Reset { force: false }, Change::Disable] {
            let delayed = begin();
            paths(&dir).change_consent(change).unwrap();
            delayed(ResultCode::Error);
            assert!(queued(&dir).is_empty());
        }
        paths(&dir).change_consent(Change::Enable).unwrap();
        begin()(ResultCode::Ok);
        let events = queued(&dir);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["properties"]["result"], "started");
        assert_eq!(events[1]["properties"]["result"], "ok");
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
    fn a_stale_writer_cannot_queue_after_disable() {
        let dir = temp("revoke");
        let p = paths(&dir);
        let r = Recorder::new(context(), p.clone(), vec![], false);
        r.mark_notice_shown().unwrap();
        let _ = queued(&dir);
        consent::disable(&p.consent).unwrap();
        r.record(Event::SessionStarted(Harness::Claude));
        r.daily_active();
        assert!(queued(&dir).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reset_revokes_an_in_flight_batch_without_losing_subsequent_reports() {
        let dir = temp("reset");
        let p = paths(&dir);
        let r = Recorder::new(context(), p.clone(), vec![], false);
        r.mark_notice_shown().unwrap();
        let old = r.next_batch().unwrap();
        let fresh = p.change_consent(Change::Reset { force: false }).unwrap();
        r.record(Event::SessionStarted(Harness::Codex));
        assert!(!r.acknowledge(old));
        let next = r.next_batch().unwrap();
        let body: serde_json::Value = serde_json::from_slice(&next.body).unwrap();
        assert_eq!(body["batch"].as_array().unwrap().len(), 1);
        assert_eq!(body["batch"][0]["distinct_id"], fresh.install_id);
        p.change_consent(Change::Disable).unwrap();
        assert!(r.next_batch().is_none());
        assert!(!r.acknowledge(next));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unavailable_storage_cannot_override_a_fresh_remote_stop() {
        let dir = temp("policy-write");
        let p = paths(&dir);
        let r = Recorder::new(context(), p.clone(), vec![], false);
        r.mark_notice_shown().unwrap();
        let enabled = br#"{"enabled":true,"sampleRate":1}"#;
        r.store_remote_config(enabled);
        assert!(r.next_batch().is_some());
        let cache = p.state_dir.join("state.json");
        let backup = p.state_dir.join("old");
        std::fs::rename(&cache, &backup).unwrap();
        std::fs::create_dir(&cache).unwrap();
        r.store_remote_config(br#"{"enabled":false}"#);
        r.refresh();
        assert_eq!(r.state(), State::Off(Off::KillSwitch));
        assert!(r.remote_config_due());
        // The old, unexpired cache becomes readable again.
        std::fs::remove_dir(&cache).unwrap();
        std::fs::rename(&backup, &cache).unwrap();
        r.refresh();
        assert_eq!(r.state(), State::Off(Off::KillSwitch));
        assert!(r.next_batch().is_none());
        r.store_remote_config(b"bad");
        assert!(r.remote_config_due());
        r.store_remote_config(enabled);
        assert_eq!(r.state(), State::On);
        assert!(!r.remote_config_due());
        assert!(r.next_batch().is_none());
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
    fn disabling_drops_queued_events_and_the_kill_switch_stops_sending() {
        let dir = temp("send");
        let p = paths(&dir);
        let r = Recorder::new(context(), p.clone(), vec![], false);
        r.mark_notice_shown().unwrap();
        r.record(Event::AppDailyActive);
        assert!(r.next_batch().is_some());
        r.record(Event::AppDailyActive);
        consent::disable(&p.consent).unwrap();
        r.refresh();
        assert!(r.next_batch().is_none());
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
        assert!(r.next_batch().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}

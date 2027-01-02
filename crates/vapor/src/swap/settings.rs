// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The session keeps its launch choices. Only the files can change between decisions.

use super::{LivePty, POLL_INTERVAL, PtyEvent, RunnerConfig};
use crate::approvals::{ApprovalMode, ApprovalSettings};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::oneshot;
use vapor_os::private_file::{file_change_time, file_identity};
use vapor_proto::settings::Saved;
use vapor_providers::interrupted::CONTINUE_PROMPT;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionSettings {
    pub approvals: ApprovalSettings,
    pub approve_folder: bool,
    pub continue_turns: bool,
    // The old retry flag still permits a recap. The saved setting forbids any handoff text.
    pub handoff: bool,
    pub followup_turns: bool,
    pub switch_logins: bool,
    pub copy_conversation: bool,
}

pub(super) type Reply = (SessionSettings, Vec<String>);

/// Only launch choices survive a reopen. A file choice is read afresh.
#[derive(Debug, Clone, Copy, Default)]
pub struct Permissions {
    pub fixed: Option<ApprovalMode>,
    pub no_copy: bool,
}

impl Permissions {
    /// Earlier sessions saved a maximum, even when it came from a file.
    /// Keep that maximum. Only an explicit choice can displace a file setting.
    pub(crate) fn restrict(limit: ApprovalMode, mode: ApprovalMode) -> ApprovalMode {
        match (limit, mode) {
            (ApprovalMode::Off, _) | (_, ApprovalMode::Off) => ApprovalMode::Off,
            (ApprovalMode::Review, _) | (_, ApprovalMode::Review) => ApprovalMode::Review,
            _ => ApprovalMode::Auto,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Reader {
    requests: mpsc::Sender<Request>,
    pub permissions: Permissions,
    pub limit: ApprovalMode,
}

struct Request {
    reply: oneshot::Sender<Reply>,
    wake: Option<mpsc::Sender<PtyEvent>>,
}

/// What the settings say right before a key or a move.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Allowed {
    Yes,
    /// The person's own choice. Nothing else gives up a key or a move for good.
    No,
    /// The client drew something first, or this computer is busy. The next pass asks again.
    Unknown,
}

impl From<bool> for Allowed {
    fn from(yes: bool) -> Self {
        if yes { Self::Yes } else { Self::No }
    }
}

/// Why the settings aren't known right before a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unread {
    /// As with [`Allowed::Unknown`].
    Later,
    /// Nobody reads them any more, so it's left to the person.
    Gone,
}

impl Reader {
    pub(crate) fn start(
        config: &RunnerConfig,
        permissions: Permissions,
        mission: bool,
        home: Option<PathBuf>,
        env: impl Fn(&str) -> Option<String>,
    ) -> std::io::Result<Self> {
        Self::start_with_access(config, permissions, mission, home, env, || {
            vapor_providers::connections::allow_subscriptions().is_ok()
        })
    }

    fn start_with_access(
        config: &RunnerConfig,
        mut permissions: Permissions,
        mission: bool,
        home: Option<PathBuf>,
        env: impl Fn(&str) -> Option<String>,
        access: impl Fn() -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let env_mode = env("VAPOR_APPROVALS");
        let (from_env, mut problems) = ApprovalSettings::resolve(None, env_mode.as_deref());
        permissions.fixed = permissions.fixed.or_else(|| {
            env_mode
                .filter(|s| !s.trim().is_empty())
                .map(|_| from_env.mode)
        });
        permissions.no_copy |= !matches!(
            env("VAPOR_AUTO_SWITCH_SLOT").as_deref(),
            None | Some("" | "1" | "true" | "on" | "yes")
        );
        let ceiling = config.approvals.mode;
        let limit = Permissions::restrict(ceiling, permissions.fixed.unwrap_or_default());
        let folder = config.auto_approve_folder;
        let retries = config.auto_continue;
        let followup = config.auto_followup;
        let decide = move |mut approvals: ApprovalSettings, saved: &Saved| {
            // Recheck on the settings thread, including for pending keys.
            // Keep the session open for its owner after a policy change.
            let allowed = access();
            let mode = permissions.fixed.unwrap_or(approvals.mode);
            approvals.mode = if allowed {
                Permissions::restrict(ceiling, mode)
            } else {
                ApprovalMode::Off
            };
            let auto = approvals.mode == ApprovalMode::Auto;
            let handoff = allowed && (mission || saved.continue_turns.unwrap_or(true));
            let continue_turns = retries && handoff;
            // Once the person has seen the list, only a session opt-out still ties
            // follow-ups to approvals. The mission manager alone asks for more work.
            let followup_turns = continue_turns
                && !mission
                && followup
                && approvals.auto_followup
                && approvals.max_auto_followups > 0
                && (auto || (limit == ApprovalMode::Auto && saved.confirmed.is_some()));
            let switch_logins = allowed && saved.switch_logins.unwrap_or(true);
            SessionSettings {
                approvals,
                approve_folder: folder && auto,
                switch_logins,
                copy_conversation: folder && !permissions.no_copy && switch_logins,
                handoff,
                continue_turns,
                followup_turns,
            }
        };

        let paths = home.map(|home| (ApprovalSettings::path(&home), home.join(Saved::FILE)));
        let (send, requests) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("vapor-settings".into())
            .spawn(move || {
                let mut approvals = Cached::<ApprovalSettings>::default();
                let mut saved = Cached::<Saved>::default();
                for request in requests {
                    if let Some((permissions, settings)) = &paths {
                        approvals.refresh(permissions, |file| {
                            let (mut value, errors) = ApprovalSettings::resolve(Some(file), None);
                            if !errors.is_empty() {
                                value.auto_followup = false;
                                problems.extend(errors);
                            }
                            value
                        });
                        saved.refresh(settings, |file| {
                            file.and_then(|text| Saved::read(Some(text)))
                                .unwrap_or_else(|_| Saved::careful())
                        });
                    }
                    let settings = decide(approvals.value.clone(), &saved.value);
                    if request
                        .reply
                        .send((settings, std::mem::take(&mut problems)))
                        .is_ok()
                        && let Some(wake) = request.wake
                    {
                        let _ = wake.send(PtyEvent::Wake);
                    }
                }
            })?;
        Ok(Self {
            requests: send,
            permissions,
            limit,
        })
    }

    /// The terminal can poll the reply while it keeps taking keys and printing output.
    pub(crate) fn request(&self) -> oneshot::Receiver<Reply> {
        self.read(None)
    }

    /// Check permissions alongside the login lookup. The settings worker
    /// signals the lookup thread only after it has sent the answer.
    pub(super) fn replacement(&self) -> Replacement {
        let (wake, ready) = mpsc::channel();
        let answer = self.read(Some(wake));
        Replacement { answer, ready }
    }

    fn read(&self, wake: Option<mpsc::Sender<PtyEvent>>) -> oneshot::Receiver<Reply> {
        let (reply, receive) = oneshot::channel();
        let _ = self.requests.send(Request { reply, wake });
        receive
    }
}

pub(super) struct Replacement {
    answer: oneshot::Receiver<Reply>,
    ready: mpsc::Receiver<PtyEvent>,
}

impl Replacement {
    /// Only the lookup thread waits. The original terminal keeps taking input.
    /// A timeout or a disconnected reader leaves review in the terminal.
    pub(super) fn wait(self, limit: Duration) -> Option<oneshot::Receiver<Reply>> {
        self.ready.recv_timeout(limit).ok()?;
        Some(self.answer)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Turns {
    pub retry: bool,
    pub handoff: bool,
    pub followups: u8,
}

impl RunnerConfig {
    /// Follow the settings under this home with the supplied launch restrictions.
    /// Returns the permission limit for registration and any initial file warnings.
    pub async fn follow_settings(
        &mut self,
        permissions: Permissions,
        mission: bool,
        home: Option<PathBuf>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<(ApprovalMode, Vec<String>), String> {
        let reader = Reader::start(self, permissions, mission, home, env)
            .map_err(|error| format!("Vapor couldn't start reading session settings. {error}"))?;
        let (initial, problems) = reader
            .request()
            .await
            .map_err(|_| "Vapor couldn't read session settings.")?;
        let limit = reader.limit;
        self.use_settings(reader, initial);
        Ok((limit, problems))
    }

    pub(crate) fn use_settings(&mut self, reader: Reader, initial: SessionSettings) {
        // Eligibility travels with the session. The first client's actual mode
        // can change before a replacement or a reopen.
        self.native_auto_review &= reader.limit == ApprovalMode::Auto;
        // The daemon gives a session that it opens again this sentence, whatever is set here.
        let goes_on = self.initial_prompt.as_deref() == Some(CONTINUE_PROMPT);
        if goes_on && !initial.continue_turns {
            self.initial_prompt = None;
        }
        self.approvals = initial.approvals.clone();
        self.settings = Some((reader, initial));
    }

    pub(super) fn turns(&self, settings: Option<&SessionSettings>, allow_followup: bool) -> Turns {
        let retry = self.auto_continue && settings.is_none_or(|s| s.continue_turns);
        let followups = if !retry || !self.auto_followup || !allow_followup {
            0
        } else if let Some(s) = settings {
            if s.followup_turns {
                s.approvals.max_auto_followups
            } else {
                0
            }
        } else if self.approvals.mode == ApprovalMode::Auto && self.approvals.auto_followup {
            self.approvals.max_auto_followups
        } else {
            0
        };
        Turns {
            retry,
            followups,
            handoff: settings.is_none_or(|s| s.handoff),
        }
    }
}

impl Turns {
    pub(super) fn update(
        &mut self,
        next: Self,
        continuation: &mut super::Continuation,
        followup: &mut super::AutoFollowup,
        now_ms: u64,
    ) -> bool {
        if self.retry != next.retry {
            continuation.client_replaced(now_ms);
        }
        let changed = self.followups != next.followups;
        if changed {
            followup.set_limit(next.followups, now_ms);
        }
        *self = next;
        changed
    }
}

/// Observe changes during a wait, even when the client sends no output. A write
/// always asks again. Keep at most one background sample outstanding.
#[derive(Default)]
pub(super) struct Watch {
    pending: Option<oneshot::Receiver<Reply>>,
    next: Option<Instant>,
}

impl Watch {
    /// A queued sample can predate the request. Never apply it over the
    /// fresh reading. If output arrived first, reconsider the new frame.
    pub(super) fn approval_mode(
        &mut self,
        pty: &LivePty,
        pending: &mut Option<PtyEvent>,
    ) -> Option<ApprovalMode> {
        self.pending = None;
        match pty.read_settings(pending) {
            Ok(fresh) => Some(fresh.approvals.mode),
            Err(Unread::Later) => None,
            Err(Unread::Gone) => Some(ApprovalMode::Off),
        }
    }

    pub(super) fn poll(&mut self, reader: &Reader, now: Instant) -> Option<SessionSettings> {
        let result = self.pending.as_mut().and_then(|rx| rx.try_recv().ok());
        if result.is_some() {
            self.pending = None;
        }
        if self.pending.is_none() && self.next.is_none_or(|next| now >= next) {
            self.next = Some(now + Duration::from_millis(100));
            self.pending = Some(reader.request());
        }
        result.map(|(settings, _)| settings)
    }
}

impl LivePty {
    /// While checking a proposed key, give any new output back to the main loop.
    /// A late reply cannot approve another key or delay terminal output.
    pub(super) fn allows(
        &self,
        pending: &mut Option<PtyEvent>,
        permitted: impl FnOnce(&SessionSettings) -> bool,
    ) -> Allowed {
        if self.settings.is_none() {
            return Allowed::Yes;
        }
        match self.read_settings(pending) {
            Ok(settings) => permitted(&settings).into(),
            Err(Unread::Later) => Allowed::Unknown,
            Err(Unread::Gone) => Allowed::No,
        }
    }

    pub(super) fn read_settings(
        &self,
        pending: &mut Option<PtyEvent>,
    ) -> Result<SessionSettings, Unread> {
        let reader = self.settings.as_ref().ok_or(Unread::Gone)?;
        if pending.is_some() {
            return Err(Unread::Later);
        }
        let mut answer = reader.read(Some(self.wake_tx.clone()));
        let deadline = Instant::now() + POLL_INTERVAL;
        loop {
            match answer.try_recv() {
                Ok((settings, _)) => return Ok(settings),
                Err(oneshot::error::TryRecvError::Closed) => return Err(Unread::Gone),
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
            let left = deadline.checked_duration_since(Instant::now());
            match self.rx.recv_timeout(left.ok_or(Unread::Later)?) {
                Ok(PtyEvent::Wake) => {}
                Ok(event) => {
                    *pending = Some(event);
                    return Err(Unread::Later);
                }
                Err(_) => return Err(Unread::Later),
            }
        }
    }

    /// Whether Vapor may type a handoff into the frame that stands now. Another one that the
    /// client draws first is no answer.
    pub(super) fn handoff_allowed(
        &mut self,
        host: &mut impl std::io::Write,
        answer_query: bool,
    ) -> Result<Allowed, String> {
        if self.skip_handoff {
            return Ok(Allowed::No);
        }
        let frame = self.handoff_frame();
        let same = |pty: &Self| pty.handoff_frame() == frame;
        self.ask_settings(host, answer_query, |s| s.handoff, same)
    }

    /// Whether the person leaves switching on. The move began with it on, so only their choice
    /// takes that back, not what the full client draws or that it ends meanwhile.
    pub(super) fn switching_allowed(
        &mut self,
        host: &mut impl std::io::Write,
    ) -> Result<bool, String> {
        // A rule may have arrived while the replacement started. Check
        // again before it can receive any work. [limit.safe]
        if self.provider == vapor_proto::ProviderKind::Grok
            && !vapor_providers::grok::can_leave_login(
                &self.account,
                std::path::Path::new(&self.cwd),
            )
        {
            return Ok(false);
        }
        let allowed = self.ask_settings(host, false, |s| s.switch_logins, |_| true)?;
        Ok(allowed != Allowed::No)
    }

    /// Keeps forwarding redraws while the settings worker answers.
    fn ask_settings(
        &mut self,
        host: &mut impl std::io::Write,
        answer_query: bool,
        permits: impl Fn(&SessionSettings) -> bool,
        accept: impl Fn(&Self) -> bool,
    ) -> Result<Allowed, String> {
        let Some(reader) = &self.settings else {
            return Ok(Allowed::Yes);
        };
        let mut answer = reader.read(Some(self.wake_tx.clone()));
        let mut allowed = Allowed::Unknown;
        let wait = self.pump_while(
            host,
            answer_query,
            Duration::from_secs(1),
            |_| {
                match answer.try_recv() {
                    Ok((settings, _)) => allowed = permits(&settings).into(),
                    Err(oneshot::error::TryRecvError::Closed) => allowed = Allowed::No,
                    Err(oneshot::error::TryRecvError::Empty) => return false,
                }
                true
            },
            accept,
        )?;
        Ok(match wait {
            super::prompt::PromptWait::Ready => allowed,
            _ => Allowed::Unknown,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    identity: Option<(u64, u64)>,
    changed: Option<(i64, i64)>,
    modified: SystemTime,
    len: u64,
}

#[derive(Default)]
struct Cached<T> {
    stamp: Option<Stamp>,
    value: T,
}

impl<T> Cached<T> {
    fn refresh(&mut self, path: &Path, parse: impl FnOnce(Result<&str, String>) -> T) {
        // Follow links to settings kept in a repository. The daemon replaces the target.
        let read = || {
            let meta = fs::metadata(path)?;
            let stamp = Stamp {
                identity: file_identity(&meta),
                changed: file_change_time(&meta),
                modified: meta.modified()?,
                len: meta.len(),
            };
            if self.stamp.as_ref() == Some(&stamp) {
                return Ok(None);
            }
            if !meta.is_file() {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
            }
            Ok(Some((stamp, fs::read(path)?)))
        };
        match read() {
            Ok(Some((stamp, bytes))) => {
                self.value = parse(std::str::from_utf8(&bytes).map_err(|e| e.to_string()));
                self.stamp = Some(stamp);
            }
            // With no previous read, only an absent file means defaults. Retry I/O
            // failures on the next decision, even if the metadata stays the same.
            Err(error)
                if self.stamp.is_none()
                    && (error.kind() != std::io::ErrorKind::NotFound || path.is_symlink()) =>
            {
                self.value = parse(Err(error.to_string()));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
impl Reader {
    /// Complete each read only when the test supplies the access decision.
    pub(super) fn delayed(config: &RunnerConfig) -> (Self, mpsc::Sender<bool>) {
        let (release, replies) = mpsc::channel();
        let reader = Self::start_with_access(
            config,
            Permissions::default(),
            false,
            None,
            |_| None,
            move || replies.recv().unwrap_or(false),
        )
        .unwrap();
        (reader, release)
    }

    /// One that nobody answers as long as the test keeps the other end.
    pub(super) fn unanswered() -> (Self, impl Sized) {
        let (requests, taken) = mpsc::channel();
        let reader = Self {
            requests,
            permissions: Permissions::default(),
            limit: ApprovalMode::Auto,
        };
        (reader, taken)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::ProviderKind;

    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".config/vapor")).unwrap();
        home
    }

    fn replace(path: &Path, text: &str) {
        let new = path.with_extension("new");
        fs::write(&new, text).unwrap();
        fs::rename(new, path).unwrap();
    }

    fn reader(home: &Path) -> Reader {
        Reader::start(
            &RunnerConfig::new(ProviderKind::Claude, "/work"),
            Permissions::default(),
            false,
            Some(home.to_owned()),
            |_| None,
        )
        .unwrap()
    }

    fn now(reader: &Reader) -> SessionSettings {
        reader.request().blocking_recv().unwrap().0
    }

    // [approvals.off] No launch can reuse a late reply or a previous mode.
    #[test]
    fn a_replacement_without_a_settings_reply_keeps_review_in_the_terminal() {
        let (reader, pending) = Reader::unanswered();
        assert!(reader.replacement().wait(Duration::ZERO).is_none());
        drop(pending);
        assert!(reader.replacement().wait(Duration::from_secs(1)).is_none());
    }

    // [sessions.by-hand] [usage.actions]
    #[test]
    fn a_policy_change_overrides_automatic_actions_in_the_open_session() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let access = Arc::new(AtomicBool::new(true));
        let check = access.clone();
        let reader = Reader::start_with_access(
            &RunnerConfig::new(ProviderKind::Claude, "/work"),
            Permissions {
                fixed: Some(ApprovalMode::Auto),
                no_copy: false,
            },
            false,
            None,
            |_| None,
            move || check.load(Ordering::Acquire),
        )
        .unwrap();
        let original = now(&reader);
        assert!(original.switch_logins && original.continue_turns);
        access.store(false, Ordering::Release);
        let blocked = now(&reader);
        assert_eq!(blocked.approvals.mode, ApprovalMode::Off);
        assert!(!blocked.approve_folder && !blocked.followup_turns);
        assert!(!blocked.continue_turns && !blocked.handoff);
        assert!(!blocked.switch_logins && !blocked.copy_conversation);
        access.store(true, Ordering::Release);
        assert_eq!(now(&reader), original);
    }

    #[test]
    fn a_disabled_retry_drops_its_wait_and_only_the_next_failure_counts() {
        use crate::autopilot::{Continuation, ContinueAction, Observed, Pace, TermModes};
        use crate::followup::AutoFollowup;
        use vapor_providers::interrupted::{ContinuationPolicy, FailureKind, TurnFailure};

        let home = home();
        let saved = home.path().join(Saved::FILE);
        let session = reader(home.path());
        let config = RunnerConfig::new(ProviderKind::Claude, "/work");
        let mut turns = config.turns(Some(&now(&session)), true);
        let pace = Pace {
            idle_settle: Duration::ZERO,
            idle_recheck: Duration::ZERO,
            ..Pace::default()
        };
        let mut retry = Continuation::new(true, 1).with_timing(
            ContinuationPolicy {
                first_wait_ms: 100,
                ..ContinuationPolicy::default()
            },
            pace,
        );
        let mut follow = AutoFollowup::new(true, turns.followups, 1, pace);
        let start = Instant::now();
        let tick = |retry: &mut Continuation, now_ms, at_ms| {
            let seen = Observed {
                now: start + Duration::from_millis(now_ms),
                now_ms,
                working: at_ms == 0,
                at_empty_prompt: at_ms != 0,
                last_typed_ms: None,
                clear_to_submit: true,
            };
            retry.tick(seen, &TermModes::default(), &mut || {
                Some(TurnFailure {
                    id: format!("failure-{at_ms}"),
                    kind: FailureKind::Transient,
                    at_ms,
                    summary: "Busy".into(),
                    recent: 1,
                })
            })
        };
        tick(&mut retry, 10, 0);
        assert_eq!(tick(&mut retry, 30, 20), ContinueAction::Nothing);
        assert!(!retry.is_quiet());
        for (time, text) in [(40, r#"{"continue-turns":false}"#), (150, "{}")] {
            replace(&saved, text);
            let next = config.turns(Some(&now(&session)), true);
            assert!(turns.update(next, &mut retry, &mut follow, time));
            assert!(retry.is_quiet());
        }
        tick(&mut retry, 160, 0);
        assert_eq!(tick(&mut retry, 170, 100), ContinueAction::Nothing);
        assert!(retry.is_quiet());
        assert!(matches!(
            tick(&mut retry, 300, 180),
            ContinueAction::Type(_)
        ));
        replace(&saved, r#"{"continue-turns":false}"#);
        turns.update(
            config.turns(Some(&now(&session)), true),
            &mut retry,
            &mut follow,
            310,
        );
        assert!(!retry.typing());
    }

    #[test]
    fn a_retry_flag_allows_a_recap_but_the_saved_setting_stops_both() {
        let home = home();
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
        config.auto_continue = false;
        let session = Reader::start(
            &config,
            Permissions::default(),
            false,
            Some(home.path().to_owned()),
            |_| None,
        )
        .unwrap();
        let legacy = now(&session);
        assert!(!legacy.continue_turns && legacy.handoff);
        replace(
            &home.path().join(Saved::FILE),
            r#"{"continue-turns":false}"#,
        );
        assert!(!now(&session).handoff);
    }

    // [sessions.reopen]
    #[test]
    fn a_session_opened_again_goes_on_by_itself_only_when_the_person_lets_it() {
        let home = home();
        for (file, text, typed) in [
            ("{}", CONTINUE_PROMPT, true),
            (r#"{"continue-turns":false}"#, CONTINUE_PROMPT, false),
            (r#"{"continue-turns":false}"#, "Fix the tests", true),
        ] {
            replace(&home.path().join(Saved::FILE), file);
            let session = reader(home.path());
            let initial = now(&session);
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
            config.initial_prompt = Some(text.into());
            config.use_settings(session, initial);
            assert_eq!(config.initial_prompt.is_some(), typed, "{file} {text}");
        }
    }

    #[test]
    fn open_session_follows_each_file_and_confirmation_separately() {
        let home = home();
        let approvals = ApprovalSettings::path(home.path());
        let saved = home.path().join(Saved::FILE);
        let session = reader(home.path());
        let initial = now(&session);
        assert!(initial.approve_folder && initial.copy_conversation);
        assert!(initial.continue_turns && initial.followup_turns);

        replace(&approvals, r#"{"mode":"review"}"#);
        let review = now(&session);
        assert_eq!(review.approvals.mode, ApprovalMode::Review);
        assert!(!review.approve_folder && !review.followup_turns);
        assert!(review.continue_turns && review.copy_conversation);

        replace(&saved, r#"{"confirmed":1,"switch-logins":false}"#);
        let confirmed = now(&session);
        assert!(!confirmed.copy_conversation && !confirmed.approve_folder);
        assert!(confirmed.followup_turns);
        for text in [
            r#"{"mode":"off","auto_followup":false}"#,
            r#"{"max_auto_followups":0}"#,
        ] {
            replace(&approvals, text);
            let retry = now(&session);
            assert!(retry.continue_turns && !retry.followup_turns);
        }
        replace(&approvals, r#"{"mode":"off"}"#);
        assert!(now(&session).followup_turns);
        replace(&saved, r#"{"confirmed":1,"continue-turns":false}"#);
        replace(&approvals, "{}");
        let stopped = now(&session);
        assert!(stopped.approve_folder && stopped.copy_conversation);
        assert!(!stopped.continue_turns && !stopped.followup_turns);
        replace(&saved, "{}");
        assert_eq!(now(&session), initial);
    }

    #[test]
    fn launch_choices_survive_confirmation_and_file_changes() {
        let home = home();
        let saved = home.path().join(Saved::FILE);
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
        let start = |config: &RunnerConfig, mode, env: &str| {
            Reader::start(
                config,
                Permissions {
                    fixed: mode,
                    ..Permissions::default()
                },
                false,
                Some(home.path().to_owned()),
                |name| match name {
                    "VAPOR_APPROVALS" => Some(env.into()),
                    "VAPOR_AUTO_SWITCH_SLOT" => Some("0".into()),
                    _ => None,
                },
            )
            .unwrap()
        };
        let off = start(&config, Some(ApprovalMode::Off), "auto");
        let review = start(&config, None, "review");
        let auto = start(&config, Some(ApprovalMode::Auto), "off");
        assert_eq!(now(&auto).approvals.mode, ApprovalMode::Auto);
        assert!(!now(&off).approve_folder);
        replace(&saved, r#"{"confirmed":2}"#);
        let choice = now(&off);
        assert_eq!(choice.approvals.mode, ApprovalMode::Off);
        assert!(!choice.followup_turns && !choice.copy_conversation);
        assert!(choice.continue_turns);
        let choice = now(&review);
        assert_eq!(choice.approvals.mode, ApprovalMode::Review);
        assert!(!choice.followup_turns && !choice.approve_folder);

        config.auto_followup = false;
        let retry = now(&start(&config, None, ""));
        assert!(!retry.followup_turns && retry.continue_turns);
        config.auto_approve_folder = false;
        let questions = Reader::start(
            &config,
            Permissions {
                fixed: Some(ApprovalMode::Off),
                ..Permissions::default()
            },
            false,
            Some(home.path().to_owned()),
            |_| None,
        )
        .unwrap();
        assert!(!now(&questions).copy_conversation);
    }

    #[test]
    fn a_restored_permission_limit_survives_a_change_to_auto() {
        let home = home();
        let path = ApprovalSettings::path(home.path());
        for mode in [ApprovalMode::Off, ApprovalMode::Review] {
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
            config.approvals.mode = mode;
            replace(&path, r#"{"mode":"off"}"#);
            let session = Reader::start(
                &config,
                Permissions::default(),
                false,
                Some(home.path().to_owned()),
                |_| None,
            )
            .unwrap();
            assert_eq!(now(&session).approvals.mode, ApprovalMode::Off);
            replace(&path, r#"{"mode":"auto"}"#);
            let latest = now(&session);
            assert_eq!(latest.approvals.mode, mode);
            assert!(!latest.approve_folder);
        }
    }

    #[test]
    fn only_the_manager_follows_up_and_mission_retries_still_respect_launch_flags() {
        let home = home();
        replace(
            &home.path().join(Saved::FILE),
            r#"{"continue-turns":false,"switch-logins":false}"#,
        );
        replace(&ApprovalSettings::path(home.path()), r#"{"mode":"off"}"#);
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
        let mission = |config: &RunnerConfig| {
            Reader::start(
                config,
                Permissions::default(),
                true,
                Some(home.path().to_owned()),
                |_| None,
            )
            .unwrap()
        };
        let session = mission(&config);
        let running = now(&session);
        assert!(running.continue_turns);
        assert!(!running.copy_conversation && !running.approve_folder);
        replace(&ApprovalSettings::path(home.path()), "{}");
        assert!(!now(&session).followup_turns);
        config.auto_continue = false;
        assert!(!now(&mission(&config)).continue_turns);
    }

    #[test]
    fn bad_contents_disable_only_that_files_actions_until_repaired() {
        let home = home();
        let approvals = ApprovalSettings::path(home.path());
        let saved = home.path().join(Saved::FILE);
        replace(&saved, r#"{"confirmed":1}"#);
        let session = reader(home.path());
        for text in ["{", r#"{"mode":"typo"}"#] {
            replace(&approvals, text);
            let (bad, problems) = session.request().blocking_recv().unwrap();
            assert!(!problems.is_empty());
            assert!(!bad.approve_folder && !bad.followup_turns);
            assert!(bad.continue_turns && bad.copy_conversation);
        }
        replace(&approvals, "{}");
        replace(&saved, r#"{"continue-turns":"no"}"#);
        let bad = now(&session);
        assert!(bad.approve_folder);
        assert!(!bad.copy_conversation && !bad.continue_turns && !bad.followup_turns);
        replace(&saved, "{}");
        assert!(now(&session).followup_turns);
    }

    #[test]
    fn failed_reads_keep_prior_choices_and_do_not_cache_the_failure() {
        let home = home();
        let saved = home.path().join(Saved::FILE);
        let approvals = ApprovalSettings::path(home.path());
        replace(&saved, r#"{"switch-logins":false}"#);
        replace(&approvals, r#"{"mode":"review"}"#);
        let session = reader(home.path());
        let prior = now(&session);
        for path in [&saved, &approvals] {
            fs::remove_file(path).unwrap();
            fs::create_dir(path).unwrap();
        }
        assert_eq!(now(&session), prior);
        let fresh = now(&reader(home.path()));
        assert!(!fresh.continue_turns && !fresh.approve_folder);
        for path in [&saved, &approvals] {
            fs::remove_dir(path).unwrap();
            replace(path, "{}");
        }
        let recovered = now(&session);
        assert!(recovered.copy_conversation && recovered.approve_folder);
    }

    #[cfg(unix)]
    #[test]
    fn unchanged_files_skip_parsing_and_atomic_replacements_through_links_count() {
        let home = home();
        let target = home.path().join("target");
        let path = home.path().join(Saved::FILE);
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let session = reader(home.path());
        assert!(!now(&session).continue_turns);
        replace(&target, "{}");
        assert!(now(&session).continue_turns);
        let mut cache = Cached::<String>::default();
        replace(&target, "one");
        let modified = fs::metadata(&target).unwrap().modified().unwrap();
        cache.refresh(&path, |text| text.unwrap().to_owned());
        cache.refresh(&path, |_| panic!("parsed unchanged settings"));
        replace(&target, "two");
        fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        cache.refresh(&path, |text| text.unwrap().to_owned());
        assert_eq!(cache.value, "two");
    }
}

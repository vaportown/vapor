// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A running session moves to a newer installed release without restarting its client.
//!
//! A wrapper started before an update keeps running the code it started with. When the
//! session sits idle at an empty prompt and a newer release is installed, the wrapper
//! replaces itself with that release's `vapor` through `exec`. The process id, the
//! terminal, and client stay the same. The new program inherits the terminal's controlling
//! side and any lock on a task. A private pipe carries the lease, launch choices, terminal
//! modes, and roles the daemon issued to this wrapper. The new program reads it once,
//! redraws the client, and carries on supervising it.
//!
//! The new release is asked first, in a separate process. It gets the very message, and says
//! yes when it can read it and list the logins, so a release that can't take the session is
//! never given the terminal. Once a release has it, the client runs on whatever else goes
//! wrong: what the new program can't find out, it takes from the message, and tries again
//! later. A saved option that it doesn't know is left out, and the session's record says so.

use crate::client::{ReportCarry, VaporClient};
use crate::host_tty::HostCarry;
use crate::session_approval::ReviewRoute;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vapor_core::contracts::{PoolTransport as _, SpawnSpec};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, Lease, ProviderKind, SessionId};

/// The variable naming the pipe that holds the message, in the new program.
pub(crate) const HANDOVER_ENV: &str = "VAPOR_HANDOVER_FD";

/// The hidden command a release answers with success when it can take a session over.
pub(crate) const CHECK_COMMAND: &str = "__handover-check";

/// Follows the protocol when the message itself is on the standard input. A session of version
/// 0.8.0 or earlier names only the protocol.
const WITH_MESSAGE: &str = "-";

/// The message format this build writes and reads.
pub(crate) const PROTOCOL: u32 = 1;

const MAX_MESSAGE: usize = vapor_os::command_output::MAX_REQUEST;

/// How long a release may take to answer. The session draws nothing meanwhile.
const ANSWER: Duration = Duration::from_secs(5);

/// The folder of a login that nobody could name. Nothing is ever found below it, so the
/// session follows no records, rather than those of another login.
pub(crate) const UNKNOWN_FOLDER: &str = "/dev/null";

/// Tests and qualification name the program to move to, in place of the installed
/// release. Debug builds only.
const PROGRAM_OVERRIDE_ENV: &str = "VAPOR_HANDOVER_PROGRAM";

/// The waits before an idle session moves.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// How often an idle session looks for a newer installed release.
    pub check_every: Duration,
    /// How long the person must have left the keyboard.
    pub person_quiet: Duration,
    /// How long the client must have drawn nothing.
    pub output_quiet: Duration,
}

/// The waits this process uses: a fraction of a second each when a test names the
/// program to move to.
pub(crate) fn timing() -> Timing {
    if program_override().is_some() {
        Timing {
            check_every: Duration::from_millis(500),
            person_quiet: Duration::from_millis(500),
            output_quiet: Duration::from_millis(300),
        }
    } else {
        Timing {
            check_every: Duration::from_secs(60),
            person_quiet: Duration::from_secs(30),
            output_quiet: Duration::from_secs(3),
        }
    }
}

fn program_override() -> Option<PathBuf> {
    cfg!(debug_assertions)
        .then(|| std::env::var_os(PROGRAM_OVERRIDE_ENV))
        .flatten()
        .map(PathBuf::from)
}

/// Whether this build can read what [`CHECK_COMMAND`] asks about. A yes also needs
/// [`lists_logins`].
pub(crate) fn accepts(asked: &[String], message: impl Read) -> bool {
    let reads = |protocol: &str| protocol.trim().parse::<u32>().ok() == Some(PROTOCOL);
    match asked {
        [protocol] => reads(protocol),
        [protocol, follows] if follows == WITH_MESSAGE => {
            let mut bytes = vapor_os::secrets::Zeroizing::new(Vec::new());
            let got = message.take(MAX_MESSAGE as u64 + 1).read_to_end(&mut bytes);
            reads(protocol) && got.is_ok_and(|len| len <= MAX_MESSAGE) && parse(&bytes).is_ok()
        }
        _ => false,
    }
}

/// Whether the logins can be read now. The session that asks draws nothing until it has the
/// answer. After a no it stays where it is, and asks again later.
pub(crate) fn lists_logins() -> bool {
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let logins = VaporClient::from_env().and_then(|daemon| daemon.list_accounts());
        let _ = tell.send(logins.is_ok());
    });
    told.recv_timeout(Duration::from_secs(2)) == Ok(true)
}

/// How a permission prompt is owned, as the message spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RouteCarry {
    Terminal,
    Native,
    Person,
}

impl From<ReviewRoute> for RouteCarry {
    fn from(route: ReviewRoute) -> Self {
        match route {
            ReviewRoute::Terminal => Self::Terminal,
            ReviewRoute::Native => Self::Native,
            ReviewRoute::Person => Self::Person,
        }
    }
}

impl From<RouteCarry> for ReviewRoute {
    fn from(route: RouteCarry) -> Self {
        match route {
            RouteCarry::Terminal => Self::Terminal,
            RouteCarry::Native => Self::Native,
            RouteCarry::Person => Self::Person,
        }
    }
}

/// The running client, as the new program takes it over.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ClientCarry {
    pub provider: ProviderKind,
    pub program: String,
    pub cwd: String,
    pub home: Option<String>,
    /// The folder of the login that the client runs with. Version 0.7 doesn't name it.
    #[serde(default = "unknown_folder")]
    pub config_dir: Option<String>,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub explicit_id: Option<String>,
    pub native_id: Option<String>,
    pub collect: bool,
    pub index_metadata: bool,
    /// Bytes that set the terminal modes the client turned on.
    pub modes: Vec<u8>,
    pub review_route: RouteCarry,
    pub resumed: Option<String>,
    pub forks: bool,
    /// Whether it opened a conversation and has not been asked for anything yet.
    #[serde(default)]
    pub only_opened: bool,
}

fn unknown_folder() -> Option<String> {
    Some(UNKNOWN_FOLDER.into())
}

impl ClientCarry {
    /// The launch as far as the running client still needs it: no arguments, and only
    /// the `HOME` it was given.
    pub(crate) fn spec(&self) -> SpawnSpec {
        SpawnSpec {
            program: self.program.clone(),
            argv: Vec::new(),
            env: self
                .home
                .iter()
                .map(|home| ("HOME".to_owned(), home.clone()))
                .collect(),
            cwd: self.cwd.clone(),
            initial_prompt_via_queue: false,
        }
    }
}

/// The parts of a task or Rex restore that still apply after launch. Never carry a
/// prompt, a claim to make, or permission to continue an interrupted turn.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Opening {
    pub provider: ProviderKind,
    pub task_id: Option<String>,
    pub receipt_fd: Option<i32>,
    pub started: Option<vapor_proto::dispatch::Started>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub knows_the_choice: bool,
    pub resume: Option<super::ResumeConversation>,
    pub allow_cross_provider: bool,
    pub options: Option<vapor_providers::session_options::Saved>,
    pub native_review: bool,
    pub mission: Option<vapor_proto::home::Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_folder: Option<String>,
    pub recoverable: bool,
}

/// Everything that crosses `exec`. `Debug` prints no token.
#[derive(Serialize, Deserialize)]
pub(crate) struct Handover {
    pub protocol: u32,
    pub from_version: String,
    pub session_id: SessionId,
    pub master_fd: i32,
    pub child_pid: u32,
    pub lease: Lease,
    pub account_id: AccountId,
    pub swap_epoch: u64,
    pub client: ClientCarry,
    pub host: HostCarry,
    pub reports: ReportCarry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<Opening>,
    /// The launch can name a level the client has yet to write to its own record.
    #[serde(default)]
    pub chosen: super::running::Kept,
    /// The permission mode, which the client can have changed since it wrote a record.
    #[serde(default)]
    pub held: super::mode::Held,
    /// The launch key of the client's link to its session credential.
    pub access_key: Option<String>,
    /// Harnesses the session saw at a limit, and when each limit lifts (Unix seconds).
    #[serde(default)]
    pub limited: std::collections::BTreeMap<AccountId, u64>,
    /// The model and effort that each client last ran with in this session.
    #[serde(default)]
    pub kept: std::collections::BTreeMap<ProviderKind, super::running::Kept>,
    /// The client of the model that the person picked last, if that isn't the one that the
    /// session was started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<ProviderKind>,
    /// Whether a client asked about trust in this session and could go on after a no. Then
    /// Vapor leaves the next such question to the person. Version 0.8.0 doesn't say.
    #[serde(default)]
    pub declinable: bool,
    /// What became of the daemon's last messages, by their IDs, so that none is typed twice.
    /// Version 0.8.0 doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<(String, String)>>,
}

impl Handover {
    /// The client's login as far as this message knows it, for when Vapor doesn't list it.
    pub(crate) fn login(&self) -> AccountRecord {
        let name = &self.account_id.0;
        AccountRecord {
            facets: Default::default(),
            id: self.account_id.clone(),
            label: name.split_once(':').map_or(&**name, |(_, own)| own).into(),
            provider: self.client.provider,
            host_id: None,
            pinned_host: None,
            config_dir: self.client.config_dir.clone(),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }
}

impl std::fmt::Debug for Handover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handover")
            .field("from_version", &self.from_version)
            .field("session_id", &self.session_id)
            .field("child_pid", &self.child_pid)
            .finish_non_exhaustive()
    }
}

impl Drop for Handover {
    fn drop(&mut self) {
        if let Some(key) = self.access_key.take() {
            drop(vapor_os::secrets::Zeroizing::new(key));
        }
    }
}

/// The message this process inherited, read once. `None` when this process started
/// normally, an error when it inherited a message it cannot use.
pub(crate) fn inherited() -> Option<Result<Handover, String>> {
    static TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let value = std::env::var(HANDOVER_ENV).ok()?;
    if TAKEN.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return None;
    }
    Some(read(&value))
}

fn read(value: &str) -> Result<Handover, String> {
    let fd: i32 = value
        .trim()
        .parse()
        .map_err(|_| "The handed session names no pipe.".to_owned())?;
    let bytes = vapor_os::secrets::Zeroizing::new(
        vapor_os::pty_handover::read_payload(fd, MAX_MESSAGE)
            .map_err(|e| format!("The handed session could not be read: {e}"))?,
    );
    let handover = parse(&bytes)?;
    if let Some(fd) = handover.opening.as_ref().and_then(|o| o.receipt_fd) {
        // Only the wrapper holds the claim. Later clients must not inherit it.
        let _ = vapor_os::pty_handover::close_on_exec(fd);
    }
    Ok(handover)
}

fn parse(message: &[u8]) -> Result<Handover, String> {
    let handover: Handover = serde_json::from_slice(message)
        .map_err(|e| format!("The handed session could not be read: {e}"))?;
    if handover.protocol != PROTOCOL {
        return Err(format!(
            "The handed session uses protocol {}, and this release reads {PROTOCOL}.",
            handover.protocol
        ));
    }
    Ok(handover)
}

/// The newer release's `vapor` to move to, if one is installed.
pub(crate) fn target(running: &str) -> Option<PathBuf> {
    if let Some(program) = program_override() {
        // A test moves the session once: the copy it moved to is the newest.
        let handed = std::env::var_os(HANDOVER_ENV).is_some();
        return (!handed).then_some(program);
    }
    let ctx = vapor_update::Context::discover(running).ok()?;
    if ctx.plain || ctx.settings.updates_disabled {
        return None;
    }
    let release = ctx.layout.current()?;
    if release.version <= ctx.running {
        return None;
    }
    Some(ctx.layout.release_dir(&release).join("vapor"))
}

/// Whether `program` runs and can take over the session that `handover` describes.
pub(crate) fn confirms(program: &Path, handover: &Handover) -> bool {
    let Ok(message) = serde_json::to_vec(handover).map(vapor_os::secrets::Zeroizing::new) else {
        return false;
    };
    let mut asks = std::process::Command::new(program);
    asks.args([CHECK_COMMAND, &PROTOCOL.to_string(), WITH_MESSAGE])
        .env_remove(HANDOVER_ENV);
    let start = Instant::now();
    vapor_os::command_output::capture_with_input(&mut asks, &message, MAX_MESSAGE, || {
        start.elapsed() > ANSWER
    })
    .is_ok_and(|answer| answer.status.success())
}

/// Replaces this process with `program`, which takes over the session `handover`
/// describes. Returns only when that fails, with the reason; the terminal is then
/// closed again to children and the session carries on here.
pub(crate) fn exec(program: &Path, handover: &Handover) -> String {
    let bytes = match serde_json::to_vec(handover) {
        Ok(bytes) => vapor_os::secrets::Zeroizing::new(bytes),
        Err(e) => return format!("could not write the handover: {e}"),
    };
    let pipe = match vapor_os::pty_handover::payload_pipe(&bytes) {
        Ok(fd) => fd,
        Err(e) => return format!("could not hand over the session: {e}"),
    };
    if let Err(e) = vapor_os::pty_handover::keep_across_exec(handover.master_fd) {
        drop(vapor_os::pty_handover::read_payload(pipe, MAX_MESSAGE));
        return format!("could not hand over the terminal: {e}");
    }
    let receipt = handover.opening.as_ref().and_then(|o| o.receipt_fd);
    if let Some(fd) = receipt
        && let Err(e) = vapor_os::pty_handover::keep_across_exec(fd)
    {
        let _ = vapor_os::pty_handover::close_on_exec(handover.master_fd);
        drop(vapor_os::pty_handover::read_payload(pipe, MAX_MESSAGE));
        return format!("could not hand over the session lock: {e}");
    }
    // The new release marks its own folder as in use.
    crate::update_cli::forget_release();
    let mut command = std::process::Command::new(program);
    command
        .args(std::env::args_os().skip(1))
        .env(HANDOVER_ENV, pipe.to_string());
    let err = vapor_os::update::exec(&mut command);
    if let Some(fd) = receipt {
        let _ = vapor_os::pty_handover::close_on_exec(fd);
    }
    drop(vapor_os::pty_handover::read_payload(pipe, MAX_MESSAGE));
    let _ = vapor_os::pty_handover::close_on_exec(handover.master_fd);
    // This release keeps running: mark its folder in use again until the process ends.
    if let Some(marker) = crate::update_cli::hold_release() {
        let _ = marker.keep();
    }
    format!("could not start {}: {err}", program.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What version 0.8.0 writes, with every part and every option that it can carry. This text
    /// never changes: a session of that version runs until somebody closes it.
    const FROM_0_8_0: &str = r#"{"protocol":1,"from_version":"0.8.0","session_id":"vapor-1-2",
        "master_fd":9,"child_pid":42,"lease":{"token":3,"session_id":"vapor-1-2",
        "host_id":"local","account_id":"codex:work","provider":"codex","tier":"frontier",
        "acquired_at_secs":1,"expires_at_secs":2},"account_id":"codex:work","swap_epoch":2,
        "client":{"provider":"codex","program":"codex","cwd":"/tmp","home":"/tmp/home",
        "config_dir":"/tmp/login","started_at_ms":5,"model":"gpt-6.3-astra",
        "explicit_id":null,"native_id":"abc","collect":true,"index_metadata":true,
        "modes":[27],"review_route":"native","resumed":"abc","forks":false,
        "only_opened":true},"host":{"attrs":[1],"modes":[27]},"reports":{
        "wrapper":["w","s"],"session_token":["t","s"],"enrollment":["a","b",1,2]},
        "opening":{"provider":"claude","task_id":"task-1","receipt_fd":10,
        "started":{"family":"opus","effort":"max","ultra":true,"persistent":true,
        "release":"claude-opus-5-5"},"resume":{"id":"abc","account":"claude:work"},
        "allow_cross_provider":true,"options":{"model":"claude-opus-5-5","effort":"max",
        "sandbox":"read-only","approval":"never","mode":"plan",
        "permissions":"no-copy:fixed-review","native_review":true,"launch_questions":true,
        "retries":true,"followup":true,"primer":true},"native_review":true,
        "mission":"worker","recoverable":true},"chosen":{"model":"gpt-6.3-astra",
        "effort":"max","ultracode":true,"older":"gpt-6.1-terra","lower":"high",
        "switch":false},"held":{"chosen":"plan","last":"read","given":"refuse",
        "replaced":true,"said":true,"seen":true},"access_key":"key",
        "limited":{"claude:home":7},"kept":{"claude":{"model":"claude-opus-5-5",
        "effort":"xhigh","ultracode":null,"older":null,"lower":null}}}"#;

    #[test]
    fn a_release_takes_a_session_only_after_it_read_the_message() {
        let asks = |asked: &str, message: &str| {
            let asked: Vec<String> = asked.split(' ').map(str::to_owned).collect();
            accepts(&asked, message.as_bytes())
        };
        // Version 0.8.0 and earlier ask with the protocol alone.
        for (asked, yes) in [("1", true), ("1\n", true), ("2", false), ("one", false)] {
            assert_eq!(asks(asked, ""), yes, "{asked:?}");
        }
        assert!(!asks("", "") && !accepts(&[], "".as_bytes()));
        assert!(asks("1 -", FROM_0_8_0));
        assert!(!asks("2 -", FROM_0_8_0) && !asks("1 --help", FROM_0_8_0));
        let next = FROM_0_8_0.replace("\"protocol\":1", "\"protocol\":2");
        let too_long = format!("{FROM_0_8_0}{}", " ".repeat(MAX_MESSAGE));
        for unread in ["", "{}", &FROM_0_8_0[1..], next.as_str(), too_long.as_str()] {
            assert!(!asks("1 -", unread));
        }
        // Only an option can be left out.
        for (part, yes) in [
            ("\"primer\":true", true),
            ("\"retries\":true", true),
            ("\"child_pid\":42", false),
        ] {
            let changed = FROM_0_8_0.replacen(part, "\"colour\":\"green\"", 1);
            assert_eq!(asks("1 -", &changed), yes, "{part}");
        }
    }

    #[test]
    fn a_long_message_crosses_the_pipe() {
        let mut handed: Handover = serde_json::from_str(FROM_0_8_0).unwrap();
        // [sessions.open] Even full-length reply addresses in a delayed
        // batch must reach the replacement wrapper together.
        handed.messages = Some(
            (0..vapor_proto::MAX_PEER_BACKLOG)
                .map(|n| {
                    (
                        format!("reply/{n:064}/{}", u64::MAX),
                        vapor_proto::InboxSettle::NOTIFIED.to_owned(),
                    )
                })
                .collect(),
        );
        handed.client.cwd = format!("/{}", "folder/".repeat(140));
        handed.limited = (0..200)
            .map(|n| (AccountId(format!("claude:login-{n}")), 1_800_000_000 + n))
            .collect();
        let message = serde_json::to_vec(&handed).unwrap();
        assert!(message.len() > 8 * 1024, "{}", message.len());
        assert!(message.len() <= MAX_MESSAGE);
        assert_eq!(parse(&message).unwrap().messages, handed.messages);
        // A platform without pipes across exec refuses to make one.
        if let Ok(fd) = vapor_os::pty_handover::payload_pipe(&message) {
            let read = vapor_os::pty_handover::read_payload(fd, MAX_MESSAGE).unwrap();
            let next = parse(&read).unwrap();
            assert_eq!(next.limited, handed.limited);
            assert_eq!(next.messages, handed.messages);
        }
    }

    #[test]
    fn a_handover_survives_its_own_round_trip_and_prints_no_secret() {
        let handover = Handover {
            protocol: PROTOCOL,
            from_version: "0.7.80".into(),
            session_id: SessionId("vapor-1-2".into()),
            master_fd: 9,
            child_pid: 42,
            lease: vapor_proto::Lease {
                token: vapor_proto::LeaseToken(3),
                session_id: SessionId("vapor-1-2".into()),
                host_id: vapor_proto::HostId("local".into()),
                account_id: AccountId("codex:a".into()),
                provider: ProviderKind::Codex,
                tier: vapor_proto::ModelTier::Frontier,
                acquired_at_secs: 1,
                expires_at_secs: 2,
            },
            account_id: AccountId("codex:a".into()),
            swap_epoch: 2,
            client: ClientCarry {
                provider: ProviderKind::Codex,
                program: "codex".into(),
                cwd: "/tmp".into(),
                home: Some("/tmp/home".into()),
                config_dir: None,
                started_at_ms: 5,
                model: Some("gpt-6.1-terra".into()),
                explicit_id: None,
                native_id: Some("abc".into()),
                collect: true,
                index_metadata: false,
                modes: b"\x1b[?2004h".to_vec(),
                review_route: RouteCarry::Native,
                resumed: None,
                forks: false,
                only_opened: true,
            },
            host: HostCarry::default(),
            reports: ReportCarry::default(),
            opening: Some(Opening {
                provider: ProviderKind::Codex,
                task_id: Some("task-1".into()),
                receipt_fd: Some(10),
                started: None,
                knows_the_choice: true,
                resume: Some(super::super::ResumeConversation {
                    id: "abc".into(),
                    account: AccountId("codex:a".into()),
                }),
                allow_cross_provider: false,
                options: Some(
                    vapor_providers::rex_recovery::Options {
                        permissions: "off".into(),
                        sandbox: Some("read-only".into()),
                        ..Default::default()
                    }
                    .into(),
                ),
                native_review: false,
                mission: None,
                mission_folder: Some("/work/mission-repo".into()),
                recoverable: true,
            }),
            chosen: super::super::running::Kept::of(
                ProviderKind::Codex,
                &["-c".into(), "model_reasoning_effort=high".into()],
            ),
            access_key: Some("secret-key".into()),
            limited: Default::default(),
            kept: Default::default(),
            home: None,
            held: Default::default(),
            declinable: true,
            messages: Some(vec![("msg/1".into(), "sent".into())]),
        };
        let bytes = serde_json::to_vec(&handover).unwrap();
        assert!(bytes.len() < MAX_MESSAGE);
        let back: Handover = serde_json::from_slice(&bytes).unwrap();
        let opening = back.opening.as_ref().unwrap();
        assert_eq!(opening.task_id.as_deref(), Some("task-1"));
        assert_eq!(opening.receipt_fd, Some(10));
        assert_eq!(
            opening.mission_folder.as_deref(),
            Some("/work/mission-repo")
        );
        assert_eq!(opening.resume.as_ref().unwrap().id, "abc");
        let options = &opening.options.as_ref().unwrap().options;
        assert_eq!(options.permissions, "off");
        assert_eq!(back.chosen.effort(), Some("high"));
        assert_eq!(back.swap_epoch, 2);
        assert!(back.declinable);
        assert_eq!(back.messages, handover.messages);
        assert_eq!(back.client.model, handover.client.model);
        assert_eq!(back.login().config_dir, None);
        assert_eq!(
            back.client.spec().env,
            [("HOME".into(), "/tmp/home".into())]
        );
        assert_eq!(
            ReviewRoute::from(back.client.review_route),
            ReviewRoute::Native
        );
        assert!(!format!("{back:?}").contains("secret-key"));
    }

    #[test]
    fn a_message_of_0_8_0_loses_nothing() {
        // Later releases say more.
        fn keeps(now: &serde_json::Value, then: &serde_json::Value) -> bool {
            match then.as_object() {
                Some(then) => then.iter().all(|(name, then)| keeps(&now[name], then)),
                None => now == then,
            }
        }
        let sent: serde_json::Value = serde_json::from_str(FROM_0_8_0).unwrap();
        let handed: Handover = serde_json::from_str(FROM_0_8_0).unwrap();
        let read = serde_json::json!(handed);
        assert!(keeps(&read, &sent), "{read}");
        assert!(
            handed
                .opening
                .as_ref()
                .unwrap()
                .options
                .as_ref()
                .unwrap()
                .left_out
                .is_empty()
        );
    }

    /// A session's program can't change before it moves, so every later release has to read
    /// what version 0.7.84 writes.
    const EARLIER: &str = r#"{"protocol":1,"from_version":"0.7.84","session_id":"vapor-1-2",
        "master_fd":9,"child_pid":42,"lease":{"token":3,"session_id":"vapor-1-2",
        "host_id":"local","account_id":"claude:work","provider":"claude","tier":"frontier",
        "acquired_at_secs":1,"expires_at_secs":2},"account_id":"claude:work","swap_epoch":2,
        "client":{"provider":"claude","program":"claude","cwd":"/tmp","home":null,
        "started_at_ms":5,"explicit_id":null,"native_id":"abc","collect":true,
        "index_metadata":true,"modes":[27],"review_route":"native","resumed":null,
        "forks":false},"host":{"attrs":[1],"modes":[27]},"reports":{"wrapper":["w","s"],
        "session_token":["t","s"],"enrollment":["a","b",1,2]},"access_key":"key",
        "limited":{"claude:home":7}}"#;

    #[test]
    fn a_message_from_an_earlier_version_can_still_be_read() {
        let handed: Handover = serde_json::from_str(EARLIER).unwrap();
        let login = handed.login();
        assert_eq!((&*login.id.0, &*login.label), ("claude:work", "work"));
        assert_eq!(login.config_dir.as_deref(), Some(UNKNOWN_FOLDER));
        assert!(!Path::new(UNKNOWN_FOLDER).is_dir());
    }

    /// The next login's client asks again, and only the person knows what they said here.
    #[test]
    fn a_question_that_could_be_declined_is_remembered_across_an_update() {
        for (says, declinable) in [(None, false), (Some(false), false), (Some(true), true)] {
            let mut message: serde_json::Value = serde_json::from_str(EARLIER).unwrap();
            // No terminal and no client of its own is behind it.
            message["master_fd"] = (-1).into();
            message["child_pid"] = 1.into();
            if let Some(says) = says {
                message["declinable"] = says.into();
            }
            let handed: Handover = serde_json::from_value(message).unwrap();
            let config = crate::swap::RunnerConfig::new(ProviderKind::Claude, "/tmp");
            let pool = crate::client::LocalPoolStore::in_memory();
            let runner = crate::swap::PtySessionRunner::new(config, pool);
            let error = runner.adopt_handed(&handed).err().unwrap();
            assert!(error.contains("not a terminal"), "{error}");
            assert_eq!(runner.declinable.get(), declinable, "{says:?}");
        }
    }

    #[test]
    fn a_message_of_another_protocol_or_no_pipe_is_refused() {
        assert!(read("not-a-number").is_err());
        // A platform without pipes across exec refuses to make one.
        if let Ok(fd) = vapor_os::pty_handover::payload_pipe(br#"{"protocol":99}"#) {
            assert!(read(&fd.to_string()).is_err());
        }
    }
}

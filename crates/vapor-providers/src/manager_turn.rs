// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One turn of a mission's manager.
//!
//! A client runs once, without a screen, and ends with one answer in a fixed shape. Its
//! environment holds no token of Vapor's, and it keeps no conversation. So a turn that fails,
//! hangs, or answers nonsense has changed nothing, and the next one can run on any other login.
//!
//! A repository, or what a worker wrote, may hold words that ask for something else. So no
//! client gets a tool that runs, writes, or fetches. Claude Code can read, because it keeps to
//! the folders that it gets. Codex reads with a shell, which sees the whole disk, and
//! Antigravity asks before it reads, which nobody can answer here. Both get no tools, and
//! everything they need is in the prompt.

mod facts;

pub use facts::Facts;

use crate::antigravity::{QUOTA_ERROR_PATTERNS, parse_rfc3339_to_unix_secs};
use crate::claude::slug_for_cwd;
use crate::claude_usage::civil_from_days;
use crate::digest::agy;
use crate::installation::executable;
use crate::judge::{strict_frame, successful_frame};
use crate::used::{self, Tokens};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use vapor_core::missions::Outcome;
use vapor_core::secrets::redact_secrets;
use vapor_os::process::{kill_group, own_group};
use vapor_proto::home::Secs;
use vapor_proto::missions::ManagerAnswer;
use vapor_proto::{AccountRecord, ProviderKind, is_conversation_id};

/// How often a running turn looks whether it has to stop.
const TICK: Duration = Duration::from_millis(200);
/// The longest line that can matter. A client may print the whole output of a command.
const LINE: usize = 1024 * 1024;
/// How much of an error matters.
const NOISE: usize = 4 * 1024;

/// What a client keeps of the daemon's environment. Anything else could be a secret.
const KEPT: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TZ",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

const CLAUDE: &[&str] = &[
    "--print",
    "--restricted",
    "--safe-mode",
    "--tools",
    "Read,Glob,Grep",
    "--disallowedTools",
    "mcp__*",
    "--strict-mcp-config",
    "--mcp-config",
    r#"{"mcpServers":{}}"#,
    "--setting-sources",
    "",
    "--settings",
    r#"{"disableAllHooks":true}"#,
    "--prompt-suggestions",
    "false",
    "--permission-prompts",
    "none",
    "--disable-slash-commands",
    "--no-session-persistence",
    "--output-format",
    "json",
];

const CODEX: &[&str] = &[
    "exec",
    "--sandbox",
    "read-only",
    "--ephemeral",
    "--ignore-user-config",
    "--ignore-rules",
    "--skip-git-repo-check",
    "--no-subagents",
    "-c",
    r#"approval_policy="never""#,
    "-c",
    r#"web_search="disabled""#,
    "-c",
    "mcp_servers={}",
    "--json",
];

const CODEX_OFF: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "browser_use",
    "computer_use",
    "apps",
    "plugins",
    "view_image",
    "image_generation",
    "memories",
    "goals",
];

/// How Claude Code and Codex say that a login has nothing left, in lower case.
const NOTHING_LEFT: &[&str] = &[
    "rate_limit_error",
    "out of usage credits",
    "out of extra usage",
    "out of credits",
    "credit limit",
    "spend cap",
];

const MANAGER: &str = "vapor-manager";

/// Whether this client is on this computer.
pub fn installed(provider: ProviderKind) -> bool {
    executable(provider.command()).is_some()
}

/// A turn to run.
pub struct Job<'a> {
    pub login: &'a AccountRecord,
    /// The client's options for the model, from `model_cache::Offer::args`.
    pub model: &'a [String],
    /// Holds what [`Facts::write`] wrote.
    pub dir: &'a Path,
    /// The folders of the mission and of its workers, for a client that can read.
    pub folders: &'a [&'a Path],
    pub prompt: &'a str,
    /// From [`Facts::shape`].
    pub shape: &'a str,
    /// The person's home folder.
    pub home: &'a Path,
}

/// A client with everything that its one turn needs.
pub struct Call {
    pub command: Command,
    /// What it reads from its standard input.
    pub input: String,
    pub provider: ProviderKind,
    /// The login's command and conversation directory, for Antigravity only.
    pub forget: Option<(Command, PathBuf)>,
}

impl Job<'_> {
    pub fn call(&self) -> Result<Call, String> {
        let dir = self.dir.to_string_lossy();
        let adapter = crate::adapter_for(self.login.provider);
        let spec = adapter.build_spawn_spec(self.login, &dir, None, &[])?;
        let program = executable(&spec.program);
        let program = program.ok_or_else(|| format!("Vapor can't find {}", spec.program))?;
        self.call_with(&program, spec.env)
    }

    fn call_with(&self, program: &Path, env: Vec<(String, String)>) -> Result<Call, String> {
        let provider = self.login.provider;
        let new = |env| {
            let mut command = Command::new(program);
            clean(command.current_dir(self.dir), env);
            command
        };
        let mut command = new(env.clone());
        let mut input = self.prompt.to_owned();
        let mut forget = None;
        match provider {
            ProviderKind::Grok => return Err("Grok Build cannot isolate a manager turn.".into()),
            ProviderKind::Claude => {
                command.args(CLAUDE).args(self.model);
                command.arg("--json-schema").arg(self.shape);
                // A folder that is gone would stop the client.
                for folder in self.folders.iter().filter(|folder| folder.is_dir()) {
                    command.arg("--add-dir").arg(folder);
                }
            }
            ProviderKind::Codex => {
                let mut args = Vec::from(crate::codex::NO_UPDATE_QUESTION.map(String::from));
                args.extend(CODEX.iter().copied().map(String::from));
                args.extend_from_slice(self.model);
                crate::codex_options::helper(program, &mut args)?;
                let shape = self.dir.join("answer.json");
                std::fs::write(&shape, self.shape).map_err(|e| e.to_string())?;
                let (options, model) = args.split_at(args.len() - self.model.len());
                command.args(options);
                command.args(CODEX_OFF.iter().flat_map(|off| ["--disable", *off]));
                command.arg("--output-schema").arg(shape);
                command.args(model).arg("-");
            }
            // Its own way to fix the shape gets in the way of plain JSON, so it only gets the
            // words.
            ProviderKind::Antigravity => {
                agy::agent(
                    &mut command,
                    self.dir,
                    MANAGER,
                    self.model,
                    "Decide what a mission does next",
                    "Return only the requested JSON.",
                )
                .map_err(|e| e.to_string())?;
                command.args(["--print", ""]);
                let frame = json!({"event": "user", "message": {"content": self.prompt}});
                input = format!("{frame}\n");
                forget = Some((new(env), own_folder(self.login, self.home).join("brain")));
            }
        }
        Ok(Call {
            command,
            input,
            provider,
            forget,
        })
    }
}

fn clean(command: &mut Command, own: Vec<(String, String)>) {
    let kept = KEPT.iter().filter_map(|k| Some((k, std::env::var_os(k)?)));
    command.env_clear().envs(kept).envs(own);
}

/// What became of a turn.
#[derive(Debug, PartialEq, Eq)]
pub struct Ran {
    /// `None` when it was stopped.
    pub outcome: Option<Outcome>,
    /// The tokens of each model. `None` when nobody knows.
    pub used: Option<Vec<(String, Tokens)>>,
}

/// A client that runs. It ends with everything that it started.
struct Running {
    child: Child,
    ended: bool,
    success: bool,
}

impl Running {
    fn ended(&mut self) -> bool {
        if !self.ended {
            match self.child.try_wait() {
                Ok(None) => return false,
                Ok(Some(status)) => self.success = status.success(),
                Err(_) => return true,
            }
            self.ended = true;
            let _ = kill_group(self.child.id());
        }
        self.ended
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.ended {
            if kill_group(self.child.id()).is_err() {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
    }
}

enum Heard {
    Line(Vec<u8>, bool),
    ReadFailed,
    TooLong(Skipped),
    Noise(Vec<u8>),
}

impl Call {
    fn manager_conversation(&self, line: &[u8]) -> Option<String> {
        let work = self.command.get_current_dir()?.canonicalize().ok()?;
        let mut args = self.command.get_args().skip_while(|arg| *arg != "--model");
        agy::initialize(line, &work, MANAGER, args.nth(1)?.to_str()?)
    }

    /// Runs the client to the end of its turn, for at most `limit`. `stop` is asked several
    /// times a second, and a turn that it stops has no outcome.
    pub fn run(self, limit: Duration, stop: &dyn Fn() -> bool) -> Ran {
        let mut args = self.command.get_args().skip_while(|arg| *arg != "--model");
        let model = args.nth(1).unwrap_or_default().to_string_lossy();
        let mut said = Said {
            model: model.into_owned(),
            used: Some(Vec::new()),
            ..Said::default()
        };
        let outcome = self.hear(&mut said, limit, stop);
        // A login at its limit answers nothing.
        let used = match outcome {
            Some(Outcome::Limit) => said.used.or_else(|| Some(Vec::new())),
            _ => said.used,
        };
        Ran { outcome, used }
    }

    fn hear(
        mut self,
        said: &mut Said,
        limit: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Option<Outcome> {
        let failed = |why: &str| Some(Outcome::Failed(why.into()));
        let deadline = Instant::now() + limit;
        let started = self
            .forget
            .as_ref()
            .and_then(|_| agy::forget::started(&self.command, MANAGER));
        let mut conversation = None;
        let command = own_group(&mut self.command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // [missions.stop] A turn can be cancelled while preparing the command.
        if stop() {
            return None;
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return failed(&format!("The client didn't start: {e}")),
        };
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let mut running = Running {
            child,
            ended: false,
            success: false,
        };
        said.used = None;
        let (Some(mut stdin), Some(stdout), Some(mut stderr)) = pipes else {
            return failed("The client didn't start");
        };
        // If cancellation raced with spawn, reap the child without sending the prompt.
        if stop() {
            return None;
        }
        // These threads end with the client.
        // The stdout reader can stay at most four bounded lines ahead.
        // Drop the receiver on cancellation to release a blocked sender.
        let (send, heard) = mpsc::sync_channel(4);
        let noise = send.clone();
        let input = std::mem::take(&mut self.input);
        std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        std::thread::spawn(move || lines(stdout, &send));
        std::thread::spawn(move || {
            let mut some = [0; NOISE];
            while let Ok(n @ 1..) = stderr.read(&mut some) {
                if noise.send(Heard::Noise(some[..n].to_vec())).is_err() {
                    return;
                }
            }
        });
        let mut noise = Vec::new();
        let outcome = loop {
            if stop() {
                break None;
            }
            if Instant::now() >= deadline {
                break failed("It ran out of time");
            }
            let ended = running.ended();
            match heard.recv_timeout(TICK) {
                Ok(Heard::Line(line, first)) => {
                    if first && started.is_some() {
                        conversation = self.manager_conversation(&line);
                    }
                    said.line(self.provider, &line);
                }
                Ok(Heard::TooLong(skipped)) => {
                    if !matches!(skipped, Skipped::Noise) || !said.part.is_empty() {
                        // The missing event may have replaced the answer.
                        // Only the line-oriented clients can resynchronize.
                        said.discard_answer();
                        said.too_long |= self.provider == ProviderKind::Claude
                            || matches!(skipped, Skipped::Unframed);
                    }
                }
                Ok(Heard::Noise(more)) => {
                    noise.extend(more);
                    noise.drain(..noise.len().saturating_sub(NOISE));
                }
                Ok(Heard::ReadFailed) => break failed("Could not read the client's output"),
                // A final frame can arrive before the process fails. Keep
                // the usage receipt and limit diagnosis in either case.
                // A timeout after exit does not prove both pipes drained.
                Err(RecvTimeoutError::Disconnected) if ended => {
                    let result = said.outcome(&noise);
                    if !running.success && matches!(result, Outcome::Answer(..)) {
                        break failed("The client exited with an error");
                    }
                    break Some(result);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        drop(heard);
        drop(running);
        // Even a cancelled call may have already reported usage.
        said.finish_claude();
        if let (Some((command, brain)), Some(id), Some(started)) =
            (self.forget, conversation, started)
        {
            agy::forget::later(command, brain, id, started);
        }
        outcome
    }
}

fn lines(out: impl Read, send: &mpsc::SyncSender<Heard>) {
    let mut out = BufReader::new(out);
    let mut first = true;
    loop {
        let mut line = Vec::new();
        // One extra byte distinguishes a full final line from a longer one.
        match out
            .by_ref()
            .take(LINE as u64 + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return,
            Err(_) => {
                let _ = send.send(Heard::ReadFailed);
                return;
            }
            Ok(_) => {}
        }
        let event = if line.len() <= LINE {
            Heard::Line(line, first)
        } else {
            match skip_long_line(&mut out, line) {
                Ok(skipped) => Heard::TooLong(skipped),
                Err(_) => Heard::ReadFailed,
            }
        };
        let failed = matches!(event, Heard::ReadFailed);
        if send.send(event).is_err() || failed {
            return;
        }
        first = false;
    }
}

enum Skipped {
    Noise,
    Object,
    Unframed,
}

/// [missions.turn] Only recover at a line boundary outside the discarded
/// object. Track delimiters across chunks without saving the event. This
/// never decodes an answer. A new complete answer is still required.
fn skip_long_line(out: &mut impl BufRead, mut chunk: Vec<u8>) -> std::io::Result<Skipped> {
    let mut closing = Vec::new();
    let (mut started, mut quoted, mut escape) = (false, false, false);
    loop {
        let ends = chunk.ends_with(b"\n");
        for &byte in &chunk {
            if quoted {
                if escape {
                    escape = false;
                } else if byte == b'\\' {
                    escape = true;
                } else if byte == b'"' {
                    quoted = false;
                }
                continue;
            }
            if byte.is_ascii_whitespace() {
                continue;
            }
            if closing.is_empty() && (started || byte != b'{') || closing.len() >= 128 {
                if !ends {
                    out.skip_until(b'\n')?;
                }
                return Ok(if started || byte == b'[' {
                    Skipped::Unframed
                } else {
                    Skipped::Noise
                });
            }
            started = true;
            match byte {
                b'"' => quoted = true,
                b'{' => closing.push(b'}'),
                b'[' => closing.push(b']'),
                b'}' | b']' if closing.pop() != Some(byte) => {
                    if !ends {
                        out.skip_until(b'\n')?;
                    }
                    return Ok(Skipped::Unframed);
                }
                _ => {}
            }
        }
        chunk.clear();
        if ends
            || out
                .by_ref()
                .take(LINE as u64)
                .read_until(b'\n', &mut chunk)?
                == 0
        {
            break;
        }
    }
    Ok(if !started {
        Skipped::Noise
    } else if closing.is_empty() {
        Skipped::Object
    } else {
        Skipped::Unframed
    })
}

/// What a client said so far.
#[derive(Default)]
struct Said {
    /// Its last message, which should be the answer.
    message: String,
    /// It ended its turn in good order.
    done: bool,
    /// Only a new start can follow a Codex failure or completed message.
    /// Keep this boundary even when a late event invalidates the answer.
    codex_closed: bool,
    trouble: String,
    /// Claude Code prints one JSON document that may span several lines.
    part: Vec<u8>,
    /// Once a container is lost, later lines may be nested results.
    too_long: bool,
    /// A corrupt stream cannot authorize actions. Still collect usage.
    ambiguous: bool,
    /// Antigravity sends a single result, including on failure.
    result_seen: bool,
    /// The model that was asked for.
    model: String,
    /// What each model used, once the client says so.
    used: Option<Vec<(String, Tokens)>>,
}

impl Said {
    fn discard_answer(&mut self) {
        self.done = false;
        self.message.clear();
    }

    fn line(&mut self, provider: ProviderKind, line: &[u8]) {
        if provider != ProviderKind::Claude {
            let line = line.trim_ascii_start();
            if line.starts_with(b"{") || array_prefix(line) {
                match strict_frame(line) {
                    Ok(frame @ Value::Object(_)) => self.frame(provider, &frame),
                    _ => {
                        // A damaged line can hide a turn boundary, or open
                        // a container around seemingly complete events.
                        self.ambiguous = true;
                        self.discard_answer();
                    }
                }
            }
            return;
        }
        if self.too_long
            || (self.part.is_empty()
                && !matches!(line.trim_ascii_start().first(), Some(b'{' | b'[')))
        {
            return;
        }
        if self.part.len() + line.len() > LINE {
            // The bounded prefix can already contain a usage receipt.
            self.too_long = true;
            return;
        }
        self.part.extend_from_slice(line);
    }

    /// Find complete frames once, without reparsing a growing document
    /// on each line. IgnoredAny skips containers even if a number or the
    /// nesting depth would keep Value from representing them.
    fn finish_claude(&mut self) {
        let buffered = std::mem::take(&mut self.part);
        let mut rest = buffered.as_slice();
        while !rest.is_empty() {
            let mut values =
                serde_json::Deserializer::from_slice(rest).into_iter::<serde::de::IgnoredAny>();
            match values.next() {
                Some(Ok(_)) => {
                    // Include any trailing material on the same line.
                    let end = values.byte_offset();
                    let tail = rest[end..]
                        .split_inclusive(|&b| b == b'\n')
                        .next()
                        .unwrap_or_default();
                    let (line, next) = rest.split_at(end + tail.len());
                    if let Ok(frame) = strict_frame(line) {
                        self.frame(ProviderKind::Claude, &frame);
                        if frame["type"] == "result" {
                            // JSON mode has one final result. Even a second
                            // object too damaged to decode casts doubt on
                            // its actions. Keep the first usage receipt.
                            if next
                                .split(|&b| b == b'\n')
                                .map(<[u8]>::trim_ascii_start)
                                .any(|s| s.starts_with(b"{") || array_prefix(s))
                            {
                                self.discard_answer();
                                self.trouble = "Expected one result.".into();
                            }
                            return;
                        }
                    } else if line.trim_ascii_start().starts_with(b"{") {
                        self.ambiguous = true;
                    }
                    rest = next;
                }
                Some(Err(e)) if !e.is_eof() => {
                    // A damaged JSON record may contain a nested result.
                    // Keep reading for usage, but allow recovery only from
                    // plain diagnostics such as "{bad diagnostic}".
                    let start = rest.trim_ascii_start();
                    self.ambiguous |= array_prefix(start)
                        || start
                            .strip_prefix(b"{")
                            .is_some_and(|body| body.trim_ascii_start().starts_with(b"\""));
                    // A malformed diagnostic might end just before the
                    // line that cannot continue it. Always skip one line.
                    let skip = e.line().saturating_sub(1).max(1);
                    for _ in 0..skip {
                        let Some(end) = rest.iter().position(|&b| b == b'\n') else {
                            return;
                        };
                        rest = &rest[end + 1..];
                    }
                }
                _ => return,
            }
        }
    }

    fn frame(&mut self, provider: ProviderKind, frame: &Value) {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match (provider, frame["type"].as_str(), frame["event"].as_str()) {
            (ProviderKind::Claude, Some("result"), _) => {
                self.used = used::of_run(provider, &self.model, frame);
                self.done = frame["subtype"] == "success" && successful_frame(frame);
                self.message = match &frame["structured_output"] {
                    shaped @ Value::Object(_) => {
                        // Some versions add a prose acknowledgement. Do
                        // not choose between two different decisions.
                        if let Some(other) = frame["result"].as_str()
                            && let Ok(other) = answer(other)
                            && answer(&shaped.to_string()).as_ref() != Ok(&other)
                        {
                            self.ambiguous = true;
                        }
                        shaped.to_string()
                    }
                    Value::Null => text(&frame["result"]),
                    _ => String::new(),
                };
            }
            // [missions.turn] Completion belongs to one answer. A new or
            // interrupted turn cannot authorize the previous turn's actions.
            (
                ProviderKind::Codex,
                Some(event @ ("thread.started" | "turn.started" | "turn.failed" | "error")),
                _,
            ) => {
                self.discard_answer();
                // A limit may arrive as a separate error before turn.failed.
                if matches!(event, "thread.started" | "turn.started") {
                    self.codex_closed = false;
                    self.trouble.clear();
                } else if event == "turn.failed" {
                    if let Some(usage) = used::of_run(provider, &self.model, frame)
                        && (!self.codex_closed || self.used.is_none())
                    {
                        self.used = Some(usage);
                    }
                    self.codex_closed = true;
                }
            }
            (ProviderKind::Codex, Some("item.completed"), _)
                if frame["item"]["type"] == "agent_message" =>
            {
                self.discard_answer();
                if !self.codex_closed && successful_frame(frame) && successful_frame(&frame["item"])
                {
                    self.message = text(&frame["item"]["text"]);
                }
            }
            (ProviderKind::Codex, Some("turn.completed"), _) => {
                if self.done {
                    self.ambiguous = true;
                } else if !self.codex_closed || self.used.is_none() {
                    self.used = used::of_run(provider, &self.model, frame);
                }
                self.done = !self.codex_closed && successful_frame(frame);
                self.codex_closed = !self.done || !self.message.is_empty();
                if !self.done {
                    self.discard_answer();
                }
            }
            (ProviderKind::Antigravity, _, Some("error")) => {
                self.discard_answer();
                self.ambiguous = true;
            }
            (ProviderKind::Antigravity, _, Some("init" | "result" | "step_update"))
                if self.result_seen =>
            {
                self.ambiguous = true;
                self.discard_answer();
            }
            (ProviderKind::Antigravity, _, Some("result")) => {
                self.result_seen = true;
                self.used = used::of_run(provider, &self.model, frame);
                self.done = frame["result"]["status"] == "SUCCESS"
                    && successful_frame(frame)
                    && successful_frame(&frame["result"]);
                self.message = text(&frame["result"]["response"]);
            }
            _ => {}
        }
        for part in [
            frame,
            &frame["item"],
            &frame["step_update"],
            &frame["result"],
        ] {
            let words = [&part["error"]["message"], &part["error"], &part["message"]];
            if let Some(words) = words.into_iter().find_map(Value::as_str) {
                self.trouble = redact_secrets(words).chars().take(400).collect();
            }
        }
    }

    fn outcome(&mut self, noise: &[u8]) -> Outcome {
        self.finish_claude();
        if self.too_long {
            return Outcome::Failed("The client’s reply exceeded 1 MiB.".into());
        }
        let why = match answer(&self.message) {
            Ok((answer, next_check)) if self.done && !self.ambiguous => {
                return Outcome::Answer(answer, next_check);
            }
            _ if self.ambiguous => "Expected one complete answer".into(),
            Ok(_) => "It stopped before its turn was over".into(),
            Err(why) => why,
        };
        // A client can report its limit where its answer belongs.
        let message = Some(self.message.trim()).filter(|m| m.len() < 400 && !m.contains('{'));
        let trouble = match self.trouble.as_str() {
            "" => message.unwrap_or_default(),
            trouble => trouble,
        };
        let words = [message.unwrap_or_default(), trouble].join("\n");
        let words = (words + &String::from_utf8_lossy(noise)).to_lowercase();
        // A turn that ended in good order met no limit, whatever its model says about one.
        let has =
            |phrases: &[&str]| !self.done && phrases.iter().any(|phrase| words.contains(phrase));
        // Claude Code names the limit, such as "You've hit your weekly limit".
        let hit = |line: &str| {
            let limit = line.split_once("hit your ");
            !self.done && limit.is_some_and(|(_, limit)| limit.contains("limit"))
        };
        if words.lines().any(hit) || has(NOTHING_LEFT) || has(QUOTA_ERROR_PATTERNS) {
            Outcome::Limit
        } else if has(&["not logged in", "authentication_error", "invalid bearer"]) {
            Outcome::Failed("Its login has to sign in again".into())
        } else if trouble.is_empty() {
            Outcome::Failed(why)
        } else {
            Outcome::Failed(format!("The client said: {trouble}"))
        }
    }
}

/// Bracketed notices such as "[warning]" are plain text. A JSON array
/// can begin on a line by itself, even on a line-oriented client.
fn array_prefix(bytes: &[u8]) -> bool {
    let Some(items) = bytes.strip_prefix(b"[") else {
        return false;
    };
    let items = items.trim_ascii_start();
    matches!(
        items.first(),
        None | Some(b'{' | b'[' | b']' | b'"' | b'-' | b'0'..=b'9')
    ) || [b"true".as_slice(), b"false", b"null"]
        .iter()
        .any(|s| items.starts_with(s))
}

/// Reads an answer and the time of its next check. Some models put words or a fence around it.
fn answer(message: &str) -> Result<(ManagerAnswer, Secs), String> {
    let (Some(from), Some(to)) = (message.find('{'), message.rfind('}')) else {
        return Err("It gave no answer".into());
    };
    // Wrapped prose and code fences are fine, but never pull one action
    // object out of a list or the middle of a truncated second answer.
    let prefix = &message[..from];
    let suffix = &message[to + 1..];
    if prefix.contains(['}', '[', ']']) || suffix.contains(['{', '[', ']']) {
        return Err("Give one JSON object as the answer.".into());
    }
    let object = message.get(from..=to).unwrap_or_default();
    let answer: ManagerAnswer = strict_frame(object.as_bytes())
        .and_then(serde_json::from_value)
        .map_err(|e| format!("The answer doesn't have the right shape: {e}"))?;
    if answer
        .actions
        .iter()
        .any(|act| matches!(act, vapor_proto::missions::Act::Signal { .. }))
    {
        return Err("A manager cannot send a signal.".into());
    }
    match parse_rfc3339_to_unix_secs(answer.next_check.trim()) {
        Some(at) => Ok((answer, at)),
        None => Err("next_check isn't a time such as 2026-12-23T09:00:00Z".into()),
    }
}

/// The folder in which a login's client keeps its files.
pub(crate) fn own_folder(login: &AccountRecord, home: &Path) -> PathBuf {
    let own = login.config_dir.as_deref().filter(|dir| !dir.is_empty());
    own.map(PathBuf::from)
        .unwrap_or_else(|| home.join(crate::installation(login.provider).folder))
}

/// A snapshot of Codex file names for one discovery pass. Drop it between
/// passes so a missing conversation or directory can appear on the next one.
#[derive(Default)]
pub struct Transcripts {
    days: HashMap<PathBuf, HashMap<String, Vec<PathBuf>>>,
}

impl Transcripts {
    pub fn find(
        &mut self,
        login: &AccountRecord,
        home: &Path,
        cwd: &str,
        id: &str,
    ) -> Option<PathBuf> {
        find_transcript(login, home, cwd, id, false, |folder, matches| {
            let by_id = self.days.entry(folder).or_insert_with_key(|day| {
                let mut names = HashMap::<String, Vec<PathBuf>>::new();
                for file in std::fs::read_dir(day).into_iter().flatten().flatten() {
                    let name = file.file_name();
                    let name = name.to_string_lossy();
                    // IDs are validated UUIDs. The prefix may contain dashes.
                    let Some(stem) = name.strip_suffix(".jsonl") else {
                        continue;
                    };
                    let start = stem.len().saturating_sub(1 + id.len());
                    if let Some(key) = stem.get(start..).and_then(|s| s.strip_prefix('-'))
                        && key.len() == id.len()
                    {
                        names.entry(key.into()).or_default().push(file.path());
                    }
                }
                names
            });
            if let Some(paths) = by_id.get(id) {
                matches.extend_from_slice(paths);
            }
        })
    }
}

/// The file in which a login's client keeps the conversation `id` that it had in `cwd`.
pub fn transcript(login: &AccountRecord, home: &Path, cwd: &str, id: &str) -> Option<PathBuf> {
    find_transcript(login, home, cwd, id, false, |folder, matches| {
        let end = format!("-{id}.jsonl");
        for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if file.file_name().to_string_lossy().ends_with(&end) {
                matches.push(file.path());
            }
        }
    })
}

pub(crate) fn find_transcript(
    login: &AccountRecord,
    home: &Path,
    cwd: &str,
    id: &str,
    exact_project: bool,
    mut codex: impl FnMut(PathBuf, &mut Vec<PathBuf>),
) -> Option<PathBuf> {
    // An ID becomes part of a path.
    if !is_conversation_id(id) {
        return None;
    }
    let own = own_folder(login, home);
    match login.provider {
        ProviderKind::Claude => {
            let (projects, name) = (own.join("projects"), format!("{id}.jsonl"));
            let usual = projects.join(slug_for_cwd(cwd)).join(&name);
            if usual.is_file() {
                return Some(usual);
            }
            if exact_project {
                return None;
            }
            let mut others = std::fs::read_dir(projects).ok()?.flatten();
            others.find_map(|at| Some(at.path().join(&name)).filter(|path| path.is_file()))
        }
        ProviderKind::Codex => {
            // An ID begins with the milliseconds at which its conversation did, and the file is
            // in the folder of that day. Which day it was depends on the time zone.
            let began = i64::from_str_radix(&id.replace('-', "")[..12], 16).ok()? / 86_400_000;
            let mut matches = Vec::new();
            for day in began - 1..=began + 1 {
                let (year, month, day) = civil_from_days(day);
                let folder = own.join(format!("sessions/{year}/{month:02}/{day:02}"));
                codex(folder, &mut matches);
            }
            matches.into_iter().max_by_key(|path| {
                path.symlink_metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
            })
        }
        ProviderKind::Grok => crate::grok::transcript(&own, cwd, id),
        ProviderKind::Antigravity => {
            let logs = format!("brain/{id}/.system_generated/logs/transcript.jsonl");
            Some(own.join(logs)).filter(|path| path.is_file())
        }
    }
}

#[cfg(test)]
#[path = "manager_turn_tests.rs"]
mod tests;

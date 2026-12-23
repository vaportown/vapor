// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
use crate::mission_routing::executable;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};
use vapor_core::missions::Outcome;
use vapor_os::command_output::capture;
use vapor_os::process::{kill_group, own_group};
use vapor_proto::home::Secs;
use vapor_proto::missions::ManagerAnswer;
use vapor_proto::{AccountRecord, ProviderKind, is_conversation_id};

/// How often a running turn looks whether it has to stop.
const TICK: Duration = Duration::from_millis(200);
/// How long a client may take to remove a conversation. With 2,000 of them it took 2 to 12
/// seconds.
const CLEANING: Duration = Duration::from_secs(60);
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

/// Without an agent of its own it would search the web and start other agents, which no rule
/// here can stop. The rules are for what a later version may add. Paid credits stay unused.
pub(crate) const AGY_SETTINGS: &str = r#"{"agentMode":"","toolPermission":"strict","useG1Credits":false,"allowNonWorkspaceAccess":false,"permissions":{"deny":["read_file(*)","write_file(*)","command(*)","read_url(*)","execute_url(*)","download_url(*)","mcp(*)"]}}"#;

const ANTIGRAVITY: &[&str] = &[
    "--sandbox",
    "--no-server",
    "--disable-slash-commands",
    "--agent",
    "vapor-manager",
    "--settings",
    AGY_SETTINGS,
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
];

pub(crate) fn agy_agent(name: &str, description: &str, instruction: &str) -> String {
    format!(
        r#"---
name: {name}
description: "{description}"
mainAgent: true
subagent: false
excludeDefaultComponents: true
tools: []
mcpServers: []
model: inherit
commandExecutionPolicy: "off"
---

{instruction}
"#
    )
}

/// Whether this client is on this computer.
pub fn installed(provider: ProviderKind) -> bool {
    executable(match provider {
        ProviderKind::Claude => "claude",
        ProviderKind::Codex => "codex",
        ProviderKind::Antigravity => "agy",
    })
    .is_some()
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
    /// How to remove the conversation of this turn when the client keeps it, so that the
    /// person's own list stays theirs.
    pub forget: Option<Forget>,
}

/// Antigravity takes a conversation off its list when it is asked to by its ID. The folder with
/// everything that was said stays, so that goes too.
pub struct Forget {
    command: Command,
    /// The folders of all its conversations.
    brain: PathBuf,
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
            ProviderKind::Claude => {
                command.args(CLAUDE).args(self.model);
                command.arg("--json-schema").arg(self.shape);
                // A folder that is gone would stop the client.
                for folder in self.folders.iter().filter(|folder| folder.is_dir()) {
                    command.arg("--add-dir").arg(folder);
                }
            }
            ProviderKind::Codex => {
                let shape = self.dir.join("answer.json");
                std::fs::write(&shape, self.shape).map_err(|e| e.to_string())?;
                command.args(crate::codex::NO_UPDATE_QUESTION).args(CODEX);
                command.args(CODEX_OFF.iter().flat_map(|off| ["--disable", *off]));
                command.arg("--output-schema").arg(shape);
                command.args(self.model).arg("-");
            }
            // Its own way to fix the shape gets in the way of plain JSON, so it only gets the
            // words.
            ProviderKind::Antigravity => {
                let agent = agy_agent(
                    "vapor-manager",
                    "Decide what a mission does next",
                    "Return only the requested JSON.",
                );
                let agents = self.dir.join(".agents/agents");
                std::fs::create_dir_all(&agents)
                    .and_then(|()| std::fs::write(agents.join("vapor-manager.md"), agent))
                    .map_err(|e| e.to_string())?;
                command.args(ANTIGRAVITY).args(self.model);
                command.args(["--print", ""]);
                let frame = json!({"event": "user", "message": {"content": self.prompt}});
                input = format!("{frame}\n");
                let mut command = new(env);
                command.args(["conversations", "clean", "--yes"]);
                let brain = own_folder(self.login, self.home).join("brain");
                forget = Some(Forget { command, brain });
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

/// A client that runs. It ends with everything that it started.
struct Running {
    child: Child,
    ended: bool,
}

impl Running {
    fn ended(&mut self) -> bool {
        if !self.ended && !matches!(self.child.try_wait(), Ok(None)) {
            self.ended = true;
            let _ = kill_group(self.child.id());
        }
        self.ended
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.ended() {
            if kill_group(self.child.id()).is_err() {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
    }
}

enum Heard {
    Line(Vec<u8>),
    Noise(Vec<u8>),
}

impl Call {
    /// Runs the client to the end of its turn, for at most `limit`. `stop` is asked several
    /// times a second, and a turn that it stops has no outcome.
    pub fn run(mut self, limit: Duration, stop: &dyn Fn() -> bool) -> Option<Outcome> {
        let failed = |why: &str| Some(Outcome::Failed(why.into()));
        let (began, deadline) = (SystemTime::now(), Instant::now() + limit);
        let command = own_group(&mut self.command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return failed(&format!("The client didn't start: {e}")),
        };
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let mut running = Running {
            child,
            ended: false,
        };
        let (Some(mut stdin), Some(stdout), Some(mut stderr)) = pipes else {
            return failed("The client didn't start");
        };
        // These threads end with the client.
        let (send, heard) = mpsc::channel();
        let noise = send.clone();
        std::thread::spawn(move || stdin.write_all(self.input.as_bytes()));
        std::thread::spawn(move || lines(stdout, &send));
        std::thread::spawn(move || {
            let mut some = [0; NOISE];
            while let Ok(n @ 1..) = stderr.read(&mut some) {
                if noise.send(Heard::Noise(some[..n].to_vec())).is_err() {
                    return;
                }
            }
        });
        let (mut said, mut noise) = (Said::default(), Vec::new());
        let outcome = loop {
            if stop() {
                break None;
            }
            if Instant::now() >= deadline {
                break failed("It ran out of time");
            }
            let ended = running.ended();
            match heard.recv_timeout(TICK) {
                Ok(Heard::Line(line)) => said.line(self.provider, &line),
                Ok(Heard::Noise(more)) => {
                    noise.extend(more);
                    noise.drain(..noise.len().saturating_sub(NOISE));
                }
                Err(RecvTimeoutError::Disconnected) => break Some(said.outcome(&noise)),
                // Something that it started still holds its output open.
                Err(RecvTimeoutError::Timeout) if ended => break Some(said.outcome(&noise)),
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        drop(running);
        if let (Some(forget), Some(id)) = (self.forget, &said.kept) {
            forget.run(id, began);
        }
        outcome
    }
}

impl Forget {
    /// Removes the conversation `id` if it is newer than `began`.
    fn run(mut self, id: &str, began: SystemTime) {
        let folder = self.brain.join(id);
        let made = std::fs::symlink_metadata(&folder)
            .and_then(|at| at.created().or_else(|_| at.modified()));
        if made.is_ok_and(|made| made + Duration::from_secs(2) >= began) {
            let until = Instant::now() + CLEANING;
            let _ = capture(self.command.arg(id), LINE, || Instant::now() >= until);
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

fn lines(out: impl Read, send: &mpsc::Sender<Heard>) {
    let mut out = BufReader::new(out);
    let mut starts = true;
    loop {
        let mut line = Vec::new();
        match out.by_ref().take(LINE as u64).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let ends = line.ends_with(b"\n");
        let whole = starts && (ends || line.len() < LINE);
        starts = ends;
        if whole && send.send(Heard::Line(line)).is_err() {
            return;
        }
    }
}

/// What a client said so far.
#[derive(Default)]
struct Said {
    /// Its last message, which should be the answer.
    message: String,
    /// It ended its turn in good order.
    done: bool,
    trouble: String,
    /// The start of an object that spans several lines.
    part: Vec<u8>,
    /// The conversation that Antigravity keeps of this turn.
    kept: Option<String>,
}

impl Said {
    fn line(&mut self, provider: ProviderKind, line: &[u8]) {
        self.part.extend(line);
        // Claude Code prints one object, which may span lines.
        let more = provider == ProviderKind::Claude
            && self.part.trim_ascii_start().starts_with(b"{")
            && self.part.len() < LINE;
        match serde_json::from_slice(&self.part) {
            Ok(frame) => self.frame(provider, &frame),
            Err(_) if more => return,
            Err(_) => {}
        }
        self.part.clear();
    }

    fn frame(&mut self, provider: ProviderKind, frame: &Value) {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match (provider, frame["type"].as_str(), frame["event"].as_str()) {
            (ProviderKind::Claude, Some("result"), _) => {
                self.done = frame["subtype"] == "success" && frame["is_error"] != true;
                self.message = match &frame["structured_output"] {
                    shaped @ Value::Object(_) => shaped.to_string(),
                    _ => text(&frame["result"]),
                };
            }
            (ProviderKind::Codex, Some("item.completed"), _)
                if frame["item"]["type"] == "agent_message" =>
            {
                self.message = text(&frame["item"]["text"]);
            }
            (ProviderKind::Codex, Some("turn.completed"), _) => self.done = true,
            (ProviderKind::Antigravity, _, Some("init")) => {
                let id = frame["conversation_id"].as_str();
                self.kept = id.filter(|id| is_conversation_id(id)).map(str::to_owned);
            }
            (ProviderKind::Antigravity, _, Some("result")) => {
                self.done = frame["result"]["status"] == "SUCCESS";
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
                self.trouble = words.chars().take(400).collect();
            }
        }
    }

    fn outcome(&self, noise: &[u8]) -> Outcome {
        let why = match answer(&self.message) {
            Ok((answer, next_check)) if self.done => {
                return Outcome::Answer(answer, next_check);
            }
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
        let has = |phrases: &[&str]| phrases.iter().any(|phrase| words.contains(phrase));
        if has(&["rate_limit_error", "hit your limit"]) || has(QUOTA_ERROR_PATTERNS) {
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

/// Reads an answer and the time of its next check. Some models put words or a fence around it.
fn answer(message: &str) -> Result<(ManagerAnswer, Secs), String> {
    let (Some(from), Some(to)) = (message.find('{'), message.rfind('}')) else {
        return Err("It gave no answer".into());
    };
    let object = message.get(from..=to).unwrap_or_default();
    let answer: ManagerAnswer = serde_json::from_str(object)
        .map_err(|e| format!("The answer doesn't have the right shape: {e}"))?;
    match parse_rfc3339_to_unix_secs(answer.next_check.trim()) {
        Some(at) => Ok((answer, at)),
        None => Err("next_check isn't a time such as 2026-12-23T09:00:00Z".into()),
    }
}

/// The folder in which a login's client keeps its files.
fn own_folder(login: &AccountRecord, home: &Path) -> PathBuf {
    let own = login.config_dir.as_deref().filter(|dir| !dir.is_empty());
    own.map(PathBuf::from).unwrap_or_else(|| {
        home.join(match login.provider {
            ProviderKind::Claude => ".claude",
            ProviderKind::Codex => ".codex",
            ProviderKind::Antigravity => ".gemini/antigravity-cli",
        })
    })
}

/// The file in which a login's client keeps the conversation `id` that it had in `cwd`.
pub fn transcript(login: &AccountRecord, home: &Path, cwd: &str, id: &str) -> Option<PathBuf> {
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
            let mut others = std::fs::read_dir(projects).ok()?.flatten();
            others.find_map(|at| Some(at.path().join(&name)).filter(|path| path.is_file()))
        }
        ProviderKind::Codex => {
            // An ID begins with the milliseconds at which its conversation did, and the file is
            // in the folder of that day. Which day it was depends on the time zone.
            let began = i64::from_str_radix(&id.replace('-', "")[..12], 16).ok()? / 86_400_000;
            let days = (began - 1..=began + 1).flat_map(|day| {
                let (year, month, day) = civil_from_days(day);
                let folder = own.join(format!("sessions/{year}/{month:02}/{day:02}"));
                std::fs::read_dir(folder).into_iter().flatten().flatten()
            });
            let end = format!("-{id}.jsonl");
            let its = days.filter(|at| at.file_name().to_string_lossy().ends_with(&end));
            let newest = its.max_by_key(|at| at.metadata().and_then(|meta| meta.modified()).ok());
            newest.map(|at| at.path())
        }
        ProviderKind::Antigravity => {
            let logs = format!("brain/{id}/.system_generated/logs/transcript.jsonl");
            Some(own.join(logs)).filter(|path| path.is_file())
        }
    }
}

#[cfg(test)]
#[path = "manager_turn_tests.rs"]
mod tests;

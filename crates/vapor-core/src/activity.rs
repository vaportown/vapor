//! The live activity line: what a session's row shows while a turn is working.
//!
//! The line is a headline (the newest thinking text, else the newest response, shortened)
//! and up to three tool groups, each a verb and an object ("Read main.rs", "Ran cargo
//! test", "Edited 3 files +12 −4"). It is computed by rule from the turn's recent steps,
//! with no model, no clock, and no store: the caller passes the time.
//!
//! The line is shown in the menu bar, on a phone, and in synced frames, so everything in
//! it is reduced before it is cut to length: commands show their program and a plain
//! subcommand only, URLs their host only, paths their file name only, and any span shaped
//! like a secret shows as `•••`. Tool input bodies and outputs are never read; the only
//! result fields used are line counts, exit codes, and plan step counts.

use serde::{Deserialize, Serialize};

use crate::approval::{KEY_PREFIXES, redact_secrets};

/// The builder revision. Raise it whenever the same steps would yield a different line.
pub const BUILDER: u32 = 1;

/// The longest headline, in characters (Unicode scalar values), after redaction.
pub const HEADLINE_LIMIT: usize = 140;
/// The longest phrase of one tool group, in characters.
pub const PHRASE_LIMIT: usize = 48;
/// The longest run of tool groups with their "+{n} more", in characters, as
/// [`ActivityLine::tools_text`] joins them.
pub const TOOLS_LIMIT: usize = 96;
/// The longest command display inside a phrase, in characters.
pub const COMMAND_LIMIT: usize = 32;
/// The longest file name inside a phrase; longer ones are cut in the middle.
pub const FILE_NAME_LIMIT: usize = 32;
/// The longest other object inside a phrase (a query, a host, a label, a recipient).
pub const OBJECT_LIMIT: usize = 32;
/// The longest MCP server name or MCP tool name inside a phrase.
pub const MCP_NAME_LIMIT: usize = 24;
/// The most tool groups a line shows.
pub const GROUPS_SHOWN: usize = 3;
/// A thinking headline changes at most this often, so it does not flicker.
pub const THINKING_HOLD_MS: i64 = 3_500;
/// A call running longer than this shows its elapsed time.
pub const SLOW_CALL_MS: i64 = 30_000;
/// What a redacted span shows as.
pub const REDACTED: &str = "•••";
/// What [`ActivityLine::tools_text`] puts between groups.
pub const GROUP_SEPARATOR: &str = " · ";

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// The client whose native tool names a step carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    ClaudeCode,
    Codex,
    Antigravity,
    Other,
}

/// A tool call's normalized kind, as the trail names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Search,
    Edit,
    Delete,
    Move,
    Execute,
    Fetch,
    Agent,
    Message,
    Question,
    Plan,
    Schedule,
    Think,
    Other,
}

impl ToolKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Delete => "delete",
            Self::Move => "move",
            Self::Execute => "execute",
            Self::Fetch => "fetch",
            Self::Agent => "agent",
            Self::Message => "message",
            Self::Question => "question",
            Self::Plan => "plan",
            Self::Schedule => "schedule",
            Self::Think => "think",
            Self::Other => "other",
        }
    }
}

/// Where a tool call stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum CallStatus {
    Running,
    Done,
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit: Option<i32>,
    },
    Declined,
    Interrupted,
}

/// Steps of a plan: how many are done out of how many.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSteps {
    pub done: u32,
    pub total: u32,
}

/// Lines an edit added and removed, from its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineCounts {
    pub added: u32,
    pub removed: u32,
}

/// The few inputs of a call a phrase may draw on. Each is raw: the builder reduces it
/// (a path to its file name, a URL to its host, a command to its program) before use.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolArgs {
    /// The file a read, edit, delete, or move works on (the source of a move).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A search pattern or query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// A command line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// A short label the client wrote for people, such as Claude Code's `Bash`
    /// `description` or Antigravity's `toolSummary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The URL a fetch opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// An agent's description, else its role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Who a message goes to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    /// A plan's step counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanSteps>,
    /// When a scheduled wake-up fires, as the caller formats a time of day ("14:30").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<String>,
    /// An edit's line counts, once its result has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<LineCounts>,
}

/// One tool call of the open turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The client's native tool name, such as `Bash`, `read_file`, or
    /// `mcp__github__create_issue`.
    pub name: String,
    /// The trail's normalized kind, when the reader gave one. Without it the kind comes
    /// from [`TOOL_NAMES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    /// The MCP server, when the reader separated it from the tool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    pub status: CallStatus,
    pub started_ms: i64,
    #[serde(default)]
    pub args: ToolArgs,
}

/// One step of the open turn, oldest first.
// Steps are built, read once, and dropped; boxing the tool call would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "step")]
pub enum Step {
    /// Reasoning. `text` is `None` when the client sealed it or wrote none.
    Reasoning {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        at_ms: i64,
    },
    /// Text the model wrote to the person between tool calls.
    Message {
        text: String,
        at_ms: i64,
    },
    Tool(ToolCall),
}

/// Everything the line is built from.
#[derive(Debug, Clone, Copy)]
pub struct ActivityInput<'a> {
    pub client: Client,
    /// The open turn's steps, oldest first.
    pub steps: &'a [Step],
    /// Lanes (child agents) running now.
    pub lanes_running: u32,
    /// The caller's clock, for elapsed times.
    pub now_ms: i64,
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadlineKind {
    Thinking,
    Response,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Headline {
    pub kind: HeadlineKind,
    /// Unformatted, redacted, at most [`HEADLINE_LIMIT`] characters.
    pub text: String,
    /// When the step it came from was written.
    pub at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolGroup {
    /// The tool kind, or `mcp`, or `explore` for reads and searches back to back.
    pub kind: String,
    /// The phrase, unformatted, at most [`PHRASE_LIMIT`] characters.
    pub text: String,
    /// The number the phrase counts: distinct files for reads, edits, deletes, and moves,
    /// calls otherwise.
    pub count: u32,
    pub running: u32,
    pub failed: u32,
    /// The MCP server of an `mcp` group, reduced like the phrase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// The rule-built part of the activity line. The turn's activity, phase, pause, start,
/// and wake-up come from the turn state and join it where the line is served.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityLine {
    /// Rises by one each time the line's content changes; see [`revise`].
    pub rev: u64,
    pub builder: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline: Option<Headline>,
    /// Newest last, at most [`GROUPS_SHOWN`].
    pub groups: Vec<ToolGroup>,
    /// Groups not shown.
    pub more: u32,
    pub lanes_running: u32,
}

impl ActivityLine {
    /// The tool groups as one run of text, with "+{n} more" at the end. Never longer than
    /// [`TOOLS_LIMIT`] characters.
    #[must_use]
    pub fn tools_text(&self) -> String {
        let mut parts: Vec<String> = self.groups.iter().map(|g| g.text.clone()).collect();
        if self.more > 0 {
            parts.push(format!("+{} more", self.more));
        }
        parts.join(GROUP_SEPARATOR)
    }

    fn same_content(&self, other: &Self) -> bool {
        self.builder == other.builder
            && self.groups == other.groups
            && self.more == other.more
            && self.lanes_running == other.lanes_running
            && match (&self.headline, &other.headline) {
                (None, None) => true,
                (Some(a), Some(b)) => a.kind == b.kind && a.text == b.text,
                _ => false,
            }
    }
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// Native tool names, per client, and the kind each one has. A name not listed here shows
/// as itself ("Used {name}"), and a name of the form `mcp__{server}__{tool}` as an MCP call.
pub const TOOL_NAMES: &[(Client, &str, ToolKind)] = &[
    (Client::ClaudeCode, "Read", ToolKind::Read),
    (Client::ClaudeCode, "Write", ToolKind::Edit),
    (Client::ClaudeCode, "Edit", ToolKind::Edit),
    (Client::ClaudeCode, "MultiEdit", ToolKind::Edit),
    (Client::ClaudeCode, "NotebookEdit", ToolKind::Edit),
    (Client::ClaudeCode, "Glob", ToolKind::Search),
    (Client::ClaudeCode, "Grep", ToolKind::Search),
    (Client::ClaudeCode, "LS", ToolKind::Search),
    (Client::ClaudeCode, "WebSearch", ToolKind::Search),
    (Client::ClaudeCode, "ToolSearch", ToolKind::Search),
    (Client::ClaudeCode, "Bash", ToolKind::Execute),
    (Client::ClaudeCode, "BashOutput", ToolKind::Execute),
    (Client::ClaudeCode, "KillShell", ToolKind::Execute),
    (Client::ClaudeCode, "Monitor", ToolKind::Execute),
    (Client::ClaudeCode, "TaskStop", ToolKind::Execute),
    (Client::ClaudeCode, "WebFetch", ToolKind::Fetch),
    (Client::ClaudeCode, "Agent", ToolKind::Agent),
    (Client::ClaudeCode, "Task", ToolKind::Agent),
    (Client::ClaudeCode, "ListAgents", ToolKind::Agent),
    (Client::ClaudeCode, "Workflow", ToolKind::Agent),
    (Client::ClaudeCode, "SendMessage", ToolKind::Message),
    (Client::ClaudeCode, "AskUserQuestion", ToolKind::Question),
    (Client::ClaudeCode, "TodoWrite", ToolKind::Plan),
    (Client::ClaudeCode, "ExitPlanMode", ToolKind::Plan),
    (Client::ClaudeCode, "ScheduleWakeup", ToolKind::Schedule),
    (Client::ClaudeCode, "CronCreate", ToolKind::Schedule),
    (Client::Codex, "exec", ToolKind::Execute),
    (Client::Codex, "exec_command", ToolKind::Execute),
    (Client::Codex, "shell", ToolKind::Execute),
    (Client::Codex, "local_shell", ToolKind::Execute),
    (Client::Codex, "apply_patch", ToolKind::Edit),
    (Client::Codex, "read_file", ToolKind::Read),
    (Client::Codex, "view_image", ToolKind::Read),
    (Client::Codex, "list_dir", ToolKind::Search),
    (Client::Codex, "grep_files", ToolKind::Search),
    (Client::Codex, "web_search", ToolKind::Search),
    (Client::Codex, "update_plan", ToolKind::Plan),
    (Client::Codex, "collaboration.spawn_agent", ToolKind::Agent),
    (Client::Codex, "collaboration.wait_agent", ToolKind::Agent),
    (Client::Codex, "collaboration.list_agents", ToolKind::Agent),
    (
        Client::Codex,
        "collaboration.interrupt_agent",
        ToolKind::Agent,
    ),
    (
        Client::Codex,
        "collaboration.send_message",
        ToolKind::Message,
    ),
    (
        Client::Codex,
        "collaboration.followup_task",
        ToolKind::Message,
    ),
    (
        Client::Codex,
        "send_message_to_user_async",
        ToolKind::Message,
    ),
    (
        Client::Codex,
        "request_user_input_async",
        ToolKind::Question,
    ),
    (Client::Antigravity, "run_command", ToolKind::Execute),
    (Client::Antigravity, "manage_task", ToolKind::Execute),
    (Client::Antigravity, "read_file", ToolKind::Read),
    (Client::Antigravity, "edit_file", ToolKind::Edit),
    (Client::Antigravity, "write_file", ToolKind::Edit),
    (Client::Antigravity, "search_web", ToolKind::Search),
    (Client::Antigravity, "update_steps", ToolKind::Plan),
    (Client::Antigravity, "send_message", ToolKind::Message),
    (Client::Antigravity, "invoke_subagent", ToolKind::Agent),
    (Client::Antigravity, "manage_subagents", ToolKind::Agent),
    (Client::Antigravity, "schedule", ToolKind::Schedule),
    (Client::Antigravity, "ask_question", ToolKind::Question),
];

/// The phrases of one kind. `{o}` is the object and `{n}` the count.
#[derive(Debug, Clone, Copy)]
pub struct Phrases {
    pub kind: ToolKind,
    pub running: &'static str,
    pub done: &'static str,
    /// When the call has no usable object.
    pub running_bare: &'static str,
    pub done_bare: &'static str,
    /// When the group counts two or more.
    pub running_many: &'static str,
    pub done_many: &'static str,
}

const fn p(
    kind: ToolKind,
    running: &'static str,
    done: &'static str,
    running_bare: &'static str,
    done_bare: &'static str,
    running_many: &'static str,
    done_many: &'static str,
) -> Phrases {
    Phrases {
        kind,
        running,
        done,
        running_bare,
        done_bare,
        running_many,
        done_many,
    }
}

/// The phrase table. MCP calls and unknown tools use `Other`, with `{o}` the server and
/// tool name, or the native name.
pub const PHRASES: &[Phrases] = &[
    p(
        ToolKind::Read,
        "Reading {o}",
        "Read {o}",
        "Reading a file",
        "Read a file",
        "Reading {n} files",
        "Read {n} files",
    ),
    p(
        ToolKind::Search,
        "Searching for {o}",
        "Searched for {o}",
        "Searching",
        "Searched",
        "Running {n} searches",
        "Searched {n} times",
    ),
    p(
        ToolKind::Edit,
        "Editing {o}",
        "Edited {o}",
        "Editing a file",
        "Edited a file",
        "Editing {n} files",
        "Edited {n} files",
    ),
    p(
        ToolKind::Delete,
        "Deleting {o}",
        "Deleted {o}",
        "Deleting a file",
        "Deleted a file",
        "Deleting {n} files",
        "Deleted {n} files",
    ),
    p(
        ToolKind::Move,
        "Moving {o}",
        "Moved {o}",
        "Moving a file",
        "Moved a file",
        "Moving {n} files",
        "Moved {n} files",
    ),
    p(
        ToolKind::Execute,
        "Running {o}",
        "Ran {o}",
        "Running a command",
        "Ran a command",
        "Running {n} commands",
        "Ran {n} commands",
    ),
    p(
        ToolKind::Fetch,
        "Fetching {o}",
        "Fetched {o}",
        "Fetching a page",
        "Fetched a page",
        "Fetching {n} pages",
        "Fetched {n} pages",
    ),
    p(
        ToolKind::Agent,
        "Starting an agent: {o}",
        "Agent finished: {o}",
        "Starting an agent",
        "Agent finished",
        "Running {n} agents",
        "{n} agents",
    ),
    p(
        ToolKind::Message,
        "Messaging {o}",
        "Messaged {o}",
        "Sending a message",
        "Sent a message",
        "Sending {n} messages",
        "Sent {n} messages",
    ),
    p(
        ToolKind::Question,
        "Asking you",
        "Asked you",
        "Asking you",
        "Asked you",
        "Asking you",
        "Asked you {n} times",
    ),
    p(
        ToolKind::Plan,
        "Updating the plan",
        "Updated the plan {o}",
        "Updating the plan",
        "Updated the plan",
        "Updating the plan",
        "Updated the plan {o}",
    ),
    p(
        ToolKind::Schedule,
        "Scheduling a wake-up",
        "Scheduled a wake-up for {o}",
        "Scheduling a wake-up",
        "Scheduled a wake-up",
        "Scheduling {n} wake-ups",
        "Scheduled {n} wake-ups",
    ),
    p(
        ToolKind::Think,
        "Thinking",
        "Thought",
        "Thinking",
        "Thought",
        "Thinking",
        "Thought",
    ),
    p(
        ToolKind::Other,
        "Using {o}",
        "Used {o}",
        "Using a tool",
        "Used a tool",
        "Using {o} {n} times",
        "Used {o} {n} times",
    ),
];

/// Programs whose first argument is data (a path, a host, text to print), never a
/// subcommand, so a command display shows the program alone.
const DATA_PROGRAMS: &[&str] = &[
    ".",
    "[",
    "ag",
    "awk",
    "base64",
    "bat",
    "cat",
    "cd",
    "chmod",
    "chown",
    "cp",
    "curl",
    "dig",
    "diff",
    "echo",
    "export",
    "fd",
    "file",
    "find",
    "grep",
    "head",
    "http",
    "kill",
    "killall",
    "less",
    "ln",
    "ls",
    "man",
    "mkdir",
    "more",
    "mv",
    "node",
    "nslookup",
    "op",
    "open",
    "openssl",
    "osascript",
    "pbcopy",
    "perl",
    "php",
    "ping",
    "pkill",
    "printf",
    "pushd",
    "python",
    "python3",
    "read",
    "rg",
    "rm",
    "rmdir",
    "rsync",
    "ruby",
    "say",
    "scp",
    "security",
    "sed",
    "sleep",
    "sort",
    "source",
    "ssh",
    "stat",
    "tail",
    "tee",
    "test",
    "touch",
    "uniq",
    "wc",
    "wget",
    "which",
    "xargs",
];

/// Names before `=` or `:` whose value is a credential.
const SECRET_NAMES: &[&str] = &[
    "pass",
    "pwd",
    "secret",
    "token",
    "key",
    "auth",
    "cookie",
    "credential",
    "session",
    "signature",
    "private",
];

/// Key prefixes beyond the approval module's.
const MORE_KEY_PREFIXES: &[&str] = &[
    "eyJ", "sk_test_", "rk_test_", "whsec_", "ASIA", "ya29.", "hf_", "xoxa-", "xapp-", "ghu_",
    "ghr_", "pypi-",
];

// ---------------------------------------------------------------------------
// The builder
// ---------------------------------------------------------------------------

/// The activity line for the open turn's steps. Its `rev` is zero; pass it through
/// [`revise`] with the line shown before to number it and to hold a thinking headline.
#[must_use]
pub fn build(input: &ActivityInput<'_>) -> ActivityLine {
    let headline = headline(input.steps, input.now_ms);
    let since = input
        .steps
        .iter()
        .rposition(|s| matches!(s, Step::Message { .. }))
        .map_or(0, |i| i + 1);
    let items: Vec<Item> = input.steps[since..]
        .iter()
        .filter_map(|s| match s {
            Step::Tool(call) => Some(item(input.client, call)),
            _ => None,
        })
        .collect();
    let mut groups: Vec<ToolGroup> = group(&items)
        .iter()
        .map(|g| render_group(g, input.now_ms))
        .collect();
    if input.lanes_running > 0 {
        let n = input.lanes_running;
        groups.push(ToolGroup {
            kind: ToolKind::Agent.as_str().into(),
            text: if n == 1 {
                "1 agent working".into()
            } else {
                format!("{n} agents working")
            },
            count: n,
            running: n,
            failed: 0,
            server: None,
        });
    }
    let mut more = groups.len().saturating_sub(GROUPS_SHOWN);
    groups.drain(..more);
    let mut line = ActivityLine {
        rev: 0,
        builder: BUILDER,
        headline,
        groups,
        more: 0,
        lanes_running: input.lanes_running,
    };
    loop {
        line.more = u32::try_from(more).unwrap_or(u32::MAX);
        if line.groups.len() <= 1 || chars(&line.tools_text()) <= TOOLS_LIMIT {
            break;
        }
        line.groups.remove(0);
        more += 1;
    }
    line
}

/// `next` numbered after `prev`: the same `rev` when nothing shown changed, one more when
/// something did. A thinking headline that changes within [`THINKING_HOLD_MS`] of the
/// one shown keeps the one shown.
#[must_use]
pub fn revise(prev: Option<&ActivityLine>, mut next: ActivityLine) -> ActivityLine {
    let Some(prev) = prev else {
        next.rev = 1;
        return next;
    };
    if let (Some(old), Some(new)) = (&prev.headline, &next.headline)
        && old.kind == HeadlineKind::Thinking
        && new.kind == HeadlineKind::Thinking
        && new.at_ms != old.at_ms
        && new.at_ms.saturating_sub(old.at_ms) < THINKING_HOLD_MS
    {
        next.headline = Some(old.clone());
    }
    next.rev = if prev.same_content(&next) {
        prev.rev
    } else {
        prev.rev.saturating_add(1)
    };
    next
}

// ---------------------------------------------------------------------------
// Headline
// ---------------------------------------------------------------------------

fn headline(steps: &[Step], now_ms: i64) -> Option<Headline> {
    let i = steps
        .iter()
        .rposition(|s| matches!(s, Step::Reasoning { .. } | Step::Message { .. }))?;
    match &steps[i] {
        Step::Message { text, at_ms } => {
            let text = shorten_message(text);
            (!text.is_empty()).then_some(Headline {
                kind: HeadlineKind::Response,
                text,
                at_ms: *at_ms,
            })
        }
        Step::Reasoning { text, at_ms } => {
            if let Some(text) = text.as_deref().and_then(thinking_text) {
                return Some(Headline {
                    kind: HeadlineKind::Thinking,
                    text,
                    at_ms: *at_ms,
                });
            }
            let previous = steps[..i].iter().rev().find_map(|s| match s {
                Step::Message { text, at_ms } => {
                    let text = shorten_message(text);
                    (!text.is_empty()).then_some((text, *at_ms))
                }
                _ => None,
            });
            let (text, at) = match previous {
                Some(found) => found,
                None => {
                    let ms = now_ms.saturating_sub(*at_ms);
                    let text = if ms >= 1_000 {
                        format!("Thinking ({})", elapsed(ms))
                    } else {
                        "Thinking".to_string()
                    };
                    (text, *at_ms)
                }
            };
            Some(Headline {
                kind: HeadlineKind::Thinking,
                text,
                at_ms: at,
            })
        }
        Step::Tool(_) => None,
    }
}

/// The headline of a reasoning text: its newest complete `**heading**` line without the
/// markers, else the first sentence of its newest paragraph. A heading whose closing
/// `**` has not arrived is skipped.
#[must_use]
pub fn thinking_text(text: &str) -> Option<String> {
    let heading = text.lines().rev().find_map(|line| {
        let t = line.trim();
        let inner = t.strip_prefix("**")?.strip_suffix("**")?;
        (!inner.is_empty() && !inner.contains("**")).then_some(inner)
    });
    let chosen = match heading {
        Some(h) => clean(&plain_markdown(h)),
        None => {
            let paragraph = paragraphs(text)
                .into_iter()
                .rev()
                .find(|p| !(p.trim_start().starts_with("**") && !closed_heading(p)))?;
            clean(&first_sentence(&plain_markdown(&paragraph)))
        }
    };
    let cut = cut_words(&chosen, HEADLINE_LIMIT);
    (!cut.is_empty()).then_some(cut)
}

/// A message shortened for the line: the plain text of its first paragraph, reduced and
/// redacted, then cut at the last sentence end within [`HEADLINE_LIMIT`] characters, else
/// at a word with an ellipsis.
#[must_use]
pub fn shorten_message(text: &str) -> String {
    let Some(first) = paragraphs(text).into_iter().next() else {
        return String::new();
    };
    let text = clean(&plain_markdown(&first));
    if chars(&text) <= HEADLINE_LIMIT {
        return text;
    }
    let head: String = text.chars().take(HEADLINE_LIMIT).collect();
    let mut end = None;
    for (i, c) in head.char_indices() {
        if matches!(c, '.' | '!' | '?') {
            let after = &head[i + c.len_utf8()..];
            if after.is_empty() || after.starts_with(' ') {
                end = Some(i + c.len_utf8());
            }
        }
    }
    match end {
        Some(end) if end > 0 => head[..end].to_string(),
        _ => cut_words(&text, HEADLINE_LIMIT),
    }
}

fn closed_heading(p: &str) -> bool {
    let t = p.trim();
    t.len() > 4 && t.starts_with("**") && t[2..].contains("**")
}

/// Paragraphs: runs of non-blank lines, without code fence lines.
fn paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("```") || t.starts_with("~~~") {
            continue;
        }
        if t.is_empty() {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        } else {
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(line);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn first_sentence(text: &str) -> String {
    for (i, c) in text.char_indices() {
        if matches!(c, '.' | '!' | '?') {
            let rest = &text[i + c.len_utf8()..];
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                return text[..i + c.len_utf8()].to_string();
            }
        }
    }
    text.to_string()
}

/// Markdown markers removed: headings, quotes, list bullets, emphasis, code spans, and
/// link targets (a link keeps its text).
fn plain_markdown(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut t = line.trim();
        t = t.trim_start_matches('#').trim_start();
        while let Some(rest) = t.strip_prefix('>') {
            t = rest.trim_start();
        }
        for bullet in ["- ", "* ", "+ "] {
            if let Some(rest) = t.strip_prefix(bullet) {
                t = rest;
            }
        }
        let digits = t.chars().take_while(char::is_ascii_digit).count();
        if digits > 0
            && let Some(rest) = t[digits..].strip_prefix(". ")
        {
            t = rest;
        }
        lines.push(t);
    }
    let joined = lines.join(" ");
    let mut out = String::with_capacity(joined.len());
    let mut rest = joined.as_str();
    while let Some(c) = rest.chars().next() {
        if c == '!' && rest[1..].starts_with('[') {
            rest = &rest[1..];
            continue;
        }
        if c == '['
            && let Some(close) = rest.find("](")
            && let Some(end) = rest[close..].find(')')
        {
            out.push_str(&rest[1..close]);
            rest = &rest[close + end + 1..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    for marker in ["**", "__", "~~", "`"] {
        out = out.replace(marker, "");
    }
    out
}

// ---------------------------------------------------------------------------
// Tool groups
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Class {
    Kind(ToolKind),
    Mcp { server: String, tool: String },
    Unknown(String),
}

#[derive(Debug, Clone)]
struct Item {
    class: Class,
    /// What makes two calls the same object (a file's full path); `None` counts each call.
    key: Option<String>,
    object: Option<Object>,
    status: CallStatus,
    started_ms: i64,
    lines: Option<LineCounts>,
}

#[derive(Debug, Clone)]
enum Object {
    /// Cut in the middle.
    File(String),
    /// Cut at the end.
    Text(String),
    /// A label the client wrote for people, shown as the whole phrase.
    Label(String),
}

/// The kind a native tool name has for a client, from [`TOOL_NAMES`].
#[must_use]
pub fn kind_of(client: Client, name: &str) -> Option<ToolKind> {
    TOOL_NAMES
        .iter()
        .find(|(c, n, _)| *c == client && *n == name)
        .map(|(_, _, k)| *k)
}

/// `mcp__{server}__{tool}` split into its server and tool.
fn split_mcp_name(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("mcp__")?;
    Some(rest.split_once("__").unwrap_or((rest, "")))
}

fn class_of(client: Client, call: &ToolCall) -> Class {
    match call.kind {
        Some(kind) if kind != ToolKind::Other => return Class::Kind(kind),
        _ => {}
    }
    if let Some(server) = call.server.as_deref() {
        let tool = split_mcp_name(&call.name).map_or(call.name.as_str(), |(_, t)| t);
        return Class::Mcp {
            server: tool_name(server, MCP_NAME_LIMIT),
            tool: tool_name(tool, MCP_NAME_LIMIT),
        };
    }
    if let Some((server, tool)) = split_mcp_name(&call.name) {
        return Class::Mcp {
            server: tool_name(server, MCP_NAME_LIMIT),
            tool: tool_name(tool, MCP_NAME_LIMIT),
        };
    }
    match (call.kind, kind_of(client, &call.name)) {
        (None, Some(kind)) => Class::Kind(kind),
        _ => Class::Unknown(tool_name(&call.name, OBJECT_LIMIT)),
    }
}

fn item(client: Client, call: &ToolCall) -> Item {
    let class = class_of(client, call);
    let args = &call.args;
    let text = |s: &Option<String>, limit: usize| {
        s.as_deref()
            .map(|s| cut_end(&clean(s), limit))
            .filter(|s| !s.is_empty())
            .map(Object::Text)
    };
    let (key, object) = match &class {
        Class::Kind(ToolKind::Read | ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => {
            let name = args.path.as_deref().and_then(file_name);
            (
                args.path.clone(),
                name.map(|n| Object::File(cut_middle(&redact(&n), FILE_NAME_LIMIT))),
            )
        }
        Class::Kind(ToolKind::Search) => (None, text(&args.query, OBJECT_LIMIT)),
        Class::Kind(ToolKind::Execute) => (
            None,
            match label_display(args.label.as_deref()) {
                Some(label) => Some(Object::Label(label)),
                None => command_display(args.command.as_deref(), None).map(Object::Text),
            },
        ),
        Class::Kind(ToolKind::Fetch) => (
            None,
            args.url
                .as_deref()
                .and_then(host_of)
                .map(|h| Object::Text(cut_end(&redact(&h), OBJECT_LIMIT))),
        ),
        Class::Kind(ToolKind::Agent) => (None, text(&args.agent, OBJECT_LIMIT)),
        Class::Kind(ToolKind::Message) => (None, text(&args.recipient, OBJECT_LIMIT)),
        Class::Kind(ToolKind::Plan) => (
            None,
            args.plan
                .map(|p| Object::Text(format!("({}/{})", p.done, p.total))),
        ),
        Class::Kind(ToolKind::Schedule) => (None, text(&args.wake_at, 16)),
        Class::Kind(ToolKind::Question | ToolKind::Think | ToolKind::Other) => (None, None),
        Class::Mcp { server, tool } => (
            None,
            match (server.is_empty(), tool.is_empty()) {
                (true, true) => None,
                (false, true) => Some(Object::Text(server.clone())),
                (true, false) => Some(Object::Text(tool.clone())),
                (false, false) => Some(Object::Text(format!("{server}: {tool}"))),
            },
        ),
        Class::Unknown(name) => (None, (!name.is_empty()).then(|| Object::Text(name.clone()))),
    };
    Item {
        class,
        key,
        object,
        status: call.status,
        started_ms: call.started_ms,
        lines: args.lines,
    }
}

fn is_explore(class: &Class) -> bool {
    matches!(class, Class::Kind(ToolKind::Read | ToolKind::Search))
}

/// Calls of one kind, MCP calls to one server, or calls of one unknown tool.
fn same_group(a: &Class, b: &Class) -> bool {
    match (a, b) {
        (Class::Mcp { server: x, .. }, Class::Mcp { server: y, .. }) => x == y,
        _ => a == b,
    }
}

/// Consecutive calls of one class, with reads and searches back to back as one group. A
/// failed call ends its group.
fn group(items: &[Item]) -> Vec<Vec<Item>> {
    let mut groups: Vec<Vec<Item>> = Vec::new();
    let mut open = false;
    for it in items {
        let joins = open
            && groups.last().is_some_and(|g| {
                let last = &g[g.len() - 1].class;
                same_group(last, &it.class) || (is_explore(last) && is_explore(&it.class))
            });
        if joins {
            if let Some(g) = groups.last_mut() {
                g.push(it.clone());
            }
        } else {
            groups.push(vec![it.clone()]);
        }
        open = !matches!(it.status, CallStatus::Failed { .. });
    }
    groups
}

/// The distinct objects a group counts.
fn distinct(items: &[&Item]) -> u32 {
    let mut keys: Vec<&str> = Vec::new();
    let mut unkeyed = 0u32;
    for it in items {
        match it.key.as_deref() {
            Some(k) if !keys.contains(&k) => keys.push(k),
            Some(_) => {}
            None => unkeyed = unkeyed.saturating_add(1),
        }
    }
    u32::try_from(keys.len())
        .unwrap_or(u32::MAX)
        .saturating_add(unkeyed)
}

fn count_where(items: &[Item], f: impl Fn(&Item) -> bool) -> u32 {
    u32::try_from(items.iter().filter(|i| f(i)).count()).unwrap_or(u32::MAX)
}

fn render_group(items: &[Item], now_ms: i64) -> ToolGroup {
    let running = count_where(items, |i| i.status == CallStatus::Running);
    let failed = count_where(items, |i| matches!(i.status, CallStatus::Failed { .. }));
    let declined = count_where(items, |i| i.status == CallStatus::Declined);
    let stopped = count_where(items, |i| i.status == CallStatus::Interrupted);
    let mut tail = String::new();
    let last = &items[items.len() - 1];
    let reads: Vec<&Item> = items
        .iter()
        .filter(|i| i.class == Class::Kind(ToolKind::Read))
        .collect();
    let searches = count_where(items, |i| i.class == Class::Kind(ToolKind::Search));
    let explore = !reads.is_empty() && searches > 0;
    let class = &items[0].class;
    let file_kind = matches!(
        class,
        Class::Kind(ToolKind::Read | ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
    );
    let all: Vec<&Item> = items.iter().collect();
    let count = if explore {
        distinct(&reads).saturating_add(searches)
    } else if file_kind {
        distinct(&all)
    } else {
        u32::try_from(items.len()).unwrap_or(u32::MAX)
    };
    let one = count == 1;

    if *class == Class::Kind(ToolKind::Edit) && running == 0 {
        let counted: Vec<LineCounts> = items.iter().filter_map(|i| i.lines).collect();
        if !counted.is_empty() {
            let added: u32 = counted.iter().fold(0, |a, c| a.saturating_add(c.added));
            let removed: u32 = counted.iter().fold(0, |a, c| a.saturating_add(c.removed));
            tail.push_str(&format!(" +{added} \u{2212}{removed}"));
        }
    }
    if one {
        match last.status {
            CallStatus::Failed { exit: Some(code) } if *class == Class::Kind(ToolKind::Execute) => {
                tail.push_str(&format!(" (failed, exit {code})"));
            }
            CallStatus::Failed { .. } => tail.push_str(" (failed)"),
            CallStatus::Declined => tail.push_str(" (declined)"),
            CallStatus::Interrupted => tail.push_str(" (stopped)"),
            CallStatus::Running | CallStatus::Done => {}
        }
    } else {
        let mut words = Vec::new();
        for (n, word) in [
            (failed, "failed"),
            (declined, "declined"),
            (stopped, "stopped"),
        ] {
            if n > 0 {
                words.push(format!("{n} {word}"));
            }
        }
        if !words.is_empty() {
            tail.push_str(&format!(" ({})", words.join(", ")));
        }
    }
    if let Some(oldest) = items
        .iter()
        .filter(|i| i.status == CallStatus::Running)
        .map(|i| i.started_ms)
        .min()
    {
        let ms = now_ms.saturating_sub(oldest);
        if ms > SLOW_CALL_MS {
            tail.push_str(&format!(" ({})", elapsed(ms)));
        }
    }

    let (kind, server, text) = if explore {
        let r = distinct(&reads);
        let verb = if running > 0 { "Exploring" } else { "Explored" };
        let reads = if r == 1 {
            "read 1 file".to_string()
        } else {
            format!("read {r} files")
        };
        let searched = if searches == 1 {
            "searched once".to_string()
        } else {
            format!("searched {searches} times")
        };
        (
            "explore".to_string(),
            None,
            cut_end(&format!("{verb}: {reads}, {searched}{tail}"), PHRASE_LIMIT),
        )
    } else {
        let (kind_name, phrases_kind, server, object) = match class {
            Class::Kind(k) => (
                k.as_str().to_string(),
                *k,
                None,
                if one || matches!(k, ToolKind::Plan) {
                    last.object.clone()
                } else {
                    None
                },
            ),
            Class::Mcp { server, .. } => (
                "mcp".to_string(),
                ToolKind::Other,
                Some(server.clone()),
                if one || server.is_empty() {
                    last.object.clone()
                } else {
                    Some(Object::Text(server.clone()))
                },
            ),
            Class::Unknown(name) => (
                ToolKind::Other.as_str().to_string(),
                ToolKind::Other,
                None,
                (!name.is_empty()).then(|| Object::Text(name.clone())),
            ),
        };
        let phrases = phrases_for(phrases_kind);
        let template = match (running > 0, one, object.is_some()) {
            (true, true, true) => phrases.running,
            (true, true, false) => phrases.running_bare,
            (false, true, true) => phrases.done,
            (false, true, false) => phrases.done_bare,
            (true, false, _) => phrases.running_many,
            (false, false, _) => phrases.done_many,
        };
        let template = if one && matches!(object, Some(Object::Label(_))) {
            "{o}"
        } else if template.contains("{o}") && object.is_none() {
            if running > 0 {
                phrases.running_bare
            } else {
                phrases.done_bare
            }
        } else {
            template
        };
        (kind_name, server, compose(template, object, count, &tail))
    };
    ToolGroup {
        kind,
        text,
        count,
        running,
        failed,
        server,
    }
}

fn phrases_for(kind: ToolKind) -> &'static Phrases {
    PHRASES
        .iter()
        .find(|p| p.kind == kind)
        .unwrap_or(&PHRASES[PHRASES.len() - 1])
}

/// A template filled in and cut to [`PHRASE_LIMIT`]: the object gives way first, then
/// the phrase.
fn compose(template: &str, object: Option<Object>, n: u32, tail: &str) -> String {
    let filled = template.replace("{n}", &n.to_string());
    let text = match (filled.split_once("{o}"), object) {
        (Some((pre, post)), Some(object)) => {
            let fixed = chars(pre) + chars(post) + chars(tail);
            let budget = PHRASE_LIMIT.saturating_sub(fixed);
            let object = match object {
                Object::File(s) => cut_middle(&s, budget),
                Object::Text(s) | Object::Label(s) => cut_end(&s, budget),
            };
            format!("{pre}{object}{post}{tail}")
        }
        (Some((pre, post)), None) => format!("{}{post}{tail}", pre.trim_end()),
        (None, _) => format!("{filled}{tail}"),
    };
    cut_end(text.trim_end(), PHRASE_LIMIT)
}

fn elapsed(ms: i64) -> String {
    let s = ms.max(0) / 1_000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3_600 {
        format!("{}m", s / 60)
    } else {
        format!("{}h {}m", s / 3_600, (s % 3_600) / 60)
    }
}

// ---------------------------------------------------------------------------
// Command display
// ---------------------------------------------------------------------------

/// What a command shows as: the client's label for people when it gave one, else the
/// program's base name and its first argument when that argument is a plain word, with
/// "+{n}" for further pipeline stages. Never an argument value, a flag, a path, or an
/// environment assignment. At most [`COMMAND_LIMIT`] characters.
#[must_use]
pub fn command_display(command: Option<&str>, label: Option<&str>) -> Option<String> {
    if let Some(label) = label_display(label) {
        return Some(label);
    }
    let line = command?.lines().find(|l| !l.trim().is_empty())?;
    let (program, sub, extra) = parse_command(&redact(line), 0)?;
    let mut shown = program;
    if let Some(sub) = sub {
        shown.push(' ');
        shown.push_str(&sub);
    }
    if extra > 0 {
        shown.push_str(&format!(" +{extra}"));
    }
    let shown = cut_end(&redact(&shown), COMMAND_LIMIT);
    (!shown.is_empty()).then_some(shown)
}

fn label_display(label: Option<&str>) -> Option<String> {
    let label = cut_words(&clean(label?), COMMAND_LIMIT);
    (!label.is_empty()).then_some(label)
}

fn parse_command(line: &str, depth: u8) -> Option<(String, Option<String>, usize)> {
    let mut segments = tokenize(&sanitize(line));
    loop {
        let first = segments.first()?;
        let words = strip_wrappers(first);
        let program = words.first().map(|w| base_name(w));
        if segments.len() > 1 && matches!(program, Some("cd" | "pushd") | None) {
            segments.remove(0);
            continue;
        }
        break;
    }
    let extra = segments.len() - 1;
    let words = strip_wrappers(&segments[0]);
    let first = words.first()?;
    // A program given by path shows its file name, and a home folder shows nothing.
    let program = if first.contains(['/', '\\']) {
        file_name(first)?
    } else {
        first.clone()
    };
    let program = program.as_str();
    if matches!(program, "bash" | "sh" | "zsh" | "dash" | "fish")
        && let Some(flag) = words.get(1)
        && flag.starts_with('-')
        && flag[1..].chars().all(|c| c.is_ascii_alphabetic())
        && flag.contains('c')
        && depth < 3
        && let Some(inner) = words.get(2)
    {
        let inner_line = inner.lines().find(|l| !l.trim().is_empty())?;
        let (p, s, e) = parse_command(inner_line, depth + 1)?;
        return Some((p, s, e + extra));
    }
    let program_ok = !program.is_empty()
        && chars(program) <= COMMAND_LIMIT
        && !program.starts_with('-')
        && program.chars().any(|c| c.is_ascii_alphanumeric())
        && program
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'));
    if !program_ok {
        return None;
    }
    let sub = words
        .get(1)
        .filter(|w| !DATA_PROGRAMS.contains(&program) && is_plain_subcommand(w))
        .cloned();
    Some((program.to_string(), sub, extra))
}

/// A first argument that reads as a subcommand: lowercase letters, digits, and `-`, not
/// a flag, at most 24 characters and three digits.
fn is_plain_subcommand(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word.len() <= 24
        && word.chars().filter(char::is_ascii_digit).count() <= 3
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn base_name(word: &str) -> &str {
    word.rsplit(['/', '\\']).next().unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut cs = name.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The words after leading environment assignments and `sudo`, `env`, `time`, and
/// `timeout N` wrappers.
fn strip_wrappers(words: &[String]) -> &[String] {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if is_assignment(w) {
            i += 1;
            continue;
        }
        match base_name(w) {
            "sudo" => {
                i += 1;
                while let Some(f) = words.get(i) {
                    if f == "--" {
                        i += 1;
                        break;
                    }
                    if !f.starts_with('-') {
                        break;
                    }
                    let takes = matches!(
                        f.as_str(),
                        "-u" | "-g" | "-U" | "-p" | "-C" | "-D" | "-r" | "-t" | "-h" | "-T"
                    );
                    i += if takes { 2 } else { 1 };
                }
            }
            "env" => {
                i += 1;
                while let Some(f) = words.get(i) {
                    if f == "--" {
                        i += 1;
                        break;
                    }
                    if f.starts_with('-') {
                        let takes = matches!(f.as_str(), "-u" | "-C" | "-S" | "-P");
                        i += if takes { 2 } else { 1 };
                    } else if is_assignment(f) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "time" => {
                i += 1;
                while words.get(i).is_some_and(|f| f.starts_with('-')) {
                    i += 1;
                }
            }
            "timeout" => {
                i += 1;
                while let Some(f) = words.get(i) {
                    if !f.starts_with('-') {
                        break;
                    }
                    i += if matches!(f.as_str(), "-s" | "-k") {
                        2
                    } else {
                        1
                    };
                }
                i += 1;
            }
            _ => break,
        }
    }
    &words[i.min(words.len())..]
}

/// Shell words, split into pipeline and list stages. Quotes are removed, redirection
/// targets and comments dropped.
fn tokenize(line: &str) -> Vec<Vec<String>> {
    let mut segments: Vec<Vec<String>> = vec![Vec::new()];
    let mut cur = String::new();
    let mut in_word = false;
    let mut skip_word = false;
    let mut cs = line.chars().peekable();
    let end_word = |segments: &mut Vec<Vec<String>>,
                    cur: &mut String,
                    in_word: &mut bool,
                    skip_word: &mut bool| {
        if *in_word {
            if *skip_word {
                *skip_word = false;
            } else if let Some(seg) = segments.last_mut() {
                seg.push(std::mem::take(cur));
            }
            cur.clear();
            *in_word = false;
        }
    };
    while let Some(c) = cs.next() {
        match c {
            ' ' => end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word),
            '\'' => {
                in_word = true;
                for d in cs.by_ref() {
                    if d == '\'' {
                        break;
                    }
                    cur.push(d);
                }
            }
            '"' => {
                in_word = true;
                while let Some(d) = cs.next() {
                    match d {
                        '"' => break,
                        '\\' => {
                            if let Some(e) = cs.next() {
                                cur.push(e);
                            }
                        }
                        _ => cur.push(d),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(e) = cs.next() {
                    cur.push(e);
                }
            }
            '|' | ';' | '&' => {
                end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word);
                skip_word = false;
                while cs.peek().is_some_and(|d| matches!(d, '|' | '&' | ';')) {
                    cs.next();
                }
                if segments.last().is_some_and(|s| !s.is_empty()) {
                    segments.push(Vec::new());
                }
            }
            '>' | '<' => {
                end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word);
                while cs.peek().is_some_and(|d| matches!(d, '>' | '<' | '-')) {
                    cs.next();
                }
                if cs.peek() == Some(&'&') {
                    cs.next();
                    while cs.peek().is_some_and(|d| d.is_ascii_digit() || *d == '-') {
                        cs.next();
                    }
                } else {
                    skip_word = true;
                }
            }
            '(' | ')' | '`' | '{' | '}' => {
                end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word)
            }
            '#' if !in_word => break,
            _ => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word);
    segments.retain(|s| !s.is_empty());
    segments
}

// ---------------------------------------------------------------------------
// Reducing and redacting text
// ---------------------------------------------------------------------------

/// Characters that change how text around them shows without showing themselves:
/// bidirectional controls, zero-width characters, and other format characters.
fn is_hidden(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}'
        | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}' | '\u{FFFE}' | '\u{FFFF}'
        | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}')
}

/// One line of visible text: controls and whitespace become single spaces, hidden
/// characters go.
fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = true;
    for c in text.chars() {
        if c.is_control() || c.is_whitespace() {
            if !space {
                out.push(' ');
                space = true;
            }
        } else if !is_hidden(c) {
            out.push(c);
            space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Free text made safe to show: one line, URLs reduced to their host, absolute paths to
/// their file name, and secrets redacted.
fn clean(text: &str) -> String {
    // URLs first, so a credential name in a URL's user part cannot swallow its `@`; then
    // named values, while their quotes still mark where they end; then paths and hosts
    // written without a scheme; then everything shaped like a secret.
    let urls: Vec<String> = sanitize(text)
        .split(' ')
        .map(|w| {
            if w.contains("://") {
                reduce_word(w)
            } else {
                w.to_string()
            }
        })
        .collect();
    let words: Vec<String> = redact_named(&urls.join(" "))
        .split(' ')
        .map(reduce_word)
        .filter(|w| !w.is_empty())
        .collect();
    sanitize(&redact(&words.join(" ")))
}

const LEADING: &[char] = &['(', '[', '{', '<', '"', '\'', '`'];
const TRAILING: &[char] = &[
    ')', ']', '}', '>', '"', '\'', '`', ',', '.', ';', ':', '!', '?',
];

fn reduce_word(word: &str) -> String {
    let core_start = word.len() - word.trim_start_matches(LEADING).len();
    let (lead, rest) = word.split_at(core_start);
    let core_len = rest.trim_end_matches(TRAILING).len();
    let (core, trail) = rest.split_at(core_len);
    if core.is_empty() {
        return word.to_string();
    }
    let replaced = if let Some(i) = core.find("://") {
        if core[..i].to_ascii_lowercase().ends_with("file") {
            file_name(&core[i + 3..]).map(|n| redact(&n))
        } else {
            host_of(core)
        }
    } else if redact(core) != core {
        // A secret with a `/` in it must not be reduced to its last part before redaction
        // sees it; `file_name` redacts the whole word first.
        file_name(core)
    } else if let Some(host) = bare_host(core) {
        Some(host)
    } else if is_path(core) {
        let from = ["/Users/", "/home/", "\\Users\\"]
            .iter()
            .filter_map(|m| core.find(m))
            .min()
            .unwrap_or(0);
        file_name(&core[from..]).map(|n| redact(&n))
    } else {
        return word.to_string();
    };
    match replaced {
        Some(r) => format!("{lead}{r}{trail}"),
        None => format!("{lead}{trail}").trim().to_string(),
    }
}

/// A word that names a path: it has a separator and either starts at a root or home, or
/// has a part longer than three characters ("and/or" and "1/2" are words, not paths).
fn is_path(word: &str) -> bool {
    word.contains(['/', '\\'])
        && (word.starts_with(['/', '\\', '~'])
            || word.split(['/', '\\']).any(|part| part.chars().count() > 3))
        || word == "~"
}

/// A host written without a scheme: `example.com/path`, or `user:pass@example.com`.
fn bare_host(s: &str) -> Option<String> {
    let has_path = s.contains('/');
    let has_userinfo = s.find('@').is_some_and(|at| s[..at].contains(':'));
    if !has_path && !has_userinfo {
        return None;
    }
    let authority = &s[..s.find('/').unwrap_or(s.len())];
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_part.split(':').next().unwrap_or("");
    let tld = host.rsplit('.').next().unwrap_or("");
    let hostlike = host.contains('.')
        && !host.starts_with('.')
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    if hostlike {
        Some(host.to_ascii_lowercase())
    } else if has_userinfo {
        Some(String::new())
    } else {
        None
    }
}

/// A URL's host, without scheme, user, password, port, path, query, or fragment.
fn host_of(url: &str) -> Option<String> {
    let url = sanitize(url);
    let rest = match url.find("://") {
        Some(i) => &url[i + 3..],
        None => url.trim_start_matches("//"),
    };
    let end = rest.find(['/', '?', '#', '\\', ' ']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        &host_port[..=host_port.find(']')?]
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let ok = !host.is_empty()
        && host.len() <= 253
        && if host.starts_with('[') {
            host.chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '[' | ']'))
        } else {
            host.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
                && host.chars().any(|c| c.is_ascii_alphanumeric())
        };
    ok.then(|| redact(&host))
}

/// A path's file name, or `None` for a home folder or a path with no name.
fn file_name(path: &str) -> Option<String> {
    // Redact first: a secret with a `/` in it must not lose all but its last part.
    let path = redact(path);
    let path = path.strip_prefix("file://").unwrap_or(&path);
    if path.contains("://") {
        return None;
    }
    let path = path[..path.find(['?', '#']).unwrap_or(path.len())].trim_end_matches(['/', '\\']);
    let rooted = path.starts_with(['/', '\\']);
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let last = *parts.last()?;
    // A home folder: `~user`, or the part after `Users` or `home` (wherever it is, so a
    // word that glues two paths together still hides the user name).
    let n = parts.len();
    let home = (n == 1
        && (last.starts_with('~') || (rooted && matches!(last, "root" | "Users" | "home"))))
        || (n >= 2 && (parts[n - 2].eq_ignore_ascii_case("users") || parts[n - 2] == "home"));
    if home || last == ".." || last == "~" {
        return None;
    }
    Some(last.to_string())
}

/// A tool or server name reduced to name characters and redacted.
fn tool_name(name: &str, limit: usize) -> String {
    let name = if name.contains(['/', '\\']) {
        file_name(name).unwrap_or_default()
    } else {
        name.to_string()
    };
    let kept: String = redact(&name)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '•'))
        .collect();
    cut_end(&redact(&kept), limit)
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=' | '.')
}

/// Spans shaped like secrets replaced by [`REDACTED`]: values after credential names,
/// well-known key prefixes, the word after `Bearer`, random-looking runs, and long blobs,
/// then the approval module's own redaction.
fn redact(text: &str) -> String {
    let named = redact_named(text);
    let runs = redact_runs(&named);
    sanitize(&redact_secrets(&runs).replace("[redacted]", REDACTED))
}

fn redact_named(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut name_start = 0;
    // While a value is skipped: the quote that ends it, or `None` for an unquoted value.
    let mut skipping: Option<Option<char>> = None;
    let mut cs = text.char_indices().peekable();
    while let Some((i, c)) = cs.next() {
        if let Some(quote) = skipping {
            let ends = match quote {
                Some(q) => c == q,
                // To the end of the word: a value can hide more after `&` or `#`.
                None => c.is_whitespace(),
            };
            if ends {
                skipping = None;
                if quote.is_none() {
                    out.push(c);
                }
                name_start = i + c.len_utf8();
            }
            continue;
        }
        if matches!(c, '=' | ':') {
            let name = text[name_start..i].to_ascii_lowercase();
            out.push(c);
            let next = cs.peek().map(|&(_, n)| n);
            if SECRET_NAMES.iter().any(|n| name.contains(n))
                && next.is_some_and(|n| !n.is_whitespace())
            {
                out.push_str(REDACTED);
                skipping = Some(match next {
                    Some(q @ ('"' | '\'' | '`')) => {
                        cs.next();
                        Some(q)
                    }
                    _ => None,
                });
            } else {
                name_start = i + 1;
            }
            continue;
        }
        if !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
            name_start = i + c.len_utf8();
        }
        out.push(c);
    }
    out
}

fn class_of_char(c: char) -> u8 {
    if c.is_ascii_digit() {
        0
    } else if c.is_ascii_uppercase() {
        1
    } else {
        2
    }
}

fn secret_run(run: &str) -> bool {
    // Random-looking: letters, capitals, and digits change places often. Count changes
    // over the whole run and over every stretch of 24 characters, so a key glued to a
    // path or a word still shows its randomness.
    let alnum: Vec<u8> = run
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(class_of_char)
        .collect();
    let n = alnum.len();
    if n >= 16 {
        let changes: Vec<usize> = alnum
            .windows(2)
            .map(|w| usize::from(w[0] != w[1]))
            .collect();
        let total: usize = changes.iter().sum();
        let span = 23.min(changes.len());
        let mut in_span: usize = changes[..span].iter().sum();
        let mut busiest = in_span;
        for i in span..changes.len() {
            in_span = in_span + changes[i] - changes[i - span];
            busiest = busiest.max(in_span);
        }
        if total * 3 >= n || busiest * 5 >= span * 2 {
            return true;
        }
    }
    run.split(['/', '.', '\\', '=', '+']).any(|part| {
        let part = part.trim_start_matches(['=', '+', '-', '_']);
        part.chars().filter(char::is_ascii_alphanumeric).count() >= 48
            || KEY_PREFIXES
                .iter()
                .chain(MORE_KEY_PREFIXES)
                .any(|p| part.starts_with(p) && part.len() > p.len() + 8)
    }) || KEY_PREFIXES
        .iter()
        .chain(MORE_KEY_PREFIXES)
        .any(|p| run.starts_with(p) && run.len() > p.len() + 8)
}

fn redact_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut after_bearer = false;
    let mut rest = text;
    while !rest.is_empty() {
        let start = rest.find(is_key_char).unwrap_or(rest.len());
        let gap = &rest[..start];
        if !gap.chars().all(char::is_whitespace) {
            after_bearer = false;
        }
        out.push_str(gap);
        rest = &rest[start..];
        if rest.is_empty() {
            break;
        }
        let end = rest.find(|c: char| !is_key_char(c)).unwrap_or(rest.len());
        let run = &rest[..end];
        let bearer = run.eq_ignore_ascii_case("bearer");
        if (after_bearer && !bearer) || secret_run(run) {
            out.push_str(REDACTED);
        } else {
            out.push_str(run);
        }
        after_bearer = bearer;
        rest = &rest[end..];
    }
    out
}

// ---------------------------------------------------------------------------
// Cutting
// ---------------------------------------------------------------------------

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// `s` cut at the end to `limit` characters, with an ellipsis when cut.
fn cut_end(s: &str, limit: usize) -> String {
    if chars(s) <= limit {
        return s.to_string();
    }
    if limit == 0 {
        return String::new();
    }
    let head: String = s.chars().take(limit - 1).collect();
    format!("{}…", head.trim_end())
}

/// `s` cut in the middle to `limit` characters, so a file's extension stays.
fn cut_middle(s: &str, limit: usize) -> String {
    let n = chars(s);
    if n <= limit {
        return s.to_string();
    }
    if limit < 3 {
        return cut_end(s, limit);
    }
    let keep = limit - 1;
    let head = keep.div_ceil(2);
    let tail = keep / 2;
    let h: String = s.chars().take(head).collect();
    let t: String = s.chars().skip(n - tail).collect();
    format!("{h}…{t}")
}

/// `s` cut at a word to `limit` characters, with an ellipsis when cut.
fn cut_words(s: &str, limit: usize) -> String {
    if chars(s) <= limit {
        return s.to_string();
    }
    if limit == 0 {
        return String::new();
    }
    let head: String = s.chars().take(limit - 1).collect();
    let at_word = head
        .rfind(' ')
        .filter(|&i| chars(&head[..i]) > limit / 2)
        .map_or(head.as_str(), |i| &head[..i]);
    let at_word = at_word.trim_end_matches([' ', ',', ';', ':', '-']);
    format!("{at_word}…")
}

#[cfg(test)]
#[path = "activity_tests.rs"]
mod tests;

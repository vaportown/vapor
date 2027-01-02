// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Shell completion script generation for `bash`, `zsh`, and `fish`.

use std::fmt::Write as _;

/// Supported target shells for `vapor completions <shell>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    /// Parse a shell name from the CLI argument.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "bash" => Ok(Self::Bash),
            "zsh" => Ok(Self::Zsh),
            "fish" => Ok(Self::Fish),
            other => Err(format!(
                "unsupported shell `{other}` (expected: bash, zsh, or fish)"
            )),
        }
    }
}

/// Parsed action for `vapor completions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Generate(Shell),
    Help,
}

/// Parse arguments after `vapor completions`.
pub fn parse_args<I>(mut iter: I) -> Result<Action, String>
where
    I: Iterator<Item = String>,
{
    let Some(first) = iter.next() else {
        return Err("missing shell name (usage: vapor completions <bash|zsh|fish>)".to_string());
    };
    if matches!(first.as_str(), "-h" | "--help") {
        return Ok(Action::Help);
    }
    if let Some(extra) = iter.next() {
        return Err(format!(
            "unexpected argument `{extra}` for `vapor completions` (usage: vapor completions <bash|zsh|fish>)"
        ));
    }
    Shell::parse(&first).map(Action::Generate)
}

/// Usage text for `vapor completions --help`.
pub fn help_text() -> &'static str {
    "\
Print a shell completion script for vapor.

USAGE:
  vapor completions <bash|zsh|fish>

EXAMPLES:
  bash:  eval \"$(vapor completions bash)\"
  zsh:   vapor completions zsh > \"${fpath[1]}/_vapor\"
  fish:  vapor completions fish > ~/.config/fish/completions/vapor.fish"
}

/// Specification of a top-level `vapor` command for completion generation.
///
/// Lists glossary command and flag names only; retired aliases are omitted.
pub struct CommandSpec {
    pub name: &'static str,
    description: &'static str,
    pub subcommands: &'static [&'static str],
    flags: &'static [&'static str],
}

const FIELD: CommandSpec = CommandSpec {
    name: "field",
    description: "Read project decisions, notes, and work in progress",
    subcommands: &[
        "status", "stats", "ask", "find", "note", "decide", "work", "renew", "done", "checks",
        "replay",
    ],
    flags: &[
        "--file",
        "--source",
        "--replaces",
        "--topic",
        "--session",
        "--kind",
        "--since",
        "--until",
        "--history",
        "--page",
        "--worker",
        "--key",
        "--notes",
        "--next",
        "--after",
        "--related",
        "--days",
        "--storage",
        "--review",
        "--diagnostic",
        "--json",
        "-h",
        "--help",
    ],
};

const PROVIDER_FLAGS: &[&str] = &[
    "--connection",
    "--subscription",
    "--here",
    "--session",
    "--no-auto-approve",
    "--no-auto-continue",
    "--no-auto-followup",
    "--no-primer",
    "--approvals",
    "-h",
    "--help",
];

// Keep subcommand-only flags off the launch command (except --no-zdr, which applies to both).
const OPENCODE_OUTPUT_FLAGS: &[(&str, &[&str])] = &[
    (
        "models",
        &["all", "max-price", "min-bench", "open-weight", "no-zdr"],
    ),
    ("status", &["json"]),
];

// The build script generates the completions without linking vapor-proto.
const SETTING_NAMES: &[&str] = &[
    "model-quality",
    "claim-resets",
    "approve-permissions",
    "continue-turns",
    "switch-logins",
    "summarize-sessions",
    "local-summaries",
    "other-clients",
    "renew-sign-ins",
    "focus-needs",
    "session-questions",
    "shepherd",
    "question-hints",
    "close-finished",
    "session-details",
    "mission-scaling",
];

pub(super) fn switches() -> &'static [&'static str] {
    &SETTING_NAMES[1..]
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "claude",
        description: "Start a Claude Code session",
        subcommands: &[],
        flags: PROVIDER_FLAGS,
    },
    CommandSpec {
        name: "codex",
        description: "Start a Codex session",
        subcommands: &[],
        flags: PROVIDER_FLAGS,
    },
    CommandSpec {
        name: "agy",
        description: "Start an Antigravity session",
        subcommands: &[],
        flags: PROVIDER_FLAGS,
    },
    CommandSpec {
        name: "grok",
        description: "Start a Grok Build session",
        subcommands: &[],
        flags: &[
            "--subscription",
            "--here",
            "--session",
            "--no-auto-approve",
            "--no-auto-continue",
            "--no-auto-followup",
            "--no-primer",
            "--approvals",
            "--model",
            "--effort",
            "--resume",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "connections",
        description: "Set up local API and cloud connections",
        subcommands: &[
            "here", "list", "show", "add", "default", "forget", "remove", "bind", "unbind",
        ],
        flags: &[
            "--json",
            "--source",
            "--model",
            "--payer",
            "--credential-env",
            "--endpoint",
            "--provider",
            "--profile",
            "--project",
            "--location",
            "--cloud-profile",
            "--help",
        ],
    },
    CommandSpec {
        name: "local",
        description: "Set up and manage local Ollama models",
        subcommands: &["status", "setup", "models", "pull", "use", "warm", "off"],
        flags: &[
            "--json",
            "--model",
            "--yes",
            "--hints",
            "--summaries",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "opencode",
        description: "Start OpenCode with OpenRouter or local Ollama models",
        subcommands: &[
            "install", "setup", "status", "login", "logout", "models", "usage", "credits",
            "budget", "resolve",
        ],
        flags: &[
            "--here",
            "--model",
            "--local",
            "--no-zdr",
            "--auto",
            "--approvals",
            "--no-auto-approve",
            "--no-auto-continue",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "dispatch",
        description: "Dispatch a prompt to a session",
        subcommands: &[],
        flags: &[
            "--choice",
            "--ultra",
            "--prompt-stdin",
            "--json",
            "--host",
            "--request-id",
            "--check-receipt",
            "--project",
            "-p",
            "--cwd",
            "--provider",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "desktop",
        description: "Open the Vapor screen in a desktop window",
        subcommands: &[],
        flags: &["--protocol", "--install-launcher", "-h", "--help"],
    },
    CommandSpec {
        name: "guide",
        description: "Print the reference for agents in a Vapor session",
        subcommands: &[],
        flags: &["-h", "--help"],
    },
    CommandSpec {
        name: "history",
        description: "Read chapters and manage summaries of local sessions",
        subcommands: &["chapters", "session-summaries", "auto-summaries", "forget"],
        flags: &[
            "--query-stdin",
            "--source",
            "--daily-fuel",
            "--turn-fuel",
            "--fallbacks",
            "--model",
            "--effort",
            "--if-host",
            "--if-revision",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "mission",
        description: "Keep work going after the session closes",
        subcommands: &[
            "create", "list", "show", "log", "edit", "worker", "pause", "resume", "archive",
            "reopen", "finding", "take", "route", "repair", "repairs",
        ],
        flags: &["-h", "--help"],
    },
    CommandSpec {
        name: "event",
        description: "Read what happened on this host, in order",
        subcommands: &["ls", "show", "tail", "types"],
        flags: &["--type", "--json", "-h", "--help"],
    },
    CommandSpec {
        name: "notification",
        description: "Read and answer what needs you on this host",
        subcommands: &["ls"],
        flags: &["--stdin", "--json", "-h", "--help"],
    },
    CommandSpec {
        name: "ask",
        description: "Ask the person and wait for the answer",
        subcommands: &[],
        flags: &["--choice", "--many", "--key", "--no-wait", "-h", "--help"],
    },
    CommandSpec {
        name: "land",
        description: "Watch checks and merge a pull request",
        subcommands: &[],
        flags: &[
            "--no-merge",
            "--merge",
            "--method",
            "--list",
            "--cancel",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "msg",
        description: "Message another session or check delivery on this host",
        subcommands: &["send", "reply", "status", "read"],
        flags: &[
            "--expect-reply",
            "--mode",
            "--until-merged",
            "--until-done",
            "--from",
            "--json",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "prs",
        description: "Follow a review or request a reminder after it merges",
        subcommands: &["list", "track", "untrack", "sweep", "revivals", "ack"],
        flags: &[
            "--external",
            "--followup-repo",
            "--followup-goal",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "grid",
        description: "Queue commands with Vapor Grid",
        subcommands: &[
            "status", "hosts", "jobs", "save", "check", "setup", "allow", "connect", "run", "plan",
            "batch", "history", "matrix", "shard", "verify", "actions",
        ],
        flags: &["--mem", "--lane", "--remote", "--version", "-h", "--help"],
    },
    CommandSpec {
        name: "monitor",
        description: "Wake an open session on a timer or GitHub run",
        subcommands: &["add", "ls", "show", "done", "rm"],
        flags: &[
            "--in",
            "--every",
            "--github-run",
            "--max-checks",
            "--until",
            "--label",
            "--key",
            "--note",
            "--all",
            "--session",
            "--json",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "trail",
        description: "Run Vapor Trail on this machine",
        subcommands: &["status", "list", "show", "fuel", "forecast", "advise"],
        flags: &[
            "--provider",
            "--fuel",
            "--model",
            "--project",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "sessions",
        description: "List, approve, or resume sessions",
        subcommands: &["approve", "resume"],
        flags: &["--all", "-h", "--help"],
    },
    CommandSpec {
        name: "harness",
        description: "Manage AI harnesses on this host",
        subcommands: &[
            "ls",
            "add",
            "import",
            "status",
            "refresh",
            "health",
            "resets",
            "switch",
            "unhold",
            "rm",
            "claim-reset",
            "renew",
            "login",
        ],
        flags: &[
            "--id",
            "--provider",
            "--label",
            "--config-dir",
            "--host",
            "--email",
            "--browser-profile",
            "--private",
            "--default",
            "--json",
            "--harness",
            "--since",
            "--reason",
            "--until",
            "--force",
            "-f",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "daemon",
        description: "Manage the local Vapor daemon service",
        subcommands: &[
            "install",
            "start",
            "restart",
            "stop",
            "uninstall",
            "status",
            "proxy",
        ],
        flags: &[
            "--listen", "--state", "--force", "--save", "--clear", "-h", "--help",
        ],
    },
    CommandSpec {
        name: "update",
        description: "Install or roll back a signed Vapor release",
        subcommands: &[],
        flags: &[
            "--check",
            "--channel",
            "--version",
            "--yes",
            "--rollback",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "rex",
        description: "Check Rex status, print a key for Rex, and configure session recovery",
        subcommands: &["status", "key", "open", "recovery"],
        flags: &["--continue", "-h", "--help"],
    },
    CommandSpec {
        name: "work",
        description: "Follow a request in a session or mission",
        subcommands: &[
            "list",
            "show",
            "find",
            "stats",
            "share",
            "start",
            "progress",
            "wait",
            "target",
            "review",
            "rely",
            "require",
            "hold",
            "release",
            "transfer",
            "pending",
            "resolve",
            "upgrade",
            "authorize",
            "revoke",
            "statement",
            "claim",
            "receipt",
            "inconclusive",
            "finish",
            "cancel",
        ],
        flags: &[
            "--session",
            "--mission",
            "--until",
            "--json",
            "--none",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "guidance",
        description: "Read standing instructions for this project",
        subcommands: &["set", "revoke"],
        flags: &["--for", "--global", "--json", "-h", "--help"],
    },
    FIELD,
    CommandSpec {
        name: "board",
        ..FIELD
    },
    CommandSpec {
        name: "search",
        description: "Search session titles and summaries",
        subcommands: &[],
        flags: &["--project", "-h", "--help"],
    },
    CommandSpec {
        name: "settings",
        description: "See or change what Vapor does by itself",
        subcommands: SETTING_NAMES,
        flags: &["--json", "-h", "--help"],
    },
    CommandSpec {
        name: "shepherd",
        description: "Check disk space, preview cache cleanup, or look for unfinished work",
        subcommands: &[
            "check", "watch", "reclaim", "status", "pause", "mission", "sweep",
        ],
        flags: &[
            "--scratch",
            "--reserve",
            "--recover",
            "--pending",
            "--dry-run",
            "--apply",
            "--schedule",
            "--below",
            "--idle",
            "--status",
            "--pause",
            "--dir",
            "--since",
            "--stale",
            "--github",
            "--no-missions",
            "--enable",
            "--folder",
            "--every",
            "--model",
            "--instructions-stdin",
            "--json",
            "-h",
            "--help",
        ],
    },
    CommandSpec {
        name: "bug",
        description: "Print a link to a GitHub issue draft",
        subcommands: &[],
        flags: &["--json", "-h", "--help"],
    },
    CommandSpec {
        name: "presence",
        description: "Check the local network route",
        subcommands: &["network"],
        flags: &["--json", "-h", "--help"],
    },
    CommandSpec {
        name: "doctor",
        description: "Check Vapor services or a local Codex package",
        subcommands: &["codex"],
        flags: &["--json", "-h", "--help"],
    },
    CommandSpec {
        name: "telemetry",
        description: "Configure usage data and crash reports",
        subcommands: &["status", "enable", "disable", "reset"],
        flags: &["-h", "--help"],
    },
    CommandSpec {
        name: "completions",
        description: "Print shell completion script for bash, zsh, or fish",
        subcommands: &["bash", "zsh", "fish"],
        flags: &["-h", "--help"],
    },
    CommandSpec {
        name: "help",
        description: "Print usage information",
        subcommands: &[],
        flags: &[],
    },
    CommandSpec {
        name: "version",
        description: "Print the Vapor version",
        subcommands: &[],
        flags: &[],
    },
];

/// Generate the completion script for `shell`.
pub fn generate(shell: Shell) -> String {
    match shell {
        Shell::Bash => generate_bash(),
        Shell::Zsh => generate_zsh(),
        Shell::Fish => generate_fish(),
    }
}

fn generate_bash() -> String {
    let mut out = String::with_capacity(4096);
    let command_names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();

    out.push_str("# bash completion for vapor\n");
    out.push_str("# Load with: eval \"$(vapor completions bash)\"\n\n");
    out.push_str("_vapor_completions() {\n");
    out.push_str("    local cur cmd\n");
    out.push_str("    cur=\"${COMP_WORDS[COMP_CWORD]}\"\n\n");
    let _ = writeln!(out, "    local commands=\"{}\"", command_names.join(" "));
    out.push_str("    local global_flags=\"-h --help -V --version\"\n\n");
    out.push_str("    if [[ ${COMP_CWORD} -eq 1 ]]; then\n");
    out.push_str("        if [[ ${cur} == -* ]]; then\n");
    out.push_str("            COMPREPLY=( $(compgen -W \"${global_flags}\" -- \"${cur}\") )\n");
    out.push_str("        else\n");
    out.push_str("            COMPREPLY=( $(compgen -W \"${commands}\" -- \"${cur}\") )\n");
    out.push_str("        fi\n");
    out.push_str("        return 0\n");
    out.push_str("    fi\n\n");
    out.push_str("    cmd=\"${COMP_WORDS[1]}\"\n");
    out.push_str("    case \"${cmd}\" in\n");
    for spec in COMMANDS {
        let mut words = Vec::with_capacity(spec.subcommands.len() + spec.flags.len());
        words.extend_from_slice(spec.subcommands);
        words.extend_from_slice(spec.flags);
        if words.is_empty() {
            continue;
        }
        let _ = writeln!(out, "        {})", spec.name);
        if spec.name == "connections" {
            out.push_str(
                r#"            if (( COMP_CWORD == 3 )) && [[ ${COMP_WORDS[2]} == forget ]]; then
                COMPREPLY=( $(compgen -W 'codex claude agy' -- "$cur") )
                return 0
            fi
"#,
            );
        }
        if spec.name == "settings" {
            let _ = writeln!(
                out,
                r#"            case "${{COMP_WORDS[COMP_CWORD-1]}}" in
                model-quality) COMPREPLY=( $(compgen -W 'best balanced --json' -- "$cur") ); return 0 ;;
                {}) COMPREPLY=( $(compgen -W 'on off --json' -- "$cur") ); return 0 ;;
                on|off|best|balanced) COMPREPLY=( $(compgen -W '--json' -- "$cur") ); return 0 ;;
            esac"#,
                switches().join("|")
            );
        }
        if spec.name == "doctor" {
            out.push_str("            if (( COMP_CWORD >= 3 )); then\n");
            out.push_str("                COMPREPLY=()\n");
            out.push_str("                if (( COMP_CWORD == 3 )) && [[ ${COMP_WORDS[2]} == codex ]]; then\n");
            let _ = writeln!(
                out,
                "                    COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") )",
                spec.flags.join(" ")
            );
            out.push_str("                fi\n                return 0\n            fi\n");
        }
        if spec.name == "opencode" {
            out.push_str("            if (( COMP_CWORD >= 3 )); then\n");
            out.push_str("                case \"${COMP_WORDS[2]}\" in\n");
            for &(name, flags) in OPENCODE_OUTPUT_FLAGS {
                let words = flags
                    .iter()
                    .map(|flag| format!("--{flag}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = writeln!(out, "                    {name})");
                out.push_str("                        COMPREPLY=()\n");
                if flags.len() == 1 {
                    let _ = writeln!(
                        out,
                        "                        if (( COMP_CWORD == 3 )); then COMPREPLY=( $(compgen -W '{words}' -- \"$cur\") ); fi"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "                        COMPREPLY=( $(compgen -W '{words}' -- \"$cur\") )"
                    );
                }
                out.push_str("                        return 0 ;;\n");
            }
            out.push_str("                esac\n            fi\n");
        }
        let _ = writeln!(
            out,
            "            COMPREPLY=( $(compgen -W \"{}\" -- \"${{cur}}\") )",
            words.join(" ")
        );
        out.push_str("            return 0\n");
        out.push_str("            ;;\n");
    }
    out.push_str("    esac\n");
    out.push_str("}\n\n");
    out.push_str("complete -o default -F _vapor_completions vapor\n");
    out
}

fn escape_single_quotes(s: &str) -> String {
    s.replace('\'', "'\\''")
}

fn generate_zsh() -> String {
    let mut out = String::with_capacity(4096);

    out.push_str("#compdef vapor\n");
    out.push_str("# zsh completion for vapor\n");
    out.push_str("# Install with: vapor completions zsh > \"${fpath[1]}/_vapor\"\n\n");
    out.push_str("_vapor() {\n");
    out.push_str("    local -a commands\n");
    out.push_str("    commands=(\n");
    for spec in COMMANDS {
        let desc = escape_single_quotes(spec.description);
        let _ = writeln!(out, "        '{}:{}'", spec.name, desc);
    }
    out.push_str("    )\n\n");
    out.push_str("    local -a global_flags\n");
    out.push_str("    global_flags=(\n");
    out.push_str("        '-h[Print usage information]'\n");
    out.push_str("        '--help[Print usage information]'\n");
    out.push_str("        '-V[Print the Vapor version]'\n");
    out.push_str("        '--version[Print the Vapor version]'\n");
    out.push_str("    )\n\n");
    out.push_str("    if (( CURRENT == 2 )); then\n");
    out.push_str("        if [[ \"${words[2]}\" == -* ]]; then\n");
    out.push_str("            _arguments -s : $global_flags\n");
    out.push_str("        else\n");
    out.push_str("            _describe -t commands 'vapor command' commands\n");
    out.push_str("        fi\n");
    out.push_str("        return\n");
    out.push_str("    fi\n\n");
    out.push_str("    case \"${words[2]}\" in\n");
    for spec in COMMANDS {
        let mut words = Vec::with_capacity(spec.subcommands.len() + spec.flags.len());
        words.extend_from_slice(spec.subcommands);
        words.extend_from_slice(spec.flags);
        if words.is_empty() {
            continue;
        }
        let quoted: Vec<String> = words
            .iter()
            .map(|w| format!("'{}'", escape_single_quotes(w)))
            .collect();
        let _ = writeln!(out, "        {})", spec.name);
        if spec.name == "connections" {
            out.push_str(
                r#"            if (( CURRENT == 4 )) && [[ ${words[3]} == forget ]]; then
                _values 'client' 'codex' 'claude' 'agy'
                return
            fi
"#,
            );
        }
        if spec.name == "settings" {
            let _ = writeln!(
                out,
                r#"            case "${{words[CURRENT-1]}}" in
                model-quality) _values 'quality' 'best' 'balanced' '--json'; return ;;
                {}) _values 'setting' 'on' 'off' '--json'; return ;;
                on|off|best|balanced) _values 'output' '--json'; return ;;
            esac"#,
                switches().join("|")
            );
        }
        if spec.name == "doctor" {
            out.push_str("            if (( CURRENT >= 4 )); then\n");
            out.push_str(
                "                if (( CURRENT == 4 )) && [[ ${words[3]} == codex ]]; then\n",
            );
            let _ = writeln!(
                out,
                "                    _values 'doctor options' {}",
                quoted[spec.subcommands.len()..].join(" ")
            );
            out.push_str("                fi\n                return 0\n            fi\n");
        }
        if spec.name == "opencode" {
            out.push_str("            if (( CURRENT >= 4 )); then\n");
            out.push_str("                case \"${words[3]}\" in\n");
            for &(name, flags) in OPENCODE_OUTPUT_FLAGS {
                let values = flags
                    .iter()
                    .map(|flag| format!("'--{flag}'"))
                    .collect::<Vec<_>>()
                    .join(" ");
                if flags.len() == 1 {
                    let _ = writeln!(
                        out,
                        "                    {name}) (( CURRENT == 4 )) && _values '{name} options' {values}; return ;;"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "                    {name}) _values '{name} options' {values}; return ;;"
                    );
                }
            }
            out.push_str("                esac\n            fi\n");
        }
        let _ = writeln!(
            out,
            "            _values '{} options' {}",
            spec.name,
            quoted.join(" ")
        );
        out.push_str("            ;;\n");
    }
    out.push_str("        *)\n");
    out.push_str("            _files\n");
    out.push_str("            ;;\n");
    out.push_str("    esac\n");
    out.push_str("}\n\n");
    out.push_str("if [[ \"${funcstack[1]}\" == \"_vapor\" ]]; then\n");
    out.push_str("    _vapor \"$@\"\n");
    out.push_str("else\n");
    out.push_str("    compdef _vapor vapor\n");
    out.push_str("fi\n");
    out
}

fn generate_fish() -> String {
    let mut out = String::with_capacity(4096);

    out.push_str("# fish completion for vapor\n");
    out.push_str(
        "# Install with: vapor completions fish > ~/.config/fish/completions/vapor.fish\n\n",
    );
    out.push_str("complete -c vapor -f\n\n");
    out.push_str("# Global flags\n");
    out.push_str(
        "complete -c vapor -n '__fish_use_subcommand' -s h -l help -d 'Print usage information'\n",
    );
    out.push_str(
        "complete -c vapor -n '__fish_use_subcommand' -s V -l version -d 'Print the Vapor version'\n\n",
    );
    out.push_str("# Top-level subcommands\n");
    for spec in COMMANDS {
        let desc = escape_single_quotes(spec.description);
        let _ = writeln!(
            out,
            "complete -c vapor -n '__fish_use_subcommand' -a '{}' -d '{}'",
            spec.name, desc
        );
    }
    out.push_str("\n# Subcommand options and flags\n");
    for spec in COMMANDS {
        let mut condition = format!("__fish_seen_subcommand_from {}", spec.name);
        // The Codex package check has none of the session launch flags.
        if spec.name == "codex" {
            condition =
                "test (count (commandline -opc)) -gt 1; and test (commandline -opc)[2] = codex"
                    .to_owned();
        }
        if spec.name == "connections" {
            let _ = writeln!(
                out,
                "complete -c vapor -n '{condition}; and test (commandline -opc)[-1] = forget' -a 'codex claude agy'"
            );
            condition.push_str("; and test (commandline -opc)[-1] != forget");
        }
        if spec.name == "settings" {
            let _ = writeln!(
                out,
                "complete -c vapor -n '{condition}; and test (commandline -opc)[-1] = model-quality' -a 'best balanced'"
            );
            let _ = writeln!(
                out,
                "complete -c vapor -n '{condition}; and contains -- (commandline -opc)[-1] {}' -a 'on off'",
                switches().join(" ")
            );
            let _ = write!(
                condition,
                "; and not __fish_seen_subcommand_from {}",
                spec.subcommands.join(" ")
            );
        }
        if spec.name == "doctor" {
            condition =
                "test (count (commandline -opc)) -eq 2; and test (commandline -opc)[2] = doctor"
                    .to_owned();
        }
        if spec.name == "opencode" {
            let mut names = Vec::new();
            for &(name, flags) in OPENCODE_OUTPUT_FLAGS {
                names.push(name);
                for &flag in flags {
                    let cond = if flags.len() == 1 {
                        format!(
                            "test (count (commandline -opc)) -eq 3; and test (commandline -opc)[2] = opencode; and test (commandline -opc)[3] = {name}"
                        )
                    } else {
                        format!(
                            "test (count (commandline -opc)) -ge 3; and test (commandline -opc)[2] = opencode; and test (commandline -opc)[3] = {name}"
                        )
                    };
                    let _ = writeln!(out, "complete -c vapor -n '{cond}' -l {flag}");
                }
            }
            let _ = write!(
                condition,
                "; and not __fish_seen_subcommand_from {}",
                names.join(" ")
            );
        }
        if !spec.subcommands.is_empty() {
            let _ = writeln!(
                out,
                "complete -c vapor -n '{condition}' -a '{}'",
                spec.subcommands.join(" ")
            );
        }
        if spec.name == "settings" {
            condition = "__fish_seen_subcommand_from settings".to_owned();
        }
        if spec.name == "doctor" {
            condition =
                r#"contains -- (string join -- " " (commandline -opc)[2..]) doctor "doctor codex""#
                    .to_owned();
        }
        for flag in spec.flags {
            if let Some(long) = flag.strip_prefix("--") {
                let _ = writeln!(out, "complete -c vapor -n '{condition}' -l {long}");
            } else if let Some(short) = flag.strip_prefix('-')
                && short.len() == 1
            {
                let _ = writeln!(out, "complete -c vapor -n '{condition}' -s {short}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAJOR_SUBCOMMANDS: &[&str] = &[
        "claude",
        "codex",
        "agy",
        "grok",
        "local",
        "opencode",
        "connections",
        "dispatch",
        "guide",
        "harness",
        "sessions",
        "daemon",
        "mission",
        "monitor",
        "trail",
        "grid",
        "land",
        "prs",
        "ask",
        "msg",
        "event",
        "notification",
        "shepherd",
        "bug",
        "presence",
        "doctor",
        "settings",
        "update",
        "completions",
    ];

    #[test]
    fn field_and_board_complete_the_commands_and_options_in_help() {
        for name in ["field", "board"] {
            let spec = COMMANDS.iter().find(|cmd| cmd.name == name).unwrap();
            for line in vapor_field::HELP.lines() {
                if let Some(command) = line
                    .strip_prefix("  vapor field ")
                    .and_then(|s| s.split_whitespace().next())
                    && command.starts_with(char::is_alphabetic)
                {
                    assert!(spec.subcommands.contains(&command), "{name} {command}");
                }
                for flag in line
                    .split(|c: char| c != '-' && !c.is_alphanumeric())
                    .filter(|s| s.starts_with("--") && s.len() > 2)
                {
                    assert!(spec.flags.contains(&flag), "{name} {flag}");
                }
            }
        }
    }

    #[test]
    fn completions_offer_message_conditions_and_receipts() {
        let spec = COMMANDS
            .iter()
            .find(|command| command.name == "msg")
            .unwrap();
        for verb in ["send", "reply", "status", "read"] {
            assert!(spec.subcommands.contains(&verb));
        }
        for flag in ["--until-merged", "--until-done", "--json"] {
            assert!(spec.flags.contains(&flag));
        }
    }

    #[test]
    fn completions_offer_a_mission_start_for_work_beyond_the_session() {
        let spec = COMMANDS
            .iter()
            .find(|command| command.name == "mission")
            .unwrap();
        assert!(spec.subcommands.contains(&"create"));
    }

    #[test]
    fn parse_valid_shells_and_help() {
        assert_eq!(
            parse_args(["bash".to_string()].into_iter()),
            Ok(Action::Generate(Shell::Bash))
        );
        assert_eq!(
            parse_args(["zsh".to_string()].into_iter()),
            Ok(Action::Generate(Shell::Zsh))
        );
        assert_eq!(
            parse_args(["fish".to_string()].into_iter()),
            Ok(Action::Generate(Shell::Fish))
        );
        assert_eq!(
            parse_args(["--help".to_string()].into_iter()),
            Ok(Action::Help)
        );
        assert_eq!(parse_args(["-h".to_string()].into_iter()), Ok(Action::Help));
    }

    #[test]
    fn parse_rejects_missing_invalid_or_extra_args() {
        let missing = parse_args(std::iter::empty()).unwrap_err();
        assert!(missing.contains("vapor completions <bash|zsh|fish>"));

        let invalid = parse_args(["powershell".to_string()].into_iter()).unwrap_err();
        assert!(invalid.contains("unsupported shell `powershell`"));
        assert!(invalid.contains("bash, zsh, or fish"));

        let extra = parse_args(["bash".to_string(), "extra".to_string()].into_iter()).unwrap_err();
        assert!(extra.contains("unexpected argument `extra`"));
    }

    #[test]
    fn bash_completion_contains_major_subcommands_and_structure() {
        let script = generate(Shell::Bash);
        assert!(script.contains("_vapor_completions()"));
        assert!(script.contains("complete -o default -F _vapor_completions vapor"));
        for cmd in MAJOR_SUBCOMMANDS {
            assert!(
                script.contains(cmd),
                "bash completion missing subcommand `{cmd}`"
            );
        }
    }

    #[test]
    fn zsh_completion_contains_major_subcommands_and_structure() {
        let script = generate(Shell::Zsh);
        assert!(script.starts_with("#compdef vapor\n"));
        assert!(script.contains("_vapor()"));
        assert!(script.contains("compdef _vapor vapor"));
        for cmd in MAJOR_SUBCOMMANDS {
            assert!(
                script.contains(&format!("'{cmd}:")),
                "zsh completion missing subcommand `{cmd}`"
            );
        }
    }

    #[test]
    fn fish_completion_contains_major_subcommands_and_structure() {
        let script = generate(Shell::Fish);
        assert!(script.contains("complete -c vapor -f"));
        for cmd in MAJOR_SUBCOMMANDS {
            assert!(
                script.contains(&format!("-a '{cmd}'")),
                "fish completion missing subcommand `{cmd}`"
            );
        }
    }

    #[test]
    fn settings_complete_the_names_and_switch_values() {
        use vapor_proto::settings::{Quality, Setting};

        assert_eq!(SETTING_NAMES[0], Quality::NAME);
        assert_eq!(switches(), Setting::ALL.map(Setting::name));
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            let script = generate(shell);
            for &name in SETTING_NAMES {
                assert!(script.contains(name));
            }
            let quality = script
                .lines()
                .find(|s| s.contains(Quality::NAME) && s.contains("balanced"))
                .unwrap();
            for value in Quality::ALL {
                assert!(quality.contains(value.name()));
            }
            assert!(script.contains("on off") || script.contains("'on' 'off'"));
        }
    }

    #[test]
    fn forget_completes_client_names_and_each_client_offers_a_one_time_login() {
        let bash = generate(Shell::Bash);
        let zsh = generate(Shell::Zsh);
        let fish = generate(Shell::Fish);
        assert!(bash.contains("compgen -W 'codex claude agy'"));
        assert!(zsh.contains("_values 'client' 'codex' 'claude' 'agy'"));
        assert!(fish.contains("= forget' -a 'codex claude agy'"));
        for (script, flag) in [
            (&bash, "--subscription"),
            (&zsh, "--subscription"),
            (&fish, "-l subscription"),
        ] {
            assert!(
                script
                    .lines()
                    .any(|line| line.contains("default") && line.contains("forget"))
            );
            assert_eq!(
                script.matches(flag).count(),
                vapor_proto::ProviderKind::ALL.len()
            );
        }
    }

    #[test]
    fn doctor_codex_keeps_launch_flags_out_of_the_package_check() {
        let bash = generate(Shell::Bash);
        let zsh = generate(Shell::Zsh);
        let fish = generate(Shell::Fish);
        assert!(bash.contains("COMP_CWORD == 3 )) && [[ ${COMP_WORDS[2]} == codex ]]"));
        assert!(bash.contains("compgen -W \"codex --json -h --help\""));
        assert!(zsh.contains("CURRENT == 4 )) && [[ ${words[3]} == codex ]]"));
        assert!(zsh.contains("_values 'doctor options' '--json' '-h' '--help'"));
        assert!(fish.contains("(commandline -opc)[2] = doctor' -a 'codex'"));
        assert!(fish.contains("doctor \"doctor codex\"' -l json"));
        assert!(fish.contains("(commandline -opc)[2] = codex' -l session"));
        assert!(!fish.contains("__fish_seen_subcommand_from codex' -l"));
    }

    #[test]
    fn opencode_output_flags_only_complete_after_their_subcommands() {
        let launch = COMMANDS
            .iter()
            .find(|spec| spec.name == "opencode")
            .unwrap();
        let bash = generate(Shell::Bash);
        let zsh = generate(Shell::Zsh);
        let fish = generate(Shell::Fish);
        for &(name, flags) in OPENCODE_OUTPUT_FLAGS {
            assert!(launch.subcommands.contains(&name));
            let arm = bash
                .split_once(&format!(" {name})\n"))
                .unwrap()
                .1
                .split_once(";;")
                .unwrap()
                .0;
            for &flag in flags {
                if flag != "no-zdr" {
                    assert!(!launch.flags.contains(&format!("--{flag}").as_str()));
                }
                assert!(arm.contains(&format!("--{flag}")));
                assert!(zsh.contains(&format!("'--{flag}'")));
                assert!(fish.contains(&format!("(commandline -opc)[3] = {name}' -l {flag}")));
            }
        }
    }

    #[test]
    fn completions_omit_retired_command_aliases() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            let script = generate(shell);
            for alias in crate::compat::aliases::ALIASES {
                assert!(
                    !script.contains(&format!("'{}'", alias.retired))
                        && !script.contains(&format!(" {} ", alias.retired))
                        && !script.contains(&format!("'{}:", alias.retired)),
                    "{shell:?} completion leaked retired alias `{}`",
                    alias.retired
                );
            }
        }
    }
}

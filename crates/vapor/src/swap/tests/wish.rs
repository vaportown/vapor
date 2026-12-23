// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the person chose for a session outlives every client that runs it.

use super::*;
use vapor_providers::mode::Mode;

const CONVERSATION: &str = "01a29d9f-6a00-7222-8333-444455556666";

/// Whether a client that starts with `argv` leaves the files alone: its options say so, or
/// they name no mode and it opens its own conversation again, which brings the mode back.
fn only_plans(argv: &[String], same_client: bool) -> bool {
    let mut mode = None;
    for (index, arg) in argv.iter().enumerate() {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        if [
            "--permission-mode",
            "--sandbox",
            "-s",
            "sandbox_mode",
            "default_permissions",
        ]
        .contains(&name)
        {
            mode = value.or(argv.get(index + 1).map(String::as_str));
        }
    }
    match mode {
        Some(mode) => ["plan", "read-only"].contains(&mode.trim_matches(['"', ':'])),
        None => same_client && argv.iter().any(|arg| arg == CONVERSATION),
    }
}

/// The person lets a session only plan or read: with an option at the start, or inside the
/// client. No process that Vapor starts for it later may change files. Claude Code opens a
/// conversation again in plan mode, and Codex with the permissions of its last turn, unless
/// an option names others. Vapor's own `auto` is such an option.
#[test]
fn a_session_that_only_plans_never_gets_a_client_that_edits() {
    let dir = unique_temp_dir("only-plans");
    let cwd = dir.to_string_lossy().into_owned();
    // The rows that Claude Code 2.1.357 writes for a prompt in plan mode.
    let claude_rows = [
        serde_json::json!({"type":"permission-mode","permissionMode":"plan",
            "sessionId":CONVERSATION}),
        serde_json::json!({"type":"user","sessionId":CONVERSATION,"cwd":cwd,
            "permissionMode":"plan","message":{"role":"user","content":"Plan the change."}}),
        serde_json::json!({"type":"assistant","sessionId":CONVERSATION,"cwd":cwd,"effort":"max",
            "message":{"id":"msg_1","role":"assistant","model":"claude-opus-5-6",
                "stop_reason":"end_turn","content":[{"type":"text","text":"The plan."}]}}),
    ];
    let codex_rows = [
        serde_json::json!({"timestamp":"2026-12-22T12:00:00.000Z","type":"session_meta",
            "payload":{"id":CONVERSATION,"cwd":cwd,"source":"cli","model_provider":"openai"}}),
        serde_json::json!({"timestamp":"2026-12-22T12:00:01.000Z","type":"turn_context",
            "payload":{"cwd":cwd,"approval_policy":"on-request",
                "permission_profile":{"type":"managed","network":"restricted",
                    "file_system":{"type":"restricted","entries":[{"access":"read",
                        "path":{"type":"special","value":{"kind":"root"}}}]}},
                "active_permission_profile":{"id":":read-only"},
                "model":"gpt-6.3-astra","effort":"max"}}),
    ];
    let mut edits = Vec::new();
    for (client, other, option, rows) in [
        (
            ProviderKind::Claude,
            ProviderKind::Codex,
            ["--permission-mode", "plan"],
            &claude_rows[..],
        ),
        (
            ProviderKind::Codex,
            ProviderKind::Claude,
            ["--sandbox", "read-only"],
            &codex_rows[..],
        ),
    ] {
        let login = |name: &str, provider| {
            let name = format!("{client:?}-{name}");
            let mut login = codex_account(&name, &name, &dir.join(&name), false);
            login.provider = provider;
            login
        };
        let logins = [
            ("opened again", login("own", client), true),
            ("on the next login", login("next", client), false),
            ("in another client", login("other", other), false),
        ];
        let home = PathBuf::from(logins[0].1.config_dir.as_deref().unwrap());
        let record = match client {
            ProviderKind::Claude => {
                vapor_providers::claude::conversation_path(&home, &cwd, CONVERSATION)
            }
            _ => home.join(format!(
                "sessions/2026/12/22/rollout-2026-12-22T12-00-00-{CONVERSATION}.jsonl"
            )),
        };
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&record, rows).unwrap();
        for (said, typed) in [
            ("with an option", &option[..]),
            ("inside the client", &option[..0]),
        ] {
            let store = LocalPoolStore::in_memory();
            for (_, login, _) in &logins {
                store.upsert_account(login.clone()).unwrap();
            }
            let mut config = RunnerConfig::new(client, cwd.as_str());
            config.primer = false;
            config.native_auto_review = true;
            config.approvals.mode = ApprovalMode::Auto;
            config.extra_args = typed.iter().map(|arg| (*arg).to_owned()).collect();
            config.resume = Some(ResumeConversation {
                id: CONVERSATION.into(),
                account: logins[0].1.id.clone(),
            });
            let mut runner = PtySessionRunner::new(config, store);
            runner.remember_what_it_resumes();
            for (what, login, first) in &logins {
                if login.provider != client {
                    // The handoff takes the conversation there, as for a session that was
                    // never opened again.
                    runner.config.resume = None;
                }
                let argv = runner.build_spawn_spec(login, *first).unwrap().argv;
                if !only_plans(&argv, login.provider == client) {
                    edits.push(format!("{client:?}, said {said}, {what}: {argv:?}"));
                }
            }
        }
    }
    assert!(
        edits.is_empty(),
        "these clients may change files:\n{}",
        edits.join("\n")
    );
}

/// A session, and the options of each client that it starts.
struct Session {
    held: super::mode::Held,
}

impl Session {
    fn next(&self, kind: ProviderKind, own: bool, args: &str) -> String {
        let mut args: Vec<_> = args.split_whitespace().map(str::to_owned).collect();
        let reviewed = crate::approvals::leaves_permissions(kind, &args);
        let start = super::mode::Start {
            kind,
            own,
            typed: &[],
            reviewed,
        };
        self.held.settle(&start, &mut args);
        args.join(" ")
    }

    fn starts(&mut self, kind: ProviderKind, own: bool, args: &str) -> String {
        let args = self.next(kind, own, args);
        let argv: Vec<_> = args.split_whitespace().map(str::to_owned).collect();
        self.held.starts(kind, &argv);
        args
    }
}

const CLAUDE_AUTO: &str = "--permission-mode auto";
const CLAUDE_PLAN: &str = "--permission-mode plan";
const CODEX_AUTO: &str = r#"-c sandbox_mode="workspace-write" --ask-for-approval on-request -c approvals_reviewer="auto_review""#;
const CODEX_READS: &str =
    r#"-c sandbox_mode="read-only" --ask-for-approval on-request -c approvals_reviewer="user""#;

/// The person switches with Shift+Tab, and the session goes from one client to the next.
#[test]
fn the_mode_that_the_person_picks_inside_a_client_goes_along() {
    use ProviderKind::{Claude, Codex};
    let mut session = Session {
        held: Default::default(),
    };
    // A new session gets Vapor's own mode, and so does the other client.
    assert_eq!(session.starts(Claude, true, ""), CLAUDE_AUTO);
    session.held.is(Mode::Auto);
    assert_eq!(session.next(Codex, false, ""), CODEX_AUTO);
    // The conversation brings its mode back by itself.
    assert_eq!(session.next(Claude, true, "--resume x"), "--resume x");
    assert!(!session.held.only_reads());

    session.held.is(Mode::Plan);
    assert!(session.held.only_reads());
    let resumed = format!("{CLAUDE_PLAN} --resume x");
    assert_eq!(session.next(Claude, true, "--resume x"), resumed);
    assert_eq!(session.starts(Codex, false, ""), CODEX_READS);
    // Codex says in its own words what it was given. That is no choice.
    session.held.is(Mode::Read);
    assert_eq!(session.starts(Claude, true, "--resume x"), resumed);
    session.held.is(Mode::Plan);

    // The plan is approved.
    session.held.is(Mode::Edit);
    assert!(!session.held.only_reads());
    assert_eq!(
        session.next(Claude, true, "--resume x"),
        "--permission-mode acceptEdits --resume x"
    );
    assert_eq!(
        session.next(Codex, false, ""),
        CODEX_AUTO.replace("auto_review", "user")
    );
}

/// What was typed at the start is the person's word until they pick something else.
#[test]
fn a_later_choice_replaces_the_mode_that_the_session_was_started_with() {
    use ProviderKind::{Claude, Codex};
    let mut session = Session {
        held: Default::default(),
    };
    let typed = "--dangerously-skip-permissions --verbose";
    assert_eq!(session.starts(Claude, true, typed), typed);
    session.held.is(Mode::Free);
    assert_eq!(session.next(Claude, true, typed), typed);
    // Seen in 2.1.357: `--dangerously-skip-permissions` beats a mode that stands beside it.
    session.held.is(Mode::Plan);
    assert_eq!(
        session.next(Claude, true, typed),
        format!("{CLAUDE_PLAN} --allow-dangerously-skip-permissions --verbose")
    );

    let mut session = Session {
        held: Default::default(),
    };
    let typed = "--sandbox read-only -c model_reasoning_effort=high";
    assert_eq!(session.starts(Codex, true, typed), typed);
    session.held.is(Mode::Read);
    session.held.is(Mode::Auto);
    assert_eq!(
        session.next(Codex, true, typed),
        format!("{CODEX_AUTO} -c model_reasoning_effort=high")
    );
    // Codex brings back every detail of its own conversation.
    assert_eq!(
        session.next(Codex, true, &format!("{typed} resume x")),
        "-c model_reasoning_effort=high resume x"
    );
}

/// Claude Code shows manual mode on a login that may not use automatic mode.
#[test]
fn a_login_without_automatic_mode_does_not_end_it_for_the_next_one() {
    let mut session = Session {
        held: Default::default(),
    };
    session.starts(ProviderKind::Claude, true, "");
    session.held.is(Mode::Ask);
    let next = format!("{CLAUDE_AUTO} --resume x");
    assert_eq!(session.next(ProviderKind::Claude, true, "--resume x"), next);
    // The same mode is a choice when the person comes back to it.
    session.held.is(Mode::Plan);
    session.held.is(Mode::Ask);
    assert_eq!(
        session.next(ProviderKind::Claude, true, "--resume x"),
        "--permission-mode default --resume x"
    );
}

/// Seen in 2.1.357: a fork of a conversation in plan mode starts in automatic mode.
#[test]
fn a_fork_of_a_plan_plans() {
    let mut session = Session {
        held: Default::default(),
    };
    session.held.was(Some(Mode::Plan));
    let args = "--resume x --fork-session";
    assert_eq!(
        session.next(ProviderKind::Claude, true, args),
        format!("{CLAUDE_PLAN} {args}")
    );
    assert_eq!(
        session.next(ProviderKind::Codex, true, "fork x"),
        format!("{CODEX_READS} fork x")
    );
    assert_eq!(
        session.next(ProviderKind::Codex, true, "resume x"),
        "resume x"
    );
}

/// The rows at the foot of Claude Code 2.1.357.
#[test]
fn the_foot_of_the_screen_names_the_mode() {
    let rule = "\u{2500}".repeat(40);
    let screen = |foot: &str| {
        [
            "\u{23f8} plan mode on",
            &rule,
            "\u{276f} Type here",
            &rule,
            foot,
        ]
        .map(str::to_owned)
    };
    let read = |kind, foot: &str| super::mode::on_screen(kind, &screen(foot));
    use ProviderKind::{Antigravity, Claude};
    for (foot, mode) in [
        (
            "  \u{23f8} plan mode on (shift+tab to cycle) \u{b7} \u{2190} for agents",
            Some(Mode::Plan),
        ),
        (
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle)",
            Some(Mode::Auto),
        ),
        (
            "  \u{23f5}\u{23f5} accept edits on (shift+tab to cycle)",
            Some(Mode::Edit),
        ),
        (
            "  \u{23f8} manual mode on \u{b7} ? for shortcuts",
            Some(Mode::Ask),
        ),
        (
            "  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)",
            Some(Mode::Free),
        ),
        ("  plan mode on", None),
        ("  Press Ctrl-C again to exit", None),
    ] {
        assert_eq!(read(Claude, foot), mode, "{foot}");
    }
    let foot = "? for shortcuts      plan \u{b7} Gemini 4 Carbon \u{b7} medium";
    assert_eq!(read(Antigravity, foot), Some(Mode::Plan));
    assert_eq!(read(Antigravity, "note \u{b7} Gemini 4"), None);
    // A dialog hides the prompt.
    let dialog = ["\u{276f} 1. Yes", "  2. No", "\u{23f8} plan mode on"].map(str::to_owned);
    assert_eq!(super::mode::on_screen(Claude, &dialog), None);
}

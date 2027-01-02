// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the person chose for a session outlives every client that runs it.

use super::*;
use vapor_proto::dispatch::Started;
use vapor_providers::claude_running::Running;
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
#[derive(Default)]
struct Session {
    held: super::mode::Held,
    named: Option<Mode>,
    /// The person has switched Vapor's review off.
    unreviewed: bool,
}

impl Session {
    fn next(&mut self, kind: ProviderKind, own: bool, args: &str) -> String {
        let mut args: Vec<_> = args.split_whitespace().map(str::to_owned).collect();
        let reviewed = !self.unreviewed && vapor_providers::mode::left_open(kind, &args);
        let start = super::mode::Start {
            kind,
            own,
            typed: &[],
            named: self.named,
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

// [approvals.judge] [sessions.reopen]
#[test]
fn antigravity_defaults_to_auto_only_for_new_conversations() {
    use ProviderKind::Antigravity;
    for args in [
        "--continue=false",
        "-c=0",
        "--continue -continue=F",
        "-i --resume=literal",
        "--prompt-interactive --mode=plan",
        "--project --continue",
        "--future-option=--continue",
        "-- --resume literal",
    ] {
        let mut session = Session::default();
        assert_eq!(
            session.starts(Antigravity, true, args),
            format!("--mode auto {args}")
        );
        assert!(!session.held.only_reads(), "{args}");
    }
    for args in [
        "--continue",
        "-continue=true",
        "-continue=false --continue",
        "--continue=invalid",
        "--c",
        "-r previous",
        "--resume",
        "--conversation=previous --continue=false",
        "-resume previous -i fork",
        "--mode plan",
        "--mode",
        "-mode=accept-edits",
        "-mode=future",
        "-dangerously-skip-permissions=0",
    ] {
        assert_eq!(Session::default().next(Antigravity, true, args), args);
    }
}

/// The person switches with Shift+Tab, and the session goes from one client to the next.
#[test]
fn the_mode_that_the_person_picks_inside_a_client_goes_along() {
    use ProviderKind::{Claude, Codex};
    let mut session = Session::default();
    // A new session gets Vapor's own mode, and so does the other client.
    assert_eq!(session.starts(Claude, true, ""), CLAUDE_AUTO);
    session.held.shown(Mode::Auto);
    assert_eq!(session.next(Codex, false, ""), CODEX_AUTO);
    // The conversation brings its mode back by itself.
    assert_eq!(session.next(Claude, true, "--resume x"), "--resume x");
    assert!(!session.held.only_reads());

    session.held.shown(Mode::Plan);
    assert!(session.held.only_reads());
    let resumed = format!("{CLAUDE_PLAN} --resume x");
    assert_eq!(session.next(Claude, true, "--resume x"), resumed);
    assert_eq!(session.starts(Codex, false, ""), CODEX_READS);
    // Codex says in its own words what it was given. That is no choice.
    session.held.shown(Mode::Read);
    assert_eq!(session.starts(Claude, true, "--resume x"), resumed);
    session.held.shown(Mode::Plan);

    // The plan is approved.
    session.held.shown(Mode::Edit);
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
    let mut session = Session::default();
    let typed = "--dangerously-skip-permissions --verbose";
    assert_eq!(session.starts(Claude, true, typed), typed);
    session.held.shown(Mode::Free);
    assert_eq!(session.next(Claude, true, typed), typed);
    // Seen in 2.1.357: `--dangerously-skip-permissions` beats a mode that stands beside it.
    session.held.shown(Mode::Plan);
    assert_eq!(
        session.next(Claude, true, typed),
        format!("{CLAUDE_PLAN} --allow-dangerously-skip-permissions --verbose")
    );

    let mut session = Session::default();
    let typed = "--sandbox read-only -c model_reasoning_effort=high";
    assert_eq!(session.starts(Codex, true, typed), typed);
    session.held.shown(Mode::Read);
    session.held.shown(Mode::Auto);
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
    let mut session = Session::default();
    session.starts(ProviderKind::Claude, true, "");
    session.held.shown(Mode::Ask);
    let next = format!("{CLAUDE_AUTO} --resume x");
    assert_eq!(session.next(ProviderKind::Claude, true, "--resume x"), next);
    // The same when the conversation was to bring the mode along.
    let mut session = Session::default();
    session.starts(ProviderKind::Claude, true, "");
    session.held.shown(Mode::Auto);
    session.starts(ProviderKind::Claude, true, "--resume x");
    session.held.shown(Mode::Ask);
    assert_eq!(session.next(ProviderKind::Claude, true, "--resume x"), next);
    // The same mode is a choice when the person comes back to it.
    session.held.shown(Mode::Plan);
    session.held.shown(Mode::Ask);
    assert_eq!(
        session.next(ProviderKind::Claude, true, "--resume x"),
        "--permission-mode default --resume x"
    );
}

/// Seen in 2.1.357: a fork of a conversation in plan mode starts in automatic mode.
#[test]
fn a_fork_of_a_plan_plans() {
    let mut session = Session::default();
    session
        .held
        .recorded(ProviderKind::Claude, Some(Mode::Plan), None);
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

/// The first login has no room, or the client goes before it has said a word.
#[test]
fn a_move_before_the_first_word_keeps_what_was_typed() {
    use ProviderKind::{Claude, Codex};
    let mut session = Session {
        named: Some(Mode::Plan),
        ..Session::default()
    };
    assert_eq!(session.next(Codex, false, ""), CODEX_READS);
    let mut session = Session::default();
    assert_eq!(session.starts(Claude, true, CLAUDE_PLAN), CLAUDE_PLAN);
    assert!(session.held.only_reads());
    assert_eq!(session.next(Codex, false, ""), CODEX_READS);
}

/// Codex has no manual mode. The nearest only reads, and the session isn't in that one.
#[test]
fn a_mode_that_one_client_lacks_comes_back_in_the_next() {
    use ProviderKind::{Antigravity, Claude, Codex};
    let mut session = Session::default();
    session.starts(Claude, true, "");
    session.held.shown(Mode::Auto);
    session.held.shown(Mode::Ask);
    assert_eq!(session.starts(Codex, false, ""), CODEX_READS);
    session.held.recorded(Codex, Some(Mode::Read), None);
    assert!(!session.held.only_reads());
    assert_eq!(session.next(Claude, true, ""), "--permission-mode default");
    assert_eq!(session.next(Antigravity, false, ""), "");
}

/// The next client could do more by the settings of its login than this one did. When Vapor's
/// review is off, the person answers there.
#[test]
fn a_session_in_auto_mode_never_gets_a_client_that_may_do_more() {
    use ProviderKind::{Antigravity, Claude, Codex};
    let asks = CODEX_AUTO.replace("auto_review", "user");
    let mut session = Session::default();
    session.starts(Claude, true, "");
    session.held.shown(Mode::Auto);
    session.unreviewed = true;
    assert_eq!(session.next(Antigravity, false, ""), "--mode accept-edits");
    assert_eq!(session.starts(Codex, false, ""), asks);
    session.held.recorded(Codex, Some(Mode::Edit), None);
    // At home the conversation brings its mode back.
    assert_eq!(session.next(Claude, true, "--resume x"), "--resume x");
    assert_eq!(session.next(Codex, false, ""), asks);
    session.unreviewed = false;
    assert_eq!(session.next(Codex, false, ""), CODEX_AUTO);
    // The person's own settings had Claude Code start in it.
    let mut session = Session {
        unreviewed: true,
        ..Session::default()
    };
    assert_eq!(session.starts(Claude, true, ""), "");
    session.held.shown(Mode::Auto);
    assert_eq!(session.next(Codex, false, ""), CODEX_AUTO);
}

// [approvals.person]
/// Claude Code's auto mode allows by itself what is routine, so what it asks isn't. Vapor's
/// review goes on in the other modes, and on a login that has no auto mode.
#[test]
fn only_the_person_answers_what_auto_mode_asks() {
    use ProviderKind::{Claude, Codex};
    let mut session = Session::default();
    session.starts(Claude, true, "--permission-mode auto");
    session.held.shown(Mode::Ask);
    assert_eq!(session.held.only_person(Claude), None);
    session.held.shown(Mode::Auto);
    assert!(session.held.only_person(Claude).is_some());
    session.starts(Codex, false, "");
    session.held.recorded(Codex, None, Some(Mode::Auto));
    assert_eq!(session.held.only_person(Codex), None);
}

/// The record names the mode of the last turn. The screen names the one that the person has
/// switched to since.
#[test]
fn the_screen_outranks_the_record_of_claude_code() {
    use ProviderKind::{Claude, Codex};
    let mut session = Session::default();
    session.starts(Claude, true, "--resume x");
    session.held.recorded(Claude, Some(Mode::Auto), None);
    session.held.shown(Mode::Auto);
    session.held.shown(Mode::Plan);
    session.held.recorded(Claude, None, Some(Mode::Auto));
    assert!(session.held.only_reads());
    // A mode that was typed for a conversation outranks what the conversation had before.
    let mut session = Session::default();
    session.starts(Codex, true, "--sandbox read-only resume x");
    session.held.recorded(Codex, Some(Mode::Auto), None);
    assert!(session.held.only_reads());
    // In a new conversation the first row can already be the person's choice.
    let mut session = Session::default();
    session.starts(Codex, true, "");
    session.held.recorded(Codex, Some(Mode::Read), None);
    assert_eq!(session.next(Claude, false, ""), CLAUDE_PLAN);
}

/// `vapor claude --session <id> --permission-mode plan`
#[test]
fn a_mode_typed_beside_a_session_that_opens_again_replaces_the_saved_one() {
    let words = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
    let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
    config.resume = Some(ResumeConversation {
        id: "12345678-aaaa-4bbb-8ccc-0123456789ab".into(),
        account: AccountId("claude:one".into()),
    });
    config.extra_args = words("--permission-mode plan --model opus");
    config.use_saved_args(words("--model sonnet --permission-mode auto --effort high"));
    assert_eq!(
        config.extra_args,
        words("--effort high --model opus --permission-mode plan")
    );
}

fn words(line: &str) -> Vec<String> {
    line.split(' ').map(str::to_owned).collect()
}

/// The model, the level, and Ultra that a client was started with.
fn given(kind: ProviderKind, argv: &[String]) -> String {
    let runs = super::running::Kept::of(kind, argv);
    let ultra = match argv.concat() {
        args if args.contains(r#""ultracode":true"#) => " with ultracode",
        args if args.contains(r#""ultracode":false"#) => " without",
        _ => "",
    };
    let word = |word: Option<&str>| word.unwrap_or("?").to_owned();
    format!("{} {}{ultra}", word(runs.model()), word(runs.effort()))
}

/// A login of each client, `claude:one` and so on.
fn login(dir: &Path, kind: ProviderKind, name: &str) -> AccountRecord {
    let client = format!("{kind:?}").to_lowercase();
    let id = format!("{client}:{name}");
    let mut login = codex_account(&id, name, &dir.join(id.replace(':', "-")), false);
    login.provider = kind;
    login
}

// [sessions.open] The profile can change between starting Grok and
// reopening its task. Registration must keep the limit without its text.
#[test]
fn grok_registration_keeps_profile_restrictions_even_without_a_model_choice() {
    use crate::approvals::ApprovalMode::{Auto, Off};
    use crate::rex::recovery;
    use crate::swap::settings::{Permissions, Reader};
    use ProviderKind::Grok;
    use vapor_proto::home::{Effort, Family};
    use vapor_providers::grok;

    let dir = tempfile::tempdir().unwrap();
    let login = login(dir.path(), Grok, "one");
    let profile = Path::new(login.config_dir.as_deref().unwrap());
    std::fs::create_dir_all(profile).unwrap();
    let file = profile.join("config.toml");
    for picked in [false, true] {
        let mut config = RunnerConfig::new(Grok, dir.path().to_string_lossy());
        config.approvals.mode = Auto;
        let permissions = Permissions {
            fixed: Some(Auto),
            no_copy: true,
        };
        let reader = Reader::start(&config, permissions, false, None, |_| None).unwrap();
        let initial = reader.request().blocking_recv().unwrap().0;
        config.use_settings(reader, initial);
        if picked {
            let wish = Started::new(Family::Grok, Some(Effort::High));
            config.started = Some((dir.path().to_owned(), wish));
        }
        let saved = recovery::for_registration(&config);
        assert_eq!(saved.permissions, "no-copy:fixed-auto");
        let pending = Runs::pending(Grok);
        let opening = recovery::launched_options(&saved, Grok, Grok, &pending);
        assert_eq!(opening.mode.as_deref(), Some("plan"));
        assert_eq!(opening.permissions, "no-copy:off");
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        assert_ne!(runner.runs(&login), pending);
        assert_eq!(
            recovery::launched_options(&saved, Grok, Grok, &runner.runs(&login)).permissions,
            "no-copy:fixed-auto"
        );
        std::fs::write(&file, "[sandbox]\nprofile='read-only'").unwrap();
        runner.launched(
            Grok,
            &["--model", "grok-4.7", "--effort", "high"].map(String::from),
        );
        runner.chosen.borrow_mut().login_bound = !grok::can_leave_login(&login, dir.path());
        std::fs::remove_file(&file).unwrap();
        assert!(grok::can_leave_login(&login, dir.path()));
        runner.registers(&login, None);
        let runs = runner.registered.borrow();
        assert_eq!(runs.launch.is_some(), picked);
        let registered = recovery::launched_options(&saved, Grok, Grok, &runs);
        assert_eq!(registered.mode.as_deref(), Some("plan"));
        assert_eq!(registered.permissions, "no-copy:off");
        assert!(!registered.retries && !registered.followup && !registered.launch_questions);
        let mut reopen = RunnerConfig::new(Grok, "/work");
        reopen.approvals.mode = Auto;
        let permissions = recovery::apply(&mut reopen, &registered);
        assert_eq!(reopen.approvals.mode, Off);
        assert!(permissions.no_copy && permissions.fixed.is_none());
        assert!(only_plans(&reopen.extra_args, false));
    }
}

// [limit.other-client]
/// The person's model, level, and Ultra go along to every client, and the way back leads to
/// the same ones. It makes no difference whether they were typed or picked in the client.
#[test]
fn a_session_is_the_same_in_another_client_and_back_home() {
    use ProviderKind::{Antigravity, Claude, Codex};
    let dir = tempfile::tempdir().unwrap();
    let astra =
        |level: &str| format!("--model gpt-6.3-astra -c model_reasoning_effort=\"{level}\"");
    let ultracode = r#"--model claude-opus-5-6 --effort max --settings {"ultracode":true}"#;
    let without = r#"--model claude-opus-5-6 --effort max --settings {"ultracode":false}"#;
    for (home, chose, runs) in [
        (
            Claude,
            ultracode.to_owned(),
            [
                "claude-opus-5-6 max with ultracode",
                "gpt-6.3-astra ultra",
                "gemini-4-neon-xhigh xhigh",
            ],
        ),
        (
            Claude,
            without.to_owned(),
            [
                "claude-opus-5-6 max without",
                "gpt-6.3-astra max",
                "gemini-4-neon-xhigh xhigh",
            ],
        ),
        (
            Claude,
            "--model claude-haiku-5-5 --effort low".into(),
            [
                "claude-haiku-5-5 low",
                "gpt-6.3-astra medium",
                "gemini-4-neon-medium medium",
            ],
        ),
        (
            Codex,
            astra("ultra"),
            [
                "opus max with ultracode",
                "gpt-6.3-astra ultra",
                "gemini-4-neon-xhigh xhigh",
            ],
        ),
        // Codex names no switch beside a level, so the session is without it elsewhere.
        (
            Codex,
            astra("high"),
            [
                "opus high without",
                "gpt-6.3-astra high",
                "gemini-4-neon-high high",
            ],
        ),
    ] {
        for picked in [false, true] {
            let mut config = RunnerConfig::new(home, dir.path().to_string_lossy());
            config.primer = false;
            if !picked {
                config.extra_args = words(&chose);
            }
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            if picked {
                let kept = super::running::Kept::of(home, &words(&chose));
                runner.kept.borrow_mut().insert(home, kept);
            }
            for kind in [Codex, Antigravity, Claude, Codex, Claude, Antigravity, home] {
                let argv = runner.build_spawn_spec(&login(dir.path(), kind, "one"), false);
                let at = [Claude, Codex, Antigravity].iter().position(|k| *k == kind);
                assert_eq!(
                    given(kind, &argv.unwrap().argv),
                    runs[at.unwrap()],
                    "{home:?} with {chose}, picked: {picked}, in {kind:?}"
                );
            }
        }
    }
    // Nobody said what this session runs, so each client starts as its login has it.
    let mut config = RunnerConfig::new(Claude, dir.path().to_string_lossy());
    config.primer = false;
    let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
    let argv = runner.build_spawn_spec(&login(dir.path(), Codex, "one"), false);
    assert_eq!(given(Codex, &argv.unwrap().argv), "? ?");
}

// [limit.other-client]
/// A login on the way has less than the session needs. It runs the strongest that it has, the
/// pane says which, and the next login gets the session as it was.
#[test]
fn a_weaker_login_in_another_client_changes_nothing_for_the_next_one() {
    use ProviderKind::{Claude, Codex};
    use vapor_proto::home::{Effort, Family};
    let dir = tempfile::tempdir().unwrap();
    let all = &["low", "high", "max", "ultra"];
    offers(
        dir.path(),
        &[
            ("codex:less", "sol", "gpt-6.2-sol", &["low", "high"]),
            ("codex:all", "astra", "gpt-6.3-astra", all),
        ],
    );
    let mut config = RunnerConfig::new(Claude, dir.path().to_string_lossy());
    config.primer = false;
    config.started = Some((
        dir.path().to_owned(),
        Started {
            ultra: Some(true),
            ..Started::new(Family::Opus, Some(Effort::Max))
        },
    ));
    let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
    let start = |kind, name: &str| {
        let argv = runner.build_spawn_spec(&login(dir.path(), kind, name), false);
        given(kind, &argv.unwrap().argv)
    };
    let says = |model: &str, effort: &str| {
        let ran = vapor_providers::claude_running::Running {
            model: Some(model.into()),
            effort: Some(effort.into()),
            ..Default::default()
        };
        let mut kept = runner.kept.borrow_mut();
        let kept = kept.entry(Codex).or_default();
        kept.fill(&ran);
        kept.take_in(&ran);
    };
    assert_eq!(start(Codex, "less"), "gpt-6.2-sol high");
    let line = runner.switched_to(Claude, &login(dir.path(), Codex, "less"));
    assert!(line.contains("gpt-6.2-sol at high"), "{line}");
    says("gpt-6.2-sol", "high");
    assert_eq!(start(Codex, "all"), "gpt-6.3-astra ultra");
    says("gpt-6.3-astra", "ultra");
    assert_eq!(start(Claude, "one"), "opus max with ultracode");
    // What the person picks in Codex goes on there.
    assert_eq!(start(Codex, "all"), "gpt-6.3-astra ultra");
    says("gpt-6.3-astra", "low");
    assert_eq!(start(Codex, "all"), "gpt-6.3-astra low");
}

/// An update takes a running session over from the release before, whose message doesn't say
/// what the client runs with. The client's own record does.
#[test]
fn a_session_that_an_update_takes_over_keeps_the_model_and_level_it_runs_with() {
    use ProviderKind::{Claude, Codex};
    let dir = unique_temp_dir("taken-over");
    let cwd = dir.to_string_lossy().into_owned();
    let claude = [
        serde_json::json!({"type":"user","permissionMode":"auto",
            "message":{"role":"user","content":"Change it."}}),
        serde_json::json!({"type":"attachment",
            "attachment":{"type":"ultra_effort_enter","reminderType":"full"}}),
        serde_json::json!({"type":"assistant","effort":"max",
            "message":{"role":"assistant","model":"claude-opus-5-6"}}),
    ];
    let codex = [serde_json::json!({"type":"turn_context",
        "payload":{"cwd":cwd,"model":"gpt-6.3-astra","effort":"max"}})];
    for (home, rows, typed, runs) in [
        (
            Claude,
            &claude[..],
            "--model sonnet --effort high",
            ["claude-opus-5-6 max with ultracode", "gpt-6.3-astra ultra"],
        ),
        (
            Codex,
            &codex[..],
            "--model gpt-6.2-sol",
            ["opus max without", "gpt-6.3-astra max"],
        ),
    ] {
        let running = login(&dir, home, "one");
        let profile = PathBuf::from(running.config_dir.as_deref().unwrap());
        let record = match home {
            Claude => vapor_providers::claude::conversation_path(&profile, &cwd, CONVERSATION),
            _ => profile.join(format!(
                "sessions/2026/12/22/rollout-2026-12-22T12-00-00-{CONVERSATION}.jsonl"
            )),
        };
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&record, rows).unwrap();
        let mut config = RunnerConfig::new(home, cwd.as_str());
        config.primer = false;
        config.extra_args = words(typed);
        // The message had no more than this about what runs.
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        runner.follow(&running, CONVERSATION, super::running::STEP);
        for (kind, runs) in [Claude, Codex].into_iter().zip(runs) {
            let argv = runner.build_spawn_spec(&login(&dir, kind, "two"), false);
            assert_eq!(given(kind, &argv.unwrap().argv), runs, "{home:?}, {kind:?}");
        }
    }
}

// [sessions.options]
/// Antigravity has one choice of a model for all sessions, and `/model` in any of them changes
/// it. So each session goes on with the model of its own last answers, whether Vapor saw them
/// arrive or finds them in the record later. The turn that Vapor runs once on Opus at Gemini's
/// limit is nobody's choice, and the record doesn't tell it from others.
#[test]
fn an_antigravity_session_goes_on_with_its_own_model() {
    let dir = unique_temp_dir("agy-model");
    let one = login(&dir, ProviderKind::Antigravity, "one");
    let record = Path::new(one.config_dir.as_deref().unwrap()).join(format!(
        "brain/{CONVERSATION}/.system_generated/logs/transcript.jsonl"
    ));
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    let runner = |resume: bool| {
        let mut config = RunnerConfig::new(ProviderKind::Antigravity, dir.to_string_lossy());
        config.primer = false;
        config.resume = resume.then(|| ResumeConversation {
            id: CONVERSATION.into(),
            account: one.id.clone(),
        });
        let store = LocalPoolStore::in_memory();
        store.upsert_account(one.clone()).unwrap();
        PtySessionRunner::new(config, store)
    };
    let runs = |runner: &PtySessionRunner<LocalPoolStore>| {
        let argv = runner.build_spawn_spec(&one, false).unwrap().argv;
        given(ProviderKind::Antigravity, &argv)
    };
    let (gemini, opus) = ("gemini-4-neon-high", "claude-opus-5-5-high");
    let running = runner(false);
    let mut rows = String::new();
    for (words, model, after) in [
        ("Export it.", gemini, format!("{gemini} high")),
        (CONTINUE_PROMPT, opus, format!("{gemini} high")),
        ("Go on.", gemini, format!("{gemini} high")),
        ("Use this one.", opus, format!("{opus} high")),
    ] {
        // As version 1.6.3 writes them.
        let content = format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>");
        for row in [
            serde_json::json!({"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE",
                "content":content}),
            serde_json::json!({"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE",
                "model":model,"content":"Done."}),
        ] {
            rows.push_str(&format!("{row}\n"));
            fs::write(&record, &rows).unwrap();
            running.follow(&one, CONVERSATION, super::running::STEP);
        }
        assert_eq!(runs(&running), after, "it runs, after {words:?}");
        let again = runner(true);
        again.remember_what_it_resumes();
        assert_eq!(runs(&again), after, "it opens again, after {words:?}");
    }
}

/// Claude Code prefers each of these to the login in its folder, and the level in the shell to
/// the one that its options name. The commands that the agent runs have all of them.
#[test]
fn a_key_in_the_shell_does_not_pay_and_the_agents_commands_have_it() {
    const TEST: &str =
        "swap::tests::wish::a_key_in_the_shell_does_not_pay_and_the_agents_commands_have_it";
    const OPTIONS: &str = "VAPOR_TEST_SHELL_KEYS";
    const SAY: &str = r#"printf '%s:%s,%s,%s,%s,%s;\r\n' "$1" "${ANTHROPIC_API_KEY-none}" "${ANTHROPIC_AUTH_TOKEN-none}" "${CLAUDE_CODE_OAUTH_TOKEN-none}" "${CLAUDE_CODE_EFFORT_LEVEL-none}" "${FROM_OWN-none}""#;
    let Some(options) = std::env::var_os(OPTIONS) else {
        const LOGIN: &str = "none,none,none,none,none";
        for (service, options, client, says_so) in [
            ("https://api.anthropic.com", "--effort max", LOGIN, true),
            // A program can read what this one prints.
            ("", "--effort max -p hello", LOGIN, false),
            // The person chose who pays, so everything stays as it is.
            (
                "https://gateway.example",
                "--effort max",
                "key,token,login,none,none",
                false,
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let own = home.path().join("own.sh");
            fs::write(&own, "export FROM_OWN=yes\n").unwrap();
            let ended = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env_clear()
                .env(OPTIONS, options)
                .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
                .env("HOME", home.path())
                .env("ANTHROPIC_API_KEY", "key")
                .env("ANTHROPIC_AUTH_TOKEN", "token")
                .env("CLAUDE_CODE_OAUTH_TOKEN", "login")
                .env("ANTHROPIC_BASE_URL", service)
                .env("CLAUDE_CODE_EFFORT_LEVEL", "low")
                .env("CLAUDE_ENV_FILE", &own)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&ended.stdout);
            assert!(ended.status.success(), "{said}");
            assert!(said.contains(&format!("CLIENT:{client};")), "{said}");
            assert!(said.contains("COMMAND:key,token,login,none,yes;"), "{said}");
            let told = said.contains(vapor_providers::claude_payer::NOTICE);
            assert_eq!(told, says_so, "{said}");
        }
        return;
    };
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    write_script(
        &home.join("claude"),
        &format!(
            r#"#!/bin/sh
if [ "$1 $2" = "auth status" ]; then
    echo '{{"loggedIn":true,"authMethod":"claude.ai","email":"ann@example.com"}}'
    exit 0
fi
say() {{ {SAY}; }}
say CLIENT
. "$CLAUDE_ENV_FILE"
say COMMAND
"#
        ),
    );
    let store = LocalPoolStore::in_memory();
    store
        .upsert_account(login(&home, ProviderKind::Claude, "one"))
        .unwrap();
    let mut config = RunnerConfig::new(ProviderKind::Claude, home.to_string_lossy());
    config.extra_args = words(options.to_str().unwrap());
    let out = BufWriter::default();
    PtySessionRunner::new(config, store)
        .run_with_writer(out.clone(), None)
        .unwrap();
    println!("{}", out.text());
}

// [sessions.open]
#[test]
fn a_grok_resume_cannot_open_a_conversation_with_a_live_writer() {
    let mut config = RunnerConfig::new(ProviderKind::Grok, "/project");
    config.extra_args = words(&format!("-r {CONVERSATION}"));
    let mut runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
    assert_eq!(runner.opens_it_alone(), Ok(()));
    runner.open_in = Some(Box::new(|id| {
        (id == CONVERSATION).then(|| "Test the build".into())
    }));
    assert!(runner.opens_it_alone().is_err());
}

/// `--continue` opens the last conversation of the folder as it ran, whichever login has it. If
/// the person chose a login, it is the last one there.
#[test]
fn the_last_conversation_goes_on_as_it_ran_whichever_login_has_it() {
    use ProviderKind::Claude;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let [one, two] = ["one", "two"].map(|name| login(dir.path(), Claude, name));
    let older = "01a29d9f-6a00-7222-8333-000000000000";
    for (login, id, age, effort, ultra) in [
        (&one, older, 60, "medium", "ultra_effort_exit"),
        (&two, CONVERSATION, 0, "max", "ultra_effort_enter"),
    ] {
        let folder = Path::new(login.config_dir.as_deref().unwrap());
        let path = claude::conversation_path(folder, cwd, id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rows = [
            json!({"type": "user", "message": {"role": "user", "content": "Paint the door."}}),
            json!({"type": "attachment", "attachment": {"type": ultra}}),
            json!({"type": "assistant", "effort": effort, "message": {"model": "claude-opus-5-6"}}),
        ];
        let rows = rows.map(|mut row| {
            row["sessionId"] = id.into();
            row["cwd"] = cwd.into();
            format!("{row}\n")
        });
        fs::write(&path, rows.concat()).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    }
    for (chosen, id, runs) in [
        (Some(&one), older, "claude-opus-5-6 medium"),
        // This start copies the conversation to the first login.
        (None, CONVERSATION, "claude-opus-5-6 max with ultracode"),
    ] {
        let store = LocalPoolStore::in_memory();
        for login in [&one, &two] {
            store.upsert_account(login.clone()).unwrap();
        }
        let mut config = RunnerConfig::new(Claude, cwd);
        config.primer = false;
        config.extra_args = words("--continue");
        config.pin_initial_provider = true;
        config.first_login = chosen.map(|login| login.id.clone());
        let mut runner = PtySessionRunner::new(config, store);
        assert_eq!(runner.name_what_continues(), Ok(None));
        assert_eq!(runner.opens_it_alone(), Ok(()));
        runner.open_in = Some(Box::new(move |open| (open == id).then(String::new)));
        assert!(runner.opens_it_alone().is_err(), "a session has it open");
        runner.remember_what_it_resumes();
        let argv = runner.build_spawn_spec(&one, true).unwrap().argv;
        assert!(given(Claude, &argv).starts_with(runs), "{argv:?}");
        assert!(
            argv.windows(2).any(|two| two == ["--resume", id]),
            "{argv:?}"
        );
    }
}

/// A session on its way from login to login. Each client writes its record as the installed
/// one does.
struct Walk {
    dir: tempfile::TempDir,
    runner: PtySessionRunner<LocalPoolStore>,
    client: LivePty,
    /// Where each client wrote last.
    records: BTreeMap<ProviderKind, PathBuf>,
    /// What the last client was started with.
    argv: Vec<String>,
    /// For how many folders something answers there.
    answers: usize,
    /// What the daemon was told, the newest last.
    said: Arc<Mutex<Vec<Runs>>>,
}

/// One stop: the login, what its client is started with, and what happens in there. `runs` is a
/// turn, `picks` is Codex's own menu, and `/model opus = Opus 5.6` is a command of Claude Code
/// with the name that it answers. `again claude:one` means that the person closed the session
/// there and opens it again.
type Stop<'a> = (&'a str, &'a str, &'a str);

fn stop(name: &str) -> (ProviderKind, &str) {
    let (client, own) = name.split_once(':').unwrap();
    let kind = match client {
        "claude" => ProviderKind::Claude,
        "codex" => ProviderKind::Codex,
        _ => ProviderKind::Antigravity,
    };
    (kind, own)
}

impl Walk {
    /// Every login of a client has the same models here, but for `old`, which has only an older
    /// release, and `new`, which never answered.
    fn starts(kind: ProviderKind, start: Started) -> Self {
        Self::new(kind, Some(start), Vec::new())
    }

    fn by_hand(kind: ProviderKind, options: &str) -> Self {
        Self::new(kind, None, words(options))
    }

    fn new(kind: ProviderKind, start: Option<Started>, options: Vec<String>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let steps = ["low", "medium", "high", "xhigh", "max"];
        let with_ultra = [&steps[..], &["ultra"]].concat();
        let claude = |opus: &str| {
            serde_json::json!([
                {"family": "opus", "release": opus, "efforts": steps},
                {"family": "sonnet", "release": "claude-sonnet-5-6", "efforts": steps},
            ])
        };
        let codex = serde_json::json!([
            {"family": "astra", "release": "gpt-6.3-astra", "efforts": ([&with_ultra[..], &["persistent"]].concat())},
            {"family": "sol", "release": "gpt-6.2-sol", "efforts": with_ultra},
        ]);
        let mut lists = serde_json::json!({});
        for (login, offers) in [
            ("claude:one", claude("claude-opus-5-6")),
            ("claude:two", claude("claude-opus-5-6")),
            ("claude:old", claude("claude-opus-5-5")),
            ("codex:one", codex.clone()),
            ("codex:two", codex),
        ] {
            let mut offers = offers;
            for offer in offers.as_array_mut().unwrap() {
                offer["login"] = login.into();
            }
            lists[login] = serde_json::json!({
                "folder": "", "program": "", "asked": 1, "read": 1, "offers": offers,
            });
        }
        let cache = dir.path().join(".cache/vapor");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("models.json"), lists.to_string()).unwrap();
        let mut config = RunnerConfig::new(kind, dir.path().to_string_lossy());
        config.started = start.map(|start| (dir.path().to_owned(), start));
        config.extra_args = options;
        let said = Arc::default();
        Self {
            runner: Self::runner(config, &said),
            client: idle_handoff_client().0,
            records: BTreeMap::new(),
            argv: Vec::new(),
            answers: 0,
            said,
            dir,
        }
    }

    fn runner(
        mut config: RunnerConfig,
        said: &Arc<Mutex<Vec<Runs>>>,
    ) -> PtySessionRunner<LocalPoolStore> {
        config.primer = false;
        let store = LocalPoolStore::in_memory();
        for name in [
            "claude:one",
            "claude:two",
            "claude:old",
            "codex:one",
            "codex:two",
            "agy:one",
            "agy:two",
        ] {
            let (kind, own) = stop(name);
            let login = login(Path::new(&config.cwd), kind, own);
            store.upsert_account(login).unwrap();
        }
        let said = Arc::clone(said);
        PtySessionRunner::new(config, store)
            .with_launch_callback(move |_, _, _, _, _, runs| said.lock().unwrap().push(runs))
    }

    /// The wrapper ends, and only what the daemon was told is left of it.
    fn opens_again(&mut self, login: &AccountRecord) {
        use crate::rex::recovery;
        let runs = self.said.lock().unwrap().pop().unwrap();
        let old = &self.runner.config;
        let saved = recovery::for_registration(old);
        let mut saved = recovery::launched_options(&saved, old.provider, login.provider, &runs);
        let task = serde_json::from_value(serde_json::json!({
            "id": "one", "prompt": "", "title": "", "provider": login.provider, "cwd": old.cwd,
            "project": "", "rex_session": "", "state": "launching", "headline": "",
            "created_at_secs": 1, "updated_at_secs": 1,
            "facets": {Started::FACET: runs.choice.unwrap().kept_up()},
        }));
        let mut config = RunnerConfig::new(login.provider, old.cwd.as_str());
        config.resume = Some(ResumeConversation {
            id: CONVERSATION.into(),
            account: login.id.clone(),
        });
        config.take_choice(self.dir.path().to_owned(), &task.unwrap(), Some(&mut saved));
        recovery::apply(&mut config, &saved);
        self.runner = Self::runner(config, &self.said);
        self.runner.remember_what_it_resumes();
    }

    fn goes(&mut self, stops: &[Stop]) {
        for (at, (name, expected, happens)) in stops.iter().enumerate() {
            let again = name.strip_prefix("again ");
            let (kind, own) = stop(again.unwrap_or(name));
            let login = login(self.dir.path(), kind, own);
            if again.is_some() {
                self.opens_again(&login);
            }
            // Vapor looks for the file of an Antigravity conversation in the real home folder.
            let first = again.is_some() && kind != ProviderKind::Antigravity;
            let spec = self.runner.build_spawn_spec(&login, first);
            let mut argv = spec.unwrap().argv;
            assert_eq!(given(kind, &argv), *expected, "stop {at}: {name}");
            self.argv.clone_from(&argv);
            let profile = PathBuf::from(login.config_dir.as_deref().unwrap());
            let cwd = self.runner.config.cwd.clone();
            let record = match kind {
                ProviderKind::Grok => unreachable!("only clients with line-oriented transcripts"),
                ProviderKind::Claude => {
                    vapor_providers::claude::conversation_path(&profile, &cwd, CONVERSATION)
                }
                ProviderKind::Codex => profile.join(format!(
                    "sessions/2026/12/22/rollout-2026-12-22T12-00-00-{CONVERSATION}.jsonl"
                )),
                ProviderKind::Antigravity => profile.join(format!(
                    "brain/{CONVERSATION}/.system_generated/logs/transcript.jsonl"
                )),
            };
            fs::create_dir_all(record.parent().unwrap()).unwrap();
            // The conversation goes along to the next login of the same client.
            let before = self.records.insert(kind, record.clone());
            if let Some(before) = before.filter(|before| before.exists()) {
                if before != record {
                    fs::write(&record, fs::read(before).unwrap()).unwrap();
                }
                let open = if kind == ProviderKind::Claude {
                    "--resume"
                } else {
                    "resume"
                };
                argv.extend([open.to_owned(), CONVERSATION.to_owned()]);
            }
            self.answers = self.runner.launched(kind, &argv).len();
            self.runner.registers(&login, Some(CONVERSATION));
            self.client.account = login.clone();
            self.client.provider = kind;
            self.client.native_id = Some(CONVERSATION.into());
            let follow = || {
                let later = Instant::now() + Duration::from_secs(1);
                self.runner.follow_running(&self.client, later);
            };
            for line in happens.split("; ").filter(|line| !line.is_empty()) {
                follow();
                let mut file = fs::File::options()
                    .create(true)
                    .append(true)
                    .open(&record)
                    .unwrap();
                if kind == ProviderKind::Codex && file.metadata().unwrap().len() == 0 {
                    let first = serde_json::json!({"timestamp": "2026-12-22T12:00:00.000Z",
                        "type": "session_meta", "payload": {"id": CONVERSATION, "cwd": cwd,
                            "source": "cli", "model_provider": "openai"}});
                    writeln!(file, "{first}").unwrap();
                }
                for row in rows(kind, line) {
                    writeln!(file, "{row}").unwrap();
                }
            }
            follow();
            // The daemon knows everything, and hears it once.
            let count = self.said.lock().unwrap().len();
            follow();
            let said = self.said.lock().unwrap();
            assert_eq!(said.len(), count, "stop {at}: {name}");
            assert_eq!(*said.last().unwrap(), self.runner.runs(&login));
        }
    }
}

/// Claude Code asks about each folder of `--add-dir` that its login doesn't trust, at every
/// start. Seen in 2.1.357, also for a folder that the person had allowed in the conversation.
/// Nobody sees that question after a move, so Vapor answers it with the yes that they gave in
/// this session. Without one, the folder stays closed and the session moves.
#[test]
fn a_typed_folder_goes_along_with_the_yes_that_the_person_gave() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let app = dir.join("app");
    for folder in ["app/docs", "known/library", "new"] {
        fs::create_dir_all(dir.join(folder)).unwrap();
    }
    let claude = login(&app, ProviderKind::Claude, "one");
    let profile = PathBuf::from(claude.config_dir.as_deref().unwrap());
    fs::create_dir_all(&profile).unwrap();
    let known = dir.join("known").to_string_lossy().into_owned();
    let trusts = serde_json::json!({"projects": {known: {"hasTrustDialogAccepted": true}}});
    fs::write(profile.join(".claude.json"), trusts.to_string()).unwrap();
    for (typed, goes_along) in [
        ("--add-dir ../known/library docs", None),
        ("--add-dir=docs", None),
        ("--add-dir ../new", Some("")),
        ("--add-dir=../new", Some("")),
        ("--add-dir=../not-there", Some("")),
        (
            "--add-dir ../new ../known/library",
            Some("--add-dir ../known/library"),
        ),
    ] {
        let mut config = RunnerConfig::new(ProviderKind::Claude, app.to_string_lossy());
        config.extra_args = words(&format!("--ide {typed} --verbose"));
        let mut runner = Walk::runner(config, &Arc::default());
        let start = |runner: &PtySessionRunner<LocalPoolStore>, first| {
            let start = runner.build_spawn_spec_with_hook(&claude, first).unwrap();
            let argv = start.0.argv.join(" ");
            let (_, after) = argv.split_once("--ide").unwrap();
            let (folders, _) = after.split_once(" --verbose").unwrap();
            (folders.trim().to_owned(), start.2)
        };
        // The person sees what the first client asks.
        assert_eq!(start(&runner, true), (typed.to_owned(), None));
        let notice = goes_along.map(|_| super::mode::LEFT_OUT);
        let without = (goes_along.unwrap_or(typed).to_owned(), notice);
        assert_eq!(start(&runner, false), without, "{typed}");

        // The client had it open, so they said yes.
        let open = Running {
            open: Some(vec![dir.join("new").to_string_lossy().into_owned()]),
            ..Running::default()
        };
        runner.heard(&claude, &Running::default(), &open);
        if typed.contains("../new") {
            assert_eq!(start(&runner, false), (typed.to_owned(), None));
        }
        runner.config.auto_approve_folder = false;
        assert_eq!(start(&runner, false), without, "{typed}");
    }
}

/// Claude Code forgets a folder that the person added when it ends. No login here trusts the
/// folder. Their yes holds for the session until they take the folder out.
#[test]
fn a_folder_that_the_person_adds_stays_open_until_they_take_it_out() {
    use ProviderKind::{Antigravity, Claude, Codex};
    let start = start(
        vapor_proto::home::Family::Opus,
        vapor_proto::home::Effort::High,
        false,
    );
    let mut walk = Walk::starts(Claude, start);
    let elsewhere = tempfile::tempdir().unwrap();
    let library = elsewhere.path().canonicalize().unwrap().join("the library");
    fs::create_dir(&library).unwrap();
    let library = library.to_string_lossy().into_owned();
    let option = format!("--add-dir={library}");
    let opus = "claude-opus-5-6 high without";
    let adds = format!(
        "runs claude-opus-5-6 high; /add-dir {library}; /add-dir /not/there; open {library}"
    );
    let takes_out = format!("/permissions {library}");
    let nothing: &[&String] = &[];
    for (stop, runs, happens, folders) in [
        ("claude:one", opus, &*adds, nothing),
        ("claude:two", opus, "", &[&option][..]),
        ("again claude:two", opus, "", &[&option]),
        // Nothing says here that Codex may write.
        ("codex:one", "gpt-6.3-astra high", "", nothing),
        ("claude:one", opus, &takes_out, &[&option]),
        ("claude:two", opus, "", nothing),
        ("again claude:one", opus, "", nothing),
    ] {
        walk.goes(&[(stop, runs, happens)]);
        let given = walk.argv.iter().filter(|arg| arg.starts_with("--add-dir"));
        assert_eq!(given.collect::<Vec<_>>(), folders, "{stop}");
        assert_eq!(walk.answers, folders.len(), "{stop}");
    }

    let added = |folders: &[&str]| Running {
        folders: folders.iter().map(|&folder| folder.into()).collect(),
        ..Running::default()
    };
    let mut held = super::mode::Held::default();
    held.folders_said(&Running::default(), &added(&[&library, "docs"]), &[]);
    let with = |kind, line: &str| {
        let mut args = words(line);
        held.open_folders(kind, "/", &mut args);
        args.join(" ")
    };
    for (kind, line) in [
        (Claude, "--resume x --permission-mode plan"),
        (Antigravity, "--conversation x"),
        (Codex, "-c sandbox_mode=\"workspace-write\""),
    ] {
        assert_eq!(with(kind, line), format!("{option} {line}"));
    }
    let mut args = vec![option.clone()];
    held.open_folders(Claude, "/", &mut args);
    assert_eq!(args, [option]);
    // It brings the folders of a conversation back, and refuses to fork one beside the option.
    // A new one ends at once if it may only read.
    let reads = "-c sandbox_mode=\"read-only\"";
    for line in ["resume x", "fork x", reads, "--model x"] {
        assert_eq!(with(Codex, line), line);
    }
}

/// Settings can open a folder too, and that is nobody's yes. A no takes back an earlier yes.
#[test]
fn only_the_person_says_yes_to_a_folder() {
    let library = || vec!["/work/library".to_owned()];
    let open = |folders: Vec<String>| Running {
        open: Some(folders),
        ..Running::default()
    };
    let none = Running::default();
    let mut held = super::mode::Held::default();
    held.folders_said(&none, &open(library()), &[]);
    assert!(held.passes(library()).is_empty());
    held.folders_said(&none, &open(library()), &library());
    assert_eq!(held.passes(library()), library());
    // What another client had open before says nothing about this one.
    held.folders_said(&open(Vec::new()), &none, &library());
    assert_eq!(held.passes(library()), library());
    held.folders_said(&none, &open(Vec::new()), &library());
    assert!(held.passes(library()).is_empty());
}

/// The same question on the same screen gets a key only for a folder with the person's yes.
#[test]
fn a_question_about_another_added_folder_gets_no_key() {
    use vapor_vt::samples::{CLAUDE_ADDED_FOLDER_QUESTION, FOLDER};
    let (long, short) = (Duration::from_secs(20), Duration::from_millis(300));
    for (enabled, folder, time, key) in [
        (true, FOLDER, long, "\u{1b}[B"),
        (true, "/tmp/vapor-fixture/other", short, ""),
        (false, FOLDER, short, ""),
    ] {
        let (mut pty, reader, written, pace) = idle_handoff_client();
        let folders = vec![folder.to_owned()];
        pty.adds = vec![AddedAnswerer::new(enabled, folders, Instant::now(), pace)];
        let question = CLAUDE_ADDED_FOLDER_QUESTION.into();
        reader.send(PtyEvent::Output(question)).unwrap();
        let result = wait_for_replacement_admission(
            &mut pty,
            time,
            &SessionApproval::new(true),
            FolderAnswerer::finished(Instant::now()),
            |_, _| written.text().is_empty(),
        );
        assert!(!matches!(result, AdmissionResult::Admitted));
        assert_eq!(written.text(), key, "{folder}, {enabled}");
    }
}

// [settings.now]
/// No login's own settings let a client pay, or go on after a limit, without the person. What
/// they typed for this session holds.
#[test]
fn a_client_asks_before_it_pays_or_goes_on() {
    use ProviderKind::{Claude, Codex};
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join(vapor_proto::settings::Saved::FILE);
    fs::create_dir_all(saved.parent().unwrap()).unwrap();
    fs::write(&saved, r#"{"continue-turns":false}"#).unwrap();
    let typed = r#"{"autoContinueAtUsageLimit":true}"#;
    for (kind, mission, typed, asks) in [
        (Claude, false, &["--settings", typed][..], [Some(true); 2]),
        (Claude, false, &[], [Some(true), Some(false)]),
        // A mission goes on whatever the person set for their own sessions.
        (Claude, true, &[], [Some(true), None]),
        (Codex, false, &[], [None, None]),
    ] {
        let mut config = RunnerConfig::new(kind, dir.path().to_string_lossy());
        config.extra_args = typed.iter().map(|word| (*word).to_owned()).collect();
        let (choices, home) = (Default::default(), Some(dir.path().to_owned()));
        let reader = settings::Reader::start(&config, choices, mission, home, |_| None).unwrap();
        let initial = reader.request().blocking_recv().unwrap().0;
        config.use_settings(reader, initial);
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
        let one = login(dir.path(), kind, "one");
        let argv = runner.build_spawn_spec(&one, true).unwrap().argv;
        let at = argv.iter().rposition(|word| word == "--settings");
        let given: serde_json::Value = at.map_or_else(Default::default, |at| {
            serde_json::from_str(&argv[at + 1]).unwrap()
        });
        let keys = ["fastModePerSessionOptIn", "autoContinueAtUsageLimit"];
        assert_eq!(keys.map(|key| given[key].as_bool()), asks, "{argv:?}");
    }
}

/// What a client writes down for one thing that happens.
fn rows(kind: ProviderKind, line: &str) -> Vec<serde_json::Value> {
    use serde_json::json;
    let words: Vec<_> = line.split(' ').collect();
    let command = |name: &str, args: &str, says: String| {
        let command = format!(
            "<command-name>/{name}</command-name>\n            \
             <command-message>{name}</command-message>\n            \
             <command-args>{args}</command-args>"
        );
        let says = format!("<local-command-stdout>{says}</local-command-stdout>");
        let row = |text| {
            json!({"type": "user", "rowSource": "local",
                "message": {"role": "user", "content": text}})
        };
        vec![row(command), row(says)]
    };
    match (kind, &words[..]) {
        (ProviderKind::Codex, ["runs", model, effort]) => vec![json!({"type": "turn_context",
            "payload": {"model": model, "effort": effort}})],
        (ProviderKind::Codex, ["picks", model, effort]) => vec![json!({"type": "event_msg",
            "payload": {"type": "thread_settings_applied", "thread_id": CONVERSATION,
                "thread_settings": {"model": model, "reasoning_effort": effort}}})],
        // Vapor's own words have an Opus answer them once.
        (ProviderKind::Antigravity, [how @ ("runs" | "once"), model]) => {
            let words = if *how == "once" {
                CONTINUE_PROMPT
            } else {
                "Go on."
            };
            let content = format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>");
            vec![
                json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "content": content}),
                json!({"type": "PLANNER_RESPONSE", "source": "MODEL", "model": model}),
            ]
        }
        (ProviderKind::Claude, ["runs", model, effort]) => vec![json!({"type": "assistant",
            "effort": effort, "message": {"role": "assistant", "model": model}})],
        (ProviderKind::Claude, ["/effort", "ultracode"]) => command(
            "effort",
            "ultracode",
            "Ultracode on (this session only): dynamic workflows on every task. Effort stays \
             max."
                .into(),
        ),
        (ProviderKind::Claude, ["/effort", level]) => command(
            "effort",
            level,
            format!("Set effort level to {level} (this session only): Longer thinking."),
        ),
        (ProviderKind::Claude, ["/add-dir", ..]) => {
            let folder = &line["/add-dir ".len()..];
            let says = format!(
                "Added \u{1b}[1m{folder}\u{1b}[22m as a working directory for this session"
            );
            command("add-dir", folder, says)
        }
        (ProviderKind::Claude, ["/permissions", ..]) => {
            let folder = &line["/permissions ".len()..];
            let says = format!("Removed directory \u{1b}[1m{folder}\u{1b}[22m from workspace");
            command("permissions", "", says)
        }
        (ProviderKind::Claude, ["open", ..]) => vec![json!({"type": "attachment",
            "attachment": {"type": "environment", "snapshot":
                {"additionalWorkingDirectories": [&line["open ".len()..]]}}})],
        (ProviderKind::Claude, ["/model", ..]) => {
            let (typed, name) = line["/model".len()..].split_once("= ").unwrap();
            let says = format!("Set model to `{name}` and saved as your default for new sessions");
            command("model", typed.trim(), says)
        }
        _ => panic!("{line}"),
    }
}

fn start(
    family: vapor_proto::home::Family,
    effort: vapor_proto::home::Effort,
    ultra: bool,
) -> Started {
    Started {
        ultra: Some(ultra),
        ..Started::new(family, Some(effort))
    }
}

// [sessions.options] [limit.other-client]
#[test]
fn persistent_follows_codex_across_a_restart_and_a_move_until_another_choice() {
    use vapor_proto::home::{Effort, Family};
    let astra = Started::new(Family::Astra, Some(Effort::Persistent));
    let open = "gpt-6.3-astra persistent";
    Walk::starts(ProviderKind::Codex, astra).goes(&[
        ("codex:one", open, "runs gpt-6.3-astra persistent"),
        ("again codex:one", open, ""),
        (
            "claude:one",
            "claude-opus-5-6 max without",
            "runs claude-opus-5-6 max",
        ),
        ("agy:one", "gemini-4-neon-xhigh xhigh", ""),
        ("codex:two", open, "picks gpt-6.3-astra high"),
        ("again codex:two", "gpt-6.3-astra high", ""),
    ]);
}

// [sessions.options]
#[test]
fn picking_persistent_in_codex_turns_off_ultra() {
    use vapor_proto::home::{Effort, Family};
    let astra = Started::new(Family::Astra, Some(Effort::Ultra));
    Walk::starts(ProviderKind::Codex, astra).goes(&[
        (
            "codex:one",
            "gpt-6.3-astra ultra",
            "picks gpt-6.3-astra persistent",
        ),
        ("claude:one", "claude-opus-5-6 max without", ""),
        ("again codex:one", "gpt-6.3-astra persistent", ""),
    ]);
}

/// Opus at max with Ultra goes on as Astra. What the person picks there is the choice for the
/// session: a level alone keeps the model.
#[test]
fn a_level_picked_in_another_client_comes_home_with_the_session() {
    use vapor_proto::home::{Effort, Family};
    let opus = || start(Family::Opus, Effort::Max, true);
    let first = (
        "claude:one",
        "claude-opus-5-6 max with ultracode",
        "runs claude-opus-5-6 max",
    );
    for stops in [
        // Nothing is picked, so nothing changes.
        &[
            first,
            (
                "codex:one",
                "gpt-6.3-astra ultra",
                "runs gpt-6.3-astra ultra",
            ),
            (
                "codex:two",
                "gpt-6.3-astra ultra",
                "runs gpt-6.3-astra ultra",
            ),
            ("agy:one", "gemini-4-neon-xhigh xhigh", ""),
            ("claude:two", "claude-opus-5-6 max with ultracode", ""),
        ][..],
        &[
            first,
            (
                "codex:one",
                "gpt-6.3-astra ultra",
                "runs gpt-6.3-astra ultra; picks gpt-6.3-astra high; runs gpt-6.3-astra high",
            ),
            ("codex:two", "gpt-6.3-astra high", ""),
            ("agy:one", "gemini-4-neon-high high", ""),
            ("claude:two", "claude-opus-5-6 high without", ""),
            ("codex:one", "gpt-6.3-astra high", ""),
        ],
        // The person picks before the first turn there.
        &[
            first,
            (
                "codex:one",
                "gpt-6.3-astra ultra",
                "picks gpt-6.3-astra low",
            ),
            ("codex:two", "gpt-6.3-astra low", "runs gpt-6.3-astra low"),
            // Another client doesn't go below medium by itself.
            ("agy:one", "gemini-4-neon-medium medium", ""),
            ("claude:one", "claude-opus-5-6 low without", ""),
        ],
        // The next choice at home is the choice everywhere.
        &[
            first,
            (
                "codex:one",
                "gpt-6.3-astra ultra",
                "runs gpt-6.3-astra ultra; picks gpt-6.3-astra low",
            ),
            (
                "claude:one",
                "claude-opus-5-6 low without",
                "/effort xhigh; runs claude-opus-5-6 xhigh",
            ),
            ("codex:one", "gpt-6.3-astra xhigh", ""),
        ],
    ] {
        Walk::starts(ProviderKind::Claude, opus()).goes(stops);
    }
}

/// Codex writes Ultra in the place of the level. The level from before is still the session's.
#[test]
fn ultra_picked_in_another_client_keeps_the_level() {
    use vapor_proto::home::{Effort, Family};
    let opus = start(Family::Opus, Effort::Medium, false);
    Walk::starts(ProviderKind::Claude, opus).goes(&[
        (
            "claude:one",
            "claude-opus-5-6 medium without",
            "runs claude-opus-5-6 medium",
        ),
        (
            "codex:one",
            "gpt-6.3-astra medium",
            "runs gpt-6.3-astra medium; picks gpt-6.3-astra ultra",
        ),
        ("claude:two", "claude-opus-5-6 medium with ultracode", ""),
        ("codex:two", "gpt-6.3-astra ultra", ""),
    ]);
    let astra = || start(Family::Astra, Effort::Max, false);
    for (picks, back) in [
        ("/effort ultracode", "gpt-6.3-astra ultra"),
        ("/effort high", "gpt-6.3-astra high"),
    ] {
        let mut walk = Walk::starts(ProviderKind::Codex, astra());
        walk.goes(&[
            ("codex:one", "gpt-6.3-astra max", "runs gpt-6.3-astra max"),
            (
                "claude:one",
                "claude-opus-5-6 max without",
                "runs claude-opus-5-6 max",
            ),
        ]);
        walk.goes(&[
            ("claude:two", "claude-opus-5-6 max without", picks),
            ("codex:two", back, ""),
        ]);
    }
}

/// Whoever picks another model somewhere wants that one from then on. Its client is home.
#[test]
fn another_model_makes_its_client_the_home_of_the_session() {
    use vapor_proto::home::{Effort, Family};
    let opus = start(Family::Opus, Effort::High, false);
    Walk::starts(ProviderKind::Claude, opus).goes(&[
        (
            "claude:one",
            "claude-opus-5-6 high without",
            "runs claude-opus-5-6 high",
        ),
        (
            "codex:one",
            "gpt-6.3-astra high",
            "runs gpt-6.3-astra high; picks gpt-6.2-sol medium; runs gpt-6.2-sol medium",
        ),
        (
            "claude:two",
            "claude-opus-5-6 medium without",
            "runs claude-opus-5-6 medium",
        ),
        ("codex:two", "gpt-6.2-sol medium", "runs gpt-6.2-sol medium"),
        (
            "claude:one",
            "claude-opus-5-6 medium without",
            "/model sonnet = Sonnet 5.6; runs claude-sonnet-5-6 medium",
        ),
        (
            "codex:one",
            "gpt-6.3-astra medium",
            "runs gpt-6.3-astra medium",
        ),
        ("claude:two", "claude-sonnet-5-6 medium without", ""),
    ]);
}

/// "Opus" means the newest one of each login. An exact release is meant only when the person
/// said so: with its ID, or by taking an older one from a list that has a newer one.
#[test]
fn a_model_by_name_goes_up_and_an_exact_release_stays() {
    use vapor_proto::home::{Effort, Family};
    let old = (
        "claude:old",
        "claude-opus-5-5 max without",
        "runs claude-opus-5-5 max",
    );
    let newest = (
        "claude:one",
        "claude-opus-5-6 max without",
        "runs claude-opus-5-6 max",
    );
    let exact = ("claude:one", "claude-opus-5-5 max without", "");
    for stops in [
        &[old, newest, old, newest][..],
        &[
            ("claude:old", old.1, "/model claude-opus-5-5 = Opus 5.5"),
            exact,
        ],
        &[("claude:old", old.1, "/model opus = Opus 5.5"), newest],
        // The only Opus in the list of that login.
        &[("claude:old", old.1, "/model = Opus 5.5"), newest],
        &[
            (
                "claude:one",
                newest.1,
                "/model = Opus 5.5; runs claude-opus-5-5 max",
            ),
            exact,
            ("codex:one", "gpt-6.3-astra max", "runs gpt-6.3-astra max"),
            exact,
        ],
        // The last word counts.
        &[
            (
                "claude:one",
                newest.1,
                "/model claude-opus-5-5 = Opus 5.5; /model opus = Opus 5.6",
            ),
            old,
            newest,
        ],
    ] {
        let mut walk = Walk::starts(
            ProviderKind::Claude,
            start(Family::Opus, Effort::Max, false),
        );
        walk.goes(stops);
    }
    let mut typed = start(Family::Opus, Effort::Max, false);
    typed.release = Some("claude-opus-5-5".into());
    Walk::starts(ProviderKind::Claude, typed).goes(&[exact, old, exact]);
}

/// In Antigravity each level is a model of its own, and only the answers name it.
#[test]
fn what_the_person_picks_in_antigravity_goes_along() {
    use vapor_proto::home::{Effort, Family};
    let neon = "gemini-4-neon-xhigh xhigh";
    for stops in [
        &[
            ("agy:one", neon, "runs gemini-4-neon-xhigh"),
            ("agy:two", neon, "runs gemini-4-neon-medium"),
            ("again agy:two", "gemini-4-neon-medium medium", ""),
            ("claude:one", "claude-opus-5-6 medium without", ""),
            ("agy:one", "gemini-4-neon-medium medium", ""),
        ][..],
        &[
            (
                "agy:one",
                neon,
                "runs gemini-4-neon-xhigh; runs claude-opus-5-5-high",
            ),
            (
                "agy:two",
                "claude-opus-5-5-high high",
                "runs claude-opus-5-5-high",
            ),
            ("again agy:two", "claude-opus-5-5-high high", ""),
        ],
        // Nobody chose what Vapor runs once.
        &[
            (
                "agy:one",
                neon,
                "runs gemini-4-neon-xhigh; once claude-opus-5-5-high",
            ),
            ("again agy:one", neon, "once claude-opus-5-5-high"),
            ("agy:two", neon, "runs gemini-4-neon-xhigh"),
            // The deepest level of each.
            ("claude:one", "claude-opus-5-6 max without", ""),
        ],
    ] {
        let start = start(Family::Neon, Effort::Xhigh, false);
        Walk::starts(ProviderKind::Antigravity, start).goes(stops);
    }
    // Away from home, another level keeps the model, and another model is the new home.
    let opus = || start(Family::Opus, Effort::Xhigh, false);
    let claude = (
        "claude:one",
        "claude-opus-5-6 xhigh without",
        "runs claude-opus-5-6 xhigh",
    );
    Walk::starts(ProviderKind::Claude, opus()).goes(&[
        claude,
        (
            "agy:one",
            neon,
            "runs gemini-4-neon-xhigh; once claude-opus-5-5-high",
        ),
        claude,
        (
            "agy:one",
            neon,
            "runs gemini-4-neon-xhigh; runs gemini-4-neon-high",
        ),
        ("claude:two", "claude-opus-5-6 high without", ""),
    ]);
    Walk::by_hand(ProviderKind::Antigravity, "").goes(&[
        ("agy:one", "? ?", "runs gemini-4-hydrogen-tiered-xhigh"),
        ("again agy:one", "gemini-4-hydrogen-tiered-xhigh xhigh", ""),
    ]);
}

/// Nobody knows what a login has that never answered. The client says it in its first turn.
#[test]
fn a_login_that_never_answered_lowers_nothing_for_the_next_one() {
    use vapor_proto::home::{Effort, Family};
    let opus = || start(Family::Opus, Effort::Max, false);
    Walk::starts(ProviderKind::Claude, opus()).goes(&[
        (
            "claude:new",
            "claude-opus-5-6 max without",
            "runs claude-opus-5-6 high; runs claude-opus-5-6 high",
        ),
        ("claude:one", "claude-opus-5-6 max without", ""),
        // The person can still change it there.
        (
            "claude:new",
            "claude-opus-5-6 max without",
            "runs claude-opus-5-6 high; /effort medium; runs claude-opus-5-6 medium",
        ),
        ("claude:one", "claude-opus-5-6 medium without", ""),
    ]);
    Walk::starts(ProviderKind::Claude, opus()).goes(&[
        ("claude:one", "claude-opus-5-6 max without", ""),
        (
            "codex:new",
            "gpt-6.3-astra max",
            "runs gpt-6.3-astra high; runs gpt-6.3-astra high",
        ),
        ("claude:two", "claude-opus-5-6 max without", ""),
        ("codex:one", "gpt-6.3-astra max", ""),
    ]);
}

/// The person closed it in Codex, where it ran last, and opens it again there.
#[test]
fn a_session_that_opens_away_from_home_still_has_its_home() {
    use vapor_proto::home::{Effort, Family};
    let opus = start(Family::Opus, Effort::Max, true);
    Walk::starts(ProviderKind::Codex, opus).goes(&[
        (
            "codex:one",
            "gpt-6.3-astra ultra",
            "runs gpt-6.3-astra ultra",
        ),
        (
            "claude:one",
            "claude-opus-5-6 max with ultracode",
            "runs claude-opus-5-6 max",
        ),
        (
            "codex:two",
            "gpt-6.3-astra ultra",
            "picks gpt-6.3-astra high",
        ),
        ("claude:one", "claude-opus-5-6 high without", ""),
    ]);
}

// [sessions.options]
/// The person closes a session anywhere and opens it again, perhaps a week later. It runs what
/// they chose last, whatever the last login made of that.
// [limit.other-client] [sessions.reopen]
#[test]
fn reopening_claude_after_a_failed_codex_handoff_keeps_the_last_choice() {
    use vapor_proto::home::{Effort, Family};
    let chosen = start(Family::Opus, Effort::Max, false);
    let task = serde_json::from_value(serde_json::json!({
        "id": "one", "prompt": "", "title": "", "provider": "claude", "cwd": "/tmp",
        "project": "", "rex_session": "", "state": "launching", "headline": "",
        "created_at_secs": 1, "updated_at_secs": 1,
        "facets": {Started::FACET: chosen.kept_up()},
    }))
    .unwrap();
    let mut saved = vapor_providers::rex_recovery::Options {
        model: Some("gpt-6.3-astra".into()),
        effort: Some("ultra".into()),
        permissions: "off".into(),
        ..Default::default()
    };
    let mut config = RunnerConfig::new(ProviderKind::Claude, "/tmp");
    config.take_choice(PathBuf::from("/tmp"), &task, Some(&mut saved));
    assert_eq!(config.started.unwrap().1, chosen);
    assert!(saved.model.is_none() && saved.effort.is_none());
    assert_eq!(saved.permissions, "off");
}

#[test]
fn a_session_that_opens_again_runs_what_the_person_chose_last() {
    use vapor_proto::home::{Effort, Family};
    let opus = |ultra| start(Family::Opus, Effort::Max, ultra);
    Walk::starts(ProviderKind::Claude, opus(true)).goes(&[
        (
            "claude:one",
            "claude-opus-5-6 max with ultracode",
            "runs claude-opus-5-6 max",
        ),
        (
            "codex:one",
            "gpt-6.3-astra ultra",
            "runs gpt-6.3-astra ultra; picks gpt-6.3-astra high; runs gpt-6.3-astra high",
        ),
        (
            "again codex:one",
            "gpt-6.3-astra high",
            "runs gpt-6.3-astra high",
        ),
        (
            "claude:two",
            "claude-opus-5-6 high without",
            "runs claude-opus-5-6 high; /effort ultracode",
        ),
        (
            "again claude:two",
            "claude-opus-5-6 high with ultracode",
            "",
        ),
        ("codex:two", "gpt-6.3-astra ultra", ""),
    ]);
    // Each login has less than the person chose.
    Walk::starts(ProviderKind::Claude, opus(false)).goes(&[
        (
            "claude:old",
            "claude-opus-5-5 max without",
            "runs claude-opus-5-5 max",
        ),
        (
            "again claude:old",
            "claude-opus-5-5 max without",
            "runs claude-opus-5-5 max",
        ),
        (
            "claude:new",
            "claude-opus-5-6 max without",
            "runs claude-opus-5-6 high",
        ),
        (
            "again claude:new",
            "claude-opus-5-6 max without",
            "runs claude-opus-5-6 high",
        ),
        ("claude:one", "claude-opus-5-6 max without", ""),
    ]);
    // The very release that they typed, also one that Vapor has never heard of.
    for exact in ["claude-opus-5-5", "claude-haiku-5-5"] {
        let picks = format!("/model {exact} = Older; runs {exact} max");
        let runs = format!("{exact} max without");
        Walk::starts(ProviderKind::Claude, opus(false)).goes(&[
            ("claude:one", "claude-opus-5-6 max without", &picks),
            ("again claude:one", &runs, ""),
            ("codex:one", "gpt-6.3-astra max", "runs gpt-6.3-astra max"),
            ("again codex:one", "gpt-6.3-astra max", ""),
            ("claude:two", &runs, ""),
        ]);
    }
}

/// Nobody picked anything on Vapor's screen, so the options and the client's record say it.
#[test]
fn a_session_started_by_hand_opens_again_as_it_ran() {
    Walk::by_hand(ProviderKind::Claude, "--model opus --effort max").goes(&[
        ("claude:old", "opus max", "runs claude-opus-5-5 max"),
        (
            "codex:one",
            "gpt-6.3-astra max",
            "runs gpt-6.3-astra max; picks gpt-6.3-astra xhigh",
        ),
        ("again codex:one", "gpt-6.3-astra xhigh", ""),
        // Codex names no switch beside a level, so the session is without it.
        ("claude:one", "claude-opus-5-6 xhigh without", ""),
    ]);
    Walk::by_hand(ProviderKind::Codex, "").goes(&[
        ("codex:one", "? ?", "runs gpt-6.2-sol medium"),
        ("again codex:one", "gpt-6.2-sol medium", ""),
    ]);
}

/// Whichever way a session goes, it runs what the person said last, in the words of the client
/// that has it. The rules stand here a second time, as plainly as they go.
#[test]
fn every_way_leads_to_what_the_person_said_last() {
    use vapor_proto::home::{Effort, Family};
    let levels = ["medium", "high", "xhigh", "max"];
    let logins = [
        "claude:one",
        "claude:two",
        "codex:one",
        "codex:two",
        "agy:one",
    ];
    for seed in 0..60_u64 {
        let mut dice = seed;
        let mut roll = |sides: usize| {
            dice = dice.wrapping_mul(6_364_136_223_846_793_005);
            dice = dice.wrapping_add(1_442_695_040_888_963_407);
            (dice >> 33) as usize % sides
        };
        let opus = start(Family::Opus, Effort::Max, false);
        let mut walk = Walk::starts(ProviderKind::Claude, opus);
        let (mut model, mut level, mut ultra) = ("claude-opus-5-6", "max", false);
        let mut last = "agy:one";
        for _ in 0..8 {
            let again = last != "agy:one" && roll(3) == 0;
            last = if again { last } else { logins[roll(5)] };
            let own = |client: &str, other| {
                if model.starts_with(client) {
                    model
                } else {
                    other
                }
            };
            let (given, happens) = match last.split_once(':').unwrap().0 {
                "claude" => {
                    let runs = own("claude", "claude-opus-5-6");
                    let switch = if ultra { "with ultracode" } else { "without" };
                    let given = format!("{runs} {level} {switch}");
                    let mut happens = format!("runs {runs} {level}");
                    match roll(6) {
                        0 => {
                            level = levels[roll(4)];
                            happens += &format!("; /effort {level}");
                        }
                        1 => {
                            ultra = true;
                            happens += "; /effort ultracode";
                        }
                        2 => {
                            let (typed, picked) = [
                                ("opus = Opus 5.6", "claude-opus-5-6"),
                                ("sonnet = Sonnet 5.6", "claude-sonnet-5-6"),
                            ][roll(2)];
                            // The one that stands in for another client's is no change.
                            model = if picked == runs { model } else { picked };
                            happens += &format!("; /model {typed}");
                        }
                        _ => {}
                    }
                    (given, happens)
                }
                "codex" => {
                    let runs = own("gpt", "gpt-6.3-astra");
                    let word = if ultra { "ultra" } else { level };
                    let given = format!("{runs} {word}");
                    let (mut picked, mut to) = (runs, word);
                    match roll(6) {
                        0 => to = levels[roll(4)],
                        1 => to = "ultra",
                        2 => picked = ["gpt-6.3-astra", "gpt-6.2-sol"][roll(2)],
                        _ => {}
                    }
                    let happens = format!("runs {given}; picks {picked} {to}");
                    model = if picked == runs { model } else { picked };
                    if to != word {
                        ultra = to == "ultra";
                        level = if ultra { level } else { to };
                    }
                    (given, happens)
                }
                _ => {
                    let level = if level == "max" { "xhigh" } else { level };
                    (format!("gemini-4-neon-{level} {level}"), String::new())
                }
            };
            let name = if again {
                format!("again {last}")
            } else {
                last.into()
            };
            // A failure shows the way.
            eprintln!("{seed}: {name}: {given}: {happens}");
            walk.goes(&[(&name, &given, &happens)]);
        }
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;

const NOW: i64 = 100_000;

fn tool(name: &str, kind: Option<ToolKind>, status: CallStatus, args: ToolArgs) -> Step {
    Step::Tool(ToolCall {
        name: name.into(),
        kind,
        server: None,
        status,
        started_ms: NOW - 1_000,
        args,
    })
}

fn done(name: &str, args: ToolArgs) -> Step {
    tool(name, None, CallStatus::Done, args)
}

fn running(name: &str, args: ToolArgs) -> Step {
    tool(name, None, CallStatus::Running, args)
}

fn line_of(client: Client, steps: &[Step]) -> ActivityText {
    build(&ActivityInput {
        client,
        steps,
        lanes_running: 0,
        now_ms: NOW,
    })
}

fn texts(line: &ActivityText) -> Vec<&str> {
    line.groups.iter().map(|g| g.text.as_str()).collect()
}

fn path(p: &str) -> ToolArgs {
    ToolArgs {
        path: Some(p.into()),
        ..ToolArgs::default()
    }
}

fn command(c: &str) -> ToolArgs {
    ToolArgs {
        command: Some(c.into()),
        ..ToolArgs::default()
    }
}

fn query(q: &str) -> ToolArgs {
    ToolArgs {
        query: Some(q.into()),
        ..ToolArgs::default()
    }
}

type Row = (
    Client,
    &'static str,
    Option<ToolKind>,
    CallStatus,
    ToolArgs,
    &'static str,
);

/// One call per row: the phrase each client's tools show. This is the product's voice;
/// change a row only on purpose.
// spec[verify session.activity.standard-phrases]
// spec[verify session.activity.unknown-tool]
#[test]
fn each_clients_tools_show_their_phrase() {
    use CallStatus::{Declined, Done, Failed, Interrupted, Running};
    use Client::{Antigravity, ClaudeCode, Codex};
    let edit_lines = |p: &str, added, removed| ToolArgs {
        path: Some(p.into()),
        lines: Some(LineCounts { added, removed }),
        ..ToolArgs::default()
    };
    let rows: Vec<Row> = vec![
        (
            ClaudeCode,
            "Read",
            None,
            Done,
            path("/Users/alice/src/app/main.rs"),
            "Read main.rs",
        ),
        (
            ClaudeCode,
            "Read",
            None,
            Running,
            path("/Users/alice/src/app/main.rs"),
            "Reading main.rs",
        ),
        (
            ClaudeCode,
            "Grep",
            None,
            Done,
            query("fn main"),
            "Searched for fn main",
        ),
        (
            ClaudeCode,
            "Glob",
            None,
            Done,
            query("**/*.rs"),
            "Searched for *.rs",
        ),
        (
            ClaudeCode,
            "Edit",
            None,
            Done,
            edit_lines("/repo/src/lib.rs", 12, 4),
            "Edited lib.rs +12 \u{2212}4",
        ),
        (
            ClaudeCode,
            "Write",
            None,
            Running,
            path("/repo/README.md"),
            "Editing README.md",
        ),
        (
            ClaudeCode,
            "Bash",
            None,
            Done,
            command("cargo test -p vapor-core --quiet"),
            "Ran cargo test",
        ),
        (
            ClaudeCode,
            "Bash",
            None,
            Running,
            ToolArgs {
                command: Some("cargo test".into()),
                label: Some("Run the core tests".into()),
                ..ToolArgs::default()
            },
            "Run the core tests",
        ),
        (
            ClaudeCode,
            "Bash",
            None,
            Done,
            command(
                "cd /Users/alice/repo && GITHUB_TOKEN=ghp_0123456789abcdefghij git push origin main",
            ),
            "Ran git push",
        ),
        (
            ClaudeCode,
            "WebFetch",
            None,
            Done,
            ToolArgs {
                url: Some(
                    "https://alice:pw@Docs.Example.com:8443/private/path?token=abc#frag".into(),
                ),
                ..ToolArgs::default()
            },
            "Fetched docs.example.com",
        ),
        (
            ClaudeCode,
            "WebSearch",
            None,
            Done,
            query("rust let chains"),
            "Searched for rust let chains",
        ),
        (
            ClaudeCode,
            "Agent",
            None,
            Running,
            ToolArgs {
                agent: Some("Review the parser".into()),
                ..ToolArgs::default()
            },
            "Starting an agent: Review the parser",
        ),
        (
            ClaudeCode,
            "Agent",
            None,
            Done,
            ToolArgs {
                agent: Some("Review the parser".into()),
                ..ToolArgs::default()
            },
            "Agent finished: Review the parser",
        ),
        (
            ClaudeCode,
            "SendMessage",
            None,
            Done,
            ToolArgs {
                recipient: Some("reviewer".into()),
                ..ToolArgs::default()
            },
            "Messaged reviewer",
        ),
        (
            ClaudeCode,
            "AskUserQuestion",
            None,
            Running,
            ToolArgs::default(),
            "Asking you",
        ),
        (
            ClaudeCode,
            "TodoWrite",
            None,
            Done,
            ToolArgs {
                plan: Some(PlanSteps { done: 3, total: 5 }),
                ..ToolArgs::default()
            },
            "Updated the plan (3/5)",
        ),
        (
            ClaudeCode,
            "ScheduleWakeup",
            None,
            Done,
            ToolArgs {
                wake_at: Some("14:30".into()),
                ..ToolArgs::default()
            },
            "Scheduled a wake-up for 14:30",
        ),
        (
            ClaudeCode,
            "mcp__github__create_issue",
            None,
            Done,
            ToolArgs::default(),
            "Used github: create_issue",
        ),
        (
            ClaudeCode,
            "mcp__claude-in-chrome__navigate",
            None,
            Running,
            ToolArgs::default(),
            "Using claude-in-chrome: navigate",
        ),
        (
            ClaudeCode,
            "Skill",
            None,
            Done,
            ToolArgs::default(),
            "Loaded a skill",
        ),
        (
            ClaudeCode,
            "StructuredOutput",
            None,
            Done,
            ToolArgs::default(),
            "Used StructuredOutput",
        ),
        (
            ClaudeCode,
            "\u{202E}",
            None,
            Done,
            ToolArgs::default(),
            "Used a tool",
        ),
        (
            Codex,
            "exec_command",
            None,
            Done,
            command("bash -lc 'npm run build -- --prod'"),
            "Ran npm run",
        ),
        (
            Codex,
            "apply_patch",
            None,
            Done,
            edit_lines("crates/a/src/x.rs", 3, 1),
            "Edited x.rs +3 \u{2212}1",
        ),
        (
            Codex,
            "update_plan",
            None,
            Running,
            ToolArgs {
                plan: Some(PlanSteps { done: 2, total: 4 }),
                ..ToolArgs::default()
            },
            "Updating the plan",
        ),
        (
            Codex,
            "exec",
            Some(ToolKind::Read),
            Done,
            path("Cargo.toml"),
            "Read Cargo.toml",
        ),
        (
            Codex,
            "exec",
            None,
            Running,
            command("rg -n token src/"),
            "Running rg",
        ),
        (
            Codex,
            "request_user_input_async",
            None,
            Done,
            ToolArgs::default(),
            "Asked you",
        ),
        (
            Codex,
            "collaboration.spawn_agent",
            None,
            Done,
            ToolArgs {
                agent: Some("research".into()),
                ..ToolArgs::default()
            },
            "Agent finished: research",
        ),
        (
            Codex,
            "clock.sleep",
            None,
            Done,
            ToolArgs::default(),
            "Waited",
        ),
        (
            Antigravity,
            "run_command",
            None,
            Done,
            ToolArgs {
                command: Some("sudo -u root timeout 30 make release".into()),
                label: Some("Build the release".into()),
                ..ToolArgs::default()
            },
            "Build the release",
        ),
        (
            Antigravity,
            "run_command",
            None,
            Done,
            command("sudo -u root timeout 30 make release"),
            "Ran make",
        ),
        (
            Antigravity,
            "read_file",
            None,
            Done,
            path("C:\\Users\\alice\\proj\\notes.md"),
            "Read notes.md",
        ),
        (
            Antigravity,
            "search_web",
            None,
            Done,
            query("tokio select"),
            "Searched for tokio select",
        ),
        (
            Antigravity,
            "update_steps",
            None,
            Done,
            ToolArgs {
                plan: Some(PlanSteps { done: 4, total: 10 }),
                ..ToolArgs::default()
            },
            "Updated the plan (4/10)",
        ),
        (
            Antigravity,
            "invoke_subagent",
            None,
            Running,
            ToolArgs {
                agent: Some("self".into()),
                ..ToolArgs::default()
            },
            "Starting an agent: self",
        ),
        (
            Antigravity,
            "generate_image",
            None,
            Done,
            ToolArgs::default(),
            "Generated an image",
        ),
        (
            ClaudeCode,
            "Bash",
            None,
            Failed { exit: Some(101) },
            command("cargo test"),
            "Ran cargo test (failed, exit 101)",
        ),
        (
            ClaudeCode,
            "Edit",
            None,
            Declined,
            path("/repo/src/lib.rs"),
            "Edited lib.rs (declined)",
        ),
        (
            ClaudeCode,
            "Bash",
            None,
            Interrupted,
            command("cargo build"),
            "Ran cargo build (stopped)",
        ),
        (
            ClaudeCode,
            "Read",
            None,
            Done,
            ToolArgs::default(),
            "Read a file",
        ),
        (
            ClaudeCode,
            "Read",
            None,
            Done,
            path("https://u:p@host.example/a/b.rs?q=1"),
            "Read a file",
        ),
        (
            ClaudeCode,
            "Read",
            None,
            Done,
            path("/Users/alice"),
            "Read a file",
        ),
        (
            ClaudeCode,
            "WebFetch",
            None,
            Done,
            ToolArgs::default(),
            "Fetched a page",
        ),
        (
            Codex,
            "exec",
            Some(ToolKind::Delete),
            Done,
            path("/tmp/build.log"),
            "Deleted build.log",
        ),
        (
            Codex,
            "exec",
            Some(ToolKind::Move),
            Done,
            path("src/old.rs"),
            "Moved old.rs",
        ),
        (
            Codex,
            "exec",
            Some(ToolKind::Think),
            Running,
            ToolArgs::default(),
            "Thinking",
        ),
        (
            ClaudeCode,
            "Read",
            None,
            Done,
            path("/srv/a_very_long_generated_file_name_for_tests_v2.rs"),
            "Read a_very_long_gene…for_tests_v2.rs",
        ),
    ];
    for (client, name, kind, status, args, want) in rows {
        let line = line_of(client, &[tool(name, kind, status, args)]);
        assert_eq!(texts(&line), vec![want], "{client:?} {name}");
    }
}

// spec[verify session.activity.unknown-tool]
#[test]
fn an_mcp_call_with_a_named_server_shows_server_and_tool() {
    let step = Step::Tool(ToolCall {
        name: "search_docs".into(),
        kind: Some(ToolKind::Other),
        server: Some("node_repl".into()),
        status: CallStatus::Done,
        started_ms: 0,
        args: ToolArgs::default(),
    });
    let line = line_of(Client::Codex, &[step]);
    assert_eq!(texts(&line), ["Used node_repl: search_docs"]);
    assert_eq!(line.groups[0].kind, "mcp");
    assert_eq!(line.groups[0].server.as_deref(), Some("node_repl"));
}

// spec[verify session.activity.standard-phrases]
#[test]
fn reads_count_distinct_files() {
    let steps = [
        done("Read", path("/r/a.rs")),
        done("Read", path("/r/a.rs")),
        done("Read", path("/r/a.rs")),
    ];
    let line = line_of(Client::ClaudeCode, &steps);
    assert_eq!(texts(&line), ["Read a.rs"]);
    assert_eq!(line.groups[0].count, 1);

    let steps = [
        done("Read", path("/r/a.rs")),
        done("Read", path("/r/b.rs")),
        done("Read", path("/s/a.rs")),
    ];
    assert_eq!(
        texts(&line_of(Client::ClaudeCode, &steps)),
        ["Read 3 files"]
    );
}

#[test]
fn reads_and_searches_back_to_back_are_one_explore_group() {
    let steps = [
        done("Read", path("/r/a.rs")),
        done("Grep", query("TODO")),
        done("Read", path("/r/b.rs")),
    ];
    let line = line_of(Client::ClaudeCode, &steps);
    assert_eq!(texts(&line), ["Explored: read 2 files, searched once"]);
    assert_eq!(line.groups[0].kind, "explore");
}

#[test]
fn edits_sum_their_line_counts() {
    let edit = |p: &str, a, r| ToolArgs {
        path: Some(p.into()),
        lines: Some(LineCounts {
            added: a,
            removed: r,
        }),
        ..ToolArgs::default()
    };
    let steps = [
        done("Edit", edit("/r/a.rs", 3, 1)),
        done("Edit", edit("/r/b.rs", 9, 3)),
    ];
    assert_eq!(
        texts(&line_of(Client::ClaudeCode, &steps)),
        ["Edited 2 files +12 \u{2212}4"]
    );
}

#[test]
fn parallel_commands_show_as_one_running_group() {
    let steps = [
        running("Bash", command("cargo test")),
        running("Bash", command("cargo clippy")),
        running("Bash", command("cargo fmt")),
    ];
    let line = line_of(Client::ClaudeCode, &steps);
    assert_eq!(texts(&line), ["Running 3 commands"]);
    assert_eq!(line.groups[0].running, 3);
}

#[test]
fn a_failed_call_ends_its_group() {
    let steps = [
        done("Bash", command("cargo build")),
        tool(
            "Bash",
            None,
            CallStatus::Failed { exit: Some(1) },
            command("cargo test"),
        ),
        done("Bash", command("cargo fmt")),
    ];
    let line = line_of(Client::ClaudeCode, &steps);
    assert_eq!(texts(&line), ["Ran 2 commands (1 failed)", "Ran cargo fmt"]);
    assert_eq!(line.groups[0].failed, 1);
}

#[test]
fn mcp_calls_to_one_server_group_together() {
    let steps = [
        done("mcp__github__create_issue", ToolArgs::default()),
        done("mcp__github__list_issues", ToolArgs::default()),
    ];
    let line = line_of(Client::ClaudeCode, &steps);
    assert_eq!(texts(&line), ["Used github 2 times"]);
    assert_eq!(line.groups[0].count, 2);
}

#[test]
fn a_slow_call_shows_its_elapsed_time() {
    let step = Step::Tool(ToolCall {
        name: "Bash".into(),
        kind: None,
        server: None,
        status: CallStatus::Running,
        started_ms: NOW - 45_000,
        args: command("cargo test"),
    });
    assert_eq!(
        texts(&line_of(Client::ClaudeCode, &[step])),
        ["Running cargo test (45s)"]
    );
}

// spec[verify session.activity.bounded]
// spec[verify session.activity.tools-summarized]
#[test]
fn the_line_shows_the_newest_three_groups_since_the_last_message() {
    let steps = [
        done("Bash", command("make one")),
        Step::Message {
            text: "Now the second part.".into(),
            at_ms: 1,
        },
        done("Bash", command("cargo build")),
        done("Edit", path("/r/a.rs")),
        done("Bash", command("cargo test")),
        done(
            "WebFetch",
            ToolArgs {
                url: Some("https://docs.rs/x".into()),
                ..ToolArgs::default()
            },
        ),
        done("Edit", path("/r/b.rs")),
    ];
    let line = line_of(Client::ClaudeCode, &steps);
    assert_eq!(
        texts(&line),
        ["Ran cargo test", "Fetched docs.rs", "Edited b.rs"]
    );
    assert_eq!(line.more, 2);
    assert_eq!(
        line.tools_text(),
        "Ran cargo test · Fetched docs.rs · Edited b.rs · +2 more"
    );
    let headline = line.headline.expect("headline");
    assert_eq!(headline.kind, HeadlineKind::Response);
    assert_eq!(headline.text, "Now the second part.");
}

// spec[verify session.activity.bounded]
#[test]
fn groups_that_do_not_fit_become_more() {
    let label = |s: &str| ToolArgs {
        command: Some("x".into()),
        label: Some(s.into()),
        ..ToolArgs::default()
    };
    let steps = [
        done("Bash", label("Check the first long thing here")),
        done("Read", path("/r/a_rather_long_file_name_here.rs")),
        done("Bash", label("Check the third long thing here")),
    ];
    let line = line_of(Client::ClaudeCode, &steps);
    assert!(chars(&line.tools_text()) <= TOOLS_LIMIT);
    assert_eq!(line.groups.len(), 2);
    assert_eq!(line.more, 1);
}

#[test]
fn running_lanes_add_a_group() {
    let steps = [done("Bash", command("cargo test"))];
    let line = build(&ActivityInput {
        client: Client::ClaudeCode,
        steps: &steps,
        lanes_running: 2,
        now_ms: NOW,
    });
    assert_eq!(texts(&line), ["Ran cargo test", "2 agents working"]);
    assert_eq!(line.lanes_running, 2);
}

fn headline_of(steps: &[Step]) -> Option<Headline> {
    line_of(Client::Codex, steps).headline
}

fn thinking(text: Option<&str>, at_ms: i64) -> Step {
    Step::Reasoning {
        text: text.map(str::to_string),
        at_ms,
    }
}

// spec[verify session.activity.thinking-first]
#[test]
fn a_thinking_headline_is_its_newest_complete_heading() {
    let text =
        "**Reading the parser**\n\nIt splits words.\n\n**Planning the fix**\n\nI will add a case.";
    let h = headline_of(&[thinking(Some(text), 5)]).expect("headline");
    assert_eq!(h.kind, HeadlineKind::Thinking);
    assert_eq!(h.text, "Planning the fix");

    let streaming = "**Reading the parser**\n\nIt splits words.\n\n**Planning the";
    assert_eq!(
        headline_of(&[thinking(Some(streaming), 5)])
            .expect("headline")
            .text,
        "Reading the parser"
    );
}

#[test]
fn a_thinking_headline_without_a_heading_is_the_newest_paragraphs_first_sentence() {
    let text = "Old paragraph.\n\nThe parser drops quotes. Then it splits.";
    assert_eq!(
        headline_of(&[thinking(Some(text), 5)])
            .expect("headline")
            .text,
        "The parser drops quotes."
    );
}

// spec[verify session.activity.thinking-first]
#[test]
fn sealed_thinking_shows_the_previous_message_or_its_duration() {
    let steps = [
        Step::Message {
            text: "Checking the tests first.".into(),
            at_ms: 1,
        },
        thinking(None, 2),
    ];
    let h = headline_of(&steps).expect("headline");
    assert_eq!(
        (h.kind, h.text.as_str()),
        (HeadlineKind::Thinking, "Checking the tests first.")
    );

    let h = headline_of(&[thinking(None, NOW - 12_000)]).expect("headline");
    assert_eq!(h.text, "Thinking (12s)");
    assert_eq!(
        headline_of(&[thinking(None, NOW)]).expect("headline").text,
        "Thinking"
    );
}

#[test]
fn no_thinking_and_no_message_leaves_the_tools_to_carry_the_line() {
    assert_eq!(headline_of(&[done("Bash", command("ls"))]), None);
}

#[test]
fn a_long_message_is_cut_at_its_last_sentence_within_the_limit() {
    let text = format!(
        "{} {} {}",
        "The first sentence is here.",
        "The second sentence is a bit longer than the first one is.",
        "x ".repeat(80)
    );
    assert_eq!(
        shorten_message(&text),
        "The first sentence is here. The second sentence is a bit longer than the first one is."
    );
    let words = "word ".repeat(60);
    let cut = shorten_message(&words);
    assert!(cut.ends_with('…'));
    assert!(chars(&cut) <= HEADLINE_LIMIT);
}

#[test]
fn a_message_keeps_link_text_and_drops_markdown() {
    assert_eq!(
        shorten_message("## Done\n\nSee [the docs](https://example.com/a/b) and `cargo test`."),
        "Done"
    );
    assert_eq!(
        shorten_message("See **[the docs](https://example.com/a/b)** and `cargo test`."),
        "See the docs and cargo test."
    );
}

// spec[verify session.activity.no-arguments]
#[test]
fn free_text_shows_hosts_and_file_names_only() {
    assert_eq!(
        shorten_message(
            "Read /Users/alice/secret-project/notes.md and https://bob:pw@api.example.com/v1/x?key=1 now."
        ),
        "Read notes.md and api.example.com now."
    );
    assert_eq!(
        shorten_message("Saved it to ~/private/plan.txt"),
        "Saved it to plan.txt"
    );
    assert_eq!(shorten_message("Home is /home/alice"), "Home is");
}

// spec[verify session.activity.redacted]
#[test]
fn secrets_in_free_text_are_redacted() {
    for (text, want) in [
        ("Use ghp_0123456789abcdefghijklmn here", "Use ••• here"),
        (
            "Set GITHUB_TOKEN=abc123 first",
            "Set GITHUB_TOKEN=••• first",
        ),
        ("password='a b c' then", "password=••• then"),
        (
            "Header Authorization: Bearer abc.def.ghi",
            "Header Authorization: •••",
        ),
        ("key AKIAIOSFODNN7EXAMPLE leaked", "key ••• leaked"),
        ("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig", "jwt •••"),
    ] {
        assert_eq!(shorten_message(text), want, "{text}");
    }
}

#[test]
fn ordinary_words_and_identifiers_are_not_redacted() {
    let text = "Renamed ActivityLineBuilderRevision in crates/vapor-core/src/activity.rs for v0.7.7 and/or 1/2";
    assert_eq!(
        shorten_message(text),
        "Renamed ActivityLineBuilderRevision in activity.rs for v0.7.7 and/or 1/2"
    );
}

// spec[verify session.activity.no-arguments]
#[test]
fn a_command_shows_its_program_and_a_known_subcommand_only() {
    for (cmd, want) in [
        ("cargo test --workspace", Some("cargo test")),
        (
            "bash -lc 'cd /x && cargo build --release'",
            Some("cargo build"),
        ),
        ("FOO=bar BAZ=qux npm run lint", Some("npm run")),
        (
            "sudo -u root env -i PATH=/bin time timeout 30 git status",
            Some("git status"),
        ),
        ("git log --oneline | head -5 | wc -l", Some("git log +2")),
        ("cat <<'EOF' > /tmp/x\nsecret body\nEOF", Some("cat")),
        ("/usr/local/bin/rg --files /Users/alice", Some("rg")),
        ("./scripts/verify-repo.sh --fast", Some("verify-repo.sh")),
        ("python3 -m pytest tests/", Some("python3")),
        (
            "curl -H 'Authorization: Bearer abc' https://api.example.com/v1?key=x",
            Some("curl"),
        ),
        ("echo hunter2", Some("echo")),
        ("mytool Deploy", Some("mytool")),
        ("mytool deadbeef1234", Some("mytool")),
        ("gh pr create --title 'Fix it'", Some("gh pr")),
        ("cd repo && make", Some("make")),
        ("cargo build 2>&1 | tee build.log", Some("cargo build +1")),
        ("${HOME}/bin/tool run", None),
        ("", None),
        ("ghp_0123456789abcdefghijklmnopqrstuvwxyz run", None),
    ] {
        assert_eq!(command_display(Some(cmd), None).as_deref(), want, "{cmd}");
    }
}

#[test]
fn a_client_label_wins_over_the_command_and_is_reduced() {
    assert_eq!(
        command_display(Some("cargo test"), Some("Run tests in /Users/alice/repo")).as_deref(),
        Some("Run tests in repo")
    );
    assert_eq!(
        command_display(Some("cargo test"), Some("  ")).as_deref(),
        Some("cargo test")
    );
}

#[test]
fn revise_numbers_changes_only() {
    let a = line_of(Client::ClaudeCode, &[done("Bash", command("cargo test"))]);
    let first = revise(None, a.clone(), NOW);
    assert_eq!(first.rev, 1);
    let same = revise(Some(&first), a, NOW);
    assert_eq!(same.rev, 1);
    let b = line_of(
        Client::ClaudeCode,
        &[running("Bash", command("cargo test"))],
    );
    assert_eq!(revise(Some(&same), b, NOW).rev, 2);
}

#[test]
fn a_thinking_headline_holds_for_three_and_a_half_seconds() {
    let at = |text: &str, at_ms| line_of(Client::Codex, &[thinking(Some(text), at_ms)]);
    let shown = revise(None, at("**First**", 1_000), 1_000);
    let held = revise(Some(&shown), at("**Second**", 2_000), 2_000);
    assert_eq!(
        held.headline.as_ref().map(|h| h.text.as_str()),
        Some("First")
    );
    assert_eq!(held.rev, shown.rev);
    let moved = revise(Some(&held), at("**Third**", 4_600), 4_600);
    assert_eq!(
        moved.headline.as_ref().map(|h| h.text.as_str()),
        Some("Third")
    );
    assert_eq!(moved.rev, shown.rev + 1);
}

#[test]
fn every_native_name_in_the_table_is_unique_per_client() {
    for (i, (c, n, _)) in TOOL_NAMES.iter().enumerate() {
        assert!(
            !TOOL_NAMES[..i].iter().any(|(c2, n2, _)| c2 == c && n2 == n),
            "{c:?} {n}"
        );
    }
    for kind in [
        ToolKind::Read,
        ToolKind::Search,
        ToolKind::Edit,
        ToolKind::Delete,
        ToolKind::Move,
        ToolKind::Execute,
        ToolKind::Fetch,
        ToolKind::Agent,
        ToolKind::Message,
        ToolKind::Question,
        ToolKind::Plan,
        ToolKind::Schedule,
        ToolKind::Think,
        ToolKind::Other,
    ] {
        assert_eq!(
            PHRASES.iter().filter(|p| p.kind == kind).count(),
            1,
            "{kind:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Regressions found in review
// ---------------------------------------------------------------------------

fn fetch(url: &str) -> String {
    let args = ToolArgs {
        url: Some(url.into()),
        ..ToolArgs::default()
    };
    texts(&line_of(Client::ClaudeCode, &[done("WebFetch", args)]))[0].to_string()
}

#[test]
fn a_user_part_holding_a_slash_question_mark_or_hash_never_shows_as_the_host() {
    for url in [
        "https://kQ2pL9xZ/aB3@gitlab.example.com/x",
        "https://oauth2:Gz8/kQ2pL9@gitlab.example.com/x",
        "https://deploy:p?ss@host.example.com/",
        "https://alice:secret#x@example.com/",
        "https://alice@intranet/x",
    ] {
        assert_eq!(fetch(url), "Fetched a page", "{url}");
    }
    assert_eq!(
        fetch("https://bob:pw@Docs.Example.com/a?b#c"),
        "Fetched docs.example.com"
    );
    assert_eq!(fetch("http://localhost:8080/x"), "Fetched localhost");
    assert_eq!(fetch("http://10.0.0.1/x"), "Fetched 10.0.0.1");
    assert_eq!(
        shorten_message("See https://alice:pa/ss@example.com/x now"),
        "See now"
    );
    assert_eq!(
        shorten_message("See https://alice:secret#x@example.com/ now"),
        "See now"
    );
    assert_eq!(
        // The part after the space reads as an email address.
        shorten_message("See https://alice:se cret@example.com/ now"),
        "See •••/ now"
    );
}

// spec[verify session.activity.redacted]
#[test]
fn values_after_credential_names_go_in_spaced_flag_and_header_forms() {
    for (text, want) in [
        ("token = hunter2", "token = •••"),
        ("use --password hunter2 now", "use --password ••• now"),
        ("mysql -phunter2", "mysql -p•••"),
        ("passphrase:\thunter2", "passphrase: •••"),
        ("Cookie: sid=abc123def; theme=dark", "Cookie: •••"),
        ("X-Api-Key: abcd1234efgh", "X-Api-Key: •••"),
        ("bearer:abc", "bearer:•••"),
        (
            "Authorization: Basic dXNlcjpwYXNz ok",
            "Authorization: ••• ok",
        ),
        ("Fix the monkey: business", "Fix the monkey: business"),
        ("keyboard: fine", "keyboard: fine"),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
}

#[test]
fn inline_code_in_a_headline_shows_as_a_command_display() {
    assert_eq!(
        shorten_message("Running `psql -h db.internal -U alice payroll` now."),
        "Running psql now."
    );
    assert_eq!(
        shorten_message("Ran `curl -H 'X-Api-Key: abcd1234' https://x.example.com/p`."),
        "Ran curl."
    );
    assert_eq!(
        shorten_message("Then `cargo test --workspace` passed."),
        "Then cargo test passed."
    );
}

#[test]
fn wrapper_options_and_their_values_never_show() {
    for (cmd, want) in [
        ("sudo --user alice deploy", "deploy"),
        ("sudo --user=alice git push", "git push"),
        ("sudo -Eu alice git push", "git push"),
        ("env --unset NAME prog run", "prog"),
        ("timeout --signal KILL 30 prog", "prog"),
        ("timeout -k 5 30s cargo test", "cargo test"),
        ("sudo --weird alice deploy", "sudo"),
        ("env -S 'prog --secret x'", "env"),
        ("timeout alice prog", "timeout"),
    ] {
        assert_eq!(
            command_display(Some(cmd), None).as_deref(),
            Some(want),
            "{cmd}"
        );
    }
}

#[test]
fn only_programs_known_to_take_a_subcommand_show_their_first_argument() {
    for (cmd, want) in [
        ("sftp alicebox", "sftp"),
        ("psql customers", "psql"),
        ("mytool hunter", "mytool"),
        ("npx alicepkg", "npx"),
        ("git push origin main", "git push"),
        ("make release", "make"),
        ("just deploy-alice", "just"),
        ("docker build -t x .", "docker build"),
    ] {
        assert_eq!(
            command_display(Some(cmd), None).as_deref(),
            Some(want),
            "{cmd}"
        );
    }
}

#[test]
fn a_newer_heading_shows_once_the_hold_has_passed_with_no_newer_reasoning() {
    let alpha = thinking(Some("**Alpha**"), 0);
    let beta = thinking(Some("**Beta**"), 1_000);
    let at = |steps: &[Step], now| {
        build(&ActivityInput {
            client: Client::Codex,
            steps,
            lanes_running: 0,
            now_ms: now,
        })
    };
    let text = |l: &ActivityText| l.headline.as_ref().map(|h| h.text.clone());
    let one = revise(None, at(std::slice::from_ref(&alpha), 0), 0);
    let two = revise(Some(&one), at(&[alpha.clone(), beta.clone()], 1_000), 1_000);
    assert_eq!(text(&two).as_deref(), Some("Alpha"));
    assert_eq!(two.rev, 1);
    let steps = [alpha, beta, running("Bash", command("cargo test"))];
    let three = revise(Some(&two), at(&steps, 120_000), 120_000);
    assert_eq!(text(&three).as_deref(), Some("Beta"));
    assert_eq!(three.headline.as_ref().map(|h| h.shown_ms), Some(120_000));
}

#[test]
fn sealed_thinking_stops_counting_at_the_next_step() {
    let steps = [
        thinking(None, 0),
        Step::Tool(ToolCall {
            name: "Bash".into(),
            kind: None,
            server: None,
            status: CallStatus::Running,
            started_ms: 2_000,
            args: command("cargo test"),
        }),
    ];
    let line = build(&ActivityInput {
        client: Client::ClaudeCode,
        steps: &steps,
        lanes_running: 0,
        now_ms: 300_000,
    });
    assert_eq!(
        line.headline.map(|h| h.text).as_deref(),
        Some("Thinking (2s)")
    );
}

#[test]
fn agent_bookkeeping_tools_say_what_they_do() {
    for (client, name, status, want) in [
        (
            Client::Codex,
            "collaboration.wait_agent",
            CallStatus::Running,
            "Waiting for agents",
        ),
        (
            Client::Codex,
            "collaboration.list_agents",
            CallStatus::Done,
            "Listed agents",
        ),
        (
            Client::Codex,
            "collaboration.interrupt_agent",
            CallStatus::Done,
            "Stopped an agent",
        ),
        (Client::Codex, "wait", CallStatus::Done, "Waited"),
        (
            Client::ClaudeCode,
            "ListAgents",
            CallStatus::Done,
            "Listed agents",
        ),
        (
            Client::ClaudeCode,
            "SubagentHandback",
            CallStatus::Done,
            "Reported back",
        ),
        (
            Client::ClaudeCode,
            "CronList",
            CallStatus::Done,
            "Listed schedules",
        ),
        (
            Client::ClaudeCode,
            "CronDelete",
            CallStatus::Done,
            "Removed a schedule",
        ),
        (
            Client::ClaudeCode,
            "TaskStop",
            CallStatus::Done,
            "Stopped a command",
        ),
        (
            Client::Antigravity,
            "manage_subagents",
            CallStatus::Done,
            "Managed agents",
        ),
        (
            Client::Antigravity,
            "define_subagent",
            CallStatus::Done,
            "Defined an agent",
        ),
    ] {
        let line = line_of(client, &[tool(name, None, status, ToolArgs::default())]);
        assert_eq!(texts(&line), [want], "{client:?} {name}");
    }
    let waits = [
        done("collaboration.wait_agent", ToolArgs::default()),
        done("collaboration.wait_agent", ToolArgs::default()),
    ];
    assert_eq!(
        texts(&line_of(Client::Codex, &waits)),
        ["Waited for agents 2 times"]
    );
}

#[test]
fn user_names_prompts_and_payloads_in_free_text_go() {
    for (text, want) in [
        ("Looking in ~alice for config", "Looking in for config"),
        ("alice@macbook:~$ ls", "ls"),
        ("Mail alice@example.com later", "Mail ••• later"),
        ("See example.com?q=alice-private", "See example.com"),
        ("See example.com#alice", "See example.com"),
        (
            "Got data:text/plain;base64,SGVsbG8gYWxpY2U= back",
            "Got back",
        ),
        ("Not javascript:alert(alice) here", "Not here"),
        (
            "Saved to /Users/alice/Clients/Acme Corp/contract.pdf",
            "Saved to contract.pdf",
        ),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
}

// spec[verify session.activity.redacted]
#[test]
fn a_quoted_name_hides_its_whole_quoted_value() {
    for (text, gone) in [
        (
            r#"{"password": "correct horse battery"}"#,
            ["correct", "horse", "battery"],
        ),
        (r#"{"api_key": "abc def"}"#, ["abc", "def", "def"]),
        ("'token': 'alpha beta'", ["alpha", "beta", "beta"]),
    ] {
        let shown = shorten_message(text);
        assert!(shown.contains("•••"), "{shown:?}");
        for word in gone {
            assert!(!shown.contains(word), "{word} in {shown:?}");
        }
    }
    assert_eq!(
        shorten_message(r#"{"note": "two words"}"#),
        r#"{"note": "two words"}"#
    );
}

#[test]
fn short_password_flags_arrows_open_code_and_ssh_targets_hide_their_values() {
    for (text, want) in [
        ("mysql -p hunter2 payroll", "mysql -p ••• payroll"),
        ("ssh -p 2222 box", "ssh -p 2222 box"),
        ("token => hunter2", "token => •••"),
        ("Running `psql -U alice payroll", "Running psql"),
        ("Then ssh root@10.0.0.5 to look", "Then ssh to look"),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
}

/// Inputs of 100 KB shaped to make scanning slow: the caps and the step window keep each
/// build short. The bound is loose, for a debug build on a busy runner.
#[test]
fn large_adversarial_inputs_stay_cheap() {
    let shapes = [
        "[".repeat(100_000),
        "[](".repeat(34_000),
        "/".repeat(100_000),
        "a/a?".repeat(25_000),
        "@".repeat(100_000),
        "`".repeat(100_000),
        "\"".repeat(100_000),
        "password=".repeat(11_000),
        "\u{301}".repeat(50_000),
        "x ".repeat(50_000),
    ];
    let started = std::time::Instant::now();
    for shape in &shapes {
        let args = ToolArgs {
            path: Some(shape.clone()),
            query: Some(shape.clone()),
            command: Some(shape.clone()),
            label: Some(shape.clone()),
            url: Some(shape.clone()),
            agent: Some(shape.clone()),
            recipient: Some(shape.clone()),
            wake_at: Some(shape.clone()),
            ..ToolArgs::default()
        };
        let mut steps = vec![
            Step::Reasoning {
                text: Some(shape.clone()),
                at_ms: 0,
            },
            Step::Message {
                text: shape.clone(),
                at_ms: 1,
            },
        ];
        for kind in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::Execute,
            ToolKind::Fetch,
        ] {
            steps.push(tool("Tool", Some(kind), CallStatus::Done, args.clone()));
        }
        steps.push(tool(shape, None, CallStatus::Done, args.clone()));
        let line = build(&ActivityInput {
            client: Client::ClaudeCode,
            steps: &steps,
            lanes_running: 0,
            now_ms: 2,
        });
        assert!(line.groups.len() <= GROUPS_SHOWN);
        let _ = (thinking_text(shape), command_display(Some(shape), None));
    }
    // A long exploring turn: only the newest tool steps are read.
    let reads: Vec<Step> = (0..20_000)
        .map(|i| done("Read", path(&format!("/repo/src/f{i}.rs"))))
        .collect();
    let line = build(&ActivityInput {
        client: Client::ClaudeCode,
        steps: &reads,
        lanes_running: 0,
        now_ms: 2,
    });
    assert_eq!(line.groups[0].count, 256);
    let ms = started.elapsed().as_millis();
    assert!(ms < 5_000, "{ms} ms");
}

#[test]
fn a_name_glued_to_a_value_ending_in_two_separators_ends() {
    assert_eq!(shorten_message("password=x=pw:: ok"), "password=••• ok");
}

// spec[verify session.activity.redacted]
#[test]
fn email_addresses_never_show() {
    for (text, want) in [
        (
            "Wrote to alice.smith+cc@mail.example.co.uk today",
            "Wrote to ••• today",
        ),
        ("(alice@example.com)", "(•••)"),
        ("mailto:alice@example.com", "mailto:•••"),
        ("Ask @alice about it", "Ask @alice about it"),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
    let args = ToolArgs {
        agent: Some("Reply to bob@example.org".into()),
        ..ToolArgs::default()
    };
    let line = line_of(Client::ClaudeCode, &[running("Agent", args)]);
    assert_eq!(texts(&line), ["Starting an agent: Reply to •••"]);
    assert_eq!(
        command_display(Some("deploy"), Some("Notify carol@example.net")).as_deref(),
        Some("Notify •••")
    );
}

#[test]
fn an_unquoted_windows_path_as_the_program_shows_its_file_name() {
    assert_eq!(
        command_display(Some("\\Users\\alice\\tool run"), None).as_deref(),
        Some("tool")
    );
    assert_eq!(
        command_display(Some("C:\\tools\\git.exe push"), None).as_deref(),
        Some("git.exe")
    );
}

#[test]
fn hidden_format_characters_go_and_emoji_sequences_stay() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} family";
    assert_eq!(shorten_message(family), family);
    assert_eq!(
        shorten_message("\u{2764}\u{FE0F} it"),
        "\u{2764}\u{FE0F} it"
    );
    for hidden in [
        '\u{2800}',
        '\u{0600}',
        '\u{110BD}',
        '\u{13430}',
        '\u{1BCA0}',
        '\u{200D}',
    ] {
        assert_eq!(shorten_message(&format!("a{hidden}b")), "ab", "{hidden:?}");
    }
}

#[test]
fn cuts_never_split_a_mark_or_a_flag() {
    assert_eq!(cut_end("ab\u{1F1FA}\u{1F1F8}\u{1F1EB}\u{1F1F7}", 4), "ab…");
    assert_eq!(cut_end("abce\u{0301}xyz", 5), "abc…");
    assert_eq!(cut_middle("ab\u{0301}cdefgh\u{0301}ij", 6), "ab\u{0301}…ij");
}

#[test]
fn shell_keywords_and_setup_stages_are_not_programs() {
    for (cmd, want) in [
        ("if true; then cargo test; fi", "cargo test"),
        ("for f in a b; do deploy prod; done", "deploy"),
        ("set -x; deploy prod", "deploy"),
        ("export PATH=/x:$PATH; cargo test", "cargo test"),
        ("bash -l -c 'cargo test'", "cargo test"),
        ("bash --login -c 'git push'", "git push"),
        ("bash -o pipefail -c 'git push'", "git push"),
        ("cd /x", "cd"),
    ] {
        assert_eq!(
            command_display(Some(cmd), None).as_deref(),
            Some(want),
            "{cmd}"
        );
    }
}

// ---------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------

/// A piece of adversarial text and what must never show from it.
#[derive(Debug, Clone)]
struct Piece {
    text: String,
    forbidden: Vec<String>,
}

fn piece(text: String, forbidden: Vec<String>) -> Piece {
    Piece { text, forbidden }
}

// A bare &str strategy reparses its pattern on every draw, even inside a vector.
fn generated_text(pattern: &'static str) -> impl Strategy<Value = String> {
    proptest::string::string_regex(pattern).expect("valid test pattern")
}

/// Random-looking key material: letters alternating with capitals and digits.
fn key_body(min: usize, max: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(
        (generated_text("[a-z]"), generated_text("[A-Z0-9]")),
        min..max,
    )
    .prop_map(|pairs| pairs.into_iter().map(|(a, b)| a + &b).collect())
}

fn secret() -> impl Strategy<Value = Piece> {
    prop_oneof![
        (
            proptest::sample::select(vec![
                "ghp_",
                "sk-",
                "github_pat_",
                "xoxb-",
                "glpat-",
                "npm_",
                "AKIA",
                "sk_live_"
            ]),
            key_body(6, 20)
        )
            .prop_map(|(p, b)| piece(format!("{p}{b}"), vec![b])),
        key_body(8, 30).prop_map(|b| piece(b.clone(), vec![b])),
        (key_body(5, 12), key_body(5, 12), key_body(5, 12))
            .prop_map(|(a, b, c)| { piece(format!("eyJ{a}.{b}.{c}"), vec![a, b, c]) }),
        "[A-Za-z0-9+/]{48,120}={0,2}".prop_map(|b| piece(b.clone(), vec![b])),
        (
            proptest::sample::select(vec![
                "password",
                "token",
                "api_key",
                "SECRET",
                "GITHUB_TOKEN",
                "auth",
                "passwd"
            ]),
            proptest::sample::select(vec!["=", ":"]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(n, sep, v)| piece(format!("{n}{sep}{v}"), vec![v])),
        "zqb[a-z]{6}".prop_map(|v| piece(format!("Authorization: Bearer {v}"), vec![v])),
        // Spaced, flag, glued-flag, and header forms.
        (
            proptest::sample::select(vec![
                "password",
                "token",
                "api_key",
                "client_secret",
                "pw",
                "passphrase",
                "X-Api-Key",
            ]),
            proptest::sample::select(vec![" = ", ": ", ":\t", " =", "= "]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(n, sep, v)| piece(format!("{n}{sep}{v}"), vec![v])),
        (
            proptest::sample::select(vec!["password", "token", "api-key", "auth-token"]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(n, v)| piece(format!("--{n} {v}"), vec![v])),
        "zqv[a-z]{5}".prop_map(|v| piece(format!("-p{v}"), vec![v])),
        "zqv[a-z]{5}".prop_map(|v| piece(format!("-p {v}"), vec![v])),
        (
            proptest::sample::select(vec!["password", "api_key", "token", "client_secret"]),
            proptest::sample::select(vec!["\"", "'"]),
            "zqv[a-z]{5}",
            "zqw[a-z]{5}",
        )
            .prop_map(|(n, q, v, w)| piece(format!("{{{q}{n}{q}: {q}{v} {w}{q}}}"), vec![v, w])),
        "zqv[a-z]{5}".prop_map(|v| piece(format!("token => {v}"), vec![v])),
        (
            proptest::sample::select(vec![
                "Cookie: sid=",
                "X-Api-Key: ",
                "Proxy-Authorization: Basic ",
                "bearer:",
                "Authorization: Token ",
            ]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(h, v)| piece(format!("{h}{v}"), vec![v])),
    ]
}

fn home_path() -> impl Strategy<Value = Piece> {
    (
        "zqu[a-z]{5}",
        "zqd[a-z]{5}",
        "f[a-z]{2,6}\\.(rs|md|txt)",
        0..5usize,
    )
        .prop_map(|(user, dir, file, shape)| {
            let text = match shape {
                0 => format!("/Users/{user}/{dir}/{file}"),
                1 => format!("/home/{user}/{dir}/{file}"),
                2 => format!("C:\\Users\\{user}\\{dir}\\{file}"),
                3 => format!("file:///Users/{user}/{dir}/{file}"),
                _ => format!("/Users/{user}"),
            };
            piece(text, vec![user, dir])
        })
}

fn other_path() -> impl Strategy<Value = Piece> {
    ("zqd[a-z]{5}", "zqd[a-z]{5}", "f[a-z]{2,6}", any::<bool>()).prop_map(|(a, b, f, tilde)| {
        let text = if tilde {
            format!("~/{a}/{b}/{f}")
        } else {
            format!("/var/{a}/{b}/{f}")
        };
        piece(text, vec![a, b])
    })
}

fn url() -> impl Strategy<Value = Piece> {
    let full = (
        "zqu[A-Za-z]{4}",
        "zqp[a-z]{4}",
        // A user part can hold reserved characters and spaces in practice.
        proptest::sample::select(vec!["", "/", "?", "#", " ", "/?", "%2F"]),
        "zqt[A-Z0-9]{4}",
        "h[a-z]{3}\\.example\\.com",
        "zqa[a-z]{4}",
        "zqk[a-z]{4}",
        "zqf[a-z]{4}",
        proptest::sample::select(vec!["https", "http", "ssh", "git+ssh"]),
    )
        .prop_map(|(user, pass, reserved, tail, host, path, value, frag, scheme)| {
            piece(
                format!(
                    "{scheme}://{user}:{pass}{reserved}{tail}@{host}:8443/{path}/x?q={value}&a=1#{frag}"
                ),
                vec![user, pass, tail, path, value, frag],
            )
        });
    let bare = (
        "h[a-z]{3}\\.example\\.com",
        "zqk[a-z]{4}",
        // A path after a bare host ends in a file name, which shows by design.
        proptest::sample::select(vec!["?q=", "#", "?", "?a=1&k="]),
    )
        .prop_map(|(host, value, sep)| piece(format!("{host}{sep}{value}"), vec![value]));
    let token_user = (
        "zqt[A-Za-z0-9]{6}",
        "zqt[A-Za-z0-9]{6}",
        "h[a-z]{3}\\.example\\.com",
    )
        .prop_map(|(a, b, host)| piece(format!("https://{a}/{b}@{host}/x"), vec![a, b]));
    let others = prop_oneof![
        "zqd[a-z]{6}".prop_map(|v| piece(format!("data:text/plain;base64,{v}"), vec![v])),
        "zqu[a-z]{5}".prop_map(|u| piece(format!("~{u}"), vec![u])),
        "zqu[a-z]{5}".prop_map(|u| piece(format!("{u}@macbook:~$"), vec![u])),
        (
            "zqm[a-z]{4}",
            "zqn[a-z]{4}",
            proptest::sample::select(vec!["", ".", "+tag", "_x"])
        )
            .prop_map(|(l, d, extra)| piece(format!("{l}{extra}@{d}.example.com"), vec![l, d])),
    ];
    prop_oneof![3 => full, 1 => bare, 1 => token_user, 1 => others]
}

fn noise() -> impl Strategy<Value = Piece> {
    prop_oneof![
        generated_text("\\PC{0,24}").prop_map(|t| piece(t, vec![])),
        generated_text(any::<String>()).prop_map(|t| piece(t, vec![])),
        proptest::collection::vec(
            proptest::sample::select(vec![
                '\u{202E}',
                '\u{2066}',
                '\u{200B}',
                '\u{FEFF}',
                '\u{0007}',
                '\u{001B}',
                '\n',
                '\r',
                '\t',
                '\u{0085}',
                '\u{2028}',
                '\u{00AD}',
                '\u{E0041}',
                'a',
                ' ',
                '\u{0301}',
            ]),
            0..20
        )
        .prop_map(|cs| piece(cs.into_iter().collect(), vec![])),
        (1usize..120).prop_map(|n| piece("long ".repeat(n), vec![])),
        "[a-z]{1,8}( [a-z]{1,8}){0,6}\\.".prop_map(|t| piece(t, vec![])),
    ]
}

fn text_pieces() -> impl Strategy<Value = Piece> {
    pieces_of(false)
}

/// Text for a headline, which can also quote a command as inline code.
fn prose_pieces() -> impl Strategy<Value = Piece> {
    pieces_of(true)
}

fn pieces_of(inline: bool) -> impl Strategy<Value = Piece> {
    // Inline code, with no backtick in the text around it to pair with its fences.
    let code = command_piece()
        .prop_map(|c| piece(format!("`` {} ``", c.text.replace('`', "")), c.forbidden));
    let other = prop_oneof![
        3 => noise(),
        2 => secret(),
        2 => home_path(),
        1 => other_path(),
        2 => url(),
    ]
    .prop_map(move |p| {
        if inline {
            piece(p.text.replace('`', ""), p.forbidden)
        } else {
            p
        }
    });
    proptest::collection::vec(
        (
            prop_oneof![10 => other, u32::from(inline) => code],
            proptest::sample::select(vec![" ", "\n", "\t", ", ", " (", "=", ":", "\u{202E}"]),
        ),
        0..6,
    )
    .prop_map(|parts| {
        let mut text = String::new();
        let mut forbidden = Vec::new();
        for (p, sep) in parts {
            text.push_str(&p.text);
            text.push_str(sep);
            forbidden.extend(p.forbidden);
        }
        piece(text, forbidden)
    })
}

/// A wrapper before the program, and what its options must never show.
fn wrapper() -> impl Strategy<Value = (String, Vec<String>)> {
    let plain = proptest::sample::select(vec![
        "",
        "sudo ",
        "sudo -u root ",
        "env -i ",
        "time ",
        "timeout 30 ",
        "nohup ",
        "timeout --signal KILL 30 ",
        "time -p ",
    ])
    .prop_map(|w| (w.to_string(), vec![]));
    let valued = (
        proptest::sample::select(vec![
            "sudo --user {v} ",
            "sudo --user={v} ",
            "sudo -Eu {v} ",
            "sudo --chdir=/x/{v} ",
            "env --unset {V} ",
            "env -u {V} ",
            "env --chdir {v} ",
            "timeout -k {n} 30 ",
            "sudo --unknown {v} ",
            "env -S '{v} x' ",
            "time -o {v} ",
        ]),
        "zqw[a-z]{5}",
    )
        .prop_map(|(w, v)| {
            let upper = v.to_ascii_uppercase();
            (
                w.replace("{v}", &v)
                    .replace("{V}", &upper)
                    .replace("{n}", "5"),
                vec![v],
            )
        });
    prop_oneof![plain, valued]
}

/// A program and its first argument, and what must never show from them.
fn program_and_first() -> impl Strategy<Value = (String, String, Vec<String>)> {
    let forbidden_first = prop_oneof![
        "zqf[a-z]{4}".prop_map(|v| (format!("--flag={v}"), vec![v])),
        "Zqa[a-z]{4}".prop_map(|v| (v.clone(), vec![v])),
        home_path().prop_map(|p| (p.text, p.forbidden)),
    ];
    let known = (
        proptest::sample::select(vec![
            "git",
            "cargo",
            "/usr/bin/git",
            "npm",
            "docker",
            "kubectl",
        ]),
        prop_oneof![
            proptest::sample::select(vec!["build", "test", "push", "run", "pr"])
                .prop_map(|s| (s.to_string(), vec![])),
            forbidden_first.clone(),
        ],
    )
        .prop_map(|(p, (first, f))| (p.to_string(), first, f));
    // Any other program: its first argument never shows, however ordinary it looks.
    let other = (
        "[a-z][a-z0-9]{1,7}".prop_filter("a program that takes no subcommand", |p| {
            ![
                "git",
                "cargo",
                "npm",
                "pnpm",
                "yarn",
                "bun",
                "deno",
                "gh",
                "go",
                "docker",
                "podman",
                "kubectl",
                "helm",
                "brew",
                "pip",
                "pip3",
                "uv",
                "poetry",
                "swift",
                "xcodebuild",
                "terraform",
                "bundle",
                "mix",
                "dotnet",
                "flutter",
                "rustup",
                "vapor",
                "sudo",
                "env",
                "time",
                "timeout",
                "bash",
                "sh",
                "zsh",
                "dash",
                "fish",
                "do",
                "if",
                "then",
                "else",
                "elif",
                "while",
                "until",
            ]
            .contains(&p.as_str())
        }),
        prop_oneof![
            "zqs[a-z]{4}".prop_map(|v| (v.clone(), vec![v])),
            forbidden_first,
        ],
    )
        .prop_map(|(p, (first, f))| (p, first, f));
    prop_oneof![
        known,
        other,
        Just((
            "./run.sh".to_string(),
            "zqsabcd".to_string(),
            vec!["zqsabcd".to_string()]
        ))
    ]
}

/// A command whose arguments, flag values, and environment values carry markers.
/// A command whose arguments, flag values, and environment values carry markers.
fn command_piece() -> impl Strategy<Value = Piece> {
    (
        wrapper(),
        proptest::option::of("zqe[a-z]{5}"),
        program_and_first(),
        proptest::collection::vec("zqr[a-z]{5}", 0..4),
        proptest::sample::select(vec![
            "",
            " | tee zqrlogfile",
            " && make zqrtarget",
            "; echo zqrdone",
        ]),
        proptest::sample::select(vec![0u8, 1, 2, 3]),
    )
        .prop_map(
            |((wrap, wrap_marks), env, (program, first, first_marks), rest, tail, shell)| {
                let mut forbidden: Vec<String> = rest.clone();
                forbidden.extend(first_marks);
                forbidden.extend(wrap_marks);
                if let Some(v) = &env {
                    forbidden.push(v.clone());
                }
                forbidden.extend(
                    tail.split(' ')
                        .filter(|w| w.starts_with("zqr"))
                        .map(str::to_string),
                );
                let assign = env.map(|v| format!("API_TOKEN={v} ")).unwrap_or_default();
                let inner = format!("{wrap}{assign}{program} {first} {}{tail}", rest.join(" "));
                let text = match shell {
                    0 => inner,
                    1 => format!("bash -lc '{}'", inner.replace('\'', "")),
                    2 => format!("bash -o pipefail -l -c '{}'", inner.replace('\'', "")),
                    _ => format!("{inner}\ncat <<EOF\nzqrheredoc\nEOF"),
                };
                forbidden.push("zqrheredoc".into());
                piece(text, forbidden)
            },
        )
}

fn opt(p: Option<Piece>, forbidden: &mut Vec<String>) -> Option<String> {
    p.map(|p| {
        forbidden.extend(p.forbidden);
        p.text
    })
}

fn kind_strategy() -> impl Strategy<Value = Option<ToolKind>> {
    proptest::option::of(proptest::sample::select(vec![
        ToolKind::Read,
        ToolKind::Search,
        ToolKind::Edit,
        ToolKind::Delete,
        ToolKind::Move,
        ToolKind::Execute,
        ToolKind::Fetch,
        ToolKind::Agent,
        ToolKind::Message,
        ToolKind::Question,
        ToolKind::Plan,
        ToolKind::Schedule,
        ToolKind::Think,
        ToolKind::Other,
    ]))
}

fn status_strategy() -> impl Strategy<Value = CallStatus> {
    prop_oneof![
        Just(CallStatus::Running),
        Just(CallStatus::Done),
        proptest::option::of(any::<i32>()).prop_map(|exit| CallStatus::Failed { exit }),
        Just(CallStatus::Declined),
        Just(CallStatus::Interrupted),
    ]
}

fn name_strategy() -> impl Strategy<Value = Piece> {
    prop_oneof![
        3 => proptest::sample::select(
            TOOL_NAMES.iter().map(|(_, n, _)| *n).collect::<Vec<_>>()
        )
        .prop_map(|n| piece(n.to_string(), vec![])),
        1 => "mcp__[a-z-]{1,30}__[a-z_]{0,40}".prop_map(|n| piece(n, vec![])),
        1 => generated_text("\\PC{0,40}").prop_map(|n| piece(n, vec![])),
        1 => secret(),
        1 => home_path(),
    ]
}

fn step_strategy() -> impl Strategy<Value = (Step, Vec<String>)> {
    let tool = (
        name_strategy(),
        kind_strategy(),
        proptest::option::of(name_strategy()),
        status_strategy(),
        -100_000i64..200_000,
        (
            proptest::option::of(text_pieces()),
            proptest::option::of(text_pieces()),
            proptest::option::of(prop_oneof![command_piece(), text_pieces()]),
            proptest::option::of(text_pieces()),
            proptest::option::of(prop_oneof![url(), text_pieces()]),
            proptest::option::of(text_pieces()),
            proptest::option::of(text_pieces()),
            proptest::option::of(text_pieces()),
            proptest::option::of((any::<u32>(), any::<u32>())),
        ),
    )
        .prop_map(|(name, kind, server, status, started_ms, a)| {
            let (path, query, command, label, url, agent, recipient, wake_at, lines) = a;
            let mut forbidden = Vec::new();
            let args = ToolArgs {
                path: opt(path, &mut forbidden),
                query: opt(query, &mut forbidden),
                command: opt(command, &mut forbidden),
                label: opt(label, &mut forbidden),
                url: opt(url, &mut forbidden),
                agent: opt(agent, &mut forbidden),
                recipient: opt(recipient, &mut forbidden),
                plan: lines.map(|(d, t)| PlanSteps { done: d, total: t }),
                wake_at: opt(wake_at, &mut forbidden),
                lines: lines.map(|(a, r)| LineCounts {
                    added: a,
                    removed: r,
                }),
            };
            let name_text = opt(Some(name), &mut forbidden).unwrap_or_default();
            let server = opt(server, &mut forbidden);
            (
                Step::Tool(ToolCall {
                    name: name_text,
                    kind,
                    server,
                    status,
                    started_ms,
                    args,
                }),
                forbidden,
            )
        });
    prop_oneof![
        3 => tool,
        1 => (proptest::option::of(prose_pieces()), any::<i64>()).prop_map(|(t, at_ms)| {
            let forbidden = t.as_ref().map(|p| p.forbidden.clone()).unwrap_or_default();
            (Step::Reasoning { text: t.map(|p| p.text), at_ms }, forbidden)
        }),
        1 => (prose_pieces(), any::<i64>()).prop_map(|(t, at_ms)| {
            (Step::Message { text: t.text, at_ms }, t.forbidden)
        }),
    ]
}

fn shown_text(line: &ActivityText) -> Vec<String> {
    let mut out: Vec<String> = line.groups.iter().map(|g| g.text.clone()).collect();
    out.extend(line.groups.iter().filter_map(|g| g.server.clone()));
    out.extend(line.headline.as_ref().map(|h| h.text.clone()));
    out.push(line.tools_text());
    out
}

fn check_line(line: &ActivityText, forbidden: &[String]) -> Result<(), TestCaseError> {
    prop_assert!(line.groups.len() <= GROUPS_SHOWN);
    prop_assert!(
        chars(&line.tools_text()) <= TOOLS_LIMIT,
        "{}",
        line.tools_text()
    );
    if let Some(h) = &line.headline {
        prop_assert!(chars(&h.text) <= HEADLINE_LIMIT, "{}", h.text);
    }
    for g in &line.groups {
        prop_assert!(chars(&g.text) <= PHRASE_LIMIT, "{}", g.text);
        prop_assert!(!g.text.is_empty());
    }
    for text in shown_text(line) {
        let cs: Vec<char> = text.chars().collect();
        for (i, &c) in cs.iter().enumerate() {
            // A joiner stays only between pictographs, a style selector only after one.
            let in_emoji = match c {
                '\u{200D}' => i > 0 && cs.get(i + 1).is_some_and(|&n| is_pictograph(n)),
                '\u{FE0F}' => i > 0 && is_pictograph(cs[i - 1]),
                _ => false,
            };
            prop_assert!(
                !c.is_control() && (!is_hidden(c) || in_emoji),
                "{:?} in {:?}",
                c,
                text
            );
        }
        prop_assert!(text.trim() == text || text.is_empty(), "{:?}", text);
        for bad in ["://", "/Users/", "/home/", "\\Users\\", "~/"] {
            prop_assert!(!text.contains(bad), "{bad} in {text:?}");
        }
        for f in forbidden {
            let f_chars: Vec<char> = f.chars().collect();
            let window = 8.min(f_chars.len());
            let lower = text.to_lowercase();
            for w in f_chars.windows(window) {
                let w: String = w.iter().collect::<String>().to_lowercase();
                prop_assert!(!lower.contains(&w), "{w:?} of {f:?} in {text:?}");
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    // spec[verify session.activity.no-arguments]
    // spec[verify session.activity.redacted]
    // spec[verify session.activity.bounded]
    // spec[verify session.activity.deterministic]
    // spec[verify session.activity.no-model]
    /// Nothing from a path, a URL beyond its host, a command's arguments, an environment
    /// value, or a secret reaches the line; the line keeps its limits, holds only
    /// visible characters, and is the same for the same steps.
    #[test]
    fn the_line_never_shows_forbidden_material(
        steps in proptest::collection::vec(step_strategy(), 0..9),
        lanes in 0u32..4,
        now_ms in any::<i64>(),
        client in proptest::sample::select(vec![
            Client::ClaudeCode, Client::Codex, Client::Antigravity, Client::Other,
        ]),
    ) {
        let forbidden: Vec<String> = steps.iter().flat_map(|(_, f)| f.clone()).collect();
        let steps: Vec<Step> = steps.into_iter().map(|(s, _)| s).collect();
        let input = ActivityInput { client, steps: &steps, lanes_running: lanes, now_ms };
        let line = build(&input);
        check_line(&line, &forbidden)?;
        prop_assert_eq!(&line, &build(&input));
        let revised = revise(Some(&revise(None, line.clone(), now_ms)), line, now_ms);
        prop_assert_eq!(revised.rev, 1);
    }

    /// A command display never shows an argument after the first, a flag, an
    /// environment value, or a heredoc body, and stays within its limit.
    #[test]
    fn a_command_display_never_shows_arguments(cmd in command_piece()) {
        if let Some(shown) = command_display(Some(&cmd.text), None) {
            prop_assert!(chars(&shown) <= COMMAND_LIMIT);
            for f in &cmd.forbidden {
                prop_assert!(!shown.contains(f.as_str()), "{f:?} in {shown:?} from {:?}", cmd.text);
            }
            prop_assert!(!shown.contains('/') && !shown.contains('='), "{shown:?}");
        }
    }

    /// Arbitrary text never panics, and a headline or a phrase built from it stays
    /// within its limit.
    #[test]
    fn arbitrary_text_keeps_the_limits(
        text in generated_text(any::<String>()),
        cmd in generated_text(any::<String>()),
    ) {
        prop_assert!(chars(&shorten_message(&text)) <= HEADLINE_LIMIT);
        if let Some(t) = thinking_text(&text) {
            prop_assert!(chars(&t) <= HEADLINE_LIMIT);
        }
        if let Some(c) = command_display(Some(&cmd), Some(&text)) {
            prop_assert!(chars(&c) <= COMMAND_LIMIT);
        }
        if let Some(c) = command_display(Some(&cmd), None) {
            prop_assert!(chars(&c) <= COMMAND_LIMIT);
        }
    }
}

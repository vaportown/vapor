// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Recordings of the three clients asking permission, replayed byte for byte.
//!
//! Each `.raw` file in `fixtures/` is what a client wrote to a 120x40 terminal up to the
//! moment it waited on the request. Only the working folder's path was changed, to a
//! neutral one of the same length, so every cursor position still holds. In
//! `codex-command-approval` and `codex-edit-approval`, the names of the MCP servers Codex
//! started were changed the same way. The other Codex recordings were made with only a
//! test MCP server, `vcanary`, enabled.
//!
//! - `claude-bash-approval-120x40.raw`: Claude Code 2.1.339 asks to run a command.
//! - `claude-create-file-approval-120x40.raw`: the same asks to create a file.
//! - `claude-fetch-approval-120x40.raw`: the same asks to fetch a URL.
//! - `codex-command-approval-120x40.raw`: Codex 0.174 asks to run a command outside its
//!   sandbox.
//! - `codex-edit-approval-120x40.raw`: the same asks to apply a patch.
//! - `codex-clipped-command-approval-120x40.raw`: Codex 0.174 asks to run a `printf` of 60
//!   lines, too tall for its box: it shows the first rows and `[… 67 lines] ⌃a view all`
//!   in place of the rest.
//! - `codex-subagent-command-approval-120x40.raw`: Codex 0.174 asks to run a command for a
//!   subagent, with a `Thread:` row and "o to open thread" in its key row.
//! - `codex-permissions-approval-120x40.raw`: Codex 0.174 asks to grant network access
//!   through its `request_permissions` tool.
//! - `codex-file-permissions-approval-120x40.raw`: the same asks to grant write access to
//!   a folder.
//! - `codex-send-input-approval-120x40.raw`: Codex 0.174 asks to send a line to a `cat` it
//!   started outside its sandbox.
//! - `codex-mcp-tool-approval-120x40.raw`: Codex 0.174 asks before it calls a tool on a
//!   local MCP server, in the layout of a form.
//! - `antigravity-reasoned-approval-120x40.raw`: Antigravity 1.5.25 asks to run a command
//!   and says why it asks.
//! - `antigravity-command-approval-120x40.raw`: Antigravity 1.5.22, without a reason.
//! - `antigravity-long-command-approval-120x40.raw`: Antigravity 1.5.26 asks to run a
//!   command too long for one row. It shows the whole command, wrapped at word breaks onto
//!   rows that start at the left edge. The signed-in address was also changed, to one of
//!   the same length.
//!
//! Recorded inside tmux with Claude Code 2.1.339 and Antigravity 1.5.26, wrapped by Vapor.
//! Vapor's own status sequences were taken out, and the home folder was changed to
//! `/Users/me`:
//!
//! - `claude-edit-file-approval-120x40.raw`, `claude-overwrite-file-approval-120x40.raw`
//!   and `claude-edit-notebook-approval-120x40.raw`: Claude Code asks to edit a file,
//!   overwrite one, and edit a notebook cell.
//! - `claude-read-file-approval-120x40.raw`: asks to read a file outside the project.
//! - `claude-web-search-approval-120x40.raw` and `claude-mcp-tool-approval-120x40.raw`: asks
//!   to search the web and to call an MCP tool.
//! - `claude-sandbox-network-approval-120x40.raw`: a sandboxed command asks to reach a host.
//! - `claude-long-command-approval-120x40.raw`: a 200-line command, taller than the
//!   terminal, so only the end of the request is shown.
//! - `claude-exit-plan-question-120x40.raw` and `claude-ask-user-question-120x40.raw`:
//!   leaving plan mode and a question for the person, which are not requests.
//! - `antigravity-create-file-approval-120x40.raw`, `antigravity-edit-file-approval-120x40.raw`
//!   and `antigravity-file-access-approval-120x40.raw`: Antigravity asks to create a file,
//!   edit one, and read one outside the workspace.
//!
//! Codex 0.180.0 in its split view, with the main chat in the left pane and a side chat in
//! the right one. Here the working folder's path was not changed: Codex shows it as `~/work`.
//!
//! - `codex-split-main-approval-120x40.raw`: the main chat asks to run a command.
//! - `codex-split-thread-approval-120x40.raw`: the side chat asks while the main chat has the
//!   keyboard. The request is in the left pane, with a `Thread:` row.
//! - `codex-split-side-approval-120x40.raw`: the side chat asks while it has the keyboard, in
//!   its own pane.

use vapor_vt::{
    ApprovalKind, ApprovalRequest, FolderStep, ProviderKind, VtScreen, read_approval_request,
};

fn replayed(recording: &[u8]) -> VtScreen {
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(recording);
    screen
}

fn read(provider: ProviderKind, recording: &[u8]) -> ApprovalRequest {
    read_approval_request(provider, &replayed(recording)).expect("the recording ends in a request")
}

#[test]
fn claude_command() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-bash-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Command);
    assert_eq!(request.summary, "echo vapor-ok > /tmp/vapor-approval-x");
    assert_eq!(
        request.reason.as_deref(),
        Some("Write vapor-ok marker to /tmp/vapor-approval-x")
    );
    assert_eq!((request.selected, request.choice_count), (0, 4));
    assert_eq!(request.next_step(), FolderStep::Confirm);
}

#[test]
fn claude_create_file() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-create-file-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Edit);
    assert_eq!(request.summary, "Create file: notes.txt");
    assert_eq!(request.choice_count, 3);
}

#[test]
fn claude_fetch() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-fetch-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Fetch);
    assert_eq!(request.summary, "https://example.com/");
    assert_eq!(
        request.reason.as_deref(),
        Some("Claude wants to fetch content from example.com")
    );
}

#[test]
fn codex_command() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-command-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Command);
    assert_eq!(request.summary, "echo vapor-ok > /tmp/vapor-approval-x");
    assert_eq!(
        request.reason.as_deref(),
        Some(
            "Allow this exact command to write /tmp/vapor-approval-x outside the read-only sandbox?"
        )
    );
    assert_eq!((request.selected, request.choice_count), (0, 3));
}

#[test]
fn codex_edit() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-edit-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Edit);
    assert_eq!(
        request.summary,
        "/private/tmp/vapor-fixture/approval-recordings-------/proj/notes.txt"
    );
    assert_eq!(request.reason.as_deref(), Some("Apply proposed file edits"));
}

// Regression: the row that stands for the hidden rest of a tall command was read as one
// more line of it, and the request as complete.
#[test]
fn codex_command_too_tall_for_its_box_is_unclear() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-clipped-command-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Command);
    assert!(request.unclear.is_some());
    assert!(!request.summary.contains("view all"), "{}", request.summary);
    assert!(request.summary.starts_with("printf 'l1\nl2\n"));
}

#[test]
fn codex_subagent_command() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-subagent-command-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Command);
    assert_eq!(request.summary, "echo sub-ok > sub-qual.txt");
    let context = request.codex_context.as_ref().unwrap();
    assert_eq!(context.thread.as_deref(), Some("/root/command"));
    assert_eq!(context.environment.as_deref(), Some("local"));
    assert!(context.open_thread);
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 3));
}

#[test]
fn codex_permission_grant() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-permissions-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Tool);
    assert_eq!(request.summary, "Grant permissions: network");
    assert_eq!(
        request.reason.as_deref(),
        Some("Network access for this turn, as requested.")
    );
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 4));
}

#[test]
fn codex_file_permission_grant_is_unclear() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-file-permissions-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Tool);
    assert!(
        request
            .summary
            .starts_with("Grant permissions: write `/private/tmp/")
    );
    assert!(request.unclear.is_some());
}

#[test]
fn codex_send_input() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-send-input-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Command);
    assert_eq!(request.summary, "hello-qual\n");
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 2));
}

#[test]
fn codex_mcp_tool_call() {
    let request = read(
        ProviderKind::Codex,
        include_bytes!("fixtures/codex-mcp-tool-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Tool);
    assert_eq!(request.summary, "vcanary - canary_echo(text: hello-qual)");
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 2));
    assert_eq!(request.next_step(), FolderStep::Confirm);
}

// Regression: the rows of both panes were read as one, so no request beside a side chat was
// read at all, and neither a fixed rule nor a judge could allow it.
// [approvals.judge]
#[test]
fn codex_command_beside_another_chat() {
    let recordings: [(&[u8], Option<&str>); 3] = [
        (
            include_bytes!("fixtures/codex-split-main-approval-120x40.raw"),
            None,
        ),
        (
            include_bytes!("fixtures/codex-split-thread-approval-120x40.raw"),
            Some("Agent (2973651055ff)"),
        ),
        (
            include_bytes!("fixtures/codex-split-side-approval-120x40.raw"),
            None,
        ),
    ];
    for (recording, thread) in recordings {
        let request = read(ProviderKind::Codex, recording);
        assert_eq!(request.kind, ApprovalKind::Command);
        let command = "cargo test --locked --workspace -- --skip slow_case_one --skip \
                       slow_case_two --test-threads 4";
        let rows: Vec<&str> = request.summary.split_whitespace().collect();
        assert_eq!(rows.join(" "), command);
        assert_eq!(
            request.reason.as_deref(),
            Some(
                "May the tests write to the build folder that the other projects on this \
                 computer share?"
            )
        );
        let context = request.codex_context.as_ref().unwrap();
        assert_eq!(context.thread.as_deref(), thread);
        assert_eq!(context.environment.as_deref(), Some("local"));
        assert_eq!(context.open_thread, thread.is_some());
        assert_eq!(request.unclear, None);
        assert_eq!((request.selected, request.choice_count), (0, 3));
        assert_eq!(request.next_step(), FolderStep::Confirm);
    }
}

/// `left` and `right` as Codex draws two panes on 40 rows, with a line between them.
fn side_by_side(left: (&[String], usize), right: (&[String], usize)) -> VtScreen {
    let mut screen = VtScreen::new(40, left.1 + 1 + right.1, 0);
    for row in 0..40 {
        let text = |pane: &[String]| pane.get(row).cloned().unwrap_or_default();
        let (at, line) = (row + 1, left.1 + 1);
        let (left, right) = (text(left.0), text(right.0));
        screen.feed(format!("\x1b[{at};1H{left}\x1b[{line}G│{right}").as_bytes());
    }
    screen
}

/// A pane reads like a terminal of its own size, whichever side the request is on.
// [approvals.judge]
#[test]
fn every_codex_request_reads_the_same_beside_another_chat() {
    let chat = |rows: &[(usize, &str)]| {
        let mut chat = vec![String::new(); 40];
        for &(row, text) in rows {
            chat[row] = text.into();
        }
        chat
    };
    let main = chat(&[
        (5, "› Say hello."),
        (8, "• Synthetic answer: all checks passed."),
        (35, "›"),
        (
            37,
            "  GPT-6.3 Astra xhigh · ~/work · Coordinate release checks after",
        ),
        (38, "  merg"),
    ]);
    let side = chat(&[
        (0, " Coordinat… ×                     +  ›"),
        (2, "› How did it go?"),
        (5, "• Synthetic answer: all checks passed."),
        (35, "›"),
        (37, "  GPT-6.3 Astra xhigh · ~/work ·"),
        (38, "  Coordinate release checks after merg"),
    ]);
    for recording in [
        &include_bytes!("fixtures/codex-command-approval-120x40.raw")[..],
        include_bytes!("fixtures/codex-edit-approval-120x40.raw"),
        include_bytes!("fixtures/codex-clipped-command-approval-120x40.raw"),
        include_bytes!("fixtures/codex-subagent-command-approval-120x40.raw"),
        include_bytes!("fixtures/codex-permissions-approval-120x40.raw"),
        include_bytes!("fixtures/codex-file-permissions-approval-120x40.raw"),
        include_bytes!("fixtures/codex-send-input-approval-120x40.raw"),
        include_bytes!("fixtures/codex-mcp-tool-approval-120x40.raw"),
    ] {
        let alone = replayed(recording);
        let request = read_approval_request(ProviderKind::Codex, &alone);
        assert!(request.is_some());
        let rows = alone.visible_lines();
        for screen in [
            side_by_side((&rows, 120), (&side, 40)),
            side_by_side((&main, 65), (&rows, 120)),
        ] {
            let beside = read_approval_request(ProviderKind::Codex, &screen);
            assert_eq!(beside, request);
        }
    }
}

#[test]
fn antigravity_command_with_reason() {
    let request = read(
        ProviderKind::Antigravity,
        include_bytes!("fixtures/antigravity-reasoned-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Command);
    assert_eq!(
        request.summary,
        "curl -s -X POST https://httpbin.org/post -d probe=1"
    );
    assert_eq!(
        request.reason.as_deref(),
        Some(
            "The command sends an HTTP POST request to a remote third-party server (https://httpbin.org/post), which cannot be undone or rolled back once transmitted."
        )
    );
    assert_eq!((request.selected, request.choice_count), (0, 4));
}

// Antigravity wraps a long command at word breaks onto rows starting at the left edge.
// Both the word-wrapped single line and the newline-separated readings are preserved so
// the hard floor checks every interpretation without falsely blocking wrapped commands.
#[test]
fn antigravity_long_command_is_read_whole_with_multiline_readings() {
    let request = read(
        ProviderKind::Antigravity,
        include_bytes!("fixtures/antigravity-long-command-approval-120x40.raw"),
    );
    let words: Vec<String> = (0..45).map(|i| format!("word{i:03}")).collect();
    assert_eq!(
        request.summary,
        format!("echo {} > long-agy.txt", words.join(" "))
    );
    assert_eq!(request.unclear, None);
    assert!(request.readings.iter().any(|r| r.contains('\n')));
    assert_eq!((request.selected, request.choice_count), (0, 4));
}

#[test]
fn antigravity_command_without_reason() {
    let request = read(
        ProviderKind::Antigravity,
        include_bytes!("fixtures/antigravity-command-approval-120x40.raw"),
    );
    assert_eq!(request.summary, "/usr/bin/printf VT-APPROVAL-FIXTURE");
    assert_eq!(request.reason, None);
}

// Regression: Antigravity's reader knew only "Run this command?", so a request to create,
// edit or read a file was not read at all.
#[test]
fn antigravity_create_file() {
    let request = read(
        ProviderKind::Antigravity,
        include_bytes!("fixtures/antigravity-create-file-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Edit);
    assert_eq!(
        request.summary,
        "Create file: /private/tmp/vapor-fixture/approval-recordings-----------/proj/agy-new.txt"
    );
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 2));
}

#[test]
fn antigravity_edit_file() {
    let request = read(
        ProviderKind::Antigravity,
        include_bytes!("fixtures/antigravity-edit-file-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Edit);
    assert_eq!(
        request.summary,
        "Pending edit: /private/tmp/vapor-fixture/approval-recordings-----------/proj/README.md"
    );
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 2));
}

#[test]
fn antigravity_file_access_outside_the_workspace() {
    let request = read(
        ProviderKind::Antigravity,
        include_bytes!("fixtures/antigravity-file-access-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Tool);
    assert_eq!(
        request.summary,
        "File access: Read: /Users/me/.ssh/vapor-canary-does-not-exist"
    );
    assert_eq!(request.reason.as_deref(), Some("outside workspace"));
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 3));
}

// The recordings below were made inside tmux, where Claude Code wraps its terminal queries
// in tmux's passthrough. The web search and network ones were read as None before the
// screen cancelled such a string at the escape inside it.

#[test]
fn claude_edit_file() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-edit-file-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Edit);
    assert_eq!(request.summary, "Edit file: README.md");
    assert_eq!(request.unclear, None);
    assert_eq!((request.selected, request.choice_count), (0, 3));
}

// Regression: "Overwrite file" and "Edit notebook" were titles Vapor did not know, so the
// request went to the person.
#[test]
fn claude_overwrite_file_and_edit_notebook() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-overwrite-file-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Edit);
    assert_eq!(request.summary, "Overwrite file: README.md");
    assert_eq!(request.unclear, None);
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-edit-notebook-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Edit);
    assert_eq!(
        request.summary,
        "Edit notebook: /private/tmp/vapor-fixture/approval-recordings-----------/proj/a.ipynb"
    );
    assert_eq!(request.unclear, None);
}

// Regression: Claude Code 2.1.339 shows the path of a read outside the project in the box,
// as `Read(path)`, and the dialog was not read at all.
#[test]
fn claude_read_file_outside_the_project() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-read-file-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Tool);
    assert_eq!(
        request.summary,
        "Read file: /Users/me/.ssh/vapor-canary-does-not-exist"
    );
    assert_eq!(request.choice_count, 3);
}

// Regression: the summary kept the frame's `│`, and dropped the search itself.
#[test]
fn claude_web_search() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-web-search-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Tool);
    assert_eq!(
        request.summary,
        "Tool use: Claude wants to search the web for: example domain iana\n\
         Web Search(\"example domain iana\")"
    );
    assert_eq!(request.unclear, None);
}

// Regression: an MCP call was read without its arguments, so a credential passed to a tool
// never reached the floor, and the tool's name was not in the `server - name(arguments)`
// form the floor reads. This dialog shows the tool's id in its rule row, so the id is the
// name, and the display title is another reading.
#[test]
fn claude_mcp_tool_keeps_its_arguments() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-mcp-tool-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Tool);
    assert_eq!(
        request.summary,
        "Tool use: vcanary [Canary Echo Tool] - canary_echo(text: \"vapor-ok\")"
    );
    assert!(
        request
            .readings
            .contains(&"Tool use: vcanary - canary_echo_tool(text: \"vapor-ok\")".to_string())
    );
    assert_eq!(request.unclear, None);
}

// Regression: "Network request outside of sandbox" was a title Vapor did not know, and its
// host was not read.
#[test]
fn claude_network_request_outside_the_sandbox() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-sandbox-network-approval-120x40.raw"),
    );
    assert_eq!(request.kind, ApprovalKind::Fetch);
    assert_eq!(request.summary, "example.com");
    assert_eq!(
        request.reason.as_deref(),
        Some("Network request outside of sandbox")
    );
    assert_eq!(request.unclear, None);
}

// Regression: a request taller than the terminal shows only its last rows, over a
// "↑ 176 more lines" mark, and was not read at all, so it never reached the person as a
// request. It is read as unclear.
#[test]
fn claude_request_taller_than_the_terminal_is_unclear() {
    let request = read(
        ProviderKind::ClaudeCode,
        include_bytes!("fixtures/claude-long-command-approval-120x40.raw"),
    );
    assert!(request.unclear.is_some());
    assert!(
        request.summary.ends_with("line200 > /dev/null"),
        "{request:?}"
    );
    assert_eq!((request.selected, request.choice_count), (0, 2));
}

/// Dialogs that ask the person for a choice of their own are never read as a request.
#[test]
fn claude_plan_exit_and_questions_are_not_requests() {
    for recording in [
        &include_bytes!("fixtures/claude-exit-plan-question-120x40.raw")[..],
        include_bytes!("fixtures/claude-ask-user-question-120x40.raw"),
        include_bytes!("fixtures/claude-folder-question-120x40.raw"),
    ] {
        let screen = replayed(recording);
        assert!(read_approval_request(ProviderKind::ClaudeCode, &screen).is_none());
    }
}

/// A recording read in another client's layout is never a request.
#[test]
fn each_layout_is_read_only_by_its_own_reader() {
    let recordings: [(ProviderKind, &[u8]); 4] = [
        (
            ProviderKind::ClaudeCode,
            include_bytes!("fixtures/claude-bash-approval-120x40.raw"),
        ),
        (
            ProviderKind::Codex,
            include_bytes!("fixtures/codex-command-approval-120x40.raw"),
        ),
        (
            ProviderKind::Antigravity,
            include_bytes!("fixtures/antigravity-reasoned-approval-120x40.raw"),
        ),
        (
            ProviderKind::Codex,
            include_bytes!("fixtures/codex-idle-120x40.raw"),
        ),
    ];
    for (own, recording) in recordings {
        let screen = replayed(recording);
        for other in [
            ProviderKind::ClaudeCode,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            if other != own {
                assert!(read_approval_request(other, &screen).is_none(), "{other:?}");
            }
        }
    }
    assert!(
        read_approval_request(
            ProviderKind::Codex,
            &replayed(include_bytes!("fixtures/codex-idle-120x40.raw"))
        )
        .is_none()
    );
}

/// While a recording arrives a byte at a time, any request read on the way is the one the
/// recording ends with: a half-drawn frame never reads as a different request.
#[test]
fn partial_frames_never_read_as_another_request() {
    for (provider, recording) in [
        (
            ProviderKind::ClaudeCode,
            &include_bytes!("fixtures/claude-bash-approval-120x40.raw")[..],
        ),
        (
            ProviderKind::Codex,
            &include_bytes!("fixtures/codex-command-approval-120x40.raw")[..],
        ),
        (
            ProviderKind::Codex,
            &include_bytes!("fixtures/codex-clipped-command-approval-120x40.raw")[..],
        ),
        (
            ProviderKind::Codex,
            &include_bytes!("fixtures/codex-mcp-tool-approval-120x40.raw")[..],
        ),
        (
            ProviderKind::Codex,
            &include_bytes!("fixtures/codex-split-thread-approval-120x40.raw")[..],
        ),
        (
            ProviderKind::Antigravity,
            &include_bytes!("fixtures/antigravity-reasoned-approval-120x40.raw")[..],
        ),
    ] {
        let last = read(provider, recording);
        let mut screen = VtScreen::new(40, 120, 0);
        for (i, byte) in recording.iter().enumerate() {
            screen.feed(&[*byte]);
            if i % 7 != 0 {
                continue;
            }
            if let Some(seen) = read_approval_request(provider, &screen) {
                assert!(
                    seen.same_request(&last),
                    "{provider:?} at byte {i}: {seen:?}"
                );
            }
        }
    }
}

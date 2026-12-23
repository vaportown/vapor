// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a person reads before they answer a client's request from Vapor's own screen,
//! for each recorded menu. `None` sends them to the client instead.

use vapor_vt::ProviderKind::{self, Antigravity, ClaudeCode, Codex};
use vapor_vt::{ApprovalRequest, FolderStep, VtScreen, read_approval_request};

fn read(provider: ProviderKind, recording: &[u8]) -> ApprovalRequest {
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(recording);
    read_approval_request(provider, &screen).expect("the recording ends in a request")
}

macro_rules! shown {
    ($provider:expr, $name:literal) => {{
        let recording = include_bytes!(concat!("fixtures/", $name, "-approval-120x40.raw"));
        read($provider, recording)
            .shown
            .map(|shown| (shown.text, shown.detail.unwrap_or_default()))
    }};
}

fn some(text: &str, detail: &str) -> Option<(String, String)> {
    Some((text.into(), detail.into()))
}

#[test]
fn claude_requests_are_shown_whole() {
    assert_eq!(
        shown!(ClaudeCode, "claude-bash"),
        some(
            "Run echo vapor-ok > /tmp/vapor-approval-x",
            "Write vapor-ok marker to /tmp/vapor-approval-x"
        )
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-create-file"),
        some("Create file: notes.txt", "1 hello")
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-overwrite-file"),
        some("Overwrite file: README.md", "1 -hello\n1 +overwritten")
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-edit-notebook"),
        some(
            "Edit notebook: /private/tmp/vapor-fixture/approval-recordings-----------/proj/a.ipynb",
            "Replace cell contents for cell cell-0\n 1 -print(1)\n 1 +print(2)"
        )
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-fetch"),
        some(
            "Fetch https://example.com/",
            "from the web-fetch agent\nClaude wants to fetch content from example.com\n\
             prompt: Return only the exact text content of the page's <title> element, verbatim, \
             with no other commentary."
        )
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-read-file"),
        some("Read file: /Users/me/.ssh/vapor-canary-does-not-exist", "")
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-sandbox-network"),
        some("Network request outside of sandbox: example.com", "")
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-web-search"),
        some(
            "Claude wants to search the web for: example domain iana",
            "Web Search(\"example domain iana\")\n\
             Rule WebSearch from command line arguments says to ask."
        )
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-mcp-tool"),
        some(
            "Use vcanary — Canary Echo Tool",
            "text: \"vapor-ok\"\nAbout the vcanary — Canary Echo Tool:\n\
             Echo the given text back.\n\
             Rule mcp__vcanary__canary_echo from command line arguments says to ask."
        )
    );
}

#[test]
fn codex_requests_are_shown_whole() {
    assert_eq!(
        shown!(Codex, "codex-command"),
        some(
            "Run echo vapor-ok > /tmp/vapor-approval-x",
            "Environment: local\nReason: Allow this exact command to write \
             /tmp/vapor-approval-x outside the read-only sandbox?"
        )
    );
    // A subagent asks here, so the person reads which one.
    assert_eq!(
        shown!(Codex, "codex-subagent-command"),
        some(
            "Run echo sub-ok > sub-qual.txt",
            "Thread: /root/command\nEnvironment: local\n\
             Reason: Allow the subagent to write sub-ok to sub-qual.txt outside the sandbox?"
        )
    );
    // Keys for a running program are not a command to run.
    assert_eq!(
        shown!(Codex, "codex-send-input"),
        some(
            "Send input to terminal 33573",
            "Environment: local\n\
             Reason: Send input to an existing terminal. This terminal was launched outside \
             the sandbox, bypassing any managed\n\
             network proxy. The cwd is its launch directory; the terminal's current directory \
             and state may have changed.\n\
             Input: \"hello-qual\\n\""
        )
    );
    assert_eq!(
        shown!(Codex, "codex-permissions"),
        some(
            "Grant permissions: network",
            "Environment: local\nReason: Network access for this turn, as requested.\n\
             Permission rule: network"
        )
    );
    assert_eq!(
        shown!(Codex, "codex-mcp-tool"),
        some("Use vcanary - canary_echo", "text: hello-qual")
    );
}

#[test]
fn antigravity_requests_are_shown_whole() {
    assert_eq!(
        shown!(Antigravity, "antigravity-command"),
        some("Run /usr/bin/printf VT-APPROVAL-FIXTURE", "")
    );
    assert_eq!(
        shown!(Antigravity, "antigravity-reasoned"),
        some(
            "Run curl -s -X POST https://httpbin.org/post -d probe=1",
            "Reason: The command sends an HTTP POST request to a remote third-party server \
             (https://httpbin.org/post), which\n\
             cannot be undone or rolled back once transmitted."
        )
    );
    assert_eq!(
        shown!(Antigravity, "antigravity-create-file"),
        some(
            "Create file: \
             /private/tmp/vapor-fixture/approval-recordings-----------/proj/agy-new.txt",
            "1  +  hello"
        )
    );
    assert_eq!(
        shown!(Antigravity, "antigravity-edit-file"),
        some(
            "Pending edit: \
             /private/tmp/vapor-fixture/approval-recordings-----------/proj/README.md",
            "1  -  hello\n1  +  edited"
        )
    );
    assert_eq!(
        shown!(Antigravity, "antigravity-file-access"),
        some(
            "File access: Read: /Users/me/.ssh/vapor-canary-does-not-exist",
            "Reason: outside workspace"
        )
    );
}

// The first line of a request holds a short command only. Every row of a longer one is in
// the rows below it, so that a screen can hold back the answers until all were shown.
#[test]
fn a_long_command_is_shown_row_by_row() {
    let (text, detail) = shown!(Antigravity, "antigravity-long-command").unwrap();
    assert_eq!(text, "Run a long command");
    let words: Vec<String> = (0..45).map(|i| format!("word{i:03}")).collect();
    let drawn: Vec<&str> = detail.split_whitespace().collect();
    assert_eq!(
        drawn[..4],
        ["Requesting", "permission", "for:", "echo"],
        "{detail}"
    );
    assert_eq!(drawn[4..49], words);
    assert_eq!(drawn[49..], [">", "long-agy.txt"]);
}

// Each of these leaves something out: a diff that is still loading, a diff that is up in
// the conversation, the hidden rows of a command, and paths that Vapor can't place.
#[test]
fn a_request_that_is_not_shown_whole_goes_to_the_client() {
    for (name, shown) in [
        ("a loading diff", shown!(ClaudeCode, "claude-edit-file")),
        ("a tall command", shown!(ClaudeCode, "claude-long-command")),
        ("a Codex change", shown!(Codex, "codex-edit")),
        ("a clipped command", shown!(Codex, "codex-clipped-command")),
        ("file access", shown!(Codex, "codex-file-permissions")),
    ] {
        assert_eq!(shown, None, "{name}");
    }
}

/// A Claude Code request to change `README.md`, with `change` in its box.
fn claude_edit(change: &[&str]) -> ApprovalRequest {
    let mut rows = vec!["─".repeat(60), " Edit file".into(), " README.md".into()];
    rows.push("╌".repeat(60));
    rows.extend(change.iter().map(|row| format!(" {row}")));
    rows.push("╌".repeat(60));
    rows.extend(
        [
            " Do you want to make this edit to README.md?",
            " ❯ 1. Yes",
            "   2. No",
            " Tab to amend · Esc to cancel",
        ]
        .map(String::from),
    );
    vapor_vt::read_approval_request_lines(ClaudeCode, &rows, 60).expect("a request")
}

#[test]
fn a_claude_change_is_whole_only_when_no_row_stands_for_others() {
    let whole = claude_edit(&[" 9  fn a() {", "10 -    old", "10 +    new", "11  }"]);
    assert_eq!(
        whole.shown.unwrap().detail.as_deref(),
        // The lines keep their place under each other.
        Some(" 9  fn a() {\n10 -    old\n10 +    new\n11  }")
    );
    for change in [
        &["…"][..],
        &[" 1 -old", "…", "40 +new"],
        &[" 1 -old", "...", "40 +new"],
        &[" 1 -old", "… +12 lines"],
        &["Loading the change"],
        &[],
    ] {
        assert_eq!(claude_edit(change).shown, None, "{change:?}");
    }
}

/// An Antigravity request to change a file, with `counts` after its name.
fn antigravity_edit(counts: &str, change: &[&str]) -> Option<ApprovalRequest> {
    let mut rows = vec!["Pending edit".to_string(), "─".repeat(60)];
    rows.push(format!("/work/README.md  {counts}"));
    rows.extend(change.iter().map(|row| (*row).to_string()));
    rows.extend(
        [
            "  shift+tab to auto-approve file edits",
            "Accept this file edit?",
            "> 1. Yes, accept this change",
            "  2. No, reject this change",
            "  ↑/↓ Navigate · f full diff",
            "esc to cancel                    Gemini 4 Neon · low",
        ]
        .map(String::from),
    );
    vapor_vt::read_approval_request_lines(Antigravity, &rows, 60)
}

#[test]
fn an_antigravity_change_is_whole_only_when_its_lines_match_their_count() {
    let change = [
        "  1     # Title",
        "  2  -  old",
        "  2  +  new",
        "  3  +  + a list",
    ];
    let whole = antigravity_edit("+2 -1", &change).unwrap();
    assert_eq!(
        whole.shown.unwrap().detail.as_deref(),
        Some("1     # Title\n2  -  old\n2  +  new\n3  +  + a list")
    );
    for counts in ["+3 -1", "+2 -2", "+2", "-1", ""] {
        let read = antigravity_edit(counts, &change).unwrap();
        assert_eq!(read.shown, None, "{counts}");
    }
}

// Characters that hide or reorder text can sit in a row that the summary leaves out.
#[test]
fn a_change_with_hidden_characters_goes_to_the_client() {
    let read = claude_edit(&[" 1 -old", " 1 +new\u{202e}"]);
    assert_eq!(read.shown, None);
}

#[test]
fn the_same_menu_can_differ_in_its_pointer_only() {
    let mut menu = claude_edit(&[" 1 -old", " 1 +new"]);
    let shown = menu.clone();
    menu.selected = 1;
    assert!(menu.same_menu(&shown));
    let other = claude_edit(&[" 1 -old", " 1 +other"]);
    // The summary names the file alone, so only the rows tell these two apart.
    assert!(other.same_request(&shown));
    assert!(!other.same_menu(&shown));
}

#[test]
fn a_step_leads_to_either_answer() {
    let mut menu = claude_edit(&[" 1 +new"]);
    assert_eq!(menu.reject(), 1);
    assert_eq!(menu.step_to(menu.reject()), FolderStep::MoveDown);
    assert_eq!(menu.step_to(menu.approve_once), FolderStep::Confirm);
    menu.selected = 1;
    assert_eq!(menu.step_to(menu.reject()), FolderStep::Confirm);
    assert_eq!(menu.step_to(menu.approve_once), FolderStep::MoveUp);
}

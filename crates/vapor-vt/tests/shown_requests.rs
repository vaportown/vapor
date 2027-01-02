// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
        some("Create file: notes.txt\n1 hello", "")
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-overwrite-file"),
        some("Overwrite file: README.md\n1 -hello\n1 +overwritten", "")
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-edit-notebook"),
        some(
            "Edit notebook: \
             /private/tmp/vapor-fixture/approval-recordings-----------/proj/a.ipynb\n\
             1 -print(1)\n1 +print(2)",
            "Replace cell contents for cell cell-0"
        )
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-fetch"),
        some(
            "Fetch https://example.com/\nprompt: Return only the exact text content of the \
             page's <title> element, verbatim, with no other commentary.",
            "from the web-fetch agent\nClaude wants to fetch content from example.com"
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
            "Claude wants to search the web for: example domain iana\n\
             Web Search(\"example domain iana\")",
            "Rule WebSearch from command line arguments says to ask."
        )
    );
    assert_eq!(
        shown!(ClaudeCode, "claude-mcp-tool"),
        some(
            "Use vcanary — Canary Echo Tool\ntext: \"vapor-ok\"",
            "About the vcanary — Canary Echo Tool:\nEcho the given text back.\n\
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
            "Environment: local\nAllow this exact command to write \
             /tmp/vapor-approval-x outside the read-only sandbox?"
        )
    );
    // A subagent asks here, so the person reads which one.
    assert_eq!(
        shown!(Codex, "codex-subagent-command"),
        some(
            "Run echo sub-ok > sub-qual.txt",
            "Thread: /root/command\nEnvironment: local\n\
             Allow the subagent to write sub-ok to sub-qual.txt outside the sandbox?"
        )
    );
    // Keys for a running program are not a command to run.
    assert_eq!(
        shown!(Codex, "codex-send-input"),
        some(
            "Send input to terminal 33573\nInput: \"hello-qual\\n\"",
            "Environment: local\n\
             Send input to an existing terminal. This terminal was launched outside the \
             sandbox, bypassing any managed network proxy. The cwd is its launch directory; \
             the terminal's current directory and state may have changed."
        )
    );
    assert_eq!(
        shown!(Codex, "codex-permissions"),
        some(
            "Grant permissions: network",
            "Environment: local\nNetwork access for this turn, as requested."
        )
    );
    assert_eq!(
        shown!(Codex, "codex-mcp-tool"),
        some("Use vcanary - canary_echo\ntext: hello-qual", "")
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
            "The command sends an HTTP POST request to a remote third-party server \
             (https://httpbin.org/post), which cannot be undone or rolled back once transmitted."
        )
    );
    assert_eq!(
        shown!(Antigravity, "antigravity-create-file"),
        some(
            "Create file: \
             /private/tmp/vapor-fixture/approval-recordings-----------/proj/agy-new.txt\n\
             1  +  hello",
            ""
        )
    );
    assert_eq!(
        shown!(Antigravity, "antigravity-edit-file"),
        some(
            "Pending edit: \
             /private/tmp/vapor-fixture/approval-recordings-----------/proj/README.md\n\
             1  -  hello\n1  +  edited",
            ""
        )
    );
    assert_eq!(
        shown!(Antigravity, "antigravity-file-access"),
        some(
            "File access: Read: /Users/me/.ssh/vapor-canary-does-not-exist",
            "outside workspace"
        )
    );
}

#[test]
fn a_long_command_is_shown_row_by_row() {
    let (text, about) = shown!(Antigravity, "antigravity-long-command").unwrap();
    assert_eq!(about, "");
    assert_eq!(text.lines().count(), 4, "{text}");
    let words: Vec<String> = (0..45).map(|i| format!("word{i:03}")).collect();
    let shown: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(shown[0], "echo");
    assert_eq!(shown[1..46], words);
    assert_eq!(shown[46..], [">", "long-agy.txt"]);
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

/// A Claude Code request with these rows above its box and in it.
fn claude(title: &str, above: &[&str], boxed: &[&str]) -> ApprovalRequest {
    claude_in(60, title, above, boxed)
}

fn claude_in(cols: usize, title: &str, above: &[&str], boxed: &[&str]) -> ApprovalRequest {
    let mut rows = vec!["─".repeat(60), format!(" {title}")];
    rows.extend(above.iter().map(|row| format!(" {row}")));
    rows.push("╌".repeat(60));
    rows.extend(boxed.iter().map(|row| format!(" {row}")));
    rows.push("╌".repeat(60));
    rows.extend(
        [
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
            " Tab to amend · Esc to cancel",
        ]
        .map(String::from),
    );
    vapor_vt::read_approval_request_lines(ClaudeCode, &rows, cols).expect("a request")
}

fn claude_edit(change: &[&str]) -> ApprovalRequest {
    claude("Edit file", &["README.md"], change)
}

/// A Codex request to run a command, with these rows in its box.
fn codex(rows: &[&str]) -> ApprovalRequest {
    let mut drawn = vec!["  Would you like to run the following command?".to_string()];
    for row in rows {
        // The rows of a command stand together.
        let field = row.contains(": ") || row.starts_with("$ ");
        drawn.extend(field.then(String::new));
        drawn.push(format!("  {row}"));
    }
    drawn.extend(
        [
            "",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "",
            "  Press enter to confirm or esc to cancel",
        ]
        .map(String::from),
    );
    vapor_vt::read_approval_request_lines(Codex, &drawn, 100).expect("a request")
}

fn read_whole(request: ApprovalRequest) -> (String, String) {
    let shown = request.shown.expect("Vapor reads all of it");
    (shown.text, shown.detail.unwrap_or_default())
}

// Claude Code 2.1.357 draws a sentence in place of a command or a value that is too long for
// it, and `[+176 chars] …` in place of the start of a long path.
#[test]
fn a_request_that_claude_code_does_not_show_whole_asks_the_person() {
    let tool = "notes — Send Note Tool: (MCP)";
    let path = format!("│ [+176 chars] …_name/{}notes.txt", "a_folder/".repeat(15));
    let value = "body: (value of 5,000 characters cannot be shown in full — deny unless";
    let whole_value = format!("{value} expected)");
    for (title, above, boxed) in [
        ("Create file", path.as_str(), &["1 hello"][..]),
        (
            "Bash command",
            "Print words",
            &["(value cannot be shown in full — approval withheld; one-time options only)"],
        ),
        ("Tool use", tool, &["to: \"robin\"", &whole_value]),
        ("Tool use", tool, &["to: \"robin\"", value, "expected)"]),
        (
            "Tool use",
            tool,
            &["(value too large or too deeply nested to render — deny unless expected)"],
        ),
    ] {
        let read = claude_in(250, title, &[above], boxed);
        assert!(read.unclear.is_some(), "{title}: {boxed:?}");
        assert_eq!(read.once_choice(), None);
        assert_eq!(read.shown, None);
    }
    // This path is whole. The lines of the change aren't, so only the pane shows the request.
    let unseen = "Proposed content cannot be shown in full — cannot be reviewed, so approval is \
                  one-time only (deny unless expected).";
    let read = claude_in(250, "Create file", &["a.txt"], &[unseen]);
    assert_eq!(read.answerable(), None);
    assert_eq!((read.unclear, read.shown), (None, None));
}

// A screen may draw the reason less brightly than the request.
#[test]
fn no_words_of_an_agent_move_a_row_of_the_request_to_the_reason() {
    let command = ["set -eu", "rm -rf build", "cargo build", "ls build"];
    let read = claude("Bash command", &["rm -rf build"], &command);
    let request = command.join("\n");
    assert_eq!(read_whole(read), (request, "rm -rf build".into()));

    let read = codex(&[
        "Reason: rm -rf build",
        "$ set -eu",
        "Reason: tests",
        "rm -rf build",
    ]);
    let request = "set -eu\nReason: tests\nrm -rf build".to_string();
    assert_eq!(read_whole(read), (request, "rm -rf build".into()));
}

#[test]
fn a_rule_that_comes_with_a_command_is_part_of_the_request() {
    let read = codex(&["Reason: tests", "Permission rule: network", "$ npm install"]);
    let request = "Permission rule: network\n$ npm install".to_string();
    assert_eq!(read_whole(read), (request, "tests".into()));
}

#[test]
fn a_claude_change_is_whole_only_when_no_row_stands_for_others() {
    let whole = claude_edit(&[" 9  fn a() {", "10 -    old", "10 +    new", "11  }"]);
    // The lines keep their place under each other.
    let text = "Edit file: README.md\n 9  fn a() {\n10 -    old\n10 +    new\n11  }";
    assert_eq!(whole.shown.unwrap().text, text);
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
    let rows = "1     # Title\n2  -  old\n2  +  new\n3  +  + a list";
    let text = format!("Pending edit: /work/README.md\n{rows}");
    assert_eq!(whole.shown.unwrap().text, text);
    for counts in ["+3 -1", "+2 -2", "+2", "-1", ""] {
        let read = antigravity_edit(counts, &change).unwrap();
        assert_eq!(read.shown, None, "{counts}");
    }
}

// [approvals.judge] [queue.show-all] Antigravity folds the unchanged lines between edits.
#[test]
fn an_antigravity_edit_with_folded_context_has_one_target() {
    let change = [
        "    1     header",
        "    2  +  added",
        "    3     above",
        "       @@ 14 lines hidden @@",
        "   18     below",
        "   19  -  old",
        "   19  +  new",
        "Reason: outside workspace",
    ];
    let read = antigravity_edit("+2 -1", &change).unwrap();
    assert_eq!(read.once_choice(), Some(0), "{read:?}");
    assert_eq!(read.summary, "Pending edit: /work/README.md");
    let shown = read.answerable().unwrap();
    assert_eq!(shown.detail.as_deref(), Some("outside workspace"));
    assert_eq!(
        shown.text,
        "Pending edit: /work/README.md\n 1     header\n 2  +  added\n 3     above\n    @@ 14 lines hidden @@\n18     below\n19  -  old\n19  +  new"
    );

    let uncertain = |counts, rows: &[&str]| {
        let read = antigravity_edit(counts, rows).unwrap();
        assert_eq!(read.once_choice(), None, "{counts} {rows:?}");
        assert_eq!(read.shown, None);
    };
    uncertain("+3 -1", &change);
    uncertain("+2 -2", &change);
    uncertain("+2 +3 -1", &change);
    uncertain("+2 -1 -18446744073709551616", &change);
    for added in ["   19  +  clipped…", "   19  +  new\u{202e}"] {
        let mut rows = change;
        rows[6] = added;
        uncertain("+2 -1", &rows);
    }
    for above in ["    3  -  removed", "    3  +  added", "    3     above…"] {
        let mut rows = change;
        rows[2] = above;
        uncertain("+2 -1", &rows);
    }
    for marker in [
        "       @@ 13 lines hidden @@",
        "       @@ 18446744073709551615 lines hidden @@",
        "       @@ 14 lines hidden @@ /work/other",
        "       @@ +14 lines hidden @@",
        "@@ 14 lines hidden @@",
        "       ⋯ (14 lines hidden)",
        "       /work/other  +1",
    ] {
        let mut rows = change;
        rows[3] = marker;
        uncertain("+2 -1", &rows);
    }
}

proptest::proptest! {
    // [approvals.judge] A fold accounts for exactly the gap between unchanged lines.
    #[test]
    fn folded_context_cannot_hide_a_missing_change(
        line in 2usize..100_000,
        gap in 1usize..100_000,
        off_by_one in proptest::bool::ANY,
        missing_edit in proptest::bool::ANY,
    ) {
        let end = line + gap + 1 + usize::from(off_by_one);
        let rows = [
            format!(" {}  +  added", line - 1),
            format!(" {line}     above"),
            format!("       @@ {gap} lines hidden @@"),
            format!(" {end}     below"),
            format!(" {}  -  removed", end + 1),
        ];
        let counts = if missing_edit { "+1 -2" } else { "+1 -1" };
        let read = antigravity_edit(counts, &rows.each_ref().map(String::as_str)).unwrap();
        let complete = !off_by_one && !missing_edit;
        proptest::prop_assert_eq!(read.once_choice(), complete.then_some(0));
        proptest::prop_assert_eq!(read.answerable().is_some(), complete);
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

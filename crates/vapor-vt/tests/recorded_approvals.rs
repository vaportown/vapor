//! Recordings of the three clients asking permission, replayed byte for byte.
//!
//! Each `.raw` file in `fixtures/` is what a client wrote to a 120x40 terminal up to the
//! moment it waited on the request. Only the working folder's path was changed, to a
//! neutral one of the same length, so every cursor position still holds.
//!
//! - `claude-bash-approval-120x40.raw`: Claude Code 2.1.339 asks to run a command.
//! - `claude-create-file-approval-120x40.raw`: the same asks to create a file.
//! - `claude-fetch-approval-120x40.raw`: the same asks to fetch a URL.
//! - `codex-command-approval-120x40.raw`: Codex 0.174 asks to run a command outside its
//!   sandbox.
//! - `codex-edit-approval-120x40.raw`: the same asks to apply a patch.
//! - `antigravity-reasoned-approval-120x40.raw`: Antigravity 1.5.25 asks to run a command
//!   and says why it asks.
//! - `antigravity-command-approval-120x40.raw`: Antigravity 1.5.22, without a reason.
//! - `antigravity-long-command-approval-120x40.raw`: Antigravity 1.5.26 asks to run a
//!   command too long for one row. It shows the whole command, wrapped at word breaks onto
//!   rows that start at the left edge. The signed-in address was also changed, to one of
//!   the same length.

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

// Antigravity wraps a long command at word breaks, which looks the same as a command of
// several lines, so the reading is for the person.
#[test]
fn antigravity_long_command_is_read_whole_but_unclear() {
    let request = read(
        ProviderKind::Antigravity,
        include_bytes!("fixtures/antigravity-long-command-approval-120x40.raw"),
    );
    let words: Vec<String> = (0..45).map(|i| format!("word{i:03}")).collect();
    assert_eq!(
        request.summary,
        format!("echo {} > long-agy.txt", words.join(" "))
    );
    assert!(request.unclear.is_some());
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

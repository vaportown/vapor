// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Recordings of the three clients' screens, replayed byte for byte.
//!
//! Each `.raw` file in `fixtures/` is what a client wrote at the size in its name, up to the
//! moment it waited. Only names were changed (a folder's path, a marker word in a prompt),
//! each to a neutral one of the same length, so every cursor position in a recording still
//! holds.
//!
//! - Claude Code 2.1.358 shows its theme picker and security notes in the
//!   claude-setup recordings, with a fresh profile and a dummy provider.
//! - `claude-folder-question-120x40.raw`: Claude Code asks about the folder, pointer on
//!   "No, exit".
//! - `antigravity-folder-question-120x40.raw`: Antigravity asks, pointer on the accepting
//!   choice.
//! - `antigravity-folder-question-40x44.raw`: Antigravity 1.6.4 wraps the folder at the
//!   right edge and after a hyphen, and splits the question across two rows.
//! - `codex-idle-120x40.raw`: Codex 0.174 asked nothing and reached its empty editor.
//! - `codex-folder-question-120x40.raw`, `codex-folder-question-moved-120x40.raw`: Codex
//!   0.169 asks about the folder, and the same after Down moved its pointer.
//! - `codex-folder-question-0.174.0-120x40.raw`: Codex adds the Control-C quit hint.
//! - `codex-path-*.raw`: Codex 0.180.0 at its empty editor in a pane that is narrower than its
//!   status row. The folder's path goes on in the next row, or in the next two.
//! - `antigravity-command-approval-120x40.raw`: Antigravity 1.5.22 runs a turn and asks to
//!   run a command.
//! - `antigravity-conversation-120x40.raw`: Antigravity 1.5.22 asks about the folder, is
//!   answered, runs a turn and returns to its empty composer.

use vapor_vt::{
    AntigravityState, ClaudeCodeState, CodexEditor, CodexState, FolderQuestion, FolderStep,
    ProviderKind, ScreenClassification, StartupPage::*, StartupScreen, StartupScreen::Ready,
    VtScreen, classify, client_rows, codex_editor, read_folder_question, read_startup,
};

// [approvals.judge] Re-read the relative redraws, including the changes
// that move just the pointer. A separate tool sample lives in the preview.
#[test]
fn antigravity_setup_keeps_sharing_unchecked_until_done() {
    for (rows, cols, recording) in [
        (
            24,
            80,
            include_str!("fixtures/antigravity-tall-request-80x24.raw"),
        ),
        (40, 120, include_str!("fixtures/limits/agy-quota.raw")),
    ] {
        let recording = &recording[recording.find("\x1b[?1049h").unwrap()..];
        for step in [1, 73, recording.len()] {
            let mut screen = VtScreen::new(rows, cols, 0);
            let mut frames = recording.split_inclusive("\x1b[?2026l");
            for expected in [Theme, SharingOff, Previous, Done]
                .map(Ready)
                .map(Some)
                .into_iter()
                .chain([None])
            {
                for bytes in frames.next().unwrap().as_bytes().chunks(step) {
                    screen.feed(bytes);
                }
                for client in [
                    ProviderKind::Antigravity,
                    ProviderKind::ClaudeCode,
                    ProviderKind::Codex,
                    ProviderKind::Grok,
                ] {
                    let lines = client_rows(client, &screen);
                    let want = if client == ProviderKind::Antigravity {
                        expected
                    } else {
                        None
                    };
                    assert_eq!(
                        read_startup(client, &screen, &lines),
                        want,
                        "{cols} {client:?}"
                    );
                }
            }
        }
    }
}

const CLAUDE: &[u8] = include_bytes!("fixtures/claude-folder-question-120x40.raw");
const ANTIGRAVITY: &[u8] = include_bytes!("fixtures/antigravity-folder-question-120x40.raw");
const CODEX: &[u8] = include_bytes!("fixtures/codex-idle-120x40.raw");
const CODEX_QUESTION: &[u8] = include_bytes!("fixtures/codex-folder-question-120x40.raw");
const CODEX_QUESTION_MOVED: &[u8] =
    include_bytes!("fixtures/codex-folder-question-moved-120x40.raw");
const ANTIGRAVITY_APPROVAL: &[u8] =
    include_bytes!("fixtures/antigravity-command-approval-120x40.raw");
const ANTIGRAVITY_CONVERSATION: &[u8] =
    include_bytes!("fixtures/antigravity-conversation-120x40.raw");

const FOLDERS: &str = "/private/tmp/vapor-fixture/screen-emulator-120x40";
const PROVIDERS: [ProviderKind; 4] = [
    ProviderKind::Grok,
    ProviderKind::ClaudeCode,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];

fn replayed(recording: &[u8]) -> VtScreen {
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(recording);
    screen
}

/// Every state the screen reads as while the recording arrives a byte at a time, in order
/// of first appearance, and every folder question read on the way. A read that ends inside
/// an escape sequence is `Unknown`, so a screen goes back to `Unknown` between frames.
fn passed_through(
    provider: ProviderKind,
    recording: &[u8],
) -> (Vec<ScreenClassification>, Vec<FolderQuestion>) {
    let mut screen = VtScreen::new(40, 120, 0);
    let (mut states, mut questions) = (Vec::new(), Vec::new());
    let mut epoch = None;
    for byte in recording {
        screen.feed(std::slice::from_ref(byte));
        // A reading depends on the rows and on whether a frame is whole.
        let now = (screen.screen_epoch, screen.frame_complete());
        if epoch == Some(now) {
            continue;
        }
        epoch = Some(now);
        let state = classify(provider, &screen);
        if !states.contains(&state) {
            states.push(state);
        }
        if let Some(question) = read_folder_question(provider, &screen)
            && questions.last() != Some(&question)
        {
            questions.push(question);
        }
    }
    (states, questions)
}

#[test]
fn claude_codes_folder_question_is_read_and_takes_down_then_enter() {
    let mut screen = replayed(CLAUDE);
    let folder = format!("{FOLDERS}/probe-claude-cwd");
    let question = read_folder_question(ProviderKind::ClaudeCode, &screen).expect("the question");
    assert_eq!(
        question,
        FolderQuestion {
            provider: ProviderKind::ClaudeCode,
            folder: Some(folder.clone()),
            repository: None,
            selected: 0,
            accept: 1,
            choice_count: 2,
        }
    );
    assert_eq!(question.names_only(&[&folder], &[]), Some(true));
    assert_eq!(question.names_only(&["/somewhere/else"], &[]), Some(false));
    // Enter here would answer "No, exit". The pointer has to move first.
    assert_eq!(question.next_step(), FolderStep::MoveDown);
    assert_eq!(
        classify(ProviderKind::ClaudeCode, &screen),
        ScreenClassification::ClaudeCode(ClaudeCodeState::FolderTrustDialog)
    );

    // Not recorded: the client's redraw after the Down key, as it repaints the two rows.
    let lines = screen.visible_lines();
    let no = lines.iter().position(|row| row == " ❯ No, exit").unwrap();
    assert_eq!(lines[no + 1], "   Yes, I trust this folder");
    screen.feed(
        format!(
            "\x1b[{};1H   No, exit\x1b[K\x1b[{};1H ❯ Yes, I trust this folder\x1b[K",
            no + 1,
            no + 2
        )
        .as_bytes(),
    );
    let moved = read_folder_question(ProviderKind::ClaudeCode, &screen).expect("the question");
    assert_eq!((moved.selected, moved.accept), (1, 1));
    assert_eq!(moved.next_step(), FolderStep::Confirm);
}

#[test]
fn antigravitys_folder_question_is_read_and_takes_enter() {
    let screen = replayed(ANTIGRAVITY);
    let folder = format!("{FOLDERS}/probe-agy-cwd");
    let question = read_folder_question(ProviderKind::Antigravity, &screen).expect("the question");
    assert_eq!(
        question,
        FolderQuestion {
            provider: ProviderKind::Antigravity,
            folder: Some(folder.clone()),
            repository: None,
            selected: 0,
            accept: 0,
            choice_count: 2,
        }
    );
    assert_eq!(question.names_only(&[&folder], &[]), Some(true));
    assert_eq!(question.next_step(), FolderStep::Confirm);
    assert_eq!(
        classify(ProviderKind::Antigravity, &screen),
        ScreenClassification::Antigravity(AntigravityState::WorkspaceTrustDialog)
    );
}

#[test]
// [approvals.judge]
fn antigravity_wraps_the_launch_folder_and_its_question() {
    let provider = ProviderKind::Antigravity;
    let recording = include_bytes!("fixtures/antigravity-folder-question-40x44.raw");
    let folder = concat!(
        "/private/tmp/vapor-test1/.local/share/vapor/mission-worktrees/",
        "a-project-with-a-long-name/background-checks/w6",
    );
    let mut screen = VtScreen::new(44, 40, 0);
    screen.feed(b"\x1b[?2026h");
    for chunk in recording.chunks(7) {
        screen.feed(chunk);
        assert_eq!(read_folder_question(provider, &screen), None);
    }
    screen.feed(b"\x1b[?2026l");
    let question = read_folder_question(provider, &screen).expect("the complete question");
    assert_eq!(question.folder.as_deref(), Some(folder));
    assert_eq!(question.names_only(&[folder], &[]), Some(true));
    assert_eq!(question.names_only(&[&folder[..40]], &[]), Some(false));
    assert_eq!(
        question.names_only(&[&folder.replace("w6", "w7")], &[]),
        Some(false)
    );
    assert_eq!(question.next_step(), FolderStep::Confirm);
    assert_eq!(
        classify(provider, &screen),
        ScreenClassification::Antigravity(AntigravityState::WorkspaceTrustDialog)
    );
    screen.resize(44, 35);
    assert_eq!(read_folder_question(provider, &screen), None);
}

#[test]
fn codex_at_its_empty_editor_asks_nothing() {
    let screen = replayed(CODEX);
    assert_eq!(read_folder_question(ProviderKind::Codex, &screen), None);
    assert_eq!(
        classify(ProviderKind::Codex, &screen),
        ScreenClassification::Codex(CodexState::EmptyInputBox)
    );
}

/// The client breaks its status row after any slash and any hyphen, as often as it has to.
#[test]
fn codex_is_at_its_empty_editor_wherever_the_folders_path_wraps() {
    let slash = include_bytes!("fixtures/codex-path-after-a-slash-60x30.raw");
    let hyphen = include_bytes!("fixtures/codex-path-after-a-hyphen-60x30.raw");
    let twice = include_bytes!("fixtures/codex-path-in-three-rows-40x30.raw");
    for (recording, cols, last) in [
        (&slash[..], 60, "  names_and_words"),
        (&hyphen[..], 60, "  long-names"),
        (&twice[..], 40, "  list-of-tools"),
    ] {
        let mut screen = VtScreen::new(30, cols, 0);
        screen.feed(recording);
        let lines = screen.visible_lines();
        assert!(lines.iter().any(|row| row == last), "{lines:#?}");
        assert_eq!(codex_editor(&lines), Some(CodexEditor::Empty), "{last}");
        assert_eq!(
            classify(ProviderKind::Codex, &screen),
            ScreenClassification::Codex(CodexState::EmptyInputBox),
            "{last}"
        );
    }
}

#[test]
fn a_recording_is_only_ever_read_by_its_own_clients_reader() {
    for (own, recording) in [
        (ProviderKind::ClaudeCode, CLAUDE),
        (ProviderKind::Antigravity, ANTIGRAVITY),
        (ProviderKind::Codex, CODEX),
    ] {
        let screen = replayed(recording);
        for provider in PROVIDERS {
            if provider == own {
                continue;
            }
            assert_eq!(
                read_folder_question(provider, &screen),
                None,
                "{own:?} read as {provider:?}"
            );
            let unknown = match provider {
                ProviderKind::ClaudeCode => {
                    ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
                }
                ProviderKind::Grok => ScreenClassification::Grok(vapor_vt::GrokState::Unknown),
                ProviderKind::Codex => ScreenClassification::Codex(CodexState::Unknown),
                ProviderKind::Antigravity => {
                    ScreenClassification::Antigravity(AntigravityState::Unknown)
                }
            };
            assert_eq!(
                classify(provider, &screen),
                unknown,
                "{own:?} read as {provider:?}"
            );
        }
    }
}

#[test]
fn a_recording_cut_off_at_any_byte_never_reads_as_another_state() {
    // Claude Code draws the question in one go: unknown until it is whole.
    let (states, questions) = passed_through(ProviderKind::ClaudeCode, CLAUDE);
    assert_eq!(
        states,
        [
            ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown),
            ScreenClassification::ClaudeCode(ClaudeCodeState::FolderTrustDialog),
        ]
    );
    assert_eq!(
        questions,
        [read_folder_question(ProviderKind::ClaudeCode, &replayed(CLAUDE)).unwrap()]
    );

    // Antigravity signs in first, then asks.
    let (states, questions) = passed_through(ProviderKind::Antigravity, ANTIGRAVITY);
    assert_eq!(
        states,
        [
            ScreenClassification::Antigravity(AntigravityState::Unknown),
            ScreenClassification::Antigravity(AntigravityState::WorkspaceTrustDialog),
        ]
    );
    assert_eq!(
        questions,
        [read_folder_question(ProviderKind::Antigravity, &replayed(ANTIGRAVITY)).unwrap()]
    );

    // Codex paints a loading screen shaped like its editor, without the model, before it
    // decides whether to ask about the folder. That screen is not an empty editor: a
    // prompt typed into it would land in whatever comes next.
    let (states, questions) = passed_through(ProviderKind::Codex, CODEX);
    assert_eq!(
        states,
        [
            ScreenClassification::Codex(CodexState::Unknown),
            ScreenClassification::Codex(CodexState::EmptyInputBox),
        ]
    );
    assert_eq!(questions, []);
}

#[test]
fn codex_0174_launch_question_names_the_folder_and_selects_trust() {
    let capture = include_bytes!("fixtures/codex-folder-question-0.174.0-120x40.raw");
    let cwd = "/private/tmp/vapor-codex-folder-screen-0174/fixture/home/src/project";
    let question = read_folder_question(ProviderKind::Codex, &replayed(capture)).unwrap();
    assert_eq!(question.folder.as_deref(), Some(cwd));
    assert_eq!(question.repository, None);
    assert_eq!(question.next_step(), FolderStep::Confirm);
    let (_, questions) = passed_through(ProviderKind::Codex, capture);
    assert_eq!(questions, [question]);
}

#[test]
fn codexs_folder_question_is_read_and_takes_enter_or_the_way_back_up() {
    let folder = "/Volumes/vt-corpus-recordings/codex-0.169.0-folder-question-checks/proj-a";
    let asked = FolderQuestion {
        provider: ProviderKind::Codex,
        folder: Some(folder.to_owned()),
        repository: None,
        selected: 0,
        accept: 0,
        choice_count: 2,
    };
    let screen = replayed(CODEX_QUESTION);
    let question = read_folder_question(ProviderKind::Codex, &screen).expect("the question");
    assert_eq!(question, asked);
    assert_eq!(question.names_only(&[folder], &[]), Some(true));
    assert_eq!(question.next_step(), FolderStep::Confirm);
    // `CodexState` has no state for the question. It is not an editor, idle or otherwise.
    assert_eq!(
        classify(ProviderKind::Codex, &screen),
        ScreenClassification::Codex(CodexState::Unknown)
    );
    let (states, questions) = passed_through(ProviderKind::Codex, CODEX_QUESTION);
    assert_eq!(states, [ScreenClassification::Codex(CodexState::Unknown)]);
    assert_eq!(questions, std::slice::from_ref(&asked));

    // Down moved the pointer to "Back". Enter there would leave: the way back is up.
    let moved = read_folder_question(ProviderKind::Codex, &replayed(CODEX_QUESTION_MOVED))
        .expect("the question");
    assert_eq!(
        moved,
        FolderQuestion {
            selected: 1,
            ..asked.clone()
        }
    );
    assert_eq!(moved.next_step(), FolderStep::MoveUp);
    let (states, questions) = passed_through(ProviderKind::Codex, CODEX_QUESTION_MOVED);
    assert_eq!(states, [ScreenClassification::Codex(CodexState::Unknown)]);
    assert_eq!(questions, [asked, moved]);
}

#[test]
fn antigravitys_command_approval_is_read_at_the_end_of_a_turn() {
    use AntigravityState::{CommandApprovalPrompt, EmptyInputBox, Unknown, Working};
    let screen = replayed(ANTIGRAVITY_APPROVAL);
    assert_eq!(
        classify(ProviderKind::Antigravity, &screen),
        ScreenClassification::Antigravity(CommandApprovalPrompt)
    );
    assert_eq!(
        read_folder_question(ProviderKind::Antigravity, &screen),
        None
    );
    let (states, questions) = passed_through(ProviderKind::Antigravity, ANTIGRAVITY_APPROVAL);
    assert_eq!(
        states,
        [Unknown, EmptyInputBox, Working, CommandApprovalPrompt]
            .map(ScreenClassification::Antigravity)
    );
    assert_eq!(questions, []);
}

#[test]
fn antigravitys_answered_question_left_on_the_screen_is_not_asked_again() {
    use AntigravityState::{EmptyInputBox, Unknown, Working, WorkspaceTrustDialog};
    let screen = replayed(ANTIGRAVITY_CONVERSATION);
    // The grid still shows the question's rows at the top: the client moved on without
    // erasing them from this screen. Its composer under them is what the screen waits on.
    let lines = screen.visible_lines();
    assert_eq!(lines[4], "Do you trust the contents of this project?");
    assert_eq!(lines[8], "> Yes, I trust this folder");
    assert_eq!(
        classify(ProviderKind::Antigravity, &screen),
        ScreenClassification::Antigravity(EmptyInputBox)
    );
    assert_eq!(
        read_folder_question(ProviderKind::Antigravity, &screen),
        None
    );

    let (states, questions) = passed_through(ProviderKind::Antigravity, ANTIGRAVITY_CONVERSATION);
    assert_eq!(
        states,
        [Unknown, WorkspaceTrustDialog, EmptyInputBox, Working]
            .map(ScreenClassification::Antigravity)
    );
    // Asked once, about one folder, with the pointer where the client put it.
    assert_eq!(
        questions,
        [FolderQuestion {
            provider: ProviderKind::Antigravity,
            folder: Some("/tmp/synthetic-antigravity/work-clean".to_owned()),
            repository: None,
            selected: 0,
            accept: 0,
            choice_count: 2,
        }]
    );
}

// [approvals.judge] The short pane has lost the welcome header. It can ask
// for a redraw. At 38 and 39 columns, the labels fit but Claude repeats
// the diff markers in the wrapped preview. The next page is intact.
#[test]
fn claude_setup_reads_only_complete_pages() {
    let provider = ProviderKind::ClaudeCode;
    for (rows, cols, recording, first) in [
        (
            24,
            80,
            include_str!("fixtures/claude-setup-80x24.raw"),
            Ready(Theme),
        ),
        (
            50,
            39,
            include_str!("fixtures/claude-setup-39x50.raw"),
            StartupScreen::Clipped,
        ),
        (
            50,
            38,
            include_str!("fixtures/claude-setup-38x50.raw"),
            StartupScreen::Clipped,
        ),
        (
            18,
            40,
            include_str!("fixtures/claude-setup-40x18.raw"),
            StartupScreen::Clipped,
        ),
    ] {
        let mut screen = VtScreen::new(rows, cols, 0);
        let cut = recording.find("\x1b]11;?").unwrap();
        for (frame, expected) in [
            (&recording[..cut], first),
            (&recording[cut..], Ready(SecurityNotes)),
        ] {
            screen.feed(frame.as_bytes());
            let lines = client_rows(provider, &screen);
            assert_eq!(read_startup(provider, &screen, &lines), Some(expected));
            assert_eq!(read_startup(ProviderKind::Grok, &screen, &lines), None);
        }
        screen.feed(b"\x1b[1;1HTrust this folder?");
        assert_eq!(
            read_startup(provider, &screen, &client_rows(provider, &screen)),
            None
        );
    }
}

// [approvals.judge] In the smallest panes even Claude's hint wraps. Its
// security link or highlighting shortcut can request room, never a key.
#[test]
fn claude_requests_a_redraw_for_wrapped_setup_hints() {
    let client = ProviderKind::ClaudeCode;
    for (rows, cols, text) in [
        (
            6,
            12,
            "continue ·\r\nctrl+t to\r\ndisable\r\nhighlighti\r\nng",
        ),
        (
            3,
            40,
            "enter to continue · ctrl+t to enable\r\nhighlighting",
        ),
        (
            13,
            12,
            "trust\r\nLearn\r\nmore:\r\nhttps://\r\ncode.cla\r\nude.com/\r\ndocs/en/\r\nsecurity\r\nPress Enter\r\nto\r\ncontinue",
        ),
        (
            6,
            20,
            "ude.com/docs/en/\r\nsecurity\r\nPress Enter to\r\ncontinue",
        ),
        (
            19,
            30,
            "v2.1.358\r\nSecurity notes:\r\n1. Claude can make mistakes.\r\n\
             You're responsible for\r\nClaude's actions and\r\nshould always\r\nreview them, especially\r\nwhen running code.\r\n\
             2. Due to prompt injection\r\nrisks, only use it with\r\ncode you trust\r\n\
             Learn more: https://code.c\r\nlaude.com/docs/en/security\r\nPress Enter to continue",
        ),
    ] {
        let mut screen = VtScreen::new(rows, cols, 0);
        screen.feed(text.as_bytes());
        let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
        assert_eq!(read(&screen), Some(StartupScreen::Clipped), "{cols}x{rows}");
        screen.feed(b"\r\nSend?");
        assert_eq!(read(&screen), None);
    }
}

// [approvals.judge] At ten columns, Claude wraps the number and text
// separately, moving each period to the next row.
#[test]
fn claude_requests_room_for_split_numbering_without_confirming_it() {
    let provider = ProviderKind::ClaudeCode;
    for title in ["", "Welcome to\r\nClaude\r\nCode\r\n"] {
        let mut screen = VtScreen::new(80, 10, 0);
        let notes = "v2.1.358\r\nSecurity\r\nnotes:\r\n1 Claude\r\n. can\r\nmake mi\r\nstakes.\r\n\
            You're\r\nrespons\r\nible\r\nfor Cla\r\nude's\r\nactions\r\nand\r\nshould\r\nalways\r\n\
            review\r\nthem,\r\nespecia\r\nlly\r\nwhen\r\nrunning\r\ncode.\r\n2 Due to\r\n. prompt\r\n\
            injecti\r\non\r\nrisks,\r\nonly\r\nuse it\r\nwith\r\ncode\r\nyou\r\ntrust\r\nLearn\r\n\
            more:\r\nhttps:/\r\n/code.c\r\nlaude.c\r\nom/docs\r\n/en/sec\r\nurity\r\nPress\r\nEnter to\r\ncontinue";
        screen.feed(title.as_bytes());
        screen.feed(notes.as_bytes());
        let read = |s: &VtScreen| read_startup(provider, s, &client_rows(provider, s));
        assert_eq!(read(&screen), Some(StartupScreen::Clipped));
        screen.feed(b"\x1b[HSign in?");
        assert_eq!(read(&screen), None);
    }
}

// [approvals.judge] The old pointer and the new button can coexist between
// reads. A change in the wording, checkbox, or focus invalidates the page.
#[test]
fn sharing_must_stay_off_and_the_prompt_must_match() {
    let provider = ProviderKind::Antigravity;
    let recording = include_str!("fixtures/antigravity-tall-request-80x24.raw");
    let mut screen = VtScreen::new(24, 80, 0);
    for frame in recording.split_inclusive("\x1b[?2026l").take(4) {
        screen.feed(frame.as_bytes());
    }
    let lines = client_rows(provider, &screen);
    assert_eq!(read_startup(provider, &screen, &lines), Some(Ready(Done)));
    for footer in [
        "",
        "Gemini 4 Carbon · medium",
        "Gemini 4 Hydrogen · low",
        "Gemini 4 Neon · high",
        "Gemini 4 Neon · xhigh",
        "plan · Gemini 4 Neon · high",
        "accept-edits · Gemini 4 Neon · xhigh",
        "auto · Claude Opus 5.5 · medium",
        "Claude Opus 5.5 (High)",
        "plan · Claude Opus 5.6 (Low)",
        "accept-edits · Claude Sonnet 5.5 (Medium)",
        "GPT-OSS 120B (Medium)",
        "Gemini 4 Carbon · high · ▅ 60%(4d)",
        "plan · Claude Opus 5.5 (High) · ▅ 60%(4d)",
    ] {
        let changed: Vec<_> = lines
            .iter()
            .map(|line| line.replace("Gemini 3.8 Flash · high", footer))
            .collect();
        assert_ne!(changed, lines);
        assert_eq!(read_startup(provider, &screen, &changed), Some(Ready(Done)));
    }
    for (before, after) in [
        ("[ ]", "[x]"),
        ("[ ]", "[✓]"),
        ("[ ]", "> [ ]"),
        ("Yes, I agree", "Yes, I must agree"),
        ("opt out", "opt in"),
        ("[Previous]", "[Subscribe]"),
        ("Done", "Agree"),
        ("Confirm", "Toggle"),
        ("Links:", "Done confirms payment"),
        ("high", "Enter also shares my interactions"),
        ("Gemini 3.8 Flash", "> Allow sharing · Gemini 3.8 Flash"),
        ("Gemini 3.8 Flash", "auto · Confirm changes"),
        ("Gemini 3.8 Flash", "plan · auto · Gemini 4 Neon"),
        ("Gemini 3.8 Flash", "accept-edits · Gemini 4 Neon · Share"),
        ("Gemini 3.8 Flash", "plan · Claude Opus 5.5 · Subscribe"),
        ("Gemini 3.8 Flash", "Claude Opus 5.5 (High)"),
        ("Gemini 3.8 Flash · high", "Claude Opus 5.5 (Buy)"),
        ("high", "high · ▅ 60%(4d) · Subscribe"),
        ("high", "high · ▅ 60%(share)"),
        ("high", "high · ▅ 101%(4d)"),
        ("high", "high · ⚑ 1 needs you · alt+[ agents"),
        ("Gemini 3.8 Flash", "Gemini needs your approval"),
    ] {
        let changed: Vec<_> = lines.iter().map(|l| l.replace(before, after)).collect();
        assert_ne!(changed, lines, "{before}");
        assert_eq!(read_startup(provider, &screen, &changed), None, "{after}");
    }
    screen.feed(b"\x1b[?2026h");
    assert_eq!(read_startup(provider, &screen, &lines), None);
    screen.feed(b"\x1b[?2026l");
    screen.resize(40, 120);
    assert_eq!(read_startup(provider, &screen, &lines), None);
}

// [approvals.judge] With TERM=vt100, Antigravity draws on the primary
// screen with the cursor hidden. A transcript with a visible cursor waits.
#[test]
fn antigravity_setup_on_the_primary_screen_keeps_its_mode_and_effort() {
    let client = ProviderKind::Antigravity;
    let recording = include_str!("fixtures/antigravity-tall-request-80x24.raw");
    let mut source = VtScreen::new(24, 80, 0);
    let mut frames = recording.split_inclusive("\x1b[?2026l");
    for page in [Theme, SharingOff, Previous, Done] {
        source.feed(frames.next().unwrap().as_bytes());
        let mut lines = client_rows(client, &source);
        let footer = lines.iter_mut().find(|s| s.contains("Gemini")).unwrap();
        *footer = "plan · Gemini 4 Neon · xhigh".into();
        let mut screen = VtScreen::new(26, 80, 0);
        screen.feed(lines.join("\r\n").as_bytes());
        let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
        assert_eq!(read(&screen), None);
        screen.feed(b"\x1b[?25l");
        assert_eq!(read(&screen), Some(Ready(page)));
        screen.feed(b"\x1b[?25h");
        assert_eq!(read(&screen), None);
        // A soft reset retains the menu text and resets cursor
        // visibility (VT510, DECSTR, table 5-9).
        screen.feed(b"\x1b[?25l\x1b[!p");
        assert_eq!(read(&screen), None);
        screen.feed(b"\x1b[?25l\x1bc");
        screen.feed(lines.join("\r\n").as_bytes());
        assert_eq!(read(&screen), None);
    }
}

// [approvals.judge] A shallow pane can lose the title. A tall pane can
// lose the ends of both links without showing the scroll hint.
#[test]
fn clipped_antigravity_controls_can_only_request_a_redraw() {
    let client = ProviderKind::Antigravity;
    for (rows, cols, text) in [
        (
            6,
            80,
            "(1–1 of 13 lines)\r\n[Next]\r\n↑/↓ navigate · enter confirm · shift+↑/↓ scroll\r\nGemini 4 Neon · high",
        ),
        (6, 12, "[Next]\r\n↑/↓ naviga\r\nenter conf\r\nshift+↑/↓"),
        (
            50,
            10,
            "Welcome to\r\nChoose you\r\n> termin\r\n(widen t\r\n[Next]\r\n↑/↓ navi\r\nenter co",
        ),
        (
            50,
            12,
            "Terms of Ser\r\n> [ ] Yes,\r\n(1–43 of 8\r\n[Previou\r\n↑/↓ naviga\r\nenter togg\r\nshift+↑/↓",
        ),
        (
            50,
            30,
            "Terms of Service & Data Use\r\n> [ ] Yes, I agree to help\r\n\
            - Terms of Service:\r\nhttps://antigravity.google/ter\r\n\
            - Privacy Policy:\r\nhttps://policies.google.com/pr\r\n\
            [Previous]      [Done]\r\n↑/↓ navigate · enter toggle",
        ),
    ] {
        let mut screen = VtScreen::new(rows, cols, 0);
        screen.feed(b"\x1b[?1049h");
        screen.feed(text.as_bytes());
        assert_eq!(
            read_startup(client, &screen, &client_rows(client, &screen)),
            Some(StartupScreen::Clipped),
            "{cols}x{rows}"
        );
    }
}

// [approvals.judge]
#[test]
fn the_scroll_hint_can_be_on_the_enter_row_or_below_it() {
    let client = ProviderKind::Antigravity;
    let mut narrow = VtScreen::new(16, 16, 0);
    narrow.feed(
        "\x1b[?1049hWelcome to Antig\r\nChoose your colo\r\n> terminal\r\n\
         (1–9 of 13 lin\r\n[Next]\r\n↑/↓ navigate\r\nenter confirm\r\nshift+↑/↓ scro"
            .as_bytes(),
    );
    assert_eq!(
        read_startup(client, &narrow, &client_rows(client, &narrow)),
        Some(StartupScreen::Clipped)
    );
    for hint in [" · shift+↑/↓ scroll", "\r\nshift+↑/↓ scroll"] {
        let mut screen = VtScreen::new(20, 60, 0);
        screen.feed(
            format!(
                "\x1b[?1049hTerms of Service & Data Use\r\n> [ ] Yes, I agree\r\n\
             (1–14 of 19 lines)\r\n[Previous] [Done]\r\n↑/↓ navigate · enter toggle{hint}"
            )
            .as_bytes(),
        );
        assert_eq!(
            read_startup(client, &screen, &client_rows(client, &screen)),
            Some(StartupScreen::Clipped)
        );
    }
}

// [approvals.judge]
#[test]
fn only_the_codex_subscription_receipt_can_advance() {
    let (title, receipt) = vapor_vt::samples::CODEX_CHATGPT_RECEIPT
        .strip_prefix("\x1b[2J\x1b[H\x1b[?25l")
        .unwrap()
        .strip_suffix("\r\n\r\n  Press enter to continue")
        .unwrap()
        .split_once("\r\n\r\n")
        .unwrap();
    let head = format!("\x1b[?1049h{title}\r\n\r\n");
    let client = ProviderKind::Codex;
    // Codex 0.180 draws its logo in Braille cells above the welcome text
    // in a tall pane. --no-alt-screen keeps the same page on the primary.
    for entry in ["\x1b[?1049h", "\x1b[?25l"] {
        let mut screen = VtScreen::new(48, 105, 0);
        screen.feed(
            format!("{entry} ⣀⣤⣤⣤⣀⣀\r\n ⣿⣿ ⣷⣦⣀\r\n{title}\r\n\r\n{receipt}\r\n\r\n  Press enter to continue")
            .as_bytes(),
        );
        let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
        assert_eq!(read(&screen), Some(Ready(SignedIn)));
        screen.feed(b"\x1b[H");
        screen.feed("⣿".repeat(61).as_bytes());
        assert_eq!(read(&screen), None);
        screen.feed(b"\x1b[HChoose an account");
        assert_eq!(read(&screen), None);
    }
    // When even the account line is clipped, a hidden cursor and the
    // Codex title can request a larger frame. The picker also has that title.
    for (rows, cols, start) in [
        (1, 3, "  W"),
        (2, 8, "  Welcom\r\ne to"),
        (4, 5, "  Wel\r\ncome\r\nto\r\nCodex"),
        (1, 12, "  Welcome to"),
        (
            9,
            12,
            "  Welcome to\r\nCodex,\r\nOpenAI's\r\ncommand-line\r\ncoding agent\r\n\r\n\
             ✓ Signed in\r\nwith your\r\nChatGPT",
        ),
        (2, 80, title),
        (
            4,
            40,
            "Welcome to Codex, OpenAI's\r\ncommand-line coding agent\r\n\r\n✓ Signed in with your",
        ),
    ] {
        let mut short = VtScreen::new(rows, cols, 0);
        short.feed(format!("\x1b[?25l{start}").as_bytes());
        let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
        assert_eq!(read(&short), Some(StartupScreen::Clipped));
        short.feed(b"\x1b[?25h");
        assert_eq!(read(&short), None);
        short.feed(b"\x1b[?25l\r\nChoose a sign-in method");
        assert_eq!(read(&short), None);
    }
    for body in [
        receipt,
        "✓ Signed in with your\r\nChatGPT account\r\nYou're in",
    ] {
        let mut clipped = VtScreen::new(14, 60, 0);
        clipped.feed(format!("{head}{body}").as_bytes());
        assert_eq!(
            read_startup(client, &clipped, &client_rows(client, &clipped)),
            Some(StartupScreen::Clipped)
        );
    }
    for (body, result) in [
        (receipt, Some(Ready(SignedIn))),
        (
            "Choose how you want to use Codex.\r\n> 1. Sign in with ChatGPT",
            None,
        ),
        (
            "✓ API key configured\r\nCodex will use usage-based billing with your API key.",
            None,
        ),
        (
            "✓ Signed in with your ChatGPT account\r\nEnable usage-based billing?",
            None,
        ),
        ("Choose a sign-in method", None),
    ] {
        let mut screen = VtScreen::new(32, 60, 0);
        screen.feed(format!("{head}{body}\r\n\r\n  Press enter to continue").as_bytes());
        for client in [
            ProviderKind::Codex,
            ProviderKind::ClaudeCode,
            ProviderKind::Antigravity,
            ProviderKind::Grok,
        ] {
            let expected = if client == ProviderKind::Codex {
                result
            } else {
                None
            };
            assert_eq!(
                read_startup(client, &screen, &client_rows(client, &screen)),
                expected
            );
        }
    }
}

// [approvals.judge] The receipt alone cannot establish a primary-screen
// menu. Neither a damaged mode number nor a truncated list can hide the
// cursor, and a later ambiguous change invalidates an earlier hide.
#[test]
fn setup_requires_an_intact_private_mode_list() {
    let client = ProviderKind::Codex;
    let receipt = vapor_vt::samples::CODEX_CHATGPT_RECEIPT
        .split_once("\x1b[?25l")
        .unwrap()
        .1;
    let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
    let overflow = "1;".repeat(16);
    for control in [
        "?2:5l",
        "?2?5l",
        "?2\x185l",
        "?104:9h",
        "?25;l",
        "?;25l",
        "?25;65536l",
        &format!("?{overflow}25l"),
        &format!("?25;{overflow}1l"),
        "?25l\x1b[?25r",
        "?25l\x1b[?2:5h",
        "?25l\x1b[?2 5h",
        &format!("?25l\x1b[?{overflow}25h"),
    ] {
        let mut s = VtScreen::new(24, 100, 0);
        s.feed(format!("\x1b[{control}{receipt}").as_bytes());
        assert_eq!(read(&s), None, "{control:?}");
        assert!(!s.cursor_hidden() && !s.cursor_shown());
        s.feed(b"\x1b[?1049;1;25l\x1b[?25$p");
        if control != "?25l\x1b[?25r" {
            assert_eq!(read(&s), None, "{control:?}");
            s.feed(format!("\x1b[2J\x1b[H{receipt}").as_bytes());
        }
        assert_eq!(read(&s), Some(Ready(SignedIn)));
        s.feed(b"\x1b[?25;1h");
        assert_eq!(read(&s), None);
        assert!(s.cursor_shown());
    }
}

// [approvals.judge] The client can draw a receipt on one screen while
// the other holds a sign-in choice. A restored mode has an unknown value.
#[test]
fn setup_requires_fresh_rows_after_writes_to_an_unknown_buffer() {
    let client = ProviderKind::Codex;
    let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
    for select in ["?47h", "?1047h", "?1049h"] {
        let mut s = VtScreen::new(24, 100, 0);
        s.feed(b"\x1b[?47s\x1b[?47hChoose an account\x1b[?47r");
        s.feed(vapor_vt::samples::CODEX_CHATGPT_RECEIPT.as_bytes());
        s.feed(format!("\x1b[{select}").as_bytes());
        assert_eq!(read(&s), None, "{select}");
        s.feed(vapor_vt::samples::CODEX_CHATGPT_RECEIPT.as_bytes());
        assert_eq!(read(&s), Some(Ready(SignedIn)));
    }
    let receipt = vapor_vt::samples::CODEX_CHATGPT_RECEIPT;
    // Either buffer could contain a picker. A damaged first switch
    // can reach a screen for which the reader has no stored rows yet.
    for start in [
        "\x1b[?47h\x1b[24;1HChoose an account\x1b[?47s\x1b[?47l\x1b[?47r",
        "\x1b[?47r\x1b[24;1HChoose an account",
        &format!("\x1b[?{}47h\x1b[24;1HChoose an account", "1;".repeat(16)),
    ] {
        for mode in [47, 1047, 1049] {
            let mut s = VtScreen::new(24, 100, 0);
            s.feed(format!("{start}\x1b[?{mode}h").as_bytes());
            s.feed(receipt.strip_prefix("\x1b[2J").unwrap().as_bytes());
            assert_eq!(read(&s), None, "{start:?} {mode}");
            s.feed(receipt.as_bytes());
            assert_eq!(read(&s), Some(Ready(SignedIn)));
            s.feed(b"\x1b[?47l");
            assert!(!s.redrawn());
        }
    }
    // Selecting primary first makes the next switch unambiguous.
    // Only 1049 explicitly erases the newly selected alternate screen.
    for mode in [47, 1047, 1049] {
        let mut s = VtScreen::new(24, 100, 0);
        s.feed(b"\x1b[?47r\x1b[24;1HChoose an account\x1b[?47l");
        s.feed(format!("\x1b[?{mode}h").as_bytes());
        s.feed(receipt.strip_prefix("\x1b[2J").unwrap().as_bytes());
        assert_eq!(read(&s), (mode == 1049).then_some(Ready(SignedIn)));
        s.feed(receipt.as_bytes());
        assert_eq!(read(&s), Some(Ready(SignedIn)));
    }
}

// [approvals.judge] Losing the last mode in a list can leave the
// alternate buffer on file after the client returned to its main one.
#[test]
fn setup_does_not_use_an_uncertain_alternate_screen() {
    let client = ProviderKind::Codex;
    let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
    for change in [
        "?10:49l",
        "?47r",
        "?1047r",
        "?1049r",
        &format!("?{}1049l", "1;".repeat(16)),
    ] {
        let mut s = VtScreen::new(24, 100, 0);
        s.feed(b"\x1b[?1049h");
        s.feed(vapor_vt::samples::CODEX_CHATGPT_RECEIPT.as_bytes());
        assert_eq!(read(&s), Some(Ready(SignedIn)));
        s.feed(format!("\x1b[{change}").as_bytes());
        assert_eq!(read(&s), None, "{change:?}");
        // Hiding the cursor on the other screen cannot confirm this one.
        s.feed(b"\x1b[?25l");
        assert_eq!(read(&s), None, "{change:?}");
        // Screen selection alone cannot confirm rows painted on an unknown screen.
        s.feed(b"\x1b[?1049h");
        assert_eq!(read(&s), None);
        s.feed(vapor_vt::samples::CODEX_CHATGPT_RECEIPT.as_bytes());
        assert_eq!(read(&s), Some(Ready(SignedIn)));

        let mut s = VtScreen::new(24, 100, 0);
        s.feed(vapor_vt::samples::CODEX_CHATGPT_RECEIPT.as_bytes());
        s.feed(format!("\x1b[{change}\x1b[?25l").as_bytes());
        assert_eq!(read(&s), None, "primary {change:?}");
        s.feed(b"\x1b[?1049l");
        assert_eq!(read(&s), None);
        s.feed(vapor_vt::samples::CODEX_CHATGPT_RECEIPT.as_bytes());
        assert_eq!(read(&s), Some(Ready(SignedIn)));
    }
    // Claude's theme has no cursor requirement. Its rows need to belong
    // to the selected buffer too.
    let client = ProviderKind::ClaudeCode;
    let recording = include_str!("fixtures/claude-setup-80x24.raw");
    let (theme, _) = recording.split_once("\x1b]7501;?\x07").unwrap();
    let mut s = VtScreen::new(24, 80, 0);
    s.feed(theme.as_bytes());
    s.feed(b"\x1b[?47r\x1b[?25l");
    assert_eq!(read_startup(client, &s, &client_rows(client, &s)), None);
    s.feed(b"\x1b[?47l");
    assert_eq!(read_startup(client, &s, &client_rows(client, &s)), None);
    s.feed(b"\x1b[2J\x1b[H");
    s.feed(theme.as_bytes());
    assert_eq!(
        read_startup(client, &s, &client_rows(client, &s)),
        Some(Ready(Theme))
    );
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(64))]
    // [terminal.safe] Visibility changes only after the entire mode
    // list arrives, even when mode 25 lies inside the stored prefix.
    #[test]
    fn cursor_mode_lists_must_fit_in_full(
        before in 0usize..20, after in 0usize..20,
        shown in proptest::prelude::any::<bool>(),
        chunk in 1usize..16,
    ) {
        let mut screen = VtScreen::new(2, 4, 0);
        screen.feed(if shown { b"\x1b[?25l" } else { b"\x1b[?25h" });
        let body = format!("\x1b[?{}25{}", "1;".repeat(before), ";1".repeat(after));
        for part in body.as_bytes().chunks(chunk) {
            screen.feed(part);
            proptest::prop_assert!(!screen.frame_complete());
            proptest::prop_assert_eq!(screen.cursor_hidden(), shown);
        }
        screen.feed_byte(if shown { b'h' } else { b'l' });
        let fits = before + after < 16;
        proptest::prop_assert_eq!(screen.cursor_shown(), fits && shown);
        proptest::prop_assert_eq!(screen.cursor_hidden(), fits && !shown);
    }

    // [approvals.judge] Split a real redraw at arbitrary byte boundaries,
    // including inside a control sequence or a multibyte character.
    #[test]
    fn startup_input_splits_preserve_the_focused_control(
        sizes in proptest::collection::vec(1usize..80, 1..15),
        count in 1usize..=4,
        primary in proptest::prelude::any::<bool>(),
        suffix in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..32),
    ) {
        let client = ProviderKind::Antigravity;
        let recording = include_str!("fixtures/antigravity-tall-request-80x24.raw");
        let frames = recording.split_inclusive("\x1b[?2026l").take(count).collect::<String>();
        let mut bytes = if primary { frames.replace("\x1b[?1049h", "") } else { frames }.into_bytes();
        bytes.extend_from_slice(&suffix);
        let mut whole = VtScreen::new(24, 80, 0);
        whole.feed(&bytes);
        let mut parts = VtScreen::new(24, 80, 0);
        let mut rest = bytes.as_slice();
        for size in sizes.iter().cycle() {
            let (next, left) = rest.split_at((*size).min(rest.len()));
            parts.feed(next);
            if left.is_empty() { break; }
            rest = left;
        }
        let read = |s: &VtScreen| read_startup(client, s, &client_rows(client, s));
        proptest::prop_assert_eq!(read(&parts), read(&whole));
        if !parts.frame_complete() {
            proptest::prop_assert!(read(&parts).is_none());
        }
    }
}

// [approvals.judge] Claude can have a saved theme before setup finishes.
// A cursor pointing elsewhere would change the saved setting.
#[test]
fn setup_retains_the_marked_theme_only() {
    let client = ProviderKind::ClaudeCode;
    let recording = include_str!("fixtures/claude-setup-80x24.raw");
    let mut screen = VtScreen::new(24, 80, 0);
    screen.feed(recording.split_once("\x1b]11;?").unwrap().0.as_bytes());
    let mut rows = client_rows(client, &screen);
    // Ctrl+T persists even when setup is interrupted before Enter.
    let muted: Vec<_> = rows
        .iter()
        .map(|r| r.replace("disable highlighting", "enable highlighting"))
        .collect();
    assert_ne!(muted, rows);
    assert_eq!(read_startup(client, &screen, &muted), Some(Ready(Theme)));
    let mut changed = rows.clone();
    let example = changed
        .iter_mut()
        .find(|row| row.contains("function greet"))
        .unwrap();
    *example = "Confirm a change to the login?".into();
    assert_eq!(read_startup(client, &screen, &changed), None);
    let first = rows
        .iter()
        .position(|r| r.contains("Auto (match terminal)"))
        .unwrap();
    rows[first] = "Auto (match terminal)".into();
    for i in first..first + 7 {
        let name = rows[i].trim().to_owned();
        rows[i] = format!("❯ ✔ {name}");
        assert_eq!(
            read_startup(client, &screen, &rows),
            Some(Ready(Theme)),
            "{name}"
        );
        rows[i] = name;
    }
    rows[first + 1] = "✔ Dark mode".into();
    rows[first + 2] = "❯ Light mode".into();
    assert!(!matches!(
        read_startup(client, &screen, &rows),
        Some(Ready(_))
    ));
}

// [approvals.judge] The color picker can have no model footer. A missing
// pointer or one extra pointer makes the choice ambiguous.
#[test]
fn antigravity_setup_checks_the_selection_outside_the_example() {
    let client = ProviderKind::Antigravity;
    let recording = include_str!("fixtures/limits/agy-quota.raw");
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(
        recording
            .split_inclusive("\x1b[?2026l")
            .next()
            .unwrap()
            .as_bytes(),
    );
    let mut lines = client_rows(client, &screen);
    let keys = lines.iter().position(|r| r.contains("↑/↓")).unwrap();
    lines.truncate(keys + 1);
    let first = lines.iter().position(|r| r.contains("> terminal")).unwrap();
    assert_eq!(read_startup(client, &screen, &lines), Some(Ready(Theme)));
    lines[first] = lines[first].replace("> terminal", "  terminal");
    assert_eq!(read_startup(client, &screen, &lines), None);
    lines[first + 1] = lines[first + 1].replacen("  light", "> light", 1);
    assert_eq!(read_startup(client, &screen, &lines), Some(Ready(Theme)));
    lines[first] = lines[first].replacen("  terminal", "> terminal", 1);
    assert_eq!(read_startup(client, &screen, &lines), None);
}

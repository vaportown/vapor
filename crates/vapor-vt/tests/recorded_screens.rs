// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Recordings of the three clients' screens, replayed byte for byte.
//!
//! Each `.raw` file in `fixtures/` is what a client wrote at the size in its name, up to the
//! moment it waited. Only names were changed (a folder's path, a marker word in a prompt),
//! each to a neutral one of the same length, so every cursor position in a recording still
//! holds.
//!
//! - Claude Code 2.1.358 shows its theme picker and security notes in the two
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
// for a redraw. A wrapped help link on the next page is intact.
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
    let head = "\x1b[?1049h  Welcome to Codex, OpenAI's command-line coding agent\r\n\r\n";
    let receipt = "✓ Signed in with your ChatGPT account\r\n  You're in control\r\n\
        Learn about permissions and approvals in the Codex docs\r\n\
        Codex can make mistakes\r\nReview the code it writes and commands it runs\r\n\
        Included with your ChatGPT plan\r\nYour plan's rate limits and training data preferences apply";
    let client = ProviderKind::Codex;
    for body in [
        receipt,
        "✓ Signed in with your\r\nChatGPT account\r\nYou're in",
    ] {
        let mut clipped = VtScreen::new(10, 60, 0);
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

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(64))]
    // [approvals.judge] Split a real redraw at arbitrary byte boundaries,
    // including inside a control sequence or a multibyte character.
    #[test]
    fn startup_input_splits_preserve_the_focused_control(
        sizes in proptest::collection::vec(1usize..80, 1..15),
        count in 1usize..=4,
        suffix in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..32),
    ) {
        let client = ProviderKind::Antigravity;
        let recording = include_str!("fixtures/antigravity-tall-request-80x24.raw");
        let mut bytes = recording.split_inclusive("\x1b[?2026l").take(count).collect::<String>().into_bytes();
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

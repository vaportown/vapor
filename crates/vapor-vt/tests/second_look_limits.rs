// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the installed clients draw at a usage limit, before it, and after it, replayed
//! byte for byte: Claude Code 2.1.357, Codex 0.179.0, and Antigravity CLI 1.6.3 on a
//! terminal of 120 columns and 40 rows, against a stand-in service with made-up names.

use vapor_vt::{
    AccountCopyStage, FolderStep, LimitedModel, PromptEcho, ProviderKind, VtScreen, classify,
    claude_limited_model, client_dialog_lines, offers_paid_usage, prompt_echo,
    read_account_copy_question, read_approval_request, read_claude_limit_menu,
    read_folder_question, shows_draft,
};

macro_rules! scenes {
    ($($name:literal)*) => {
        &[$(($name, include_bytes!(concat!("fixtures/limits/", $name, ".raw")))),*]
    };
}

const SCENES: &[(&str, &[u8])] = scenes![
    "agy-choices-in-place" "agy-quota" "agy-quota-pro" "agy-quota-typed" "agy-quota-ultra"
    "agy-third-party-five" "agy-third-party-week"
    "claude-helpers-agents" "claude-helpers-workflow" "claude-menu-no-first" "claude-opus-limit"
    "claude-opus-limit-fallback-flag" "claude-resumed-bare" "claude-resumed-vapor"
    "claude-title-and-status-line" "claude-week-again" "claude-week-auto"
    "claude-week-claimed" "codex-choices-in-place" "codex-helpers" "codex-limit"
    "codex-limit-keep-model" "codex-limit-no-offer" "codex-near-limit"
    "codex-offer-typed" "codex-resumed-vapor" "codex-week-limit"
];

fn client(scene: &str) -> ProviderKind {
    match scene.split('-').next().unwrap() {
        "claude" => ProviderKind::ClaudeCode,
        "codex" => ProviderKind::Codex,
        _ => ProviderKind::Antigravity,
    }
}

/// Everything Vapor reads from the screen after the first `at` bytes of a scene.
fn reading(scene: &str, at: usize) -> String {
    let (_, bytes) = SCENES.iter().find(|(name, _)| *name == scene).unwrap();
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(&bytes[..at]);
    say(client(scene), &screen)
}

fn say(provider: ProviderKind, screen: &VtScreen) -> String {
    let state = format!("{:?}", classify(provider, screen));
    let inner = state.split_once('(').unwrap().1.trim_end_matches(')');
    let mut said = vec![inner.to_owned()];
    if let Some(menu) = read_claude_limit_menu(screen) {
        said.push(match menu.step_to_wait() {
            FolderStep::MoveDown => "wait is below".into(),
            step => format!("{step:?}"),
        });
    }
    match claude_limited_model(screen) {
        Some(LimitedModel::Named(name)) => said.push(format!("only {name}")),
        Some(LimitedModel::Unnamed) => said.push("only one model".into()),
        None => {}
    }
    let lines = screen.visible_lines();
    for (is, word) in [
        (offers_paid_usage(screen), "paid choice"),
        (shows_draft(provider, screen), "draft"),
        (client_dialog_lines(provider, &lines).is_some(), "dialog"),
        (
            read_folder_question(provider, screen).is_some(),
            "folder question",
        ),
        (
            read_account_copy_question(screen).is_some(),
            "account question",
        ),
        (
            read_approval_request(provider, screen).is_some(),
            "permission request",
        ),
    ] {
        if is {
            said.push(word.into());
        }
    }
    said.join(", ")
}

#[test]
fn every_screen_around_a_limit_is_read_as_what_it_is() {
    const MENU: &str = "LimitDialog, wait is below, paid choice";
    let shots = [
        // Claude Code, the week is used up. The menu opens by itself and is read.
        ("claude-week-claimed", 5_689, MENU),
        ("claude-week-claimed", 7_404, "ClientResetWait"),
        ("claude-week-claimed", 8_649, "EmptyInputBox"),
        ("claude-week-auto", 4_760, "ClientResetWait"),
        ("claude-week-auto", 5_950, "EmptyInputBox"),
        ("claude-week-again", 6_194, "ClientResetWait"),
        ("claude-week-again", 7_912, "ClientResetWait"),
        ("claude-week-again", 13_767, MENU),
        // Helpers at work, then at the limit, then the sentence.
        ("claude-helpers-agents", 6_959, "EmptyInputBox"),
        ("claude-helpers-agents", 9_302, MENU),
        ("claude-helpers-agents", 17_869, "ClientResetWait"),
        ("claude-helpers-agents", 23_135, "EmptyInputBox"),
        ("claude-helpers-workflow", 5_612, "EmptyInputBox"),
        ("claude-helpers-workflow", 7_352, MENU),
        ("claude-helpers-workflow", 9_218, "ClientResetWait"),
        ("claude-helpers-workflow", 10_455, "EmptyInputBox"),
        // A name in the rule above the prompt, and a status line of the person's own.
        ("claude-title-and-status-line", 2_670, "EmptyInputBox"),
        ("claude-title-and-status-line", 3_402, "EmptyInputBox"),
        ("claude-title-and-status-line", 5_014, MENU),
        ("claude-title-and-status-line", 6_734, "ClientResetWait"),
        // Resumed on another login: the old limit is history.
        ("claude-resumed-vapor", 4_561, "EmptyInputBox"),
        ("claude-resumed-vapor", 10_407, "EmptyInputBox"),
        ("claude-resumed-bare", 3_817, "EmptyInputBox"),
        // Codex offers a smaller model in place of its editor.
        ("codex-near-limit", 20_053, "EmptyInputBox"),
        ("codex-near-limit", 22_629, "RateLimitWarning, dialog"),
        ("codex-offer-typed", 22_470, "RateLimitWarning, dialog"),
        ("codex-offer-typed", 23_981, "EmptyInputBox"),
        ("codex-limit", 21_866, "UsageLimitRefusal, dialog"),
        ("codex-limit", 24_007, "UsageLimitRefusal"),
        ("codex-limit", 25_961, "EmptyInputBox"),
        ("codex-week-limit", 21_499, "UsageLimitRefusal, dialog"),
        ("codex-week-limit", 23_520, "UsageLimitRefusal"),
        ("codex-week-limit", 25_324, "EmptyInputBox"),
        (
            "codex-limit-keep-model",
            21_857,
            "UsageLimitRefusal, dialog",
        ),
        ("codex-limit-keep-model", 23_182, "UsageLimitRefusal"),
        ("codex-limit-keep-model", 24_642, "UsageLimitRefusal"),
        ("codex-limit-keep-model", 26_749, "EmptyInputBox"),
        ("codex-limit-no-offer", 21_411, "UsageLimitRefusal"),
        ("codex-limit-no-offer", 23_280, "EmptyInputBox"),
        ("codex-helpers", 22_731, "EmptyInputBox"),
        ("codex-helpers", 23_036, "EmptyInputBox"),
        ("codex-helpers", 24_941, "UsageLimitRefusal"),
        ("codex-helpers", 27_337, "EmptyInputBox"),
        ("codex-choices-in-place", 19_415, "EmptyInputBox"),
        ("codex-choices-in-place", 23_688, "EmptyInputBox"),
        ("codex-choices-in-place", 27_633, "UsageLimitRefusal"),
        ("codex-choices-in-place", 33_790, "EmptyInputBox"),
        ("codex-resumed-vapor", 32_258, "EmptyInputBox"),
        // Antigravity draws its refusal over an empty editor.
        ("agy-quota", 6_474, "EmptyInputBox"),
        ("agy-quota", 11_173, "EmptyInputBox"),
        ("agy-quota-pro", 10_089, "UsageLimitRefusal"),
        ("agy-quota-pro", 11_625, "EmptyInputBox"),
        ("agy-quota-ultra", 10_264, "UsageLimitRefusal"),
        ("agy-quota-ultra", 11_811, "EmptyInputBox"),
        ("agy-quota-typed", 11_570, "EmptyInputBox"),
    ];
    all_read_as(&shots);
}

fn all_read_as(shots: &[(&str, usize, &str)]) {
    let wrong: Vec<String> = shots
        .iter()
        .filter_map(|(scene, at, expected)| {
            let found = reading(scene, *at);
            (found != *expected).then(|| format!("{scene} at {at}: {found} (not {expected})"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Claude Code 2.1.357 names the model above the menu's rule, in the refusal itself, and
/// heads the menu with "What do you want to do?".
#[test]
fn a_limit_on_one_model_names_the_model() {
    const ONE: &str = "LimitDialog, wait is below, only Opus, paid choice";
    all_read_as(&[
        ("claude-opus-limit", 3_961, ONE),
        ("claude-opus-limit-fallback-flag", 4_283, ONE),
    ]);
}

/// The service words its refusal by what is used up, and the client prints it as it came.
/// Its record holds no row for any of them.
#[test]
fn antigravitys_refusals_for_claude_and_gpt_models_are_limits_too() {
    all_read_as(&[
        ("agy-third-party-week", 10_134, "UsageLimitRefusal"),
        ("agy-third-party-five", 10_253, "UsageLimitRefusal"),
    ]);
}

/// The client's own words, for a refusal that the service didn't word for the person.
#[test]
fn antigravitys_own_words_for_a_refusal_are_a_limit_too() {
    all_read_as(&[
        ("agy-quota", 10_068, "UsageLimitRefusal"),
        ("agy-quota-typed", 10_039, "UsageLimitRefusal"),
    ]);
}

/// Without its own checker, Claude Code asks for each action with "No" first, "Yes" below
/// it, and no digits. The session waits for the person as with every other menu.
#[test]
fn a_permission_menu_with_no_first_waits_for_the_person() {
    let (_, bytes) = SCENES
        .iter()
        .find(|(name, _)| *name == "claude-menu-no-first")
        .unwrap();
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(&bytes[..7_798]);
    let kind = ProviderKind::ClaudeCode;
    assert!(
        read_approval_request(kind, &screen).is_some()
            || client_dialog_lines(kind, &screen.visible_lines()).is_some(),
        "nothing says that this menu waits for the person: {}",
        say(kind, &screen)
    );
}

/// Two screens of a conversation that goes on with another login, and the one after it: a
/// name in the rule, a status line of the person's own, and no word about ultracode.
#[test]
fn a_conversation_on_another_login_asks_twice_and_then_waits_for_the_next_prompt() {
    let drawn = |text: &str| {
        let mut screen = VtScreen::new(45, 120, 0);
        screen.feed(text.trim_end().replace('\n', "\r\n").as_bytes());
        // A copied text has no cursor. The client leaves it behind its pointer.
        if let Some(row) = text.lines().position(|line| line.trim_end() == "\u{276f}") {
            screen.feed(format!("\x1b[{};3H", row + 1).as_bytes());
        }
        screen
    };
    for (text, stage, step) in [
        (
            include_str!("fixtures/limits/trial-claude-move-3.txt"),
            AccountCopyStage::OtherAccount,
            FolderStep::MoveDown,
        ),
        (
            include_str!("fixtures/limits/trial-claude-move-5.txt"),
            AccountCopyStage::ConfirmCopy,
            FolderStep::MoveUp,
        ),
    ] {
        let screen = drawn(text);
        let question = read_account_copy_question(&screen).unwrap();
        assert_eq!((question.stage, question.next_step()), (stage, step));
        assert!(question.copies_to("user@example.com"));
        assert_eq!(
            say(ProviderKind::ClaudeCode, &screen)
                .matches("question")
                .count(),
            1
        );
    }
    let after = drawn(include_str!("fixtures/limits/trial-claude-move-7.txt"));
    assert_eq!(say(ProviderKind::ClaudeCode, &after), "EmptyInputBox");
}

/// While a client draws, no moment may look like a menu that isn't there: each such moment
/// is one at which Vapor could press a key.
#[test]
fn no_moment_of_a_recording_reads_as_a_question_of_another_kind() {
    let mut seen = Vec::new();
    for (scene, bytes) in SCENES {
        // This one does ask for permission.
        if *scene == "claude-menu-no-first" {
            continue;
        }
        let mut screen = VtScreen::new(40, 120, 0);
        let (mut at_epoch, mut passed) = (None, Vec::<String>::new());
        for byte in *bytes {
            screen.feed(std::slice::from_ref(byte));
            let now = (screen.screen_epoch, screen.frame_complete());
            if at_epoch == Some(now) {
                continue;
            }
            at_epoch = Some(now);
            let mut said = say(client(scene), &screen);
            if said.contains("Confirm")
                && screen
                    .visible_lines()
                    .iter()
                    .any(|row| row.trim_start().starts_with("\u{276f} 2. Wait here, then"))
            {
                said = "the pointer is on waiting".into();
            }
            if !passed.contains(&said) {
                passed.push(said);
            }
        }
        seen.push(format!("{scene}: {}", passed.join(" | ")));
    }
    let strange: Vec<&String> = seen
        .iter()
        .filter(|line| {
            [
                "folder question",
                "account question",
                "permission request",
                "Confirm",
                "MoveUp",
            ]
            .iter()
            .any(|word| line.contains(word))
        })
        .collect();
    assert!(
        strange.is_empty(),
        "{}\n\nAll:\n{}",
        strange.len(),
        seen.join("\n")
    );
}

/// A typed line stands in the editor, byte for byte as the client drew it, and waits for its
/// Enter. Vapor sends that only when it recognizes the line.
#[test]
fn a_typed_line_is_recognized_in_every_client() {
    const SENTENCE: &str = "Continue where you left off.";
    let missed: Vec<String> = [
        ("claude-week-claimed", 7_593, SENTENCE),
        ("claude-helpers-agents", 17_980, SENTENCE),
        ("claude-helpers-workflow", 9_329, SENTENCE),
        ("codex-limit", 24_241, SENTENCE),
        ("codex-week-limit", 23_754, SENTENCE),
        ("codex-limit-keep-model", 24_876, SENTENCE),
        ("codex-limit-no-offer", 21_743, SENTENCE),
        ("codex-helpers", 25_473, SENTENCE),
        ("codex-choices-in-place", 27_965, SENTENCE),
        // Antigravity started without `--mode`: its footer holds only the model then.
        ("agy-quota-pro", 10_178, SENTENCE),
        ("agy-quota", 10_157, SENTENCE),
        ("agy-quota-typed", 10_128, SENTENCE),
        ("agy-choices-in-place", 9544, "Do the small task."),
    ]
    .into_iter()
    .filter_map(|(scene, at, typed)| {
        let (_, bytes) = SCENES.iter().find(|(name, _)| *name == scene).unwrap();
        let mut screen = VtScreen::new(40, 120, 0);
        screen.feed(&bytes[..at]);
        let echo = prompt_echo(client(scene), &screen, typed);
        (echo != Some(PromptEcho::Complete)).then(|| {
            let rows = screen.visible_lines();
            let rows: Vec<_> = rows
                .iter()
                .map(|row| row.trim())
                .filter(|row| !row.is_empty())
                .collect();
            format!(
                "{scene} at {at}: {echo:?}, draft {}\n{}",
                shows_draft(client(scene), &screen),
                rows[rows.len().saturating_sub(4)..].join("\n")
            )
        })
    })
    .collect();
    assert!(missed.is_empty(), "{}", missed.join("\n"));
}

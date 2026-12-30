// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The key that takes the keyboard from the side chat that a question of Vapor's opened in Codex.

use super::*;

/// Codex 0.180.0 at 100 columns with the side chat on the right. `main` and `side` are the first
/// rows of the two editors.
fn split(main: &str, side: &str) -> String {
    let main = [
        "• Working (18s)",
        "",
        main,
        "",
        "  GPT-6.3-Astra persistent · ~/work",
    ];
    let side = [
        " Status?    ×                 +  ›",
        "",
        "› Status?",
        "",
        "• Working (1s • esc to interrupt)",
        "",
        side,
        "",
        "  GPT-6.3-Astra default · ~/work ·",
        "  Status?",
        "  ← for agents · ⌃/ to switch",
    ];
    let above = side.len() - main.len();
    let rows = side.iter().enumerate().map(|(at, side)| {
        let main = at.checked_sub(above).map_or("", |at| main[at]);
        format!("{main:<63}│{side}")
    });
    format!("\x1b[2J\x1b[H{}", rows.collect::<Vec<_>>().join("\r\n"))
}

/// A session just after Codex opened the tab of a question.
struct Asked {
    pty: LivePty,
    reader: ScriptedReader,
    written: BufWriter,
    router: InputRouter,
    inbox: Inbox,
    seen: Observed,
    options: Vec<String>,
    folder: tempfile::TempDir,
}

impl Asked {
    fn new() -> Self {
        let (mut pty, reader, written, _) = idle_handoff_client();
        let folder = tempfile::tempdir().unwrap();
        pty.provider = ProviderKind::Codex;
        pty.cwd = folder.path().to_str().unwrap().into();
        pty.draw(split("›", "› Ask a follow-up question").as_bytes());

        let (start, pace) = (Instant::now(), Pace::default());
        let mut inbox = Inbox::new(pace);
        let mut question = InboxMessage::simple("msg/btw", "Status?");
        question.delivery_mode = vapor_proto::MessageDeliveryMode::BtwSideChat;
        inbox.offer(question);
        inbox.suit(ProviderKind::Codex);
        let mut seen = Observed {
            now: start,
            now_ms: 10_000,
            at_empty_prompt: true,
            working: false,
            last_typed_ms: None,
            clear_to_submit: true,
        };
        for after in [Duration::ZERO, pace.enter_delay] {
            seen.now = start + after;
            let action = inbox.tick(seen, &TermModes::default(), &mut |_| true);
            assert!(matches!(action, InboxAction::Type(_)), "{action:?}");
            inbox.written(seen.now);
            seen.at_empty_prompt = false;
        }
        inbox.confirm_btw(|_| true);
        Self {
            router: InputRouter::new(Arc::clone(&pty.writer)),
            pty,
            reader,
            written,
            inbox,
            seen,
            options: Vec::new(),
            folder,
        }
    }

    /// What Codex gets in one pass of the session loop, when `person` comes from the terminal
    /// after Vapor has read the screen.
    fn pass(&mut self, person: &[u8]) -> String {
        self.seen.last_typed_ms = self.router.last_typed_ms();
        let before = self.router.selection();
        if !person.is_empty() {
            self.router.forward(person);
        }
        self.pty
            .return_keyboard(&mut self.inbox, self.seen, &self.options, before);
        let written = std::mem::take(&mut *self.written.0.lock().unwrap());
        String::from_utf8(written).unwrap()
    }
}

// [sessions.open] The key switches both ways, so a second one would go back to the side chat.
#[test]
fn codex_gets_its_switch_key_once() {
    let mut chat = Asked::new();
    assert_eq!(chat.pass(b""), "\x1f");
    assert_eq!(chat.pass(b""), "");
    // A write that failed can have reached Codex.
    let mut chat = Asked::new();
    let failed = chat.folder.path().join("failed");
    super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = Some(failed.clone()));
    assert_eq!(chat.pass(b""), "");
    super::key_hooks::KEYS_FAIL.with(|path| *path.borrow_mut() = None);
    assert!(failed.exists());
    assert_eq!(chat.pass(b""), "");
}

// [sessions.open] A key or click can have moved the keyboard after the screen was read.
#[test]
fn the_switch_key_yields_to_the_person() {
    for pointer in ["\x1b[<0;9;8M", "\x1b[<35;10;5M"] {
        let mut chat = Asked::new();
        assert_eq!(chat.pass(pointer.as_bytes()), pointer);
        // The side chat has the keyboard on the next screen too.
        assert_eq!(chat.pass(b""), "\x1f", "{pointer:?}");
    }
    let mut chat = Asked::new();
    assert_eq!(chat.pass(b"x"), "x");
    assert_eq!(chat.pass(b""), "", "the person writes in the side chat");
}

// [sessions.open]
#[test]
fn the_switch_key_waits_until_the_side_chat_has_the_keyboard() {
    let mut chat = Asked::new();
    for (main, side) in [
        ("› Ask Codex to do anything", "›"),
        ("›", "› And the build?"),
    ] {
        chat.pty.draw(split(main, side).as_bytes());
        assert_eq!(chat.pass(b""), "", "{main} {side}");
    }
    chat.pty
        .draw(split("›", "› Ask a follow-up question").as_bytes());
    // Codex has written something that Vapor hasn't read.
    let unread = PtyEvent::Output(b"\x1b[?2026h\x1b[?2026l".to_vec());
    chat.reader.send(unread).unwrap();
    assert_eq!(chat.pass(b""), "");
    assert!(chat.pty.drain_before_key(&mut io::sink(), false).unwrap());
    assert_eq!(chat.pass(b""), "\x1f");
}

// [sessions.open]
#[test]
fn codex_gets_no_switch_key_when_its_keys_can_mean_something_else() {
    let keys = "tui.keymap.approval.approve=\"ctrl-/\"";
    let mut chat = Asked::new();
    let settings = chat.folder.path().join(".codex/config.toml");
    fs::create_dir(settings.parent().unwrap()).unwrap();
    fs::write(&settings, keys).unwrap();
    assert_eq!(chat.pass(b""), "");
    // Codex has read them. It doesn't matter what the file says later.
    fs::remove_file(settings).unwrap();
    assert_eq!(chat.pass(b""), "");

    let mut chat = Asked::new();
    chat.options = ["-c", keys].map(String::from).to_vec();
    assert_eq!(chat.pass(b""), "");
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A request that is longer than its pane, read on a larger screen.

use super::*;
use crate::approvals::{ApprovalMode, ApproverStep, answers::Answers};
use vapor_notify::menu::Answer;
use vapor_vt::VtScreen;

const PANE: TermSize = TermSize { rows: 24, cols: 80 };
const SMALL: (u16, u16) = (24, 80);
const LARGE: (u16, u16) = (500, 240);

// [approvals.judge] A clipped choice can cause a redraw, never an Enter.
#[test]
fn a_launch_redraw_checks_the_full_path_and_gives_the_pane_back() {
    use vapor_vt::samples::{
        ANTIGRAVITY_FOLDER_QUESTION, CLAUDE_FOLDER_QUESTION, CODEX_FOLDER_QUESTION, FOLDER,
    };
    for (provider, frame, shown) in [
        (
            ProviderKind::Claude,
            CLAUDE_FOLDER_QUESTION,
            "/tmp/… [+14 chars] …project".to_owned(),
        ),
        (ProviderKind::Codex, CODEX_FOLDER_QUESTION, String::new()),
        (
            ProviderKind::Codex,
            CODEX_FOLDER_QUESTION,
            "Note: Trust applies to the repository root:\r\n  /work/…/app".to_owned(),
        ),
        (
            ProviderKind::Antigravity,
            ANTIGRAVITY_FOLDER_QUESTION,
            format!("/{}", "a".repeat(79)),
        ),
    ] {
        for (name, typed, enabled) in [
            (FOLDER, false, true),
            ("/work/another", false, true),
            (FOLDER, true, true),
            (FOLDER, false, false),
        ] {
            let (mut pty, _reader, written, pace) = idle_handoff_client();
            pty.provider = provider;
            let router = InputRouter::new(Arc::clone(&pty.writer));
            pty.resize(PANE);
            if provider != ProviderKind::Claude {
                pty.draw(b"\x1b[?1049h");
            }
            pty.draw(frame.replace(FOLDER, &shown).as_bytes());
            let start = Instant::now();
            let mut answerer = FolderAnswerer::new(enabled, vec![FOLDER.to_owned()], start, pace);
            let small = ScreenView::read(&pty);
            let selection = || Some(router.selection());
            let at = start + Duration::from_millis(300);
            assert_eq!(
                pty.fit_folder(at, &small, &answerer, true, selection()),
                enabled,
                "{provider:?}"
            );
            assert_eq!(written.text(), "");
            if !enabled {
                continue;
            }
            assert_eq!(pty.screen.cols(), 200);
            // A delayed copy of the old frame does not settle the answer.
            pty.draw(frame.replace(FOLDER, &shown).as_bytes());
            pty.last_change = at;
            let copied = ScreenView::read(&pty);
            pty.answer_folder(
                at,
                &mut answerer,
                copied.folder_question.as_ref(),
                selection(),
            );
            assert!(answerer.left_to_person().is_none());
            assert_eq!(written.text(), "");
            pty.draw(b"\x1b[H ");
            if typed {
                router.forward(b"n");
            }
            let full = frame.replace(FOLDER, name);
            pty.draw(full.as_bytes());
            pty.last_output = at;
            pty.last_change = at;
            let view = ScreenView::read(&pty);
            let question = view.folder_question.as_ref().expect("complete folder");
            let settled = at + Duration::from_millis(600);
            pty.answer_folder(
                at + Duration::from_millis(250),
                &mut answerer,
                Some(question),
                selection(),
            );
            pty.answer_folder(settled, &mut answerer, Some(question), selection());
            if name == FOLDER && !typed && provider == ProviderKind::Claude {
                assert_eq!(written.text(), "\x1b[B");
                pty.draw(
                    full.replace(" ❯ No,", "   No,")
                        .replace("   Yes,", " ❯ Yes,")
                        .as_bytes(),
                );
                let moved = ScreenView::read(&pty);
                pty.last_output = settled;
                pty.last_change = settled;
                pty.answer_folder(
                    settled + Duration::from_millis(250),
                    &mut answerer,
                    moved.folder_question.as_ref(),
                    selection(),
                );
                pty.answer_folder(
                    settled + Duration::from_millis(850),
                    &mut answerer,
                    moved.folder_question.as_ref(),
                    selection(),
                );
            }
            let expected = match (typed, name == FOLDER, provider) {
                (true, _, _) => "n",
                (_, false, _) => "",
                (_, _, ProviderKind::Claude) => "\x1b[B\r",
                _ => "\r",
            };
            assert_eq!(written.text(), expected, "{provider:?}");
            assert!(pty.fit_folder(
                start + Duration::from_millis(1800),
                &view,
                &answerer,
                true,
                selection()
            ));
            assert_eq!(pty.screen.cols(), 80);
            pty.draw(b"\x1b[H ");
            assert!(!pty.screen.redrawn());
            assert!(ScreenView::read(&pty).folder_question.is_none());
        }
    }
}

#[test]
fn a_hidden_client_that_never_redraws_gets_one_try_and_no_keys() {
    let (mut pty, _reader, written, pace) = idle_handoff_client();
    pty.provider = ProviderKind::Codex;
    pty.resize(PANE);
    let clipped = vapor_vt::samples::CODEX_FOLDER_QUESTION.replace(vapor_vt::samples::FOLDER, "");
    pty.draw(b"\x1b[?1049h");
    pty.draw(clipped.as_bytes());
    let start = Instant::now();
    let answerer = FolderAnswerer::new(true, vec!["/work/project".into()], start, pace);
    let first = ScreenView::read(&pty);
    assert!(pty.fit_folder(start, &first, &answerer, true, None));
    pty.draw(b"\x1b[H ");
    assert!(ScreenView::read(&pty).folder_question.is_none());
    let expired = start + Duration::from_secs(3);
    let blank = ScreenView::read(&pty);
    assert!(pty.fit_folder(expired, &blank, &answerer, true, None));
    assert!(!pty.looks.on());
    assert_eq!(pty.screen.cols(), 80);
    pty.draw(clipped.as_bytes());
    let again = ScreenView::read(&pty);
    assert!(!pty.fit_folder(expired, &again, &answerer, true, None));
    assert_eq!(written.text(), "");
}

struct Recorded {
    provider: ProviderKind,
    /// What the client drew after its terminal got the size of the pane, and the large one.
    small: &'static [u8],
    large: &'static [u8],
    /// The first and the last words of the command.
    ends: [&'static str; 2],
}

macro_rules! recording {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../../../vapor-vt/tests/fixtures/look/",
            $name,
            ".raw"
        ))
    };
}

/// Claude Code 2.1.357, Codex 0.180.0, and Antigravity 1.6.3, each with a long command.
const RECORDED: [Recorded; 3] = [
    Recorded {
        provider: ProviderKind::Claude,
        small: recording!("claude-80x24"),
        large: recording!("claude-240x500"),
        ends: ["python3", "Step 56 sorts the menu"],
    },
    Recorded {
        provider: ProviderKind::Codex,
        small: recording!("codex-80x24"),
        large: recording!("codex-240x500"),
        ends: ["menu = open('menu.txt')", "print('done')"],
    },
    Recorded {
        provider: ProviderKind::Antigravity,
        small: recording!("antigravity-80x24"),
        large: recording!("antigravity-240x500"),
        ends: ["wc -w menu/part-1.txt", "menu/part-59.txt > made-up.txt"],
    },
];

/// One session loop over a made-up clock. The client draws what the test gives it.
struct Session {
    pty: LivePty,
    _reader: ScriptedReader,
    written: BufWriter,
    approver: Approver,
    answers: Answers,
    host: Vec<u8>,
    start: Instant,
    now: u64,
    typing: bool,
    pointing: bool,
    router: InputRouter,
    judged: Vec<(String, String)>,
}

impl Session {
    /// The request is on the screen, and nothing has read it yet.
    fn new(recorded: &Recorded, mode: ApprovalMode) -> Self {
        let (mut pty, reader, written, pace) = idle_handoff_client();
        pty.provider = recorded.provider;
        pty.resize(PANE);
        let answers = Answers::default();
        let approver =
            Approver::new(mode, SessionId("s".into()), pace).with_answers(answers.clone());
        let mut session = Self {
            router: InputRouter::new(Arc::clone(&pty.writer)),
            pty,
            _reader: reader,
            written,
            approver,
            answers,
            host: Vec::new(),
            start: Instant::now(),
            now: 0,
            typing: false,
            pointing: false,
            judged: Vec::new(),
        };
        session.draws(b"\x1b[?1049h");
        session.draws(recorded.small);
        assert_eq!(session.host.len(), 8 + recorded.small.len());
        session.host.clear();
        session
    }

    fn at(&self) -> Instant {
        self.start + Duration::from_millis(self.now)
    }

    fn draws(&mut self, bytes: &[u8]) {
        self.pty.reads.fetch_add(1, Ordering::Release);
        self.pty.show(&mut self.host, bytes).unwrap();
        LimitTurns::default().absorb_output(&mut self.pty, bytes, false, &mut self.approver);
        self.pty.last_change = self.at();
    }

    /// The loop looks at the screen every 20 ms.
    fn waits(&mut self, ms: u64) {
        for _ in 0..ms / 20 {
            self.now += 20;
            let step = self.pass();
            self.judged.extend(step.judge);
        }
    }

    fn pass(&mut self) -> ApproverStep {
        let (at, now) = (self.at(), self.now);
        let mut view = ScreenView::read(&self.pty);
        let occasion = crate::swap::look::Occasion {
            at,
            size: PANE,
            answering: self.approver.answering(at),
            keys: self.router.input_generation(),
            input: self.router.selection().generation,
            typing: self.typing,
            pointing: self.typing || self.pointing,
            person: &self.router.input,
        };
        if self.pty.look(&mut self.host, &view, occasion).unwrap() {
            view = ScreenView::read(&self.pty);
        }
        let frame = self.pty.approval_frame(&view, at);
        let mut step = self.approver.observe_before_input(
            at,
            1_000,
            frame,
            None,
            self.pty.provider,
            &self.pty.account.id,
            &SessionFacts::default(),
            || self.pty.screen.tail_text(40),
            &self.pty.modes,
        );
        if matches!(frame, ApprovalFrame::Visible(..)) {
            self.approver.advance_checks(
                at,
                1_000,
                &SessionFacts::default(),
                || self.pty.screen.tail_text(40),
                || {},
                &mut step,
            );
            self.approver.finish_checks();
        }
        if view.remembered || self.pty.looks.on() {
            self.approver.leave_long_edit(&mut step, 1_000);
        }
        let ready = self.approver.menu_takes_keys(at) && !view.remembered;
        if let Some(key) = step.keys {
            if ready {
                self.pty.send_approval_key(key, || true, &mut self.approver);
                if self.approver.written_answer().is_some() {
                    self.pty.looks.answered();
                }
            } else {
                self.approver.key_deferred_for_output();
            }
        }
        if let Some(key) = self
            .approver
            .person_key(|| Some(now), frame, true, &self.pty.modes)
        {
            let written = self.pty.send_keys_if(key, || ready);
            if self.approver.person_key_written(written) {
                self.pty.looks.answered();
            }
        }
        step
    }

    /// The size of the client's terminal.
    fn size(&self) -> (u16, u16) {
        let size = self.pty.master.get_size().unwrap();
        (size.rows, size.cols)
    }

    fn keys(&self) -> String {
        self.written.text()
    }

    /// The number and the words of the menu that the person can answer.
    fn offered(&self) -> Option<(u64, String)> {
        let id = self.answers.subscribe().borrow().menu.as_ref()?.id;
        let shown = self.approver.offered_menu()?.shown.clone()?;
        Some((id, shown.text))
    }

    fn pressed(&self) -> Option<bool> {
        let answers = self.answers.subscribe();
        let took = answers.borrow().took;
        took.map(|took| took.pressed)
    }

    /// The client reads its new size, and the loop reads the client.
    fn redraws(&mut self, bytes: &[u8], size: (u16, u16)) {
        assert_eq!(self.size(), size, "at {} ms", self.now);
        self.draws(bytes);
        self.waits(40);
    }
}

fn has_all(text: &str, ends: [&str; 2]) -> bool {
    let words = |text: &str| -> String { text.split_whitespace().collect() };
    ends.iter().all(|end| words(text).contains(&words(end)))
}

/// What the person's terminal shows after `more`.
fn picture(first: &[u8], more: &[u8]) -> Vec<String> {
    let mut screen = VtScreen::new(24, 80, 0);
    screen.feed(b"\x1b[?1049h");
    screen.feed(first);
    screen.feed(more);
    screen.visible_lines()
}

// [queue.show-all]
#[test]
fn a_request_longer_than_its_pane_is_read_and_answered_as_a_whole() {
    for recorded in &RECORDED {
        let mut session = Session::new(recorded, ApprovalMode::Off);
        session.waits(20);
        assert_eq!(session.offered(), None, "nobody hears of half a request");
        session.redraws(recorded.large, LARGE);
        let shown = picture(recorded.small, &session.host);
        assert_eq!(shown, picture(recorded.small, b""), "the picture stands");
        session.host.clear();
        session.redraws(recorded.small, SMALL);
        assert_eq!(session.host, recorded.small, "in one piece");
        let (id, text) = session.offered().expect("the person can answer it");
        assert!(has_all(&text, recorded.ends), "{text}");
        // Once is enough.
        session.waits(3_000);
        assert_eq!(session.size(), SMALL);
        assert_eq!(session.offered(), Some((id, text)));

        // A key needs the whole menu on the client's screen.
        let answer = Answer::new(id, true, session.now);
        session.answers.give(answer);
        session.waits(40);
        assert_eq!((session.keys().as_str(), session.pressed()), ("", None));
        session.redraws(recorded.large, LARGE);
        assert_eq!(session.keys(), "\r");
        assert_eq!(session.pressed(), Some(true));
        session.waits(200);
        assert_eq!(session.size(), SMALL);
    }
}

// [queue.unsure]
#[test]
fn a_judge_reads_all_of_a_long_request_and_its_key_waits_for_the_whole_menu() {
    for recorded in &RECORDED {
        let mut session = Session::new(recorded, ApprovalMode::Auto);
        session.waits(20);
        session.redraws(recorded.large, LARGE);
        session.redraws(recorded.small, SMALL);
        session.waits(1_000);
        let [(id, prompt)] = session.judged.as_slice() else {
            panic!("{:?}: {:?}", recorded.provider, session.judged);
        };
        assert!(has_all(prompt, recorded.ends), "{prompt}");
        let verdict = session.approver.judged(id, approves(prompt), 1_000);
        assert!(verdict.is_none());
        session.waits(400);
        assert_eq!((session.size(), session.keys().as_str()), (LARGE, ""));
        session.redraws(recorded.large, LARGE);
        session.waits(400);
        assert_eq!(session.keys(), "\r");
    }
}

// A judge gets the name of the file and the end of the pane.
#[test]
fn a_judge_never_decides_on_a_change_that_is_longer_than_its_pane() {
    let drawn = |(rows, cols): (u16, u16)| -> &'static [u8] {
        let [full, dashed] = ["─", "╌"].map(|sign| sign.repeat(cols.into()));
        let above = [full, " Create file".into(), " notes.txt".into()];
        let change = (1..=60).map(|line| format!(" {line:>2} row {line} of a page"));
        let below = " Do you want to create notes.txt?
 ❯ 1. Yes
   2. No

 Tab to amend · Esc to cancel";
        let mut all: Vec<String> = above.into_iter().chain([dashed.clone()]).collect();
        all.extend(change.chain([dashed]));
        all.extend(below.lines().map(str::to_owned));
        let seen = &all[all.len().saturating_sub(rows.into())..];
        let top = usize::from(rows) - seen.len() + 1;
        let text = format!("\x1b[2J\x1b[{top};1H{}", seen.join("\r\n"));
        text.into_bytes().leak()
    };
    let recorded = Recorded {
        provider: ProviderKind::Claude,
        small: drawn(SMALL),
        large: drawn(LARGE),
        ends: ["row 1 of a page", "row 60 of a page"],
    };
    let mut session = Session::new(&recorded, ApprovalMode::Auto);
    session.waits(20);
    session.redraws(recorded.large, LARGE);
    session.redraws(recorded.small, SMALL);
    session.waits(1_000);
    assert!(session.judged.is_empty(), "{:?}", session.judged);
    let (_, text) = session.offered().expect("the person can answer it");
    assert!(has_all(&text, recorded.ends), "{text}");
}

// [queue.unsure]
#[test]
fn a_request_that_is_longer_than_any_screen_stays_with_the_person() {
    for recorded in &RECORDED {
        let mut session = Session::new(recorded, ApprovalMode::Auto);
        session.waits(20);
        // The larger terminal shows no more of it.
        session.redraws(&[&b"\x1b[2J"[..], recorded.small].concat(), LARGE);
        session.waits(200);
        session.redraws(recorded.small, SMALL);
        session.waits(3_000);
        assert_eq!(session.size(), SMALL, "one look is enough");
        assert_eq!(session.offered(), None);
        assert!(session.judged.is_empty() && session.keys().is_empty());
        assert!(session.approver.waiting_message().is_some());
    }
}

#[test]
fn a_look_ends_when_the_person_uses_the_terminal() {
    let [recorded, ..] = &RECORDED;
    let mut session = Session::new(recorded, ApprovalMode::Off);
    session.waits(20);
    assert_eq!(session.size(), LARGE);
    session.typing = true;
    session.waits(20);
    assert_eq!(session.size(), SMALL);
    session.draws(recorded.small);
    session.waits(3_000);
    assert_eq!(
        session.size(),
        SMALL,
        "their picture and their keys come first"
    );
    session.typing = false;
    session.waits(20);
    assert_eq!(session.size(), LARGE);
    // Their terminal gets another size meanwhile.
    session.pty.look_ends(session.at());
    session.pty.resize(PANE);
    session.redraws(recorded.small, SMALL);
    assert!(session.host.ends_with(recorded.small));
}

// Codex waits up to two seconds for the answer, and its pane would stand still for as long.
#[test]
fn a_question_to_the_terminal_does_not_wait_for_the_picture() {
    let [_, codex, _] = &RECORDED;
    let asks = codex.small.windows(4).position(|part| part == b"\x1b[6n");
    let (question, drawing) = codex.small.split_at(asks.unwrap() + 4);
    let (half, rest) = drawing.split_at(drawing.len() / 2);
    let mut session = Session::new(codex, ApprovalMode::Off);
    session.waits(20);
    session.redraws(codex.large, LARGE);
    session.host.clear();
    session.draws(question);
    session.waits(20);
    assert_eq!(session.host, question);
    // It can also ask in the middle of its drawing.
    session.draws(half);
    session.waits(20);
    assert_eq!(session.host, [question, half].concat());
    session.redraws(rest, SMALL);
    assert_eq!(session.host, codex.small);
    let (_, text) = session.offered().unwrap();
    assert!(has_all(&text, codex.ends), "{text}");
}

// The person clicks on their picture, and the client would look for the place in its own.
#[test]
fn a_click_during_a_look_goes_nowhere() {
    let click = "\x1b[<0;9;8M\x1b[<0;9;8m";
    for recorded in &RECORDED {
        let mut session = Session::new(recorded, ApprovalMode::Off);
        let on_its_way = session.router.input.observe(click.as_bytes());
        session.waits(40);
        assert_eq!(session.size(), SMALL, "the client would read it too late");
        session.router.forward_observed(on_its_way);
        assert_eq!(session.keys(), click);
        session.waits(20);
        assert_eq!(session.size(), LARGE);
        session.router.forward(click.as_bytes());
        session.redraws(recorded.large, LARGE);
        assert_eq!(session.size(), SMALL);
        session.router.forward(click.as_bytes());
        assert_eq!(session.keys(), click, "nothing came after the first");
        session.redraws(recorded.small, SMALL);
        session.router.forward(click.as_bytes());
        assert_eq!(session.keys(), format!("{click}{click}"));
    }
}

// The person moves the pointer over the pane on the way to Vapor's own screen.
#[test]
fn a_pointer_that_crosses_the_pane_takes_no_answer_away() {
    for recorded in &RECORDED {
        let mut session = Session::new(recorded, ApprovalMode::Off);
        session.waits(20);
        session.redraws(recorded.large, LARGE);
        session.redraws(recorded.small, SMALL);
        let offered = session.offered();
        assert!(offered.is_some());
        session.router.forward(b"\x1b[<35;10;5M");
        session.waits(3_000);
        assert_eq!(session.size(), SMALL, "one look is enough");
        assert_eq!(session.offered(), offered);
    }
}

// [queue.unsure]
/// The mouse crossed the pane in the second before a long request appeared. Nobody typed, so the
/// request takes the way of every other one: to the rules, to a judge, or to the person.
#[test]
fn a_mouse_that_had_just_moved_sends_no_long_request_to_the_person() {
    for recorded in &RECORDED {
        let [still, moved] = [false, true].map(|moved| {
            let mut session = Session::new(recorded, ApprovalMode::Auto);
            session.pointing = moved;
            session.waits(300);
            session.pointing = false;
            session.waits(20);
            session.redraws(recorded.large, LARGE);
            session.redraws(recorded.small, SMALL);
            session.waits(1_000);
            let asks = session.approver.waiting_message().is_some();
            (
                session.judged.len(),
                session.approver.answering(session.at()),
                asks,
            )
        });
        assert_eq!(
            moved, still,
            "{:?}: a judge, a key, the person",
            recorded.provider
        );
    }
}

/// A look starts once the mouse and the client rest. Until then the request waits, but not for
/// good.
#[test]
fn a_long_request_waits_two_seconds_for_its_look_to_start() {
    for (recorded, mouse) in RECORDED.iter().flat_map(|r| [(r, true), (r, false)]) {
        let mut session = Session::new(recorded, ApprovalMode::Auto);
        session.pointing = mouse;
        let mut heard = None;
        for _ in 0..150 {
            if !mouse {
                // Something in each pass, and the menu stays as it is.
                session.now += 20;
                session.draws(b"\x1b7\x1b8");
                session.now -= 20;
            }
            session.waits(20);
            if session.approver.waiting_message().is_some() {
                heard.get_or_insert(session.now);
            }
        }
        let which = (recorded.provider, if mouse { "mouse" } else { "client" });
        assert!(
            matches!(heard, Some(2_000..=2_100)),
            "{which:?}: they hear of it after {heard:?} ms"
        );
        assert_eq!(session.size(), SMALL, "{which:?}");
        // Afterwards they get the whole text.
        session.pointing = false;
        session.waits(20);
        session.redraws(recorded.large, LARGE);
        session.redraws(recorded.small, SMALL);
        let (_, text) = session.offered().expect("the person can answer it");
        assert!(has_all(&text, recorded.ends), "{which:?}: {text}");
    }
}

// A key can end the look before the client has read its size. It finds the one that it had.
#[test]
fn a_client_that_missed_the_look_draws_again() {
    let [recorded, ..] = &RECORDED;
    let mut session = Session::new(recorded, ApprovalMode::Off);
    session.waits(20);
    assert_eq!(session.size(), LARGE);
    session.typing = true;
    session.waits(20);
    assert_eq!(session.size(), SMALL);
    assert!(ScreenView::read(&session.pty).approval.is_none());
    session.waits(2_100);
    assert_eq!(
        session.size(),
        (SMALL.0 - 1, SMALL.1),
        "a size that is new to it"
    );
    assert!(session.pty.redraw_restore.take().is_some());
    session.pty.resize(PANE);
    session.draws(recorded.small);
    session.waits(40);
    assert!(ScreenView::read(&session.pty).approval.is_some());
}

#[test]
fn the_last_words_of_a_client_reach_the_terminal() {
    let [recorded, ..] = &RECORDED;
    for large in [true, false] {
        let mut session = Session::new(recorded, ApprovalMode::Off);
        session.waits(20);
        if !large {
            session.redraws(recorded.large, LARGE);
        }
        session.host.clear();
        session.draws(b"\x1b[?1049l\r\nResume this session with claude --resume\r\n");
        session.pty.look_over(&mut session.host);
        let shown = String::from_utf8(session.host).unwrap();
        assert!(shown.contains("Resume this session"), "{shown:?}");
    }
}

#[test]
fn every_long_request_gets_a_look_of_its_own() {
    let [recorded, ..] = &RECORDED;
    let mut session = Session::new(recorded, ApprovalMode::Off);
    for _ in 0..2 {
        session.waits(40);
        session.redraws(recorded.large, LARGE);
        session.redraws(recorded.small, SMALL);
        let (id, _) = session.offered().unwrap();
        session.waits(1_000);
        session.answers.give(Answer::new(id, true, session.now));
        session.waits(40);
        session.redraws(recorded.large, LARGE);
        assert_eq!(
            std::mem::take(&mut *session.written.0.lock().unwrap()),
            b"\r"
        );
        // The client goes on, and asks for something that ends in the same rows.
        session.waits(20);
        session.redraws(vapor_vt::samples::CLAUDE_WORKING.as_bytes(), SMALL);
        session.waits(1_000);
        session.draws(recorded.small);
    }
}

// [queue.changed] Expanding is separate from answering. The next key
// from the person or a missing redraw ends the temporary view.
#[test]
fn a_larger_question_does_not_leak_to_the_pane_or_send_a_key() {
    let mut s = Session::new(&RECORDED[1], ApprovalMode::Off);
    s.draws("\x1b[2J\x1b[H• Queued follow-up inputs\r\n\r\n  Pick a color".as_bytes());
    s.host.clear();
    // The search was typed less than a second before this request.
    // Only a later key should bring the original size back.
    s.typing = true;
    assert!(s.pty.expand_question(s.router.selection()));
    assert!(!s.pty.expand_question(s.router.selection()));
    assert!(s.pty.looks.question());
    assert!(!s.pty.screen.redrawn());
    s.draws("\x1b[2J\x1b[HColor?\r\n\r\n  › 1. Purple\r\n    2. Other\r\n\r\n  enter submit ⌃] skip ⇧→ main prompt".as_bytes());
    s.waits(300);
    assert!(s.pty.looks.question());
    assert!(!String::from_utf8_lossy(&s.host).contains("Purple"));
    assert!(s.keys().is_empty());
    s.router.forward(b"k");
    s.waits(20);
    assert!(!s.pty.looks.question());
    assert_eq!(s.size(), SMALL);
    s.draws(b"\x1b[2J\x1b[Hrestored");
    s.waits(60);
    assert!(String::from_utf8_lossy(&s.host).contains("restored"));
    assert!(!s.pty.looks.on());
    s.typing = false;
    assert!(s.pty.expand_question(s.router.selection()));
    s.waits(2100);
    assert!(!s.pty.looks.question());
    assert_eq!(s.size(), SMALL);
    assert_eq!(s.keys(), "k");
}

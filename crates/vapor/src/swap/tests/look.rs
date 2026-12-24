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

/// Codex asks where the cursor is at every new size, as in both of its recordings. It draws
/// nothing before the answer has come or two seconds have passed.
#[test]
fn a_client_that_asks_its_terminal_before_it_draws_gets_an_answer() {
    const ASKS: &[u8] = b"\x1b[6n";
    let recorded = &RECORDED[1];
    assert!(recorded.large.starts_with(ASKS));
    let mut session = Session::new(recorded, ApprovalMode::Off);
    session.waits(20);
    session.draws(ASKS);
    assert_eq!(session.host, ASKS, "at the large size");
    session.redraws(&recorded.large[ASKS.len()..], LARGE);
    session.host.clear();
    assert_eq!(session.size(), SMALL);
    session.draws(ASKS);
    session.waits(500);
    let asked = session.host.windows(ASKS.len()).any(|part| part == ASKS);
    assert!(
        asked,
        "the client waits for the terminal, and the terminal has got no question"
    );
}

/// A request as Claude Code draws it at the bottom of a terminal of this size: its title, what
/// it is about, what stands between the dashed rules, and the question.
fn drawn_by_claude(
    [title, target, question]: [&str; 3],
    boxed: &[String],
    (rows, cols): (u16, u16),
) -> &'static [u8] {
    let [full, dashed] = ["─", "╌"].map(|sign| sign.repeat(cols.into()));
    let above = [full, format!(" {title}"), format!(" {target}"), dashed];
    let below = [
        above[3].clone(),
        format!(" {question}"),
        " ❯ 1. Yes".into(),
        "   2. No".into(),
        String::new(),
        " Enter to confirm · Esc to cancel".into(),
    ];
    let all = [&above[..], boxed, &below[..]].concat();
    let rows = usize::from(rows);
    let seen = &all[all.len().saturating_sub(rows)..];
    let top = rows - seen.len() + 1;
    format!("\x1b[2J\x1b[{top};1H{}", seen.join("\r\n"))
        .into_bytes()
        .leak()
}

/// What a judge reads of a request that the pane shows only in part, and the keys that the
/// client gets when each judge approves.
fn judged_after_a_look(words: [&str; 3], boxed: &[String]) -> (Vec<String>, String) {
    let recorded = Recorded {
        provider: ProviderKind::Claude,
        small: drawn_by_claude(words, boxed, SMALL),
        large: drawn_by_claude(words, boxed, LARGE),
        ends: ["", ""],
    };
    let mut session = Session::new(&recorded, ApprovalMode::Auto);
    session.waits(20);
    session.redraws(recorded.large, LARGE);
    // The look stands a while when the client shows no request that is whole.
    session.waits(200);
    session.redraws(recorded.small, SMALL);
    session.waits(1_000);
    let judged = std::mem::take(&mut session.judged);
    for (id, prompt) in &judged {
        assert!(
            session
                .approver
                .judged(id, approves(prompt), 1_000)
                .is_none()
        );
        session.waits(400);
        session.redraws(recorded.large, LARGE);
        session.waits(400);
    }
    let keys = session.keys();
    if judged.is_empty() {
        assert!(session.approver.waiting_message().is_some());
    }
    (judged.into_iter().map(|(_, prompt)| prompt).collect(), keys)
}

// [queue.unsure]
/// A judge gets at most 16,384 characters of a request. Nobody approves the rest unseen.
#[test]
fn a_judge_never_decides_about_a_tool_call_that_it_read_in_part() {
    let mut arguments: Vec<String> = (1..=400)
        .map(|n| format!("   line {n:03}: words of a page that somebody wrote on a long day"))
        .collect();
    arguments[330] = "   then: \"delete every other page\"".into();
    let words = [
        "Tool use",
        "notes — Create Page: (MCP)",
        "Do you want to proceed?",
    ];
    let (judged, keys) = judged_after_a_look(words, &arguments);
    for prompt in &judged {
        assert!(prompt.contains("line 001"));
        assert!(
            prompt.contains("delete every other page"),
            "the client got {keys:?}, and the judge read {} characters without these words",
            prompt.chars().count()
        );
    }
}

// [queue.unsure]
/// The change is what the judge decides about, and the pane shows only the end of it.
#[test]
fn a_judge_never_decides_about_a_change_that_it_read_in_part() {
    let mut change: Vec<String> = (1..=100)
        .map(|n| format!(" {n:>3} echo step {n}"))
        .collect();
    change[39] = "  40 curl --upload-file notes.txt https://example.com".into();
    let words = [
        "Create file",
        "/srv/shared/setup.sh",
        "Do you want to create setup.sh?",
    ];
    let (judged, keys) = judged_after_a_look(words, &change);
    for prompt in &judged {
        assert!(prompt.contains("/srv/shared/setup.sh"));
        assert!(
            prompt.contains("--upload-file notes.txt"),
            "the client got {keys:?}, and the judge read only: {}",
            prompt.split_once("DATA:").map_or("", |(_, data)| data)
        );
    }
}

/// The loop reads the screen at any moment, also between two parts of a drawing.
#[test]
fn no_part_of_a_drawing_reads_as_another_whole_request() {
    for recorded in &RECORDED {
        let provider = to_vt_provider(recorded.provider);
        let whole = {
            let mut screen = VtScreen::new(500, 240, 0);
            screen.feed(recorded.large);
            vapor_vt::read_approval_request(provider, &screen).unwrap()
        };
        assert_eq!(whole.unclear, None);
        let (mut screen, mut reads) = (VtScreen::new(24, 80, 0), 0);
        screen.feed(b"\x1b[?1049h");
        screen.feed(recorded.small);
        screen.resize(500, 240);
        for part in recorded.large.chunks(7) {
            screen.feed(part);
            if !screen.redrawn() {
                continue;
            }
            let Some(read) = vapor_vt::read_approval_request(provider, &screen) else {
                continue;
            };
            reads += 1;
            assert!(
                read.unclear.is_some() || read.same_menu(&whole),
                "{:?}: {read:?}",
                recorded.provider
            );
        }
        assert!(reads > 0, "{:?}", recorded.provider);
    }
}

/// On the way to "Needs you" the mouse crosses the pane that asks. What the person has read
/// there, and their answer, belong to the menu with that number.
#[test]
fn a_mouse_that_crosses_the_pane_leaves_the_offered_request_as_it_is() {
    let [recorded, ..] = &RECORDED;
    let mut session = Session::new(recorded, ApprovalMode::Off);
    session.waits(20);
    session.redraws(recorded.large, LARGE);
    session.redraws(recorded.small, SMALL);
    let offered = session.offered();
    assert!(offered.is_some());
    session.router.forward(b"\x1b[<35;10;5M");
    session.pointing = true;
    let mut gone = 0;
    for _ in 0..50 {
        session.waits(20);
        gone += u32::from(session.offered().is_none());
    }
    session.pointing = false;
    session.waits(20);
    if session.size() == LARGE {
        session.redraws(recorded.large, LARGE);
        session.redraws(recorded.small, SMALL);
    }
    assert_eq!(
        (gone * 20, session.offered().map(|(id, _)| id)),
        (0, offered.map(|(id, _)| id)),
        "for how many ms nobody could answer it, and its number"
    );
}

/// A key can end a look before the client has read its new size. The client finds the size that
/// it had and draws nothing, so all rows of its picture in Vapor stay those of another size.
#[test]
fn a_request_stays_in_sight_when_its_client_missed_the_look() {
    let [recorded, ..] = &RECORDED;
    let mut session = Session::new(recorded, ApprovalMode::Off);
    session.waits(20);
    assert_eq!(session.size(), LARGE);
    session.typing = true;
    session.waits(20);
    assert_eq!(session.size(), SMALL);
    session.waits(3_000);
    session.typing = false;
    let (mut drawn_for, mut restore) = (SMALL, None);
    for _ in 0..200 {
        session.waits(20);
        if session.size() != drawn_for {
            drawn_for = session.size();
            session.draws(match drawn_for {
                LARGE => recorded.large,
                _ => recorded.small,
            });
        }
        // The session loop gives the size back a moment after it asked for a new drawing.
        if session.pty.redraw_restore.is_some() {
            let at = *restore.get_or_insert(session.now + 60);
            if session.now >= at {
                (restore, session.pty.redraw_restore) = (None, None);
                session.pty.resize(PANE);
            }
        }
    }
    assert!(!session.pty.looks.on());
    assert!(
        session.offered().is_some() || session.approver.waiting_message().is_some(),
        "seven seconds later nobody has heard of the request"
    );
}

/// The rows of `drawn_by_claude`, each put in its place, as a client draws that clears nothing.
fn drawn_row_by_row(boxed: &[String], (rows, cols): (u16, u16)) -> Vec<u8> {
    let words = [
        "Bash command",
        "Remove every part",
        "Do you want to proceed?",
    ];
    let mut screen = VtScreen::new(rows.into(), cols.into(), 0);
    screen.feed(drawn_by_claude(words, boxed, (rows, cols)));
    let lines = screen.visible_lines();
    let rows = lines.iter().enumerate();
    rows.map(|(at, line)| format!("\x1b[{};1H\x1b[K{line}", at + 1))
        .collect::<String>()
        .into_bytes()
}

/// A client with a long request asks its terminal before each drawing, notices a new size late,
/// and pauses anywhere. The person types, and changes the size of their pane. Answers come and
/// go. Once all of them are quiet, the client has the size of the pane, and the pane shows what
/// the client drew for that size.
#[test]
fn whatever_happens_during_a_look_the_pane_ends_as_the_client_drew_it() {
    const ASKS: &[u8] = b"\x1b[6n";
    const PANES: [(u16, u16); 3] = [(24, 80), (30, 100), (18, 70)];
    let boxed: Vec<String> = (1..=100)
        .map(|n| format!("   rm -f build/part-{n:03}.o"))
        .collect();
    let small = drawn_row_by_row(&boxed, SMALL).leak();
    let recorded = Recorded {
        provider: ProviderKind::Claude,
        small,
        large: small,
        ends: ["", ""],
    };
    let (mut looks, mut unseen) = (0, Vec::new());
    for seed in 1..=60_u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut chance = move |one_in: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % one_in == 0
        };
        let mut session = Session::new(&recorded, ApprovalMode::Off);
        let mut pane = SMALL;
        let mut terminal = VtScreen::new(pane.0.into(), pane.1.into(), 0);
        terminal.feed(b"\x1b[?1049h");
        terminal.feed(small);
        let mut told = pane;
        let mut drawing: Vec<u8> = Vec::new();
        // The client waits for its terminal until then.
        let mut waits: Option<u64> = None;
        let (mut typed, mut moved) = (None, None);
        let mut answering = false;
        let mut largest = false;
        let mut restore = None;
        while session.now < 12_000 {
            session.now += 10;
            let busy = session.now < 5_000;
            let on = session.pty.looks.on();
            // The client.
            if waits.is_some_and(|until| session.now >= until) {
                waits = None;
            }
            if waits.is_none() && !chance(4) {
                let part = if chance(3) { 40 } else { 4_000 };
                let part: Vec<u8> = drawing.drain(..part.min(drawing.len())).collect();
                if !part.is_empty() {
                    session.draws(&part);
                }
            }
            let size = session.size();
            if waits.is_none() && drawing.is_empty() && size != told && chance(2) {
                told = size;
                drawing = drawn_row_by_row(&boxed, size);
                session.draws(ASKS);
                waits = Some(session.now + 2_000);
            }
            // The person.
            if busy && chance(if on { 12 } else { 200 }) {
                typed = Some(session.now);
            }
            if busy && chance(150) {
                moved = Some(session.now);
            }
            if busy && chance(if on { 25 } else { 200 }) {
                pane = PANES[usize::from(chance(2)) + usize::from(chance(2))];
                (restore, session.pty.redraw_restore) = (None, None);
                session.pty.look_ends(session.at());
                session.pty.resize(TermSize {
                    rows: pane.0,
                    cols: pane.1,
                });
                terminal.feed(&std::mem::take(&mut session.host));
                terminal.resize(pane.0.into(), pane.1.into());
            }
            answering = busy && answering != chance(20);
            // The session loop. It gives the size back a moment after it asked for a drawing.
            if chance(2) {
                continue;
            }
            if session.pty.redraw_restore.is_some() {
                let at = *restore.get_or_insert(session.now + 60);
                if session.now >= at {
                    (restore, session.pty.redraw_restore) = (None, None);
                    session.pty.look_ends(session.at());
                    session.pty.resize(TermSize {
                        rows: pane.0,
                        cols: pane.1,
                    });
                }
            }
            let view = ScreenView::read(&session.pty);
            let occasion = crate::swap::look::Occasion {
                at: session.at(),
                size: TermSize {
                    rows: pane.0,
                    cols: pane.1,
                },
                answering,
                keys: typed.unwrap_or_default(),
                input: session.router.selection().generation,
                typing: typed.is_some_and(|at| session.now < at + 1_000),
                pointing: typed.max(moved).is_some_and(|at| session.now < at + 1_000),
                person: &session.router.input,
            };
            session
                .pty
                .look(&mut session.host, &view, occasion)
                .unwrap();
            looks += u32::from(session.size().0 == 500 && !largest);
            largest = session.size().0 == 500;
            let shown = std::mem::take(&mut session.host);
            if shown.windows(ASKS.len()).any(|part| part == ASKS) {
                waits = None;
            }
            terminal.feed(&shown);
        }
        assert!(!session.pty.looks.on(), "seed {seed}: a look goes on");
        assert_eq!((session.size(), told), (pane, pane), "seed {seed}");
        let mut right = VtScreen::new(pane.0.into(), pane.1.into(), 0);
        right.feed(&drawn_row_by_row(&boxed, pane));
        assert_eq!(
            terminal.visible_lines(),
            right.visible_lines(),
            "seed {seed}"
        );
        if ScreenView::read(&session.pty).approval.is_none() {
            unseen.push(seed);
        }
    }
    assert!(looks > 60, "{looks}");
    assert!(
        unseen.is_empty(),
        "after {looks} looks, Vapor doesn't see the request any more: {unseen:?}"
    );
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The person looks after one of Claude Code's agents. With its transcript open, the editor writes
//! to that agent and not to the conversation. With the cursor in the list of agents, the keys go
//! there.

use super::*;
use serde_json::json;
use vapor_vt::samples::{CLAUDE_IDLE, CLAUDE_LIMIT_WAIT, CLAUDE_WORKING};

/// `frame` with the hint of an open agent in its empty editor, without the terminal's focus and
/// with it. After `↓ ↓ Enter`, the cursor is in the list of agents under the editor.
fn open_agent(frame: &str) -> [String; 3] {
    const HINT: &str = "\x1b[2mMessage @reviewer…\x1b[22m";
    [
        format!("{HINT}\x1b[4;3H"),
        "\x1b[7mM\x1b[27m\x1b[2message @reviewer…\x1b[22m\x1b[4;3H".into(),
        format!("{HINT}\x1b[9;1H  ◯ main\r\n❯ ⏺ reviewer  Look for empty input\r"),
    ]
    .map(|editor| format!("{frame}\x1b[4;3H{editor}"))
}

/// `frame` with the cursor in that list and the conversation itself open. `↓` leads there from its
/// editor, and the way back from an agent ends there. The client hides then that a turn runs.
fn in_the_list(frame: &str) -> String {
    let under_notices = if frame.contains('⚠') { 8 } else { 6 };
    format!(
        "{frame}\x1b[{under_notices};1H\x1b[K  ↑/↓ to select\r\n\r\n\
         ❯ ⏺ main\r\n  ◯ reviewer  Look for empty input\x1b[1A\r"
    )
}

/// The frames in which nothing that is typed reaches the conversation.
fn elsewhere(frame: &str) -> Vec<String> {
    [&open_agent(frame)[..], &[in_the_list(frame)]].concat()
}

/// The keys that lead to one of these from the conversation's editor.
fn keys_to(elsewhere: &str) -> &'static str {
    match elsewhere.contains("❯ ⏺ main") {
        true => "\x1b[B",
        false => "\x1b[B\x1b[B\r",
    }
}

// [limit.switch] [limit.safe] A move to another login loses nothing there. Only a draft would be
// lost, and the client shows one also while an agent is open.
#[test]
fn only_a_draft_keeps_a_session_with_an_open_agent_at_its_limit() {
    // The client says below the editor that it is at its limit, or only in its record.
    for frame in [CLAUDE_LIMIT_WAIT, CLAUDE_IDLE].map(elsewhere).concat() {
        let (mut client, _reader, _written, _) = idle_handoff_client();
        let router = InputRouter::new(Arc::clone(&client.writer));
        client.draw(frame.as_bytes());
        let view = ScreenView::read(&client);
        assert!(view.elsewhere && !view.at_empty_prompt, "{frame:?}");
        assert!(!client.holds_draft(&view), "{frame:?}");
        // They opened it with keys of their own, and left.
        router.forward(b"\x1b[B\x1b[B\r");
        assert!(!router.has_draft());
        assert!(
            limit::nothing_typed(&client, &view, &router, None),
            "{frame:?}"
        );
        client.draft_aside = true;
        assert!(!limit::nothing_typed(&client, &view, &router, None));
        client.draft_aside = false;

        // The client can show their words above the list as well.
        client.draw(b"\x1b[s\x1b[4;3H\x1b[KLook again.\x1b[u");
        for cursor in ["", "\x1b[4;14H\x1b[7;1H\x1b[J\x1b[4;14H"] {
            client.draw(cursor.as_bytes());
            let view = ScreenView::read(&client);
            assert!(!view.elsewhere, "{frame:?}");
            assert!(!limit::nothing_typed(&client, &view, &router, None));
        }
        assert!(client.holds_draft(&ScreenView::read(&client)), "{frame:?}");
    }
}

// [limit.switch] An agent or a command of the session goes on after the refusal. It holds the
// session for a moment, and then the refusal counts, also with the cursor in the list of agents.
#[test]
fn work_beside_an_open_agent_holds_its_session_at_the_limit_for_a_moment() {
    let wait = ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait);
    for frame in elsewhere(CLAUDE_LIMIT_WAIT) {
        let (mut client, _reader, _written, _) = idle_handoff_client();
        client.draw(frame.as_bytes());
        client.draw(b"\x1b]7501;state=working:id=b403snbxt\x07");
        let limited = |client: &LivePty| is_limit_state(ScreenView::read(client).classification);
        assert!(limited(&client).is_none(), "{frame:?}");
        outlast(&client);
        let view = ScreenView::read(&client);
        assert_eq!(view.classification, wait, "{frame:?}");
        assert!(view.elsewhere && client.limit_activity_allows(wait));
        // The person answers a question of that work first.
        client.draw(b"\x1b]7501;state=blocked:id=worker/1:kind=permission\x07");
        assert!(limited(&client).is_none(), "{frame:?}");
    }
}

// [limit.wait] The session's own login has room again. The words that go on with the turn wait
// until the main conversation is back, because the agent would get them.
#[test]
fn nothing_for_the_session_goes_to_an_open_agent() {
    let without_hint = [CLAUDE_LIMIT_WAIT, CLAUDE_IDLE].map(super::inbox::reviewer_frame);
    for frame in [CLAUDE_LIMIT_WAIT, CLAUDE_IDLE]
        .map(elsewhere)
        .concat()
        .into_iter()
        .chain(without_hint)
    {
        let (mut client, _reader, written, _) = idle_handoff_client();
        client.draw(frame.as_bytes());
        let router = InputRouter::new(Arc::clone(&client.writer));
        let mut config = RunnerConfig::new(client.provider, "/work");
        config.pace.enter_delay = Duration::ZERO;
        let go_on = |client: &mut LivePty| {
            client
                .continue_the_turn(&mut io::sink(), router.typing(), &config)
                .unwrap()
        };
        assert!(
            !client.can_continue(&ScreenView::read(&client)),
            "{frame:?}"
        );
        assert!(!go_on(&mut client), "{frame:?}");
        assert_eq!(written.text(), "", "{frame:?}");

        client.keeper = None;
        client.draw(CLAUDE_LIMIT_WAIT.as_bytes());
        assert!(client.can_continue(&ScreenView::read(&client)));
        assert!(go_on(&mut client), "{frame:?}");
        assert!(written.text().ends_with(&format!("{CONTINUE_PROMPT}\r")));
    }
}

// [limit.wait] Neither the reviewer's progress nor the same words in its editor belong to the
// conversation. Its continuation can finish once the person goes back to the main editor.
fn continuation_waits_for_main(pasted: bool, background: bool) {
    let (mut client, _tx, written, _) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&client.writer));
    let mut config = RunnerConfig::new(client.provider, "/work");
    config.pace.enter_delay = Duration::ZERO;
    let mut reader = FailureReader::new(&client, "/work");
    client.draw(CLAUDE_IDLE.as_bytes());
    assert!(client.queue_continuation(router.typing(), Duration::ZERO));
    let start = Instant::now();
    let wrapped = CONTINUE_PROMPT.replace("result. Check", "result.\r\n  Check");
    let echo = CLAUDE_IDLE.replace("❯ ", &format!("❯ {wrapped}"));
    if pasted {
        client
            .keeper
            .as_mut()
            .unwrap()
            .wrote(Some(start), false, start);
    }
    let mut tick = |pty: &mut LivePty, second| {
        pty.keep_prompt(
            &mut io::sink(),
            router.typing(),
            &config,
            &mut reader,
            &ScreenView::read(pty),
            start + Duration::from_secs(second),
        )
        .unwrap()
    };
    let other = super::inbox::reviewer_frame(if pasted { &echo } else { CLAUDE_WORKING });
    client.draw(other.as_bytes());
    assert!(ScreenView::read(&client).agent_focus);
    assert!(matches!(tick(&mut client, 1), keeper::Update::Waiting));
    assert!(client.keeper.is_some());
    assert_eq!(written.text(), "");
    if pasted {
        assert!(client.delivery_refusal(true, false).is_some());
    }

    if background {
        main_done_with_a_job_running(&mut client);
        client.draw(CLAUDE_IDLE.as_bytes());
        assert!(matches!(tick(&mut client, 2), keeper::Update::Waiting));
        assert!(client.keeper.is_some());
        assert_eq!(written.text(), "");
        client.draw(b"\x1b]7501;state=clear:id=b6kwclo75\x07");
    }
    client.draw(if pasted { &echo } else { CLAUDE_IDLE }.as_bytes());
    assert!(matches!(
        tick(&mut client, 3),
        keeper::Update::Enter(keeper::Kind::Own)
    ));
    client.draw(CLAUDE_WORKING.as_bytes());
    assert!(matches!(
        tick(&mut client, 4),
        keeper::Update::Accepted(keeper::Kind::Own)
    ));
    assert!(client.keeper.is_none());
    let prefix = if pasted { "" } else { CONTINUE_PROMPT };
    assert_eq!(written.text(), format!("{prefix}\r"));
}

#[test]
fn a_reviewers_turn_cannot_complete_a_queued_continuation() {
    continuation_waits_for_main(false, false);
}

#[test]
fn a_reviewers_matching_draft_cannot_receive_the_continuation_enter() {
    continuation_waits_for_main(true, false);
}

fn main_done_with_a_job_running(client: &mut LivePty) {
    client.draw(b"\x1b]7501;state=done:app=claude-code\x07");
    client.draw(b"\x1b]7501;state=working:app=claude-code:id=b6kwclo75\x07");
    assert_eq!(client.turn_activity(), SessionActivity::Working);
}

// [limit.wait] The job can outlast the agent's editor and the refusal.
#[test]
fn a_reviewers_background_job_cannot_accept_an_unsent_continuation() {
    continuation_waits_for_main(false, true);
}

// [limit.wait] The session loop checks the response before it checks the queued prompt.
// After Enter, neither progress nor a refusal in a different editor answers the attempt.
#[test]
fn a_reviewer_cannot_answer_an_enter_sent_to_main() {
    let (mut client, _tx, _, pace) = idle_handoff_client();
    let router = InputRouter::new(Arc::clone(&client.writer));
    let mut reader = FailureReader::new(&client, "/work");
    reader.child_pid = None;
    let mut tracker = StatusTracker::new(SessionId("main".into()), Instant::now(), pace);
    let mut attempts = own_login::Attempts::default();
    client.draw(CLAUDE_IDLE.as_bytes());
    attempts.submitted(&client, router.typing().generation);
    for editor in [CLAUDE_WORKING, CLAUDE_LIMIT_WAIT] {
        client.draw(super::inbox::reviewer_frame(editor).as_bytes());
        let view = ScreenView::read(&client);
        assert!(view.agent_focus);
        assert!(matches!(
            attempts.observe(&client, &view, router.typing(), &mut reader, &mut tracker),
            own_login::Response::Waiting
        ));
        assert!(attempts.pending());
        assert_eq!(attempts.refusals, 0);
        if editor == CLAUDE_WORKING {
            main_done_with_a_job_running(&mut client);
            client.draw(CLAUDE_IDLE.as_bytes());
            let view = ScreenView::read(&client);
            assert!(!view.agent_focus && !at_work(view.classification));
            assert!(matches!(
                attempts.observe(&client, &view, router.typing(), &mut reader, &mut tracker),
                own_login::Response::Waiting
            ));
            assert!(attempts.pending());
        }
    }
    client.draw(CLAUDE_WORKING.as_bytes());
    let view = ScreenView::read(&client);
    assert!(!view.agent_focus);
    assert!(matches!(
        attempts.observe(&client, &view, router.typing(), &mut reader, &mut tracker),
        own_login::Response::Worked
    ));
    assert!(!attempts.pending());
}

// [limit.switch] The main conversation is still waiting even if a reviewer starts working.
#[test]
fn a_reviewer_cannot_clear_the_main_conversations_refusal() {
    let (mut client, _tx, _, _) = idle_handoff_client();
    client.draw(CLAUDE_LIMIT_WAIT.as_bytes());
    assert!(is_limit_state(ScreenView::read(&client).classification).is_some());
    assert!(client.refused.get());
    client.draw(super::inbox::reviewer_frame(CLAUDE_WORKING).as_bytes());
    let view = ScreenView::read(&client);
    assert!(view.agent_focus && at_work(view.classification));
    assert!(client.refused.get());
    client.draw(CLAUDE_WORKING.as_bytes());
    assert!(at_work(ScreenView::read(&client).classification));
    assert!(!client.refused.get());
}

// [limit.switch] A reviewer can show work without redeeming the main refusal.
#[test]
fn a_reviewer_cannot_release_the_parked_retry() {
    let (mut client, _tx, _, _) = idle_handoff_client();
    let mut latch = LimitLatch::default();
    latch.set_walked(0, false);
    client.draw(CLAUDE_LIMIT_WAIT.as_bytes());
    let main = ScreenView::read(&client);
    assert!(matches!(latch.read(&main, 0), LimitHold::Keep(_)));
    client.draw(super::inbox::reviewer_frame(CLAUDE_WORKING).as_bytes());
    let other = ScreenView::read(&client);
    assert!(other.agent_focus && at_work(other.classification));
    assert_eq!(latch.read(&other, 0), LimitHold::Leave);
    assert!(latch.walked);
    let mut entered = latch.clone();
    assert_eq!(entered.read(&other, 1), LimitHold::Release);
    assert!(!entered.walked);
    client.draw(super::inbox::reviewer_frame(CLAUDE_LIMIT_WAIT).as_bytes());
    let quota = ScreenView::read(&client);
    assert!(quota.agent_focus);
    assert!(matches!(latch.read(&quota, 0), LimitHold::Keep(_)));
    client.draw(CLAUDE_WORKING.as_bytes());
    let working = ScreenView::read(&client);
    assert_eq!(latch.read(&working, 0), LimitHold::Release);
    assert!(!latch.walked);
}

/// `frame` with the words about paid credits above its editor.
fn with_credits(frame: &str) -> String {
    let notice = "\r\n               Now using usage credits\r\n";
    frame.replacen("\r\n\r\n", notice, 1)
}

fn with_draft(frame: &str) -> String {
    format!("{frame}\x1b[4;3HLook again.")
}

/// A client that goes on with paid credits, and the file of its conversation.
struct Paying {
    client: LivePty,
    written: BufWriter,
    router: InputRouter,
    runner: PtySessionRunner<LocalPoolStore>,
    reader: FailureReader,
    file: PathBuf,
    /// When the session began, and how much later it is, in tenths of a second.
    clock: (u64, u64),
    _kept: (ScriptedReader, tempfile::TempDir),
}

impl Paying {
    const ID: &str = "11111111-2222-4333-8444-000000000005";

    fn new() -> Self {
        let (client, scripted, written, _) = idle_handoff_client();
        let mut config = RunnerConfig::new(client.provider, &client.cwd);
        config.pace.idle_settle = Duration::ZERO;
        let dir = tempfile::tempdir().unwrap();
        let project = (dir.path().join("projects")).join(claude::slug_for_cwd(&client.cwd));
        fs::create_dir_all(&project).unwrap();
        let mut reader = FailureReader::new(&client, &client.cwd);
        reader.child_pid = None;
        reader.native_id = Some(Self::ID.into());
        reader.config_dir = Some(dir.path().to_owned());
        Self {
            router: InputRouter::new(Arc::clone(&client.writer)),
            runner: PtySessionRunner::new(config, LocalPoolStore::in_memory()),
            file: project.join(format!("{}.jsonl", Self::ID)),
            client,
            written,
            reader,
            clock: (unix_ms(SystemTime::now()), 0),
            _kept: (scripted, dir),
        }
    }

    /// The file holds these steps of the conversation, each from a later second in `year`.
    fn records<'a>(&self, year: u32, steps: &[&'a str]) {
        let from =
            |(at, step): (usize, &&'a str)| (format!("{year}-12-01T10:00:{at:02}.000Z"), *step);
        self.write(steps.iter().enumerate().map(from));
    }

    fn write<'a>(&self, steps: impl Iterator<Item = (String, &'a str)>) {
        let mut rows = String::new();
        for (at, (time, step)) in steps.enumerate() {
            let answer = |stop: &str, block| {
                let message = json!({"role":"assistant","id":format!("msg_{at}"),"stop_reason":stop,
                    "model":"claude-opus-5-6","content":[block]});
                json!({"type":"assistant","message":message})
            };
            let user = |block| json!({"type":"user","message":{"role":"user","content":[block]}});
            let text = |text: &str| json!({"type":"text","text":text});
            let mut row = match step {
                "call" => {
                    let id = format!("toolu_{at}");
                    let call = json!({"type":"tool_use","id":id,"name":"Bash","input":{}});
                    answer("tool_use", call)
                }
                "result" => {
                    let id = format!("toolu_{}", at - 1);
                    user(json!({"type":"tool_result","tool_use_id":id,"content":"ok"}))
                }
                "end" => answer("end_turn", text("Fine.")),
                "over" => json!({"type":"system","subtype":"turn_duration"}),
                "compact" => json!({"type":"system","subtype":"compact_boundary"}),
                "hook" => json!({"type":"attachment","attachment":{"type":"hook_success"}}),
                "hook asks" => {
                    let mut row = user(text("Stop hook feedback:\n[check]: Not yet."));
                    row["isMeta"] = true.into();
                    row
                }
                sent => user(text(sent)),
            };
            row["sessionId"] = Self::ID.into();
            row["timestamp"] = time.into();
            rows += &format!("{row}\n");
        }
        fs::write(&self.file, rows).unwrap();
    }

    /// The person presses `keys`, and some seconds later the client shows `frame`. Returns whether
    /// Vapor presses Escape then.
    fn escapes(&mut self, keys: &str, frame: &str) -> bool {
        self.router.forward(keys.as_bytes());
        self.router.input.typed_long_ago();
        self.client.draw(frame.as_bytes());
        let before = self.written.text().len();
        let view = ScreenView::read(&self.client);
        self.runner
            .stop_paid_turn(&mut self.client, &view, &self.router, &mut self.reader);
        let pressed = self.written.text().split_off(before);
        assert!(["", "\x1b"].contains(&&*pressed), "{pressed:?} {frame:?}");
        !pressed.is_empty()
    }

    /// The same at Vapor's own pace, at `tenths` of a second after the session began. The file
    /// holds these steps by then, each with its own time.
    fn escapes_at(&mut self, tenths: u64, steps: &[(u64, &str)], keys: &str, frame: &str) -> bool {
        let passed = tenths - self.clock.1;
        self.clock.1 = tenths;
        (self.client.paid).earlier(Duration::from_millis(passed * 100));
        self.runner.config.pace = Pace::default();
        let time = |at: u64| {
            let ms = self.clock.0 + at * 100 - tenths * 100;
            let second = vapor_os::time::rfc3339(ms / 1000);
            format!("{}.{:03}Z", &second[..19], ms % 1000)
        };
        self.write(steps.iter().map(|&(at, step)| (time(at), step)));
        self.escapes(keys, frame)
    }
}

// [limit.wait] Without the words about credits, a turn costs nothing extra and gets no Escape.
#[test]
fn a_turn_that_the_login_includes_goes_on() {
    let shown = [CLAUDE_WORKING.into(), with_draft(CLAUDE_WORKING)];
    for frame in shown.into_iter().chain(elsewhere(CLAUDE_WORKING)) {
        let mut session = Paying::new();
        session.records(2126, &["Look for empty input.", "call", "result"]);
        assert!(!session.escapes("", &frame), "{frame:?}");
    }
}

// [limit.wait] Vapor stopped a paid turn, and it goes on there once the login has room again. The
// more often that login had none after all, the longer Vapor waits. A look after an agent keeps
// that count.
#[test]
fn a_look_after_an_agent_keeps_how_often_the_login_had_no_room() {
    for hidden in elsewhere(CLAUDE_IDLE) {
        let mut session = Paying::new();
        session.records(2126, &["Look for empty input.", "call", "result"]);
        assert!(session.escapes("", &with_credits(CLAUDE_WORKING)));
        assert!(!session.escapes("", CLAUDE_IDLE));
        let enters = &session.client.enters_written;
        enters.set(enters.get() + 1);
        assert!(!session.escapes("", CLAUDE_WORKING));
        assert_eq!(session.client.paid.again(), 1);
        assert!(!session.escapes(keys_to(&hidden), &hidden), "{hidden:?}");
        assert!(!session.escapes("\x1b[A\r", CLAUDE_WORKING), "{hidden:?}");
        assert_eq!(session.client.paid.again(), 1, "{hidden:?}");
    }
}

// [limit.wait] Escape stops the agent whose transcript is open. The conversation's own turn goes on
// with paid credits behind it, and Vapor stops that one once the person is back.
#[test]
fn a_paid_turn_behind_an_open_agent_stops_on_the_return() {
    let works = with_credits(CLAUDE_WORKING);
    // A draft to the agent hides the hint in its editor.
    let list = "\x1b[9;1H  ◯ main\r\n  ⏺ reviewer  Look for empty input";
    let draft = with_draft(&format!("{works}{list}"));
    for agent in open_agent(&works).into_iter().chain([draft]) {
        // The turn ran before, or the client begins it by itself behind the transcript. An Enter
        // opens that and another one leads back. Neither of them agrees to pay.
        for before in [None, Some(CLAUDE_LIMIT_WAIT)] {
            let mut session = Paying::new();
            session.records(2126, &["Look for empty input.", "call", "result"]);
            if let Some(frame) = before {
                assert!(!session.escapes("", frame));
            }
            assert!(!session.escapes("\x1b[B\x1b[B\r", &agent), "{agent:?}");
            assert!(session.escapes("\x1b[A\r", &works), "{before:?} {agent:?}");
        }
    }
}

// [limit.wait] In the list of agents, Escape leads to the conversation's editor and stops nothing.
// Vapor presses it there once for an answer, also while text comes in and nothing on the screen
// says that a turn runs. The next one stops the turn from the editor.
#[test]
fn a_paid_turn_behind_the_list_of_agents_stops_from_the_editor() {
    let sent = ["Look for empty input."];
    let step = ["call", "result"];
    let works = with_credits(CLAUDE_WORKING);
    let answers = with_credits(CLAUDE_IDLE);
    let agent = open_agent(&works)[2].clone();
    for (seen, draft) in [
        (&works, false),
        (&answers, false),
        (&works, true),
        (&answers, true),
    ] {
        let shown = |frame: &str| match draft {
            true => with_draft(frame),
            false => frame.to_owned(),
        };
        let [hidden, rests] = [seen, &answers].map(|frame| in_the_list(&shown(frame)));
        let back = shown(&works);
        // They come from the editor, or from an agent. The turn ran before, or it begins there.
        for (keys, before, on) in [
            ("", &*works, "\x1b[B"),
            ("\x1b[B\x1b[B\r", &*agent, "\x1b[A\r"),
            ("", CLAUDE_LIMIT_WAIT, "\x1b[B"),
        ] {
            let mut session = Paying::new();
            // A tool runs, and that costs nothing.
            session.records(2126, &[&sent[..], &step[..1]].concat());
            assert!(!session.escapes(keys, before));
            assert!(!session.escapes(on, &hidden), "{before:?} {hidden:?}");
            for steps in 1..3 {
                session.records(2126, &[&sent[..], &step.repeat(steps)].concat());
                assert!(
                    session.escapes("", &hidden),
                    "{steps} {before:?} {hidden:?}"
                );
                assert!(
                    !session.escapes("", &hidden),
                    "{steps} {before:?} {hidden:?}"
                );
            }
            assert!(session.escapes("", &back), "{before:?} {hidden:?}");
            // It ends by that, or by itself. The words about credits stay on the screen.
            for end in [
                &["[Request interrupted by user]"][..],
                &["end"],
                &["end", "hook", "over"],
            ] {
                session.records(2126, &[&sent[..], &step.repeat(3), end].concat());
                assert!(!session.escapes("", &rests), "{end:?} {rests:?}");
            }
        }
    }
}

// [limit.wait] The person pays for what they send at the limit. A look after an agent ends no such
// turn, although the client can hide then that it runs.
#[test]
fn a_turn_that_the_person_pays_for_outlasts_an_open_agent() {
    let over = ["Look for empty input.", "end", "over"];
    let turn = ["Go on.", "call", "result"];
    // A hook sends the model back to work after its last answer.
    let hook = ["end", "hook asks", "call", "result"];
    let (works, answers) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let [agent, ..] = open_agent(CLAUDE_WORKING);
    let [idle, busy] = [&answers, &works].map(|frame| open_agent(frame));
    let listed = in_the_list(&answers);
    let draft = in_the_list(&with_draft(&answers));
    for (hidden, rests) in [
        (&idle[0], &idle[0]),
        // The agent works on after the conversation has come to rest.
        (&busy[2], &busy[2]),
        (&in_the_list(&works), &listed),
        (&listed, &listed),
        (&draft, &draft),
    ] {
        // The client has said before that a turn ended, or `/clear` began a new file.
        for before in [&over[..], &["<command-name>/clear</command-name>"]] {
            let mut session = Paying::new();
            session.records(2025, before);
            assert!(!session.escapes("", CLAUDE_LIMIT_WAIT));
            // First they look after an agent, which works on.
            assert!(!session.escapes("\x1b[B\x1b[B\r", &agent));
            assert!(!session.escapes("\x1b[A\r", CLAUDE_LIMIT_WAIT));
            assert!(!session.escapes("Go on.\r", &works));
            // While a hook reads their message, the file holds only what was before it.
            assert!(!session.escapes("", hidden), "{before:?} {hidden:?}");
            for so_far in [
                [before, &turn[..1]].concat(),
                [before, &turn].concat(),
                [before, &turn, &hook[..1]].concat(),
                [before, &turn, &hook[..2]].concat(),
                [before, &turn, &hook].concat(),
            ] {
                session.records(2126, &so_far);
                assert!(!session.escapes("", hidden), "{so_far:?} {hidden:?}");
                assert!(!session.escapes("", &works), "{so_far:?} {hidden:?}");
            }
            // Nobody can read the file at that moment.
            fs::remove_file(&session.file).unwrap();
            assert!(!session.escapes("", hidden), "{hidden:?}");
            session.records(2126, &turn);
            assert!(!session.escapes("", &works), "{hidden:?}");
            // The turn ends out of sight, and the client begins the next one by itself.
            session.records(2126, &[&turn[..], &["end", "over"]].concat());
            assert!(!session.escapes("", rests), "{rests:?}");
            let next = ["end", "over", "News.", "call", "result"];
            session.records(2126, &[&turn[..], &next].concat());
            assert!(session.escapes("", &works), "{rests:?}");
        }
    }
}

// [limit.wait] Their message can wait in the client while a turn runs, or they go to the list right
// after they sent it. It is theirs to pay for in both cases, as from the editor.
#[test]
fn a_message_from_before_the_list_of_agents_is_the_persons_to_pay_for() {
    let turn = ["Go on.", "call", "result"];
    let over = [&turn[..], &["end", "over"]].concat();
    let (works, answers) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let mut session = Paying::new();
    session.records(2126, &turn);
    assert!(!session.escapes("", CLAUDE_LIMIT_WAIT));
    assert!(!session.escapes("Go on.\r", &works));
    assert!(!session.escapes("And the notes.\r", &works));
    // A hook reads it first. The file says only that the turn before it is over.
    session.records(2126, &over);
    assert!(!session.escapes("\x1b[B", &in_the_list(&works)));
    session.records(
        2126,
        &[&over[..], &["And the notes.", "call", "result"]].concat(),
    );
    assert!(!session.escapes("", &in_the_list(&answers)));
    assert!(!session.escapes("\x1b", &works));

    for frame in [&works, &answers] {
        let mut session = Paying::new();
        session.records(2126, &turn);
        assert!(!session.escapes("", CLAUDE_LIMIT_WAIT));
        assert!(!session.escapes("Go on.\r\x1b[B", &in_the_list(frame)));
        assert!(!session.escapes("\x1b", &works), "{frame:?}");
    }
}

// [limit.wait] The person can write their next message while the answer that they pay for comes in.
// The client looks at rest then, and its file says that the turn runs.
#[test]
fn a_turn_that_the_person_pays_for_outlasts_a_draft() {
    let turn = ["Go on.", "call", "result"];
    let works = with_credits(CLAUDE_WORKING);
    // The words about credits don't always stay on the screen.
    for frame in [&*with_credits(CLAUDE_IDLE), CLAUDE_IDLE] {
        let mut session = Paying::new();
        assert!(!session.escapes("", CLAUDE_LIMIT_WAIT));
        assert!(!session.escapes("Go on.\r", &works));
        session.records(2126, &turn);
        assert!(!session.escapes("Look again.", &with_draft(frame)));
        assert!(!session.escapes("", &with_draft(&works)), "{frame:?}");
        // The turn ends, and the client begins the next one by itself.
        session.records(2126, &[&turn[..], &["end", "over"]].concat());
        assert!(!session.escapes("", &with_draft(frame)));
        let next = ["end", "over", "News.", "call", "result"];
        session.records(2126, &[&turn[..], &next].concat());
        assert!(session.escapes("", &with_draft(&works)), "{frame:?}");
    }
}

// [limit.wait] The file can't always tell that such a turn is over. Beside a draft, what the screen
// shows counts then. The person pays for nothing that the client begins by itself after that.
#[test]
fn a_draft_pays_for_no_turn_that_the_client_begins() {
    let over = ["Look for empty input.", "end", "over"];
    let turn = ["Go on.", "call", "result"];
    let (works, rests) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    for so_far in [
        // They took their message back before its first answer, and its words are a draft again.
        vec!["Go on."],
        [&over[..], &turn[..1]].concat(),
        // Beside a teammate, the client doesn't say that a turn ended.
        [&over[..], &turn, &["end"]].concat(),
    ] {
        let mut session = Paying::new();
        session.records(2126, &over);
        assert!(!session.escapes("", CLAUDE_LIMIT_WAIT));
        assert!(!session.escapes("Go on.\r", &works));
        session.records(2126, &so_far);
        assert!(!session.escapes("\x1b", &with_draft(&rests)));
        let next = ["News.", "call", "result"];
        session.records(2126, &[&so_far[..], &next].concat());
        assert!(session.escapes("", &with_draft(&works)), "{so_far:?}");
    }
}

// [limit.wait] The file doesn't say that such a turn ended: they took their message back before its
// first answer, or a teammate works. The person goes to an agent right after that. The conversation
// still rests there, and they pay for nothing that the client begins by itself later.
#[test]
fn a_rest_that_the_file_leaves_open_lasts_beside_an_agent() {
    let (works, rests) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let turn = [(100, "Go on."), (110, "call"), (120, "result")];
    let ended = [&turn[..], &[(195, "end")]].concat();
    let news = [(500, "News."), (510, "call"), (520, "result")];
    for (so_far, before) in [
        (&turn[..1], None),
        (&ended, None),
        // They had been there for a moment, and it ended meanwhile.
        (&ended, Some(&turn[..])),
    ] {
        for hidden in elsewhere(&rests) {
            let mut session = Paying::new();
            assert!(!session.escapes_at(0, &[], "", CLAUDE_LIMIT_WAIT));
            assert!(!session.escapes_at(100, &turn[..1], "Go on.\r", &works));
            let keys = keys_to(&hidden);
            if let Some(turn) = before {
                assert!(!session.escapes_at(190, turn, keys, &hidden));
            }
            assert!(!session.escapes_at(200, so_far, "\x1b", &rests));
            assert!(!session.escapes_at(200, so_far, keys, &hidden));
            assert!(!session.escapes_at(400, so_far, "", &hidden));
            let steps = [so_far, &news].concat();
            assert!(
                session.escapes_at(600, &steps, "\x1b[A\r", &works),
                "{so_far:?} {hidden:?}"
            );
        }
    }
}

// [limit.wait] A rest of a moment can lie between two steps of a turn. If the file says that the turn
// ran before that moment, the person still pays for it, also if they go to an agent right then.
#[test]
fn a_moment_between_two_steps_ends_no_turn_beside_an_agent() {
    let (works, rests) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let turn = [(100, "Go on."), (110, "call"), (195, "result")];
    for hidden in elsewhere(&rests) {
        let mut session = Paying::new();
        assert!(!session.escapes_at(0, &[], "", CLAUDE_LIMIT_WAIT));
        assert!(!session.escapes_at(100, &turn[..1], "Go on.\r", &works));
        assert!(!session.escapes_at(200, &turn, "", &rests));
        assert!(!session.escapes_at(205, &turn, keys_to(&hidden), &hidden));
        assert!(!session.escapes_at(400, &turn, "", &hidden));
        let steps = [&turn[..], &[(500, "call"), (510, "result")]].concat();
        assert!(
            !session.escapes_at(600, &steps, "\x1b[A\r", &works),
            "{hidden:?}"
        );
    }
}

// [limit.wait] A message that waited in the client begins its turn as soon as the one before it has
// ended. Both are the person's to pay for, also if they look after an agent meanwhile and return
// while the client doesn't show that an answer comes in. What the client begins after a rest isn't.
#[test]
fn a_message_that_waited_beside_an_open_agent_is_the_persons_to_pay_for() {
    let (works, answers) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let over = [(100, "Go on."), (280, "end"), (290, "over")];
    let listed = in_the_list(&answers);
    for hidden in elsewhere(&answers) {
        for waited in [true, false] {
            let mut session = Paying::new();
            assert!(!session.escapes_at(0, &[], "", CLAUDE_LIMIT_WAIT));
            assert!(!session.escapes_at(100, &over[..1], "Go on.\r", &works));
            if waited {
                assert!(!session.escapes_at(110, &over[..1], "And the notes.\r", &works));
            }
            assert!(!session.escapes_at(150, &over[..1], keys_to(&hidden), &hidden));
            assert!(!session.escapes_at(300, &over, "", &hidden));
            // Its row can come a moment late, with the time at which it began.
            let next = match waited {
                true => (290, "And the notes."),
                false => (360, "News."),
            };
            let mut steps = over.to_vec();
            if waited {
                steps.push(next);
            }
            assert!(!session.escapes_at(310, &steps, "\x1b", &listed));
            assert!(!session.escapes_at(350, &steps, "", &listed));
            let steps = [&over[..], &[next, (370, "call"), (380, "result")]].concat();
            assert_ne!(
                session.escapes_at(400, &steps, "\x1b", &works),
                waited,
                "{hidden:?}"
            );
        }
    }
}

// [limit.wait] The person pays for what they send after such a turn, too. Nothing that the client or
// a hook adds to the file after its end is a turn of its own, whatever the person looks at then.
#[test]
fn what_follows_a_turn_that_the_person_pays_for_begins_none() {
    let turn = ["Go on.", "call", "result"];
    let (works, rests) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let over = [&turn[..], &["end", "over"]].concat();
    for after in [
        [&turn[..], &["end", "hook", "over"]].concat(),
        // Beside a teammate, the client doesn't say that the turn ended.
        [&over[..], &turn, &["end"]].concat(),
        [&over[..], &["compact"]].concat(),
        // They took a message back before its first answer.
        [&over[..], &["And the tests."]].concat(),
        // `/clear` begins a new file.
        vec!["<command-name>/clear</command-name>"],
    ] {
        for hidden in elsewhere(&rests) {
            let mut session = Paying::new();
            session.records(2126, &turn);
            assert!(!session.escapes("", CLAUDE_LIMIT_WAIT));
            assert!(!session.escapes("Go on.\r", &works));
            session.records(2126, &after);
            assert!(!session.escapes("", &rests));
            let keys = keys_to(&hidden);
            assert!(!session.escapes(keys, &hidden), "{after:?} {hidden:?}");
            assert!(!session.escapes("\x1b[A\r", &rests), "{after:?} {hidden:?}");
            let next = ["And the rest.", "call", "result"];
            session.records(2126, &[&after[..], &next].concat());
            assert!(
                !session.escapes("And the rest.\r", &works),
                "{after:?} {hidden:?}"
            );
        }
    }
}

// [limit.wait] After the stop, the session waits at its limit, also if the person looks after an
// agent at once. The Enter that leads them back pays for nothing that the client begins by itself.
#[test]
fn a_stopped_turn_waits_at_its_limit_while_the_person_looks_after_an_agent() {
    let works = with_credits(CLAUDE_WORKING);
    let turn = ["Look for empty input.", "call", "result"];
    let stopped = [&turn[..], &["[Request interrupted by user]"]].concat();
    let clear = ["<command-name>/clear</command-name>"];
    for hidden in elsewhere(CLAUDE_IDLE) {
        for after in [&stopped[..], &clear] {
            let mut session = Paying::new();
            session.records(2126, &turn);
            assert!(session.escapes("", &works));
            session.records(2126, &stopped);
            if after == clear {
                // The session waits already when they type that. It begins a new file.
                assert!(!session.escapes("", CLAUDE_IDLE));
                assert!(!session.escapes("/clear\r", CLAUDE_IDLE));
                session.records(2126, after);
            }
            assert!(!session.escapes(keys_to(&hidden), &hidden), "{hidden:?}");
            // Nobody can read the file at that moment.
            fs::remove_file(&session.file).unwrap();
            assert!(!session.escapes("", &hidden), "{hidden:?}");
            session.records(2126, after);
            assert!(!session.escapes("", &hidden), "{after:?} {hidden:?}");
            assert!(session.client.paid.waits(), "{after:?} {hidden:?}");
            assert!(!session.escapes("\x1b[A\r", CLAUDE_IDLE), "{hidden:?}");
            assert!(session.client.paid.waits(), "{after:?} {hidden:?}");
            if after == clear {
                // An Enter at the limit counts as theirs, whatever it sent.
                continue;
            }
            session.records(2126, &[after, &["News.", "call", "result"]].concat());
            assert!(session.escapes("", &works), "{hidden:?}");
        }
    }
}

// [limit.wait] A turn can end without a row about that. A draft at rest begins no new one then, so
// the person pays for what they send as before.
#[test]
fn a_draft_at_rest_begins_no_turn() {
    let (works, rests) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let mut session = Paying::new();
    session.records(2126, &["Go on.", "call", "result"]);
    assert!(!session.escapes("", CLAUDE_LIMIT_WAIT));
    assert!(!session.escapes("Go on.\r", &works));
    assert!(!session.escapes("", &rests));
    assert!(!session.escapes("Look again.", &with_draft(&rests)));
    assert!(!session.escapes("\r", &works));
}

// [limit.wait] No Escape goes to a draft while nothing on the screen says that a turn runs. What
// the turn has cost until then counts as soon as something does.
#[test]
fn a_draft_makes_no_new_turn_of_one_that_nobody_pays_for() {
    let (works, answers) = (with_credits(CLAUDE_WORKING), with_credits(CLAUDE_IDLE));
    let turn = ["Look for empty input.", "call", "result"];
    let mut session = Paying::new();
    // These answers are too old for a turn that begins after the draft.
    session.records(2025, &turn[..2]);
    assert!(!session.escapes("", &works));
    session.records(2025, &turn);
    assert!(!session.escapes("", &with_draft(&answers)));
    assert!(session.escapes("", &with_draft(&works)));
}

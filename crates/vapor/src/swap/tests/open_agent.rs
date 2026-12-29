// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The person has the transcript of one of Claude Code's agents open. The editor under it writes to
//! that agent and not to the conversation.

use super::*;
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

// [limit.switch] [limit.safe] A move to another login loses nothing there. Only a draft would be
// lost, and the client shows one also while an agent is open.
#[test]
fn only_a_draft_keeps_a_session_with_an_open_agent_at_its_limit() {
    // The client says below the editor that it is at its limit, or only in its record.
    for frame in [CLAUDE_LIMIT_WAIT, CLAUDE_IDLE].map(open_agent).concat() {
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
    for frame in open_agent(CLAUDE_LIMIT_WAIT) {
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
    for frame in [CLAUDE_LIMIT_WAIT, CLAUDE_IDLE].map(open_agent).concat() {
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

// [limit.wait] Escape stops the agent whose transcript is open. The conversation's own turn goes on
// with paid credits behind it, and Vapor stops that one once the person is back.
#[test]
fn a_paid_turn_behind_an_open_agent_stops_on_the_return() {
    let notice = "\r\n               Now using usage credits\r\n";
    let paid = CLAUDE_WORKING.replacen("\r\n\r\n", notice, 1);
    // A draft to the agent hides the hint in its editor.
    let list = "\x1b[9;1H  ◯ main\r\n  ⏺ reviewer  Look for empty input";
    let draft = format!("{paid}{list}\x1b[4;3HLook again.");
    for agent in open_agent(&paid).into_iter().chain([draft]) {
        // The turn ran before, or the client begins it by itself behind the transcript. An Enter
        // opens that and another one leads back. Neither of them agrees to pay.
        for before in [None, Some(CLAUDE_LIMIT_WAIT)] {
            let (mut client, _reader, written, _) = idle_handoff_client();
            let router = InputRouter::new(Arc::clone(&client.writer));
            let mut config = RunnerConfig::new(client.provider, &client.cwd);
            config.pace.idle_settle = Duration::ZERO;
            let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory());
            // An answer after the last tool of the turn, and from after every look.
            let id = "11111111-2222-4333-8444-000000000005";
            let dir = tempfile::tempdir().unwrap();
            let project = (dir.path().join("projects")).join(claude::slug_for_cwd(&client.cwd));
            fs::create_dir_all(&project).unwrap();
            let row = serde_json::json!({"type":"assistant","timestamp":"2126-12-01T10:00:00.000Z",
                "sessionId":id,"message":{"id":"msg_1","role":"assistant",
                "model":"claude-opus-5-6",
                "content":[{"type":"text","text":"The inputs are fine."}]}});
            fs::write(project.join(format!("{id}.jsonl")), format!("{row}\n")).unwrap();
            let mut reader = FailureReader::new(&client, &client.cwd);
            reader.child_pid = None;
            reader.native_id = Some(id.into());
            reader.config_dir = Some(dir.path().to_owned());
            let mut sent = String::new();
            for (keys, frame, escape) in (before.map(|frame| ("", frame, "")).into_iter())
                .chain([("\x1b[B\x1b[B\r", &*agent, ""), ("\x1b[A\r", &paid, "\x1b")])
            {
                router.forward(keys.as_bytes());
                router.input.typed_long_ago();
                client.draw(frame.as_bytes());
                let view = ScreenView::read(&client);
                runner.stop_paid_turn(&mut client, &view, &router, &mut reader);
                sent += keys;
                sent += escape;
                assert_eq!(written.text(), sent, "{before:?} {frame:?}");
            }
        }
    }
}

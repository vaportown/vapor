// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The person has the transcript of one of Claude Code's agents open. The editor under it writes to
//! that agent and not to the conversation.

use super::*;
use vapor_vt::samples::{CLAUDE_IDLE, CLAUDE_LIMIT_WAIT};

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

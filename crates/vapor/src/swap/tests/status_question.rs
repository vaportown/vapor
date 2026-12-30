// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code asks about status reports and for the terminal's attributes in one write. If the
//! answer to the second question comes first, the client never reports a status.

use super::*;

/// What Claude Code 2.1.358 asks once it has drawn its first screen.
const QUESTIONS: &[u8] = b"\x1b[>0q\x1b[?u\x1b]7501;?\x07\x1b[c";
const ATTRIBUTES: &str = "\x1b[?62;22c";

/// A terminal whose answer is with the client before the write returns.
struct FastTerminal(BufWriter);

impl Write for FastTerminal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.ends_with(b"\x1b[c") {
            self.0.write_all(ATTRIBUTES.as_bytes())?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// [queue.unsure] Only such a report tells Vapor that something waits behind an open panel.
#[test]
fn vapor_answers_before_the_terminal_can() {
    type Wait = fn(&mut LivePty, &mut FastTerminal);
    let waits: [(&str, Wait); 4] = [
        ("before a key", |pty, terminal| {
            assert_eq!(pty.drain_before_key(terminal, true), Ok(true));
        }),
        ("before a prompt", |pty, terminal| {
            let limit = Duration::from_secs(20);
            pty.pump(terminal, true, limit, LivePty::output_current)
                .unwrap();
        }),
        ("while another login starts", |pty, terminal| {
            let mut notice = renewal::SwitchNotice::new();
            let drained = pty.drain_during_walk(terminal, true, &mut notice);
            assert!(matches!(drained, Ok((WalkDrain::Quiet, false))));
        }),
        ("while Vapor looks for another login", |pty, terminal| {
            let router = InputRouter::new(Arc::clone(&pty.writer));
            let mut overlay = selection::WalkOverlay {
                notice: &mut renewal::SwitchNotice::new(),
                notice_msg: "",
                switching_msg: "",
                last_osc_status: &mut None,
                switching_osc_active: &mut false,
            };
            let input = router.input_generation();
            let found =
                pty.ask_during_walk(terminal, true, &router, input, &mut overlay, |reply| {
                    reply.send(42);
                });
            assert_eq!(found, Ok(Some(42)));
        }),
    ];
    for (when, wait) in waits {
        let (mut pty, reader, written, _) = idle_handoff_client();
        reader.send(PtyEvent::Output(QUESTIONS.to_vec())).unwrap();
        wait(&mut pty, &mut FastTerminal(written.clone()));
        let answers = format!("{CAPABILITY_REPLY}{ATTRIBUTES}");
        assert_eq!(written.text(), answers, "{when}");
    }
}

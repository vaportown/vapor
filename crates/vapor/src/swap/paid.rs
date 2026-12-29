// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code goes on with paid credits once a login has used up what it includes, and it asks
//! nobody. Vapor uses only what a login includes. It stops that turn, and the session moves or
//! waits as after a refusal. What the person sends after that is their own decision to pay.

use super::*;

/// The Enters that the client got: the person's, and Vapor's.
type Enters = (u64, u64);

/// Who began a turn. After news of a job, or with a message that waited, a client begins one
/// by itself.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum By {
    #[default]
    Client,
    Person,
    Vapor,
}

/// What a complete picture shows of the client.
#[derive(Clone, Copy)]
struct Look {
    works: bool,
    /// It rests at a limit, also at one that Vapor made of its stop.
    limited: bool,
    enters: Enters,
}

#[derive(Default)]
pub(super) struct Paid {
    /// Whether the client works, and since when.
    state: Option<(bool, Instant)>,
    /// Since when the transcript of an agent has hidden the conversation.
    away: Option<(Instant, u64)>,
    enters: Enters,
    /// Who pressed Enter last since the client came to rest.
    by: By,
    limited: bool,
    /// The person sent this turn, or one before it, at a limit. What it costs is their decision.
    agreed: bool,
    /// Only an answer from after this time shows whether the turn is paid for. The notice stays
    /// on the screen until then.
    since_ms: u64,
    /// Vapor stopped this turn.
    stopped: bool,
    waits: bool,
    /// How often in a row Vapor went on here, and it was paid for again.
    again: usize,
    /// When the record is read next.
    next: Option<Instant>,
}

impl Paid {
    /// Takes in one look. Returns whether a turn runs that nobody agreed to pay for.
    fn look(
        &mut self,
        look: Look,
        pays: impl Fn() -> bool,
        settle: Duration,
        now: Instant,
        now_ms: u64,
    ) -> bool {
        // What the conversation did behind a transcript counts from when that hid it. The Enters
        // from there, and the one that led back, sent it nothing.
        let (now, now_ms) = match self.away.take() {
            Some(hidden) => {
                self.enters.0 = look.enters.0;
                hidden
            }
            None => (now, now_ms),
        };
        if look.enters != self.enters {
            self.by = if look.enters.0 == self.enters.0 {
                By::Vapor
            } else {
                By::Person
            };
            self.enters = look.enters;
        }
        let (worked, since) = *self.state.get_or_insert((look.works, now));
        let lasts = now.duration_since(since) >= settle;
        if look.works != worked {
            self.state = Some((look.works, now));
            self.waits = false;
            if !look.works {
                (self.by, self.limited) = (By::Client, false);
            } else if lasts {
                // A shorter rest lies between two steps, or before a message that waited.
                self.agreed = self.by == By::Person && (self.limited || self.agreed && pays());
                self.again = if self.stopped && self.by == By::Vapor {
                    self.again + 1
                } else {
                    0
                };
                self.stopped = false;
                self.since_ms = now_ms;
            }
        } else if !look.works {
            self.waits = self.stopped && lasts;
            self.limited |= look.limited || self.waits;
        }
        look.works && !self.agreed
    }

    /// The transcript of an agent hides the conversation. The Enter that opened it was no message.
    fn hide(&mut self, now: Instant, now_ms: u64) {
        if self.away.is_none() {
            (self.away, self.by) = (Some((now, now_ms)), By::Client);
        }
    }

    /// Whether the client rests because Vapor stopped its paid turn. It is at its limit then.
    pub(super) fn waits(&self) -> bool {
        self.waits
    }

    /// The turn had come to its end by itself, so nothing waits.
    pub(super) fn forget_stop(&mut self) {
        (self.stopped, self.waits, self.limited) = (false, false, false);
    }

    /// How often in a row this login had no room after all when Vapor went on.
    pub(super) fn again(&self) -> usize {
        self.again
    }

    /// Reads an editor at Vapor's own stop as one at a limit.
    pub(super) fn at_limit(
        &self,
        state: ScreenClassification,
        screen: &VtScreen,
    ) -> ScreenClassification {
        let rests = self.waits
            && match state {
                ScreenClassification::ClaudeCode(ClaudeCodeState::EmptyInputBox) => true,
                ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown) => {
                    screen.claude_rests_on_credits() || screen.claude_writes_elsewhere()
                }
                _ => false,
            };
        if rests {
            ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait)
        } else {
            state
        }
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// Stops a turn of Claude Code that goes on with paid credits.
    pub(super) fn stop_paid_turn(
        &self,
        active: &mut LivePty,
        view: &ScreenView,
        router: &InputRouter,
        reader: &mut FailureReader,
    ) {
        if active.provider != ProviderKind::Claude
            || !active.screen.frame_complete()
            || !active.screen.drawn_since_resize()
        {
            return;
        }
        let screen = &active.screen;
        let (now, now_ms) = (Instant::now(), unix_ms(SystemTime::now()));
        // Escape stops the agent whose transcript is open. The turn can wait until the person is
        // back.
        if screen.claude_shows_agent() {
            active.paid.hide(now, now_ms);
            return;
        }
        let works = at_work(view.classification);
        let limited = is_limit_state(view.classification).is_some();
        // A question, or a picture that nobody can read, is neither work nor rest.
        if !(works
            || limited
            || view.at_empty_prompt
            || screen.claude_rests_on_credits()
            || shows_draft(vapor_vt::ProviderKind::ClaudeCode, screen))
        {
            return;
        }
        let pays = || {
            screen
                .claude_limit_notice()
                .is_some_and(vapor_vt::ClaudeLimitNotice::using_credits)
        };
        let look = Look {
            works,
            limited,
            enters: (router.pressed(), active.enters_written.get()),
        };
        let settle = self.config.pace.idle_settle;
        let nobody_agreed = active.paid.look(look, pays, settle, now, now_ms);
        if !nobody_agreed || active.paid.next.is_some_and(|next| now < next) || !pays() {
            return;
        }
        active.paid.next = Some(now + settle / 3);
        let input = router.input_generation();
        let quiet = Duration::from_millis(INBOX_PERSON_QUIET_MS);
        // Escape breaks off a tool that runs, such as a push, and a tool costs nothing. The
        // answer after it does. Fable can cost credits on every login: the person chose it.
        let paid_for = reader
            .resolve_path(active.last_change)
            .and_then(|path| read_turn_tail(ProviderKind::Claude, &path).ok())
            .and_then(|tail| tail.answer_without_tool())
            .is_some_and(|(at_ms, model)| {
                at_ms >= active.paid.since_ms
                    && u128::from(now_ms.saturating_sub(at_ms)) >= settle.as_millis()
                    && !model.contains("fable")
            });
        if paid_for
            && router.since_last_typed().is_none_or(|ago| ago >= quiet)
            && active
                .send_keys_if(b"\x1b", || router.input_current(input))
                .unwrap_or(false)
        {
            // The next Escape needs an answer from after this one.
            active.paid.stopped = true;
            active.paid.since_ms = now_ms;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTLE: Duration = Duration::from_secs(1);

    /// A client that says at each look that it pays.
    struct Client {
        paid: Paid,
        start: Instant,
        enters: Enters,
    }

    impl Client {
        /// It works, and Vapor stops it after a second. Two seconds later it waits.
        fn stopped() -> Self {
            let mut client = Self {
                paid: Paid::default(),
                start: Instant::now(),
                enters: (1, 0),
            };
            assert!(client.works(0));
            client.paid.stopped = true;
            client.rests(10, false);
            client.rests(15, false);
            assert!(!client.paid.waits());
            client.rests(20, false);
            assert!(client.paid.waits());
            client
        }

        fn look(&mut self, tenths: u64, works: bool, limited: bool) -> bool {
            let look = Look {
                works,
                limited,
                enters: self.enters,
            };
            let now = self.start + Duration::from_millis(tenths * 100);
            self.paid.look(look, || true, SETTLE, now, tenths)
        }

        /// Whether a turn runs at `tenths` of a second that nobody agreed to pay for.
        fn works(&mut self, tenths: u64) -> bool {
            self.look(tenths, true, false)
        }

        fn rests(&mut self, tenths: u64, limited: bool) {
            assert!(!self.look(tenths, false, limited));
        }

        /// The person opens an agent with Enter, and its transcript hides the conversation.
        fn opens_an_agent(&mut self, tenths: u64) {
            self.enters.0 += 1;
            let now = self.start + Duration::from_millis(tenths * 100);
            self.paid.hide(now, tenths);
        }
    }

    // [limit.wait]
    #[test]
    fn what_the_person_sends_after_the_stop_is_theirs_to_pay() {
        // They can send it before the next look at the screen.
        for seen in [true, false] {
            let mut client = Client::stopped();
            if seen {
                client.rests(30, true);
            }
            client.enters.0 += 1;
            assert!(!client.works(50));
            assert!(!client.paid.waits());
            // So is their next message. A turn that the client begins by itself is nobody's.
            client.rests(60, false);
            client.rests(80, false);
            client.enters.0 += 1;
            assert!(!client.works(90));
            client.rests(100, false);
            client.rests(120, false);
            assert!(client.works(130));
        }
    }

    #[test]
    fn a_message_from_before_the_stop_pays_for_nothing() {
        // It waited in the client, which sends it as soon as the turn has stopped.
        let mut client = Client::stopped();
        client.rests(30, true);
        assert!(client.works(50));
        client.enters.0 += 1;
        client.paid.stopped = true;
        client.rests(60, false);
        assert!(client.works(63));
        assert!(client.paid.stopped);
        // The person sees the notice for the first time after a turn that ended by itself.
        let mut client = Client::stopped();
        client.paid.forget_stop();
        client.rests(30, false);
        client.enters.0 += 1;
        assert!(client.works(50));
    }

    // [limit.wait]
    #[test]
    fn no_key_for_an_open_agent_decides_who_pays() {
        // The client begins a turn by itself, behind the transcript or once the person is back.
        for (seen, back) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut client = Client::stopped();
            client.rests(30, true);
            if seen {
                // The Enter came before the client drew the transcript.
                client.enters.0 += 1;
                client.rests(40, true);
                client.enters.0 -= 1;
            }
            client.opens_an_agent(41);
            assert!(client.paid.waits());
            client.enters.0 += 2;
            if back {
                client.rests(60, true);
                assert!(client.paid.waits());
            }
            assert!(client.works(80), "{seen} {back}");
            // The answers that it has got since then are paid for.
            assert_eq!(client.paid.since_ms, if back { 80 } else { 41 });
            // The person agreed to pay for a turn, and it runs on.
            client.paid.stopped = true;
            client.rests(90, false);
            client.rests(110, true);
            client.enters.0 += 1;
            assert!(!client.works(120));
            client.opens_an_agent(130);
            client.enters.0 += 2;
            assert!(!client.works(160));
        }
    }

    #[test]
    fn what_follows_the_return_from_an_agent_counts_at_once() {
        // The model refused the turn behind the transcript. The person is back and goes on.
        let mut client = Client::stopped();
        client.rests(30, true);
        assert!(client.works(50));
        client.opens_an_agent(60);
        client.rests(90, true);
        client.rests(91, true);
        client.enters.0 += 1;
        assert!(!client.works(95));
        // Vapor went on right before they opened the agent.
        let mut client = Client::stopped();
        client.enters.1 += 1;
        client.opens_an_agent(30);
        client.opens_an_agent(50);
        assert!(client.works(60));
        assert_eq!((client.paid.again(), client.paid.since_ms), (1, 30));
    }

    #[test]
    fn the_notice_from_before_a_reset_does_not_count() {
        let mut client = Client::stopped();
        assert_eq!(client.paid.again(), 0);
        for again in 1..=3 {
            let at = again * 100;
            client.rests(at, true);
            client.enters.1 += 1;
            assert!(client.works(at + 10));
            // Only an answer from after this time shows that the login has no room after all.
            assert_eq!(client.paid.since_ms, at + 10);
            client.paid.stopped = true;
            client.rests(at + 20, false);
            client.rests(at + 40, false);
            assert!(client.paid.waits());
            assert_eq!(client.paid.again() as u64, again);
        }
        client.rests(800, true);
        client.enters.0 += 1;
        assert!(!client.works(900));
        assert_eq!(client.paid.again(), 0);
    }

    #[test]
    fn only_an_empty_editor_after_the_stop_stands_at_a_limit() {
        let rule = "─".repeat(40);
        let editor = |above: &str, draft: &str| {
            let mut screen = VtScreen::new(12, 60, 0);
            let frame = format!(
                "⏺ Done.\r\n{above:>38}\r\n{rule}\r\n❯ {draft}\r\n{rule}\r\n  ? for shortcuts\x1b[4;3H"
            );
            screen.feed(frame.as_bytes());
            screen
        };
        let pays = "Now using usage credits";
        let agent = "\x1b[2mMessage @reviewer…\x1b[22m";
        let waiting = ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait);
        let stopped = Client::stopped().paid;
        for (screen, at_limit) in [
            (editor("", ""), true),
            (editor(pays, ""), true),
            (editor(pays, "Go on"), false),
            // The editor of an open agent is empty, too.
            (editor("", agent), true),
            (editor(pays, agent), true),
        ] {
            let state = classify(vapor_vt::ProviderKind::ClaudeCode, &screen);
            assert_ne!(state, waiting);
            assert_eq!(Paid::default().at_limit(state, &screen), state);
            assert_eq!(stopped.at_limit(state, &screen) == waiting, at_limit);
        }
    }
}

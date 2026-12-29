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

/// What a complete picture shows of the client. Its file says whether it works where the picture
/// doesn't.
#[derive(Clone, Copy)]
struct Look {
    works: bool,
    /// When the picture or the file said so.
    at_ms: u64,
    /// It rests at a limit, also at one that Vapor made of its stop.
    limited: bool,
    enters: Enters,
}

#[derive(Default)]
pub(super) struct Paid {
    /// Whether the client works, and since when. What its file said before that time is out of
    /// date.
    state: Option<(bool, Instant, u64)>,
    /// Since when the person has looked after an agent, in its transcript or in the list of agents.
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
    /// When the answer began for which Escape led back from the list of agents.
    led_back_ms: u64,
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
        // What the conversation did meanwhile counts from when the person went to an agent. The
        // Enters from there, and the one that led back, sent it nothing.
        let (now, now_ms) = match self.away.take() {
            Some(hidden) => {
                self.enters.0 = look.enters.0;
                hidden
            }
            None => (now, now_ms),
        };
        self.press(look.enters);
        let seen = (look.works, now, look.at_ms);
        let (worked, since, _) = *self.state.get_or_insert(seen);
        let lasts = now.duration_since(since) >= settle;
        if look.works != worked {
            self.state = Some(seen);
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

    fn press(&mut self, enters: Enters) {
        if enters != self.enters {
            self.by = if enters.0 == self.enters.0 {
                By::Vapor
            } else {
                By::Person
            };
            self.enters = enters;
        }
    }

    /// The person looks after an agent. The Enter that opened its transcript was no message. An
    /// arrow key leads to the list, so an Enter from before that was one.
    fn hide(&mut self, transcript: bool, enters: Enters, now: Instant, now_ms: u64) {
        if transcript {
            self.by = By::Client;
        } else if self.away.is_none() {
            self.press(enters);
        }
        self.away.get_or_insert((now, now_ms));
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

    /// As if all of it had happened so much earlier.
    #[cfg(test)]
    pub(super) fn earlier(&mut self, by: Duration) {
        let ms = u64::try_from(by.as_millis()).unwrap();
        self.state = (self.state).map(|(works, at, at_ms)| (works, at - by, at_ms - ms));
        self.away = self.away.map(|(at, at_ms)| (at - by, at_ms - ms));
        self.next = self.next.map(|at| at - by);
        self.since_ms = self.since_ms.saturating_sub(ms);
        self.led_back_ms = self.led_back_ms.saturating_sub(ms);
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
        let enters = (router.pressed(), active.enters_written.get());
        let agent = screen.claude_shows_agent();
        let away = agent || screen.claude_lists_agents();
        // An agent's transcript shows the work of that agent.
        let mut works = !agent && at_work(view.classification);
        let limited = is_limit_state(view.classification).is_some();
        let draft = !(works || away) && shows_draft(vapor_vt::ProviderKind::ClaudeCode, screen);
        // A question, or a picture that nobody can read, is neither work nor rest.
        if !(works
            || limited
            || draft
            || away
            || view.at_empty_prompt
            || screen.claude_rests_on_credits())
        {
            return;
        }
        if away {
            active.paid.hide(agent, enters, now, now_ms);
        }
        let pays = || {
            screen
                .claude_limit_notice()
                .is_some_and(vapor_vt::ClaudeLimitNotice::using_credits)
        };
        let settle = self.config.pace.idle_settle;
        let due = active.paid.next.is_none_or(|next| now >= next);
        let mut record = || {
            reader
                .resolve_path(active.last_change)
                .and_then(|path| read_turn_tail(ProviderKind::Claude, &path).ok())
        };
        // An agent's transcript hides the conversation. While the list of agents has the keys, or
        // beside a draft, the client doesn't show that an answer comes in. Its file says whether
        // the turn goes on.
        let state = active.paid.state;
        let worked = state.is_some_and(|(worked, ..)| worked);
        let mut at_ms = now_ms;
        let mut tail = None;
        if !works && (away || draft && worked) {
            if active.paid.agreed || active.paid.stopped || pays() {
                if !due {
                    return;
                }
                active.paid.next = Some(now + settle / 3);
                tail = record();
                let told = tail.as_ref().and_then(|tail| tail.turn_runs());
                let (runs, told_ms) = told.unwrap_or((None, u64::MAX));
                let old = state.is_some_and(|(.., since_ms)| told_ms < since_ms);
                match runs {
                    Some(runs) if !old || runs == worked => {
                        (works, at_ms) = (runs, told_ms);
                        if away && !runs {
                            // A message that waited can follow at once.
                            active.paid.away = Some((now, now_ms));
                        }
                    }
                    // Words that the person took back stand in the editor like a draft.
                    _ if draft => {}
                    // Nothing has come since the conversation came to rest, so it still rests.
                    None if old && !worked => {}
                    _ => return,
                }
            } else if away {
                return;
            }
        }
        let look = Look {
            works,
            at_ms,
            limited,
            enters,
        };
        let nobody_agreed = active.paid.look(look, pays, settle, now, now_ms);
        if away {
            // An Enter that leads back before the next look is no message either.
            active.paid.away = Some((now, now_ms));
        }
        // Escape stops the agent whose transcript is open, so the turn waits until the person is
        // back. Beside a draft, it waits until the client shows that it runs.
        if !nobody_agreed || agent || draft || !due || !pays() {
            return;
        }
        active.paid.next = Some(now + settle / 3);
        let input = router.input_generation();
        let quiet = Duration::from_millis(INBOX_PERSON_QUIET_MS);
        // Escape breaks off a tool that runs, such as a push, and a tool costs nothing. The
        // answer after it does. Fable can cost credits on every login: the person chose it.
        let answer = (tail.or_else(record))
            .and_then(|tail| tail.answer_without_tool())
            .filter(|(at_ms, model)| {
                *at_ms >= active.paid.since_ms
                    && (!away || *at_ms > active.paid.led_back_ms)
                    && u128::from(now_ms.saturating_sub(*at_ms)) >= settle.as_millis()
                    && !model.contains("fable")
            });
        let Some((at_ms, _)) = answer else {
            return;
        };
        if router.since_last_typed().is_some_and(|ago| ago < quiet)
            || !active
                .send_keys_if(b"\x1b", || router.input_current(input))
                .unwrap_or(false)
        {
            return;
        }
        if away {
            // From the list of agents, Escape only leads to the editor. The next one stops the turn
            // there. If the person goes back to the list instead, it can wait for the next answer.
            active.paid.led_back_ms = at_ms;
        } else {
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
                at_ms: tenths,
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
            self.looks_away(tenths, true);
        }

        fn looks_away(&mut self, tenths: u64, transcript: bool) {
            let now = self.start + Duration::from_millis(tenths * 100);
            self.paid.hide(transcript, self.enters, now, tenths);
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

    // [limit.wait]
    #[test]
    fn a_message_from_right_before_the_list_of_agents_is_the_persons() {
        // The arrow key follows before the client shows that it works on the message.
        for opened in [false, true] {
            let mut client = Client::stopped();
            client.rests(30, true);
            client.enters.0 += 1;
            client.looks_away(31, false);
            if opened {
                // Then nobody can tell which Enter opened the agent.
                client.opens_an_agent(33);
            } else {
                // Enter on `main` leads back, and the keys stay in the list.
                client.enters.0 += 1;
                client.looks_away(33, false);
            }
            assert_eq!(client.works(40), opened);
        }
        // An Enter from the list sends nothing.
        let mut client = Client::stopped();
        client.rests(30, true);
        client.looks_away(31, false);
        client.enters.0 += 1;
        client.looks_away(33, false);
        assert!(client.works(40));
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
        // The list of agents has the keys.
        let listed = |mut screen: VtScreen| {
            let list = "↑/↓ to select  \r\n\r\n❯ ⏺ main\r\n  ◯ reviewer  Look for empty input";
            screen.feed(format!("\x1b[6;3H{list}\x1b[1A\r").as_bytes());
            screen
        };
        let waiting = ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait);
        let stopped = Client::stopped().paid;
        for (screen, at_limit) in [
            (editor("", ""), true),
            (editor(pays, ""), true),
            (editor(pays, "Go on"), false),
            // The editor of an open agent is empty, too.
            (editor("", agent), true),
            (editor(pays, agent), true),
            (listed(editor("", "")), true),
            (listed(editor(pays, "")), true),
            (listed(editor(pays, "Go on")), false),
            (listed(editor("", "Go on")), false),
        ] {
            let state = classify(vapor_vt::ProviderKind::ClaudeCode, &screen);
            assert_ne!(state, waiting);
            assert_eq!(Paid::default().at_limit(state, &screen), state);
            assert_eq!(stopped.at_limit(state, &screen) == waiting, at_limit);
        }
    }
}

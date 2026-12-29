// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The permission menus that sessions show now, and the person's answers on their way back.
//!
//! They stay in memory, because a command can hold a secret. A menu from a wrapper that is
//! gone, or an answer that no wrapper took in time, is worth nothing. The wrapper checks its
//! own screen before it presses, so a mistake here ends in an answer that isn't pressed.

use super::{PollReady, touch};
use crate::events_v2::HostRule;
use crate::http::Peer;
use crate::state::DaemonState;
use crate::tokens::Writer;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, timeout_at};
use vapor_notify::menu::{Answer, MAX_TEXT, Menu, Reply, Report};
use vapor_proto::TaskState;
use vapor_proto::session_approval::valid_instance;
use vapor_store::locks::{Mutex, MutexGuard};

/// JSON writes a quote or a line break as two bytes.
pub(crate) const MAX_BODY: usize = 2 * MAX_TEXT + 4096;
/// How long a report waits for the person. A wrapper waits longer than this for its reply.
const HOLD: Duration = Duration::from_secs(20);
/// How long an answer waits for a wrapper that is reconnecting.
const COLLECT: Duration = Duration::from_secs(2);
/// Allow a second for confirmation after the last permitted key.
const PRESS: Duration = Duration::from_millis(Answer::LIFETIME_MS + 1_000);
/// A client that goes on needs a moment until its session says so.
pub(super) const SETTLE: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub(crate) struct Menus {
    /// By session record.
    sessions: Mutex<HashMap<String, Wrapper>>,
    /// Counts what a waiting report has to look at: a newer report, or an answer.
    moves: watch::Sender<u64>,
}

/// [queue.unsure] Check the deadline even if the task that owns the
/// connection has not yet run its timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PollId {
    number: u64,
    until: Instant,
}

impl PollId {
    fn live(self) -> bool {
        Instant::now() < self.until
    }
}

/// What the wrapper of one session said last.
#[derive(Debug)]
struct Wrapper {
    pid: u32,
    /// Its own count names a menu, so the count means nothing without it.
    instance: String,
    /// A wrapper can outlive the daemon. Only screens from this registration may answer.
    registration: Option<u128>,
    menu: Option<Menu>,
    /// [queue.changed] Keep the last displayed number until the session leaves
    /// this prompt. The command and buttons belong only to the live connection.
    displayed: Option<u64>,
    /// Its newest report, which is the only one that waits.
    report: PollId,
    ready: PollReady,
    asked: Option<Asked>,
    /// A lost confirmation must never make the same menu answerable again.
    last_sent: Option<u64>,
    pressed: Option<Instant>,
}

impl Wrapper {
    fn unanswered(&self) -> Option<&Menu> {
        self.menu
            .as_ref()
            .filter(|menu| self.last_sent.is_none_or(|id| id < menu.id))
    }

    fn offer(&self) -> Option<(&Menu, String)> {
        if !self.ready.is_open() || !self.report.live() {
            return None;
        }
        let menu = self.unanswered()?;
        Some((menu, self.seen(menu.id)?))
    }

    fn seen(&self, id: u64) -> Option<String> {
        Some(format!("permission-{:032x}-{id}", self.registration?))
    }

    fn settles(&self) -> bool {
        self.pressed.is_some_and(|at| at.elapsed() < SETTLE)
    }
}

#[derive(Debug)]
struct Asked {
    answer: Answer,
    at: Instant,
    /// [queue.changed] The old client may confirm a choice after its prompt ended.
    retired: bool,
    /// Taken when the daemon hands the answer to the wrapper.
    dispatch: Option<oneshot::Sender<()>>,
    done: oneshot::Sender<bool>,
}

/// What came of an answer.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    NotPressed,
    Pressed,
    /// The daemon sent the answer, but the wrapper never confirmed the result.
    Unknown,
}

/// What the person sees of a session's menu.
#[derive(Debug, PartialEq)]
pub(super) enum Shown {
    Menu {
        menu: Menu,
        seen: String,
    },
    /// Only the identity survives between calls for this prompt.
    Suspended(String),
    /// Vapor pressed the answer, and the session has yet to say that it goes on.
    Pressed,
    /// The client shows none that Vapor can read, or its wrapper is from an earlier release.
    Nothing,
}

impl Menus {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Wrapper>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn moved(&self) -> u64 {
        self.moves.send_modify(|n| *n += 1);
        *self.moves.borrow()
    }

    /// `pid` is the process that runs the session now.
    pub(super) fn shown(&self, session: &str, pid: Option<u32>) -> Shown {
        let mut sessions = self.lock();
        let Some(wrapper) = sessions.get_mut(session).filter(|w| pid == Some(w.pid)) else {
            return Shown::Nothing;
        };
        if let Some((menu, seen)) = wrapper.offer() {
            let menu = menu.clone();
            wrapper.displayed = Some(menu.id);
            Shown::Menu { menu, seen }
        } else if wrapper.settles() {
            Shown::Pressed
        } else if let Some(seen) = wrapper.displayed.and_then(|id| wrapper.seen(id)) {
            Shown::Suspended(seen)
        } else {
            Shown::Nothing
        }
    }

    #[cfg(test)]
    fn take(&self, session: &str, pid: u32, report: Report) -> (PollId, bool) {
        let ready = PollReady::default();
        let taken = self.take_with(session, pid, report, ready.clone(), |_| Ok(()));
        ready.open();
        taken
    }

    /// Takes in a report. Returns its poll and whether the person's screen changes.
    fn take_with(
        &self,
        session: &str,
        pid: u32,
        report: Report,
        ready: PollReady,
        save: impl FnOnce(bool) -> Result<(), String>,
    ) -> (PollId, bool) {
        let mut sessions = self.lock();
        let poll = PollId {
            number: self.moved(),
            until: Instant::now() + HOLD,
        };
        let mut known = sessions
            .remove(session)
            .filter(|w| w.pid == pid && w.instance == report.instance)
            .unwrap_or_else(|| Wrapper {
                pid,
                instance: report.instance,
                registration: registration(),
                menu: None,
                displayed: None,
                report: poll,
                ready: ready.clone(),
                asked: None,
                last_sent: None,
                pressed: None,
            });
        let mut changed =
            known.menu != report.menu || (known.menu.is_some() && !known.report.live());
        // A confirmation before dispatch cancels the waiting answer. It cannot prove
        // that the wrapper pressed the choice this person made.
        let mut confirmed = None;
        if let Some(took) = report.took
            && let Some(asked) = known.asked.take_if(|asked| asked.answer.id == took.id)
            && known.last_sent == Some(took.id)
        {
            if took.pressed && !asked.retired {
                known.pressed = Some(Instant::now());
                known.displayed = None;
                changed = true;
            }
            confirmed = Some((asked, took.pressed));
        }
        // The wrapper says what came of an answer before it shows another menu. One that is
        // still open then never reached it, and must not keep the next answer out.
        if let Some(menu) = &report.menu
            && let Some(lost) = known.asked.take_if(|asked| asked.answer.id < menu.id)
        {
            let _ = lost.done.send(false);
        }
        known.menu = report.menu;
        known.report = poll;
        known.ready = ready;
        sessions.retain(|_, w| {
            w.menu.is_some() || w.displayed.is_some() || w.asked.is_some() || w.settles()
        });
        sessions.insert(session.to_owned(), known);
        drop(sessions);
        // Try to record the choice once, even if the screen disconnected.
        // A failed write cannot undo a key the wrapper already pressed.
        if let Some((asked, pressed)) = confirmed {
            if pressed && let Err(why) = save(asked.answer.allow) {
                eprintln!("vapord: couldn't record the permission decision: {why}");
            }
            let _ = asked.done.send(pressed);
        }
        (poll, changed)
    }

    /// What to say to this poll, or `None` while it has nothing to hear.
    fn reply(&self, session: &str, poll: PollId) -> Option<Reply> {
        let mut sessions = self.lock();
        let Some(wrapper) = sessions
            .get_mut(session)
            .filter(|w| w.report == poll && w.ready.is_open() && poll.live() && w.menu.is_some())
        else {
            return Some(Reply::default());
        };
        let id = wrapper.unanswered()?.id;
        let asked = wrapper
            .asked
            .as_mut()
            .filter(|asked| asked.answer.id == id && asked.at.elapsed() < COLLECT)?;
        asked.dispatch.take()?.send(()).ok()?;
        wrapper.last_sent = Some(id);
        Some(Reply {
            answer: Some(asked.answer),
        })
    }

    /// Passes an answer on to the wrapper. It presses nothing when the menu isn't the one that
    /// the person saw, or has an answer already.
    pub(super) async fn press(&self, session: &str, seen: &str, allow: bool) -> Delivery {
        let (mut dispatched, done) = {
            let mut sessions = self.lock();
            let Some(known) = sessions.get_mut(session) else {
                return Delivery::NotPressed;
            };
            let Some((menu, current)) = known.offer() else {
                return Delivery::NotPressed;
            };
            if current != seen || known.asked.as_ref().is_some_and(|a| a.at.elapsed() < PRESS) {
                return Delivery::NotPressed;
            }
            let Some(issued) = vapor_os::terminal::continuous_millis() else {
                return Delivery::NotPressed;
            };
            let (dispatch, dispatched) = oneshot::channel();
            let (done, hears) = oneshot::channel();
            known.asked = Some(Asked {
                answer: Answer::new(menu.id, allow, issued),
                at: Instant::now(),
                retired: false,
                dispatch: Some(dispatch),
                done,
            });
            (dispatched, hears)
        };
        self.moved();
        let until = Instant::now() + PRESS;
        match timeout_at(until, done).await {
            Ok(Ok(true)) => Delivery::Pressed,
            Ok(Ok(false)) => Delivery::NotPressed,
            _ => {
                // Close before checking so a racing reply either counts as sent or fails.
                dispatched.close();
                if dispatched.try_recv().is_ok() {
                    // Losing the wrapper can drop the confirmation sender
                    // while the answer is still in flight.
                    tokio::time::sleep_until(until).await;
                    Delivery::Unknown
                } else {
                    Delivery::NotPressed
                }
            }
        }
    }

    /// Close the poll, but allow a receipt for an answer already sent.
    pub(super) fn retire(&self, session: &str) {
        let mut sessions = self.lock();
        if let Some(wrapper) = sessions.get_mut(session) {
            if let Some(asked) = wrapper.asked.as_mut().filter(|a| a.dispatch.is_none()) {
                asked.retired = true;
                wrapper.menu = None;
                wrapper.displayed = None;
                wrapper.pressed = None;
            } else {
                sessions.remove(session);
            }
            self.moved();
        }
    }

    pub(super) fn forget(&self, session: &str) {
        if self.lock().remove(session).is_some() {
            self.moved();
        }
    }
}

pub(super) fn registration() -> Option<u128> {
    let mut bytes = [0; 16];
    vapor_os::secrets::fill_random(&mut bytes).ok()?;
    Some(u128::from_le_bytes(bytes))
}

/// [queue.changed] A closed connection can withdraw only its own offer.
/// A choice the wrapper took can get its receipt after the poll ends.
struct Poll {
    state: DaemonState,
    session: String,
    id: PollId,
}

impl Drop for Poll {
    fn drop(&mut self) {
        let mut sessions = self.state.notifications().menus.lock();
        if let Some(wrapper) = sessions.get_mut(&self.session)
            && wrapper.report == self.id
        {
            let changed = wrapper.unanswered().is_some();
            wrapper.menu = None;
            drop(sessions);
            if changed {
                touch(&self.state);
            }
        }
    }
}

/// `POST /v2/permission-menu/timed`: a wrapper says which menu its client shows, and waits for the
/// answer. A wrapper takes 404 for an earlier daemon without this route, so nothing here
/// answers with it.
pub(crate) async fn report(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    body: Bytes,
) -> Result<Json<Reply>, StatusCode> {
    let report: Report = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let here = matches!(rule, HostRule::Loopback(_) | HostRule::Socket);
    let own = matches!(&writer, Writer::Wrapper { session } if *session == report.session_id);
    if !here || !own || !valid_instance(&report.instance) {
        return Err(StatusCode::FORBIDDEN);
    }
    let long = |menu: &Menu| menu.text.len() + menu.detail.as_ref().map_or(0, String::len);
    if report.menu.as_ref().map_or(0, long) > MAX_TEXT {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let (reader, peer) = (state.clone(), peer.map(|p| p.0.0));
    let id = report.session_id.clone();
    let ready = PollReady::default();
    let pending = ready.clone();
    let has_menu = report.menu.is_some();
    let poll = crate::blocking::run(move || {
        let _report = reader.report_lock();
        let (session, pid) = wrapper(&reader, &id, peer)?;
        let save = |allow| {
            if let Some(task) = reader.get_task(&session)
                && vapor_proto::missions::mission_of(&task).is_some()
            {
                reader
                    .vapor_store()
                    .map_err(|e| e.to_string())?
                    .mission_permission(&session, allow, DaemonState::now_secs())?;
                reader.mission_wake().notify_one();
            }
            Ok(())
        };
        let (id, changed) = reader
            .notifications()
            .menus
            .take_with(&session, pid, report, pending, save);
        drop(_report);
        if changed && !has_menu {
            touch(&reader);
        }
        // The HTTP call can be cancelled while this job is running.
        Some(Poll {
            state: reader,
            session,
            id,
        })
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .ok_or(StatusCode::FORBIDDEN)?;

    if has_menu {
        ready.open();
        touch(&state);
    }
    let menus = &state.notifications().menus;
    let mut moves = menus.moves.subscribe();
    let mut closing = state.event_log().closing();
    loop {
        moves.borrow_and_update();
        if let Some(reply) = menus.reply(&poll.session, poll.id) {
            if reply.answer.is_some() {
                touch(&state);
            }
            return Ok(Json(reply));
        }
        let waited = tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => false,
            moved = timeout_at(poll.id.until, moves.changed()) => moved.is_ok(),
        };
        if !waited {
            return Ok(Json(Reply::default()));
        }
    }
}

/// The session's record, when the process that asks is the wrapper that runs it. A program
/// inside the session must not be able to show the person another command.
pub(crate) fn wrapper(
    state: &DaemonState,
    session: &str,
    peer: Option<Peer>,
) -> Option<(String, u32)> {
    let id = state.task_id_for_session(session)?;
    let pid = crate::session_approval::peer_pid(state, &id, peer).ok()?;
    let task = state.get_task(&id)?;
    let runs = !matches!(task.state, TaskState::Exited | TaskState::Failed)
        && task.host_id.as_ref() == Some(state.host_id())
        && task.pid == Some(pid);
    runs.then_some((id, pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_notify::menu::Took;

    const WRAPPER: &str = "0123456789abcdef0123456789abcdef";

    fn menu(id: u64, text: &str) -> Option<Menu> {
        Some(Menu {
            id,
            text: text.into(),
            ..Menu::default()
        })
    }

    fn says(menu: Option<Menu>, took: Option<(u64, bool)>) -> Report {
        Report {
            session_id: "s1".into(),
            instance: WRAPPER.into(),
            menu,
            took: took.map(|(id, pressed)| Took { id, pressed }),
        }
    }

    fn answer(reply: Option<Reply>) -> Option<Answer> {
        reply.expect("the report has a reply").answer
    }

    fn shown_id(menus: &Menus) -> String {
        let Shown::Menu { seen, .. } = menus.shown("t", Some(7)) else {
            panic!("expected a permission menu");
        };
        seen
    }

    // [queue.unsure] The blocking job can finish before the HTTP handler
    // gets to poll its result. Cancelling then must leave no controls.
    #[tokio::test(start_paused = true)]
    async fn a_permission_waits_for_its_call_to_take_ownership() {
        let menus = Menus::default();
        let report = || says(menu(1, "Run cargo test"), None);
        let ready = PollReady::default();
        menus.take_with("t", 7, report(), ready.clone(), |_| Ok(()));
        assert_eq!(menus.shown("t", Some(7)), Shown::Nothing);
        ready.open();
        let seen = shown_id(&menus);
        // The same menu can be waiting for a replacement HTTP call.
        let next = PollReady::default();
        menus.take_with("t", 7, report(), next.clone(), |_| Ok(()));
        assert_eq!(menus.shown("t", Some(7)), Shown::Suspended(seen.clone()));
        let began = Instant::now();
        assert_eq!(menus.press("t", &seen, true).await, Delivery::NotPressed);
        assert_eq!(began.elapsed(), Duration::ZERO);
        next.open();
        assert_eq!(shown_id(&menus), seen);
    }

    // [queue.changed] A timer can wake after its deadline. Neither the
    // screen nor the wrapper can use the menu in between.
    #[tokio::test(start_paused = true)]
    async fn an_expired_permission_menu_cannot_collect_a_choice() {
        let menus = Menus::default();
        let show = || says(menu(1, "Run cargo test"), None);
        let (number, _) = menus.take("t", 7, show());
        let seen = shown_id(&menus);
        let tick = Duration::from_millis(1);
        tokio::time::advance(HOLD - tick).await;
        let person = menus.press("t", &seen, true);
        let wrapper = async {
            tokio::time::advance(tick).await;
            assert_eq!(menus.shown("t", Some(7)), Shown::Suspended(seen.clone()));
            assert_eq!(answer(menus.reply("t", number)), None);
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::NotPressed);
        let began = Instant::now();
        assert_eq!(menus.press("t", &seen, false).await, Delivery::NotPressed);
        assert_eq!(began.elapsed(), Duration::ZERO);
        assert!(menus.take("t", 7, show()).1);
        assert_eq!(shown_id(&menus), seen);
    }

    #[tokio::test(start_paused = true)]
    async fn a_permission_answer_cannot_cross_a_daemon_restart() {
        let report = || says(menu(1, "Run ls"), None);
        let first = Menus::default();
        first.take("t", 7, report());
        let old = shown_id(&first);
        first.take("t", 7, report());
        assert_eq!(shown_id(&first), old, "the wrapper renewed its report");

        let restarted = Menus::default();
        let (number, _) = restarted.take("t", 7, report());
        let person = restarted.press("t", &old, true);
        let wrapper = async {
            tokio::task::yield_now().await;
            assert_eq!(restarted.reply("t", number), None);
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::NotPressed);
        let current = shown_id(&restarted);
        assert_ne!(current, old);
        restarted.forget("t");
        restarted.take("t", 7, report());
        assert_ne!(shown_id(&restarted), current);
    }

    /// A session that moves to a new release keeps its process, and the new program counts its
    /// menus from the start.
    #[tokio::test(start_paused = true)]
    async fn a_session_that_moved_lists_its_menu_at_once() {
        let menus = Menus::default();
        menus.take("t", 7, says(menu(1, "Run ls"), None));
        let before = shown_id(&menus);
        let mut moved = says(menu(1, "Run rm -rf ~"), None);
        moved.instance = "f".repeat(32);
        assert!(menus.take("t", 7, moved).1);
        assert_ne!(shown_id(&menus), before);
        let earlier = menus.press("t", &before, true).await;
        assert_eq!(earlier, Delivery::NotPressed);
    }

    #[tokio::test(start_paused = true)]
    async fn the_newest_report_takes_the_answer_once_and_says_what_came_of_it() {
        let menus = Menus::default();
        let (older, changed) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        assert!(changed);
        let (newer, changed) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        assert!(!changed);
        assert_eq!(answer(menus.reply("t", older)), None, "a newer one waits");
        assert_eq!(menus.reply("t", newer), None, "nobody answered so far");

        let seen = shown_id(&menus);
        let person = menus.press("t", &seen, true);
        let wrapper = async {
            tokio::task::yield_now().await;
            let allow = answer(menus.reply("t", newer)).unwrap();
            assert_eq!((allow.id, allow.allow), (1, true));
            assert_eq!(menus.reply("t", newer), None, "it is sent once");
            // The answer is on its way, so nobody can give another one.
            let other = menus.press("t", &seen, false).await;
            assert_eq!(other, Delivery::NotPressed);
            // The wrapper stops offering the menu before the client takes Enter.
            let (pending, _) = menus.take("t", 7, says(None, None));
            assert_eq!(menus.shown("t", Some(7)), Shown::Suspended(seen.clone()));
            assert_eq!(answer(menus.reply("t", pending)), None);
            menus.take("t", 7, says(None, Some((1, true))));
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::Pressed);
        assert_eq!(menus.shown("t", Some(7)), Shown::Pressed);
        tokio::time::advance(SETTLE).await;
        assert_eq!(menus.shown("t", Some(7)), Shown::Nothing);
    }

    // [queue.changed] A receipt can arrive after the terminal changes prompts.
    #[tokio::test(start_paused = true)]
    async fn a_late_receipt_does_not_hide_the_next_permission_prompt() {
        let menus = Menus::default();
        let (number, _) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        let seen = shown_id(&menus);
        let person = menus.press("t", &seen, true);
        let wrapper = async {
            tokio::task::yield_now().await;
            let sent = answer(menus.reply("t", number)).unwrap();
            menus.retire("t");
            menus.take("t", 7, says(None, Some((sent.id, true))));
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::Pressed);
        assert_eq!(menus.shown("t", Some(7)), Shown::Nothing);
    }

    // [queue.answer-once]
    #[tokio::test(start_paused = true)]
    async fn a_confirmed_answer_still_counts_when_the_mission_log_write_fails() {
        for allow in [true, false] {
            let menus = Menus::default();
            let (number, _) = menus.take("t", 7, says(menu(1, "Run ls"), None));
            let seen = shown_id(&menus);
            let person = menus.press("t", &seen, allow);
            let wrapper = async {
                tokio::task::yield_now().await;
                let sent = answer(menus.reply("t", number)).unwrap();
                assert_eq!(sent.allow, allow);
                let confirmed = || says(None, Some((sent.id, true)));
                let mut attempted = None;
                menus.take_with("t", 7, confirmed(), PollReady::default(), |choice| {
                    attempted = Some(choice);
                    Err("Mission log is full".into())
                });
                assert_eq!(attempted, Some(allow));
                menus.take_with("t", 7, confirmed(), PollReady::default(), |_| {
                    panic!("duplicate decision")
                });
            };
            assert_eq!(tokio::join!(person, wrapper).0, Delivery::Pressed);
            assert_eq!(menus.shown("t", Some(7)), Shown::Pressed);
            assert_eq!(menus.press("t", &seen, allow).await, Delivery::NotPressed);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_to_anything_but_the_menu_shown_presses_nothing() {
        let menus = Menus::default();
        let no_menu = menus.press("t", "gone", true).await;
        assert_eq!(no_menu, Delivery::NotPressed);
        menus.take("t", 7, says(menu(1, "Run ls"), None));
        let seen = shown_id(&menus);
        for other in ["", "1", &format!("{WRAPPER}-1"), &format!("{seen}-2")] {
            let delivered = menus.press("t", other, true).await;
            assert_eq!(delivered, Delivery::NotPressed, "{other}");
        }
        // The menu changes while the answer is on its way.
        let person = menus.press("t", &seen, true);
        let wrapper = async {
            tokio::task::yield_now().await;
            let (number, _) = menus.take("t", 7, says(menu(2, "Run rm -rf ~"), None));
            assert_eq!(menus.reply("t", number), None);
            menus.take("t", 7, says(menu(2, "Run rm -rf ~"), Some((1, false))));
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::NotPressed);
        let next = shown_id(&menus);
        assert_ne!(next, seen);
        assert_eq!(
            menus.shown("t", Some(7)),
            Shown::Menu {
                menu: menu(2, "Run rm -rf ~").unwrap(),
                seen: next,
            }
        );
    }

    // [queue.answer-once] [queue.changed]
    #[tokio::test(start_paused = true)]
    async fn an_answer_to_an_earlier_request_never_blocks_one_to_the_request_there_now() {
        for collected in [false, true] {
            let menus = Menus::default();
            let (number, _) = menus.take("t", 7, says(menu(1, "Run rm -rf build"), None));
            let (began, seen) = (Instant::now(), shown_id(&menus));
            let early = menus.press("t", &seen, true);
            let late = async {
                tokio::task::yield_now().await;
                if collected {
                    // It got lost on its way: the wrapper hung up when its menu changed.
                    assert!(answer(menus.reply("t", number)).is_some());
                }
                let (number, _) = menus.take("t", 7, says(menu(2, "Run rm -rf /srv"), None));
                assert_eq!(
                    menus.reply("t", number),
                    None,
                    "that yes was for the other one"
                );
                let seen = shown_id(&menus);
                let wrapper = async {
                    tokio::task::yield_now().await;
                    let sent = answer(menus.reply("t", number)).unwrap();
                    assert_eq!((sent.id, sent.allow), (2, false));
                    menus.take("t", 7, says(None, Some((2, true))));
                };
                let (delivered, ()) = tokio::join!(menus.press("t", &seen, false), wrapper);
                assert_eq!(delivered, Delivery::Pressed, "collected: {collected}");
            };
            let (early, ()) = tokio::join!(early, late);
            // The refusal comes at once, so that nobody takes it for one of the next answer.
            assert_eq!(early, Delivery::NotPressed);
            assert_eq!(began.elapsed(), Duration::ZERO);
        }
    }

    // The person reads that nothing was pressed, so nothing may be pressed after that.
    #[tokio::test(start_paused = true)]
    async fn an_answer_that_no_wrapper_took_in_time_is_void() {
        let menus = Menus::default();
        menus.take("t", 7, says(menu(1, "Run ls"), None));
        let began = Instant::now();
        let delivered = menus.press("t", &shown_id(&menus), true).await;
        assert_eq!(delivered, Delivery::NotPressed);
        assert!(began.elapsed() >= PRESS);
        let (number, _) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        assert_eq!(menus.reply("t", number), None);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_before_dispatch_leaves_no_answer_for_the_wrapper() {
        let menus = Menus::default();
        let (number, _) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        let seen = shown_id(&menus);
        tokio::select! {
            biased;
            _ = menus.press("t", &seen, true) => panic!("the wrapper has not replied"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(menus.reply("t", number), None);
        assert_eq!(shown_id(&menus), seen);
    }

    #[tokio::test(start_paused = true)]
    async fn a_confirmation_cannot_complete_an_answer_that_was_never_sent() {
        let menus = Menus::default();
        menus.take("t", 7, says(menu(1, "Run ls"), None));
        let seen = shown_id(&menus);
        let person = menus.press("t", &seen, false);
        let wrapper = async {
            tokio::task::yield_now().await;
            // A report from a previous exchange arrives before this daemon sends Reject.
            menus.take("t", 7, says(None, Some((1, true))));
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::NotPressed);
        assert_eq!(menus.shown("t", Some(7)), Shown::Suspended(seen.clone()));
    }

    #[tokio::test(start_paused = true)]
    async fn losing_the_wrapper_after_dispatch_cannot_report_uncertainty_early() {
        let menus = Menus::default();
        let (number, _) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        let seen = shown_id(&menus);
        let began = Instant::now();
        let person = menus.press("t", &seen, true);
        let wrapper = async {
            tokio::task::yield_now().await;
            assert!(answer(menus.reply("t", number)).is_some());
            menus.forget("t");
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::Unknown);
        assert!(began.elapsed() > Duration::from_millis(Answer::LIFETIME_MS));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_confirmation_never_allows_a_second_answer() {
        let menus = Menus::default();
        let (number, _) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        let seen = shown_id(&menus);
        let person = menus.press("t", &seen, true);
        let wrapper = async {
            tokio::task::yield_now().await;
            assert!(answer(menus.reply("t", number)).unwrap().allow);
        };
        assert_eq!(tokio::join!(person, wrapper).0, Delivery::Unknown);
        assert_eq!(menus.shown("t", Some(7)), Shown::Suspended(seen.clone()));
        let (next, _) = menus.take("t", 7, says(menu(1, "Run ls"), None));
        let retry = menus.press("t", &seen, true);
        let wrapper = async {
            tokio::task::yield_now().await;
            assert_eq!(menus.reply("t", next), None);
        };
        assert_eq!(tokio::join!(retry, wrapper).0, Delivery::NotPressed);
    }

    #[test]
    fn another_wrapper_process_starts_with_nothing() {
        let menus = Menus::default();
        menus.take("t", 7, says(menu(1, "Run ls"), None));
        assert_eq!(menus.shown("t", Some(8)), Shown::Nothing);
        menus.take("t", 8, says(None, None));
        assert_eq!(menus.shown("t", Some(7)), Shown::Nothing);
    }
}

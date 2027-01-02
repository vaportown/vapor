// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One mission, played forward by hand.

use super::*;

#[path = "missions/limit_tests.rs"]
mod with_a_limit;

#[path = "missions/scaling_tests.rs"]
mod with_spare_usage;

#[path = "missions/repair_tests.rs"]
mod with_repairs;

const T0: Secs = 1_800_000_000;
const CHAT: &str = "m-1-chat";
const W1: &str = "m-1-w1";

struct Bed {
    mission: MissionRecord,
    manager: Manager,
    log: Vec<Entry>,
    seen: Seen,
    now: Secs,
    busy: bool,
    asks: Vec<Question>,
    withdrawn: Vec<String>,
    messages: Vec<(String, String)>,
}

fn login(id: &str) -> Login {
    Login {
        id: AccountId(id.into()),
        client: Client::Claude,
    }
}

fn start(brief: &str) -> Act {
    Act::Start {
        client: Client::Claude,
        model: Family::Opus,
        effort: None,
        brief: brief.into(),
    }
}

fn tell(worker: &str, text: &str) -> Act {
    Act::Tell {
        session: worker.into(),
        text: text.into(),
    }
}

fn crashed() -> Doing {
    Doing::Closed(How::Crashed("it stopped with code 1".into()))
}

fn close(session: &str) -> Do {
    Do::Close {
        session: session.into(),
    }
}

fn open(key: &str, worker: &str, session: Option<&str>) -> Do {
    Do::Open {
        key: key.into(),
        worker: worker.into(),
        session: session.map(Into::into),
    }
}

fn settle(key: &str, session: Option<&str>) -> Do {
    Do::Settle {
        key: key.into(),
        session: session.map(Into::into),
    }
}

fn open_chat(key: &str, session: Option<&str>) -> Do {
    Do::OpenChat {
        key: key.into(),
        session: session.map(Into::into),
    }
}

impl Bed {
    /// A mission that just started, with its chat open.
    fn new() -> Self {
        let mut bed = Self {
            mission: MissionRecord {
                id: "m-1".into(),
                title: "Docs".into(),
                brief: "Keep the docs right.".into(),
                folder: "/work/docs".into(),
                status: Status::Active,
                status_line: String::new(),
                done: false,
                check_at: Some(T0 + 120),
                every_secs: None,
                run_at: None,
                chat: Some(CHAT.into()),
                max_workers: 4,
                effort: None,
                models: Vec::new(),
                limit: None,
                checks: None,
                auto_stop: None,
                read_to: 0,
                last_line: 0,
                revision: 1,
                brief_revision: 1,
                created: T0,
                updated: T0,
            },
            manager: Manager::default(),
            log: Vec::new(),
            seen: Seen {
                sessions: BTreeMap::new(),
                turn: None,
                room: Room::Free(login("a")),
                rex: true,
                folder: Folder::Own,
                usual: Family::Opus,
                week: None,
                count_fails: false,
            },
            now: T0,
            busy: true,
            asks: Vec::new(),
            withdrawn: Vec::new(),
            messages: Vec::new(),
        };
        bed.write(Author::Person, EntryKind::Brief, "Keep the docs right.");
        bed.does(CHAT, Doing::Idle { since: T0 });
        bed
    }

    /// Its first check is over, and the next one is in a day.
    fn checked() -> Self {
        let mut bed = Self::new();
        bed.wait(120);
        bed.answer(T0 + DAY, false, Vec::new());
        assert_eq!(bed.manager.turn, None);
        bed
    }

    fn view(&self) -> View<'_> {
        View {
            mission: &self.mission,
            manager: &self.manager,
            unread: &self.log[self.mission.read_to as usize..],
            seen: &self.seen,
            now: self.now,
        }
    }

    fn todo(&self) -> Vec<Do> {
        self.view().todo()
    }

    fn delivered(&mut self) {
        let pending = self.todo();
        let [Do::Type { key, .. }] = &pending[..] else {
            panic!("expected one instruction");
        };
        let tell = self.manager.workers[0].tell.as_mut().unwrap();
        assert_eq!(&tell.key, key);
        tell.delivered = true;
    }

    fn turn(&self) -> &Turn {
        self.manager.turn.as_ref().expect("a turn runs")
    }

    fn worker(&self, name: &str) -> &Worker {
        let mut workers = self.manager.workers.iter();
        workers.find(|w| w.name == name).expect("such a worker")
    }

    /// Whether a worker keeps others out of the mission's folder.
    fn in_folder(&self) -> bool {
        self.manager.works(&self.seen.sessions)
    }

    fn count(&self, kind: EntryKind) -> usize {
        self.log.iter().filter(|e| e.kind == kind).count()
    }

    fn last(&self) -> &Entry {
        self.log.last().expect("a log entry")
    }

    fn write(&mut self, author: Author, kind: EntryKind, text: &str) {
        self.write_about(author, kind, text, None);
    }

    fn choose(&mut self, key: &str, choice: &str) {
        let text = format!("Go on?\n\nAnswer: {choice}");
        self.write(Author::Person, EntryKind::Answer, &text);
        self.log.last_mut().unwrap().key = Some(serde_json::json!([key, choice]).to_string());
    }

    fn write_about(&mut self, by: Author, kind: EntryKind, text: &str, session: Option<String>) {
        let seq = self.log.len() as u64 + 1;
        self.log.push(Entry {
            seq,
            at: self.now,
            author: by,
            kind,
            text: text.into(),
            session,
            key: None,
        });
        self.mission.last_line = seq;
        self.mission.revision += 1;
    }

    fn permission(&mut self) {
        let key = format!("permission/{}", self.mission.revision);
        self.write_about(
            Author::Person,
            EntryKind::Decision,
            "Allowed.",
            Some(CHAT.into()),
        );
        self.log.last_mut().unwrap().key = Some(key);
    }

    /// Stores a step in the way that the store does.
    fn store(&mut self, step: Step) {
        let (manager, lost) = Manager::read(&step.manager.json(), 0);
        assert_eq!((&manager, lost), (&step.manager, None));
        assert!(step.status != Status::Active || step.check_at.is_some());
        self.busy = step.busy();
        self.manager = manager;
        self.mission.status = step.status;
        self.mission.status_line = step.status_line;
        self.mission.done = step.done;
        self.mission.check_at = step.check_at;
        self.mission.run_at = step.run_at;
        self.mission.read_to = self.mission.read_to.max(step.read_to);
        self.mission.limit = step.limit.map_or(self.mission.limit, Limit::fuel);
        self.mission.revision += 1;
        for line in step.lines {
            self.write_about(line.author, line.kind, &line.text, line.session);
            self.log.last_mut().unwrap().key = line.key;
        }
        self.withdrawn.extend(step.withdraw);
        self.asks.extend(step.asks);
        self.messages.extend(step.messages);
    }

    /// Looks until nothing changes, as the daemon does.
    fn look(&mut self) {
        for _ in 0..8 {
            let Some(step) = self.view().look() else {
                let next = self.mission.check_at.is_some_and(|at| at > self.now);
                let going = next || self.manager.turn.is_some();
                assert!(going || self.mission.status != Status::Active);
                return;
            };
            self.store(step);
            self.seen.turn = self.manager.turn.as_ref().map(|t| t.id);
        }
        panic!("the rules never settle");
    }

    fn wait(&mut self, secs: Secs) {
        self.now += secs;
        self.look();
    }

    /// The person or the chat changes the brief.
    fn edit(&mut self, brief: &str) {
        self.write(Author::Person, EntryKind::Brief, brief);
        self.mission.brief = brief.into();
        self.mission.brief_revision = self.mission.revision;
        self.mission.check_at = Some(self.now);
        self.mission.done = false;
    }

    /// The person pauses, resumes, archives, or reopens the mission.
    fn set(&mut self, status: Status) {
        self.mission.status = status;
        self.mission.check_at = (status == Status::Active).then_some(self.now + 120);
        self.write(Author::Person, EntryKind::Note, "Changed.");
        self.look();
    }

    fn does(&mut self, session: &str, doing: Doing) {
        let new = SeenSession {
            elsewhere: None,
            doing: Doing::Opening,
            turn: None,
            silent: 0,
            landing: None,
        };
        let seen = self.seen.sessions.entry(session.into()).or_insert(new);
        seen.doing = doing;
    }

    fn session(&mut self, session: &str) -> &mut SeenSession {
        self.seen.sessions.get_mut(session).expect("such a session")
    }

    /// A session ends its turn.
    fn finishes(&mut self, session: &str, turn: &str, answer: &str) {
        let since = self.now;
        self.does(session, Doing::Idle { since });
        self.session(session).turn = Some((turn.into(), answer.into()));
    }

    fn ends(&mut self, outcome: Outcome) {
        let id = self.turn().id;
        let step = self.view().ended(id, outcome).expect("a step");
        self.store(step);
        self.seen.turn = None;
        self.look();
    }

    fn fails(&mut self) {
        self.ends(Outcome::Failed("It gave no answer.".into()));
    }

    fn answer(&mut self, next: Secs, done: bool, actions: Vec<Act>) {
        let answer = ManagerAnswer {
            totals: Some(Default::default()),
            status: "It goes on.".into(),
            next_check: String::new(),
            done,
            actions,
        };
        self.ends(Outcome::Answer(answer, next));
    }

    fn act(&mut self, by: Author, act: Act) -> Result<Option<String>, String> {
        let (step, name) = self.view().act(&by, &act)?;
        self.store(step);
        self.look();
        Ok(name)
    }

    fn opened(&mut self, key: &str, pane: Pane) {
        if let Some(step) = self.view().opened(key, pane) {
            self.store(step);
        }
        self.look();
    }

    /// Rex opens the pane that a worker waits for, and its client starts to work.
    fn open(&mut self, name: &str) {
        let worker = self.worker(name);
        let key = worker.key.clone();
        let session = worker.session.clone();
        assert!(self.todo().contains(&open(&key, name, session.as_deref())));
        let session = session.unwrap_or_else(|| key.clone());
        self.does(&session, Doing::Working);
        self.opened(&key, Pane::Asked(session));
    }

    /// The chat starts a worker, and a minute later it is at work.
    fn hire(&mut self) {
        let name = self.act(Author::Chat, start("Fix it.")).unwrap();
        self.open(&name.unwrap());
        self.wait(60);
    }

    fn shown(&self, asked: bool, state: SessionState) -> MissionState {
        shown(&self.mission, &self.manager, asked, |_| Some(state))
    }
}

#[test]
fn the_first_check_comes_two_minutes_after_the_start() {
    let mut bed = Bed::new();
    bed.wait(119);
    assert_eq!(bed.manager.turn, None);
    assert_eq!(bed.mission.check_at, Some(T0 + 120));
    bed.wait(1);
    let turn = bed.turn();
    assert_eq!((turn.read, turn.brief, turn.model), (1, 1, Family::Opus));
    assert_eq!(turn.why, "The next check is due.");
    assert_eq!(bed.shown(false, SessionState::Done), MissionState::Working);
}

#[test]
fn a_turn_stops_when_the_brief_changes_and_waits_while_the_person_writes() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.edit("Only the install page.");
    bed.look();
    assert_eq!(bed.manager.turn, None);
    bed.wait(29);
    assert_eq!(bed.manager.turn, None);
    bed.wait(1);
    assert_eq!(bed.turn().id, 2);
    assert_eq!(bed.turn().brief, bed.mission.brief_revision);
}

// [missions.turn]
#[test]
fn an_answer_is_dropped_when_the_log_changed_meanwhile() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.write(Author::Person, EntryKind::Answer, "Ship?\n\nAnswer: No");
    bed.answer(T0 + DAY, true, vec![start("Ship it.")]);
    assert_eq!((bed.mission.read_to, bed.mission.done), (0, false));
    assert!(bed.manager.workers.is_empty());
    bed.wait(30);
    assert_eq!(
        bed.turn().why,
        "The next check is due. The person answered."
    );

    // What the chat decides counts too, although it wakes nobody.
    bed.write(Author::Chat, EntryKind::Decision, "Stopped w1.");
    bed.answer(T0 + DAY, true, Vec::new());
    assert!(!bed.mission.done);
}

#[test]
fn a_change_gets_a_new_turn_even_if_the_worker_has_gone_back_to_work() {
    for answer_arrives_first in [false, true] {
        let mut bed = Bed::checked();
        bed.hire();
        bed.finishes(W1, "t1", "Done.");
        bed.wait(REST);
        let turn = bed.turn().id;
        // Neither the result of a busy worker nor a chat decision wakes the manager.
        bed.does(W1, Doing::Working);
        bed.write(Author::Chat, EntryKind::Decision, "Changed the folder.");
        if answer_arrives_first {
            bed.answer(T0 + DAY, true, Vec::new());
        } else {
            bed.look();
        }
        assert!(!bed.mission.done && bed.manager.turn.is_none());
        bed.wait(30);
        assert!(bed.turn().id > turn);
    }
}

#[test]
fn a_turn_never_marks_a_gap_in_the_log_as_read() {
    let mut bed = Bed::new();
    bed.write(Author::Worker, EntryKind::Note, "Still working.");
    bed.write(Author::Person, EntryKind::Answer, "Wait.");
    bed.now += 120;
    let unread = [bed.log[0].clone(), bed.log[2].clone()];
    let view = View {
        unread: &unread,
        ..bed.view()
    };
    let step = view.look().unwrap();
    bed.store(step);
    assert!(bed.turn().why.contains("1 log entry"));
    let view = View {
        unread: &unread,
        ..bed.view()
    };
    let answer = ManagerAnswer {
        totals: Some(Default::default()),
        status: "Waiting.".into(),
        next_check: String::new(),
        done: false,
        actions: Vec::new(),
    };
    let step = view
        .ended(bed.turn().id, Outcome::Answer(answer, T0 + DAY))
        .unwrap();
    assert_eq!(step.read_to, 1);
    assert_eq!(step.status_line, "Waiting.");

    // Store and reload the manager. The answer beyond the gap must not
    // start another turn, even when it reappears on the next page.
    bed.store(step);
    bed.look();
    assert!(bed.manager.turn.is_none());
    assert_eq!(bed.mission.read_to, 1);
    bed.write(Author::Person, EntryKind::Message, "Go on.");
    bed.wait(30);
    assert_eq!(bed.turn().why, "The person wrote.");
    let end = bed.turn().read;
    bed.answer(T0 + DAY, false, Vec::new());
    assert_eq!(bed.mission.read_to, end);
    assert!(bed.manager.read_ahead.is_empty());
}

#[test]
fn a_later_worker_result_cannot_replace_the_one_the_manager_read() {
    let mut bed = Bed::new();
    bed.write(Author::Worker, EntryKind::Note, "Still working.");
    bed.write_about(Author::Worker, EntryKind::Result, "First.", Some(W1.into()));
    bed.now += 120;
    // Workers have already interrupted this manager twice. Its answer stands.
    bed.manager.voided = VOIDED;
    let page = [bed.log[0].clone(), bed.log[2].clone()];
    let view = View {
        unread: &page,
        ..bed.view()
    };
    bed.store(view.look().unwrap());

    // Only the worker's latest result accompanies the first page.
    bed.write_about(
        Author::Worker,
        EntryKind::Result,
        "Second.",
        Some(W1.into()),
    );
    let latest = [bed.log[0].clone(), bed.log[3].clone()];
    let view = View {
        unread: &latest,
        ..bed.view()
    };
    let answer = ManagerAnswer {
        totals: Some(Default::default()),
        status: "Noted.".into(),
        next_check: String::new(),
        done: false,
        actions: Vec::new(),
    };
    let step = view
        .ended(bed.turn().id, Outcome::Answer(answer, T0 + DAY))
        .unwrap();
    bed.store(step);
    assert_eq!(bed.mission.read_to, 1);
    bed.look();
    // The missing note and second result are new. The first result is context.
    assert_eq!(bed.turn().shown, [2, 4, 5]);
}

#[test]
fn a_late_answer_or_personal_note_always_overrules_a_turn() {
    for kind in [EntryKind::Answer, EntryKind::Note] {
        let mut bed = Bed::new();
        bed.manager.voided = VOIDED;
        bed.wait(120);
        for _ in 0..200 {
            bed.write(Author::Worker, EntryKind::Note, "Working.");
        }
        bed.write(Author::Person, kind, "Wait.");
        bed.answer(T0 + DAY, true, vec![start("Ship it.")]);
        assert_eq!((bed.mission.read_to, bed.mission.done), (0, false));
        assert!(bed.manager.workers.is_empty());
    }
}

// [missions.turn] A stream of updates from another mission must leave
// the manager time to read the earlier messages.
#[test]
fn peer_updates_cannot_keep_the_manager_from_working() {
    let mut bed = Bed::new();
    bed.wait(120);
    for id in [2, 3, 3] {
        bed.write(
            Author::Mission("build".into()),
            EntryKind::Message,
            "New log.",
        );
        bed.look();
        assert_eq!(bed.turn().id, id);
    }
    bed.answer(T0 + DAY, false, Vec::new());
    assert_eq!(bed.mission.read_to, 3);
    assert!(bed.turn().shown.contains(&4));
    bed.answer(T0 + DAY, false, Vec::new());
    assert!(bed.mission.read_to >= 4);
}

#[test]
fn a_peer_message_arriving_with_the_answer_prevents_completion_but_not_progress() {
    for done in [false, true] {
        let mut bed = Bed::new();
        bed.wait(120);
        bed.manager.voided = VOIDED;
        bed.write(Author::Mission("build".into()), EntryKind::Message, "Wait.");
        // Ignoring old watch events must never hide a message from a peer.
        bed.manager.watches.ignore_through = bed.mission.last_line;
        bed.answer(T0 + DAY, done, vec![start("Check the logs.")]);
        assert!(!bed.mission.done);
        assert_eq!(bed.manager.workers.len(), usize::from(!done));
        assert_eq!(bed.mission.read_to, u64::from(!done));
        assert!(bed.turn().shown.contains(&2));
    }
}

#[test]
fn workers_cant_keep_the_manager_from_working() {
    let mut bed = Bed::new();
    bed.wait(120);
    for id in 2..=3 {
        bed.write(Author::Worker, EntryKind::Result, "Done.");
        bed.look();
        assert_eq!(bed.turn().id, id);
    }
    bed.write(Author::Worker, EntryKind::Result, "Done.");
    bed.look();
    assert_eq!(bed.turn().id, 3);
    bed.answer(T0 + DAY, false, Vec::new());
    assert_eq!(bed.mission.read_to, 3);
    assert_eq!(bed.turn().why, "A worker finished.");
}

// [missions.recover] A problem in the work is different from a failed manager turn.
#[test]
fn worker_problem_reports_point_to_the_log_without_copying_the_text() {
    let mut bed = Bed::checked();
    bed.write(Author::Worker, EntryKind::Result, "Done.");
    let result = bed.last().clone();
    bed.write(Author::Worker, EntryKind::Problem, "private\nsecond line");
    let first = bed.last().clone();
    assert_eq!(
        reasons(false, &[&first]),
        format!("A worker reported a problem in log entry {}.", first.seq)
    );

    bed.write(Author::Worker, EntryKind::Problem, "another private report");
    let second = bed.last().clone();
    assert_eq!(
        reasons(false, &[&first, &second]),
        format!(
            "Worker reports flagged problems in log entries {} and {}.",
            first.seq, second.seq
        )
    );
    bed.write(Author::Worker, EntryKind::Note, "not a problem");
    bed.write(Author::Worker, EntryKind::Problem, "another report");
    let third = bed.last().clone();
    assert_eq!(
        reasons(false, &[&result, &first, &second, &third]),
        format!(
            "A worker finished. Worker reports flagged problems in log entries {}, {}, {}.",
            first.seq, second.seq, third.seq
        )
    );

    bed.write(Author::Worker, EntryKind::Problem, "one more");
    let fourth = bed.last();
    assert_eq!(
        reasons(true, &[&first, &second, &third, fourth]),
        format!(
            "The next check is due. 4 worker reports flagged problems. See log entry {} for the latest.",
            fourth.seq
        )
    );
}

#[test]
fn a_note_changes_nothing_for_a_turn() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.write(Author::Worker, EntryKind::Note, "Halfway.");
    bed.look();
    bed.answer(T0 + DAY, false, Vec::new());
    assert_eq!(
        (bed.mission.read_to, bed.manager.turn.is_some()),
        (1, false)
    );
}

#[test]
fn a_turn_that_the_daemon_left_behind_runs_again() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.seen.turn = None;
    bed.look();
    assert_eq!(bed.turn().id, 2);
    let late = Outcome::Failed("Too late.".into());
    assert_eq!(bed.view().ended(1, late), None);
}

// [missions.turn]
#[test]
fn an_answer_counts_as_a_whole_or_not_at_all() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.answer(T0 + DAY, true, vec![start("Fix it."), tell("w9", "Go on.")]);
    assert!(bed.manager.workers.is_empty() && !bed.mission.done);
    assert_eq!((bed.mission.status_line.as_str(), bed.log.len()), ("", 1));
    assert_eq!(bed.manager.trouble.why, "This mission has no worker w9.");
    // It runs again at once, on another login if there is one.
    assert_eq!(bed.manager.avoid(), [AccountId("a".into())]);
    assert_eq!(bed.turn().id, 2);
}

// Otherwise the first login would get every try, also when another one works again.
#[test]
fn the_login_that_failed_last_comes_last() {
    let mut bed = Bed::new();
    bed.wait(120);
    for (next, failed) in [("b", "a"), ("a", "a b"), ("b", "b a")] {
        bed.seen.room = Room::Free(login(next));
        bed.fails();
        let avoid = bed.manager.avoid().iter().map(|id| id.0.as_str());
        assert_eq!(avoid.collect::<Vec<_>>().join(" "), failed);
    }
}

#[test]
fn an_answer_that_doesnt_fit_is_refused() {
    let of = |model: Family, brief: &str| Act::Start {
        client: Client::Claude,
        model,
        effort: None,
        brief: brief.into(),
    };
    let message = |mission: &str, text: &str| Act::Message {
        mission: mission.into(),
        text: text.into(),
    };
    let ask = Act::Ask {
        key: "manager".into(),
        question: "Go on?".into(),
        choices: Vec::new(),
    };
    for (actions, why) in [
        (vec![of(Family::Sol, "Fix it.")], "doesn't run Sol"),
        (vec![of(Family::Fable, "Fix it.")], "may not use Fable"),
        (vec![of(Family::Opus, " ")], "1 to 20,000"),
        (vec![of(Family::Opus, &"a".repeat(20_001))], "1 to 20,000"),
        (vec![start("Fix it."); 9], "wait already"),
        (vec![message("m-2", "Hello."); 13], "More than 12 actions"),
        (vec![message("m-1", "Hello.")], "write to itself"),
        (vec![message("m-2", " ")], "1 to 8,000"),
        (vec![tell("w1", "")], "no worker w1"),
        (vec![ask], "another key"),
    ] {
        let mut bed = Bed::new();
        bed.mission.models = vec![Family::Opus];
        bed.wait(120);
        bed.answer(T0 + DAY, false, actions);
        let got = &bed.manager.trouble.why;
        assert!(got.contains(why), "{got}, not {why}");
        assert_eq!((bed.mission.read_to, bed.messages.len()), (0, 0));
    }
}

// [missions.recover] The manager can retry a smaller batch after an oversized answer.
#[test]
fn a_thirteenth_action_keeps_the_whole_batch_for_the_next_turn() {
    let mut bed = Bed::new();
    bed.wait(120);
    let messages = |n| {
        (0..n)
            .map(|i| Act::Message {
                mission: "m-2".into(),
                text: format!("Result {i}"),
            })
            .collect()
    };
    bed.answer(T0 + DAY, false, messages(13));
    assert_eq!(bed.manager.trouble.why, "More than 12 actions.");
    assert_eq!(bed.mission.read_to, 0);
    assert!(bed.messages.is_empty());
    bed.answer(T0 + DAY, false, messages(12));
    assert_eq!(bed.manager.trouble.failed, 0);
    assert_eq!(bed.messages.len(), 12);
}

// [missions.any-client]
#[test]
fn a_worker_runs_on_any_client() {
    for model in Family::ALL.into_iter().filter(|m| *m != Family::DeepSeek) {
        let mut bed = Bed::new();
        bed.mission.models = vec![model];
        bed.wait(120);
        let start = Act::Start {
            client: model.client(),
            model,
            effort: None,
            brief: "Fix it.".into(),
        };
        bed.answer(T0 + DAY, false, vec![start]);
        assert_eq!(bed.worker("w1").model, model);
        assert_eq!(bed.todo(), [open(W1, "w1", None)]);
    }
}

#[test]
fn a_manager_cannot_order_ultra_or_persistent_as_a_level() {
    for level in [Effort::Ultra, Effort::Persistent, Effort::High] {
        let mut bed = Bed::new();
        bed.wait(120);
        let start = Act::Start {
            client: Client::Codex,
            model: Family::Astra,
            effort: Some(level),
            brief: "Fix it.".into(),
        };
        bed.answer(T0 + DAY, false, vec![start]);
        assert_eq!(
            bed.worker("w1").effort,
            (level == Effort::High).then_some(level)
        );
    }
}

// A manager decides alone, so it takes nothing weaker than the person's own model.
#[test]
fn a_manager_hires_nothing_weaker_than_the_persons_model() {
    for (model, allowed) in [
        (Family::Opus, true),
        (Family::Astra, true),
        (Family::Neon, true),
        (Family::Fable, false),
        (Family::Sonnet, false),
        (Family::Sol, false),
        (Family::Terra, false),
        (Family::Helium, false),
    ] {
        let mut bed = Bed::new();
        assert_eq!(bed.seen.usual, Family::Opus);
        assert!(bed.mission.models.is_empty());
        bed.wait(120);
        let start = Act::Start {
            client: model.client(),
            model,
            effort: None,
            brief: "Fix it.".into(),
        };
        bed.answer(T0 + DAY, false, vec![start]);
        let hired = bed.manager.workers.len();
        assert_eq!(hired, usize::from(allowed), "{model:?}");
    }
}

#[test]
fn a_worker_can_move_up_on_its_client_or_take_the_first_model_elsewhere() {
    let mut bed = Bed::new();
    bed.seen.usual = Family::Sol;
    for (model, allowed) in [
        (Family::Astra, true),
        (Family::Sol, true),
        (Family::Terra, false),
        (Family::Opus, true),
        (Family::Sonnet, false),
        (Family::Neon, true),
        (Family::Carbon, false),
    ] {
        let start = Act::Start {
            client: model.client(),
            model,
            effort: None,
            brief: "Fix it.".into(),
        };
        assert_eq!(
            bed.view().act(&Author::Manager, &start).is_ok(),
            allowed,
            "{model:?}"
        );
    }
}

// [missions.any-client]
#[test]
fn deepseek_flash_is_not_a_worker_option_on_an_old_mission() {
    let allowed = [Family::DeepSeek, Family::Kimi];
    assert!(!may_hire(&allowed, Family::Opus, Family::DeepSeek));
    assert!(may_hire(&allowed, Family::Opus, Family::Kimi));
}

#[test]
fn opencode_needs_a_place_on_the_missions_list_even_if_it_is_the_default() {
    let mut bed = Bed::new();
    bed.seen.usual = Family::Kimi;
    let start = Act::Start {
        client: Client::OpenCode,
        model: Family::Kimi,
        effort: None,
        brief: "Fix it.".into(),
    };
    assert_eq!(model_for(&[], Some(bed.seen.usual)), Family::Opus);
    for by in [Author::Manager, Author::Chat, Author::Person] {
        assert!(bed.view().act(&by, &start).is_err());
    }
    bed.mission.models = vec![Family::Opus, Family::Kimi];
    assert!(bed.view().act(&Author::Manager, &start).is_ok());
}

#[test]
fn an_answer_acts_in_one_step() {
    let mut bed = Bed::new();
    bed.wait(120);
    let ask = Act::Ask {
        key: "release".into(),
        question: "Release today?".into(),
        choices: vec!["Yes".into(), "No".into()],
    };
    let message = Act::Message {
        mission: "m-2".into(),
        text: "I change the install page.".into(),
    };
    let withdraw = Act::Withdraw { key: "old".into() };
    bed.answer(
        T0 + DAY,
        false,
        vec![start("Fix it."), ask, message, withdraw],
    );
    assert_eq!(bed.mission.status_line, "It goes on.");
    assert_eq!(bed.mission.read_to, 1);
    assert_eq!(bed.todo(), [open(W1, "w1", None)]);
    assert_eq!(bed.asks[0].key, "release");
    assert_eq!(bed.messages[0].0, "m-2");
    assert_eq!(bed.withdrawn, ["old"]);
    let manager = bed.log.iter().filter(|e| e.author == Author::Manager);
    assert_eq!(manager.count(), 5, "every action and the new status");
}

fn ask(key: &str, text: &str) -> Act {
    Act::Ask {
        key: key.into(),
        question: text.into(),
        choices: vec!["Yes".into(), "No".into()],
    }
}

// [missions.turn]
#[test]
fn one_decision_survives_new_keys_restarts_and_more_work_in_the_same_scope() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.answer(
        0,
        false,
        vec![ask("release", "Go on?"), ask("again", "Go on?")],
    );
    assert_eq!(bed.asks.len(), 1);
    bed.choose("release", "No");
    bed.wait(WRITING);
    bed.answer(
        0,
        false,
        vec![ask("again", "Go on?"), start("Check the docs.")],
    );
    assert_eq!(bed.asks.len(), 1);
    assert_eq!(bed.worker("w1").brief, "Check the docs.");
    assert_eq!(bed.count(EntryKind::Question), 1);
    bed.wait(5 * MINUTE);
    bed.answer(0, false, vec![ask("release", "Go on?")]);
    assert_eq!(bed.asks.len(), 1);
    bed.edit("Release the other project.");
    bed.wait(WRITING);
    bed.answer(0, false, vec![ask("other", "Go on?")]);
    assert_eq!(bed.asks.len(), 2, "different scope needs its own decision");
}

// [missions.turn]
#[test]
fn a_changed_question_is_distinct_and_withdrawal_releases_an_open_question() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.answer(0, false, vec![ask("release", "Go on?")]);
    bed.choose("release", "Yes");
    bed.wait(WRITING);
    bed.answer(0, false, vec![ask("release", "Publish the sample too?")]);
    assert_eq!(bed.asks.len(), 2);
    bed.wait(5 * MINUTE);
    bed.answer(
        0,
        false,
        vec![Act::Withdraw {
            key: "release".into(),
        }],
    );
    bed.wait(5 * MINUTE);
    bed.answer(0, false, vec![ask("release", "Publish the sample too?")]);
    assert_eq!(bed.asks.len(), 3);
    assert_eq!(bed.withdrawn, ["release"]);
}

// [missions.turn]
#[test]
fn a_dismissal_or_a_partial_reply_does_not_authorize_other_answers() {
    for (key, words) in [
        (serde_json::json!({"dismissed":"scope"}), NO_ANSWER),
        (
            serde_json::json!(["scope", null, "Local review only."]),
            "Answer: Local review only.",
        ),
    ] {
        let mut bed = Bed::new();
        bed.wait(120);
        bed.answer(0, false, vec![ask("scope", "Allow local review?")]);
        bed.write(
            Author::Person,
            EntryKind::Answer,
            &format!("Allow local review?\n\n{words}"),
        );
        bed.log.last_mut().unwrap().key = Some(key.to_string());
        bed.wait(WRITING);
        bed.answer(0, false, vec![ask("again", "Allow local review?")]);
        assert_eq!(bed.asks.len(), 1);
        assert!(bed.todo().is_empty());
        bed.wait(5 * MINUTE);
        bed.answer(0, false, vec![ask("scope", "Also share results outside?")]);
        assert_eq!(bed.asks.len(), 2);
        assert!(bed.todo().is_empty());
    }
}

// [missions.turn]
proptest::proptest! {
    // [missions.stop] The review depends on the policy, even after retirement.
    #[test]
    fn retiring_a_scheduled_worker_preserves_result_review(
        until_done in proptest::bool::ANY,
        text in ".{1,80}",
    ) {
        let mut bed = Bed::new();
        bed.mission.auto_stop = until_done.then(Default::default);
        bed.mission.every_secs = Some(HOUR);
        bed.mission.run_at = Some(T0);
        bed.wait(0);
        bed.open("w1");
        bed.write_about(Author::Worker, EntryKind::Result, &text, Some(W1.into()));
        proptest::prop_assert!(!Work::new(bed.view()).wakes(bed.last()));
        bed.finishes(W1, "t1", &text);
        proptest::prop_assert_eq!(Work::new(bed.view()).wakes(bed.last()), until_done);
        bed.manager.workers.clear();
        let seq = bed.last().seq;
        bed.manager.scheduled_results.push(seq);
        proptest::prop_assert_eq!(Work::new(bed.view()).wakes(bed.last()), until_done);
    }

    #[test]
    fn a_worker_cannot_turn_a_log_message_into_a_personal_decision(
        key in ".{0,128}", words in ".{0,64}",
    ) {
        let mut bed = Bed::new();
        bed.choose("review", "Yes");
        let entry = bed.log.last_mut().unwrap();
        let restore = |entry: &Entry| {
            recovery::Decision::restore(
                &bed.mission, "review", "Go on?", &["Yes".into(), "No".into()], entry,
            )
        };
        proptest::prop_assert!(restore(entry).is_some());
        entry.author = Author::Worker;
        proptest::prop_assert!(restore(entry).is_none());
        entry.author = Author::Person;
        entry.session = Some(W1.into());
        proptest::prop_assert!(restore(entry).is_none());
        entry.session = None;
        entry.key = Some(key);
        entry.text = format!("A different question?\n\nAnswer: {words}");
        proptest::prop_assert!(restore(entry).is_none());
    }
}

// [missions.recover]
#[test]
fn an_older_failed_worker_retires_its_question_once() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, crashed());
    bed.look();
    bed.opened("m-1-w1-2", Pane::Never("No client.".into()));
    bed.manager.workers[0].failure = None;
    bed.look();
    assert_eq!(bed.withdrawn, ["failure/w1"]);
    bed.wait(1);
    assert_eq!(bed.withdrawn, ["failure/w1"]);
    assert!(bed.asks.is_empty());
    assert!(bed.todo().is_empty());
}

#[test]
fn a_page_of_permission_choices_waits_for_the_next_check() {
    let mut bed = Bed::checked();
    for _ in 0..100 {
        bed.permission();
    }
    bed.wait(60);
    assert!(bed.manager.turn.is_none());
    assert_eq!(bed.mission.check_at, Some(T0 + DAY));
}

#[test]
fn permission_choices_neither_cancel_nor_extend_the_failure_delay() {
    let mut bed = Bed::new();
    bed.wait(120);
    for _ in 0..3 {
        bed.ends(Outcome::Failed(
            "Bad\r\nresponse \u{1b}[31m502\u{1b}[0m".into(),
        ));
    }
    let question = &bed.asks[0].question;
    assert!(question.contains("Bad response"));
    assert!(!question.chars().any(char::is_control));
    let due = bed.now + HOUR;
    bed.permission();
    bed.wait(60);
    assert_eq!(bed.mission.check_at, Some(due));
    assert!(bed.manager.turn.is_none());
    bed.wait(HOUR - 61);
    bed.permission();
    bed.wait(1);
    assert_eq!(bed.turn().read, bed.mission.last_line);
}

#[test]
fn after_three_failures_the_person_gets_one_item_and_the_next_try_waits() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.fails();
    bed.fails();
    assert!(bed.asks.is_empty());
    bed.fails();
    assert_eq!((bed.asks.len(), bed.asks[0].key.as_str()), (1, "manager"));
    assert_eq!(bed.mission.check_at, Some(bed.now + HOUR));
    bed.wait(HOUR - 1);
    assert_eq!(bed.manager.turn, None);
    bed.wait(1);
    bed.fails();
    assert_eq!(bed.mission.check_at, Some(bed.now + 2 * HOUR));
    assert_eq!(bed.asks.len(), 1, "the outage is already reported");

    // An answer starts the next try at once, and a success takes the item back.
    bed.write(
        Author::Person,
        EntryKind::Answer,
        "It failed.\n\nAnswer: Try again now",
    );
    bed.wait(30);
    bed.answer(bed.now + DAY, false, Vec::new());
    assert_eq!(bed.withdrawn, ["manager"]);
    assert_eq!(bed.manager.trouble, Trouble::default());
}

#[test]
fn workers_carry_on_while_the_manager_fails() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.write(Author::Vapor, EntryKind::Problem, "A check failed.");
    bed.look();
    for _ in 0..3 {
        bed.fails();
    }
    bed.does(W1, crashed());
    bed.look();
    assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
}

#[test]
fn the_person_can_answer_with_a_pause() {
    let mut bed = Bed::checked();
    bed.write(
        Author::Person,
        EntryKind::Answer,
        "Do not Pause the mission",
    );
    bed.log.last_mut().unwrap().key = Some("ntf_1".into());
    bed.choose("release", PAUSE);
    bed.choose(FAILING, "Do not Pause the mission");
    bed.look();
    assert_eq!(bed.mission.status, Status::Active);
    assert_eq!(bed.manager.heard, 0);
    bed.choose(FAILING, PAUSE);
    bed.log.last_mut().unwrap().text = "The person chose the second option.".into();
    bed.look();
    assert_eq!(
        (bed.mission.status, bed.mission.check_at),
        (Status::Paused, None)
    );
    assert_eq!(bed.manager.turn, None);
    bed.set(Status::Active);
    assert_eq!(bed.mission.status, Status::Active);
}

#[test]
fn the_manager_cannot_replace_or_withdraw_vapors_questions() {
    let mut bed = Bed::checked();
    for key in [GROUP, FAILING, "failure/w1", "failure/chat"] {
        let ask = Act::Ask {
            key: key.into(),
            question: "Which label?".into(),
            choices: vec![RESUME_ALL.into(), PAUSE.into()],
        };
        assert!(bed.act(Author::Manager, ask).is_err());
        let withdraw = Act::Withdraw { key: key.into() };
        assert!(bed.act(Author::Manager, withdraw).is_err());
    }
    assert!(bed.asks.is_empty());
    assert!(bed.withdrawn.is_empty());
}

#[test]
fn a_limit_is_no_failure() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.seen.room = Room::Free(login("b"));
    bed.ends(Outcome::Limit);
    assert_eq!(bed.manager.trouble, Trouble::default());
    assert_eq!(
        (bed.turn().id, &bed.turn().login),
        (2, &AccountId("b".into()))
    );
}

#[test]
fn a_mission_gets_six_automatic_turns_an_hour() {
    let mut bed = Bed::new();
    bed.wait(120);
    for _ in 0..6 {
        bed.wait(60);
        bed.ends(Outcome::Limit);
    }
    assert_eq!((bed.manager.turns, bed.manager.turn.is_some()), (6, false));
    assert_eq!(bed.mission.check_at, Some(T0 + 120 + HOUR));
    bed.wait(T0 + 120 + HOUR - bed.now);
    assert_eq!(bed.turn().id, 7);
}

#[test]
fn a_persons_answer_or_message_gets_one_turn_even_at_the_hourly_limit() {
    let mut bed = Bed::checked();
    let first = bed.now;
    for _ in 1..6 {
        bed.wait(MINUTE);
        bed.write(Author::Worker, EntryKind::Result, "Done.");
        bed.look();
        bed.answer(bed.now + DAY, false, Vec::new());
    }
    bed.write(Author::Worker, EntryKind::Result, "Another page.");
    bed.write(
        Author::Mission("other".into()),
        EntryKind::Message,
        "Ready.",
    );
    bed.look();
    assert_eq!(bed.mission.check_at, Some(first + HOUR));
    assert!(bed.mission.status_line.contains("hourly limit"));

    bed.write(Author::Person, EntryKind::Answer, "Go ahead.");
    bed.wait(WRITING - 1);
    assert!(bed.manager.turn.is_none());
    bed.wait(1);
    assert_eq!(bed.turn().id, 7);
    assert_eq!(bed.mission.status_line, "It goes on.");
    // The daemon stops before it gets a reply. The answer is still unread.
    bed.seen.turn = None;
    bed.look();
    assert!(bed.manager.turn.is_none());
    assert!(bed.mission.status_line.contains("hourly limit"));

    bed.write(Author::Person, EntryKind::Message, "Wait.");
    bed.wait(WRITING - 1);
    bed.write(Author::Person, EntryKind::Message, "Check the links first.");
    bed.wait(WRITING - 1);
    assert!(bed.manager.turn.is_none());
    bed.wait(1);
    assert_eq!(bed.turn().id, 8);
    bed.ends(Outcome::Limit);
    assert!(bed.manager.turn.is_none());
    assert_eq!(bed.mission.check_at, Some(first + 2 * MINUTE + HOUR));
    bed.wait(first + 2 * MINUTE + HOUR - bed.now);
    assert_eq!(bed.turn().id, 9);
    assert_eq!(bed.mission.status_line, "It goes on.");
}

#[test]
fn a_note_that_arrives_during_a_failed_turn_still_gets_one_try() {
    let mut bed = Bed::new();
    bed.wait(120);
    bed.fails();
    bed.fails();
    bed.write(Author::Person, EntryKind::Message, "Check the links.");
    bed.fails();
    assert_eq!(bed.manager.trouble.failed, 3);
    assert_eq!(bed.asks[0].key, FAILING);
    assert_eq!(bed.mission.check_at, Some(bed.now + WRITING));
    bed.wait(WRITING);
    assert_eq!(bed.turn().id, 4);
    bed.fails();
    assert_eq!(bed.mission.check_at, Some(bed.now + 2 * HOUR));
}

#[test]
fn an_edit_during_a_failure_gets_a_turn_when_the_worker_is_busy_again() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(REST);
    bed.fails();
    bed.fails();
    bed.does(W1, Doing::Working);
    bed.write(Author::Chat, EntryKind::Decision, "Changed the folder.");
    bed.fails();
    assert_eq!(bed.manager.trouble.failed, 3);
    assert_eq!(bed.mission.check_at, Some(bed.now + WRITING));
    bed.wait(WRITING);
    assert_eq!(bed.turn().read, bed.mission.last_line);
    bed.fails();
    assert_eq!(bed.mission.check_at, Some(bed.now + 2 * HOUR));
}

#[test]
fn a_persons_message_waits_for_usage_without_losing_its_turn() {
    let mut bed = Bed::new();
    bed.wait(120);
    for _ in 0..6 {
        bed.ends(Outcome::Limit);
    }
    let first = bed.now;
    bed.manager.reserve_at = Some(first);
    bed.seen.room = Room::Reserve(login("a"));
    bed.write(Author::Person, EntryKind::Message, "Wait.");
    bed.wait(WRITING);
    assert!(bed.manager.turn.is_none());
    assert_eq!(bed.mission.check_at, Some(first + RESERVE));
    bed.seen.room = Room::Free(login("b"));
    bed.look();
    assert_eq!(bed.turn().id, 7);
    assert!(!bed.turn().reserve);
}

#[test]
fn setting_the_clock_back_cannot_buy_a_seventh_turn() {
    let mut bed = Bed::new();
    bed.wait(120);
    let first = bed.now;
    for _ in 1..6 {
        bed.ends(Outcome::Limit);
    }
    // The daemon stopped during the sixth turn. A problem calls for another.
    bed.seen.turn = None;
    bed.now -= 2 * HOUR;
    bed.write(Author::Vapor, EntryKind::Problem, "A check failed.");
    bed.look();
    assert_eq!(bed.manager.turn, None);
    assert_eq!(bed.mission.check_at, Some(first + HOUR));
    bed.wait(first + HOUR - bed.now);
    assert_eq!(bed.turn().id, 7);
}

// [missions.stop]
#[test]
fn a_queued_manager_rechecks_until_before_spending_a_turn() {
    let mut bed = Bed::new();
    bed.now += 120;
    bed.mission.auto_stop = Some(vapor_proto::missions::StopPolicy {
        until: Some(bed.now + 1),
        max_checks: None,
    });
    bed.store(bed.view().plan().unwrap());
    let id = bed.turn().id;
    bed.seen.turn = Some(id);
    assert!(bed.view().begin(id).is_some());
    bed.now += 1;
    assert!(bed.view().begin(id).is_none());
    assert!(bed.manager.began.is_empty());
}

#[test]
fn a_turn_queued_on_fable_before_an_update_cannot_start() {
    let mut bed = Bed::new();
    bed.now += 120;
    bed.store(bed.view().plan().unwrap());
    let id = bed.turn().id;
    bed.seen.turn = Some(id);
    bed.manager.turn.as_mut().unwrap().model = Family::Fable;
    assert!(bed.view().begin(id).is_none());
    assert!(bed.manager.began.is_empty());
}

#[test]
fn a_queued_turn_spends_the_reserve_only_when_it_starts() {
    let mut bed = Bed::new();
    bed.now += 120;
    bed.seen.room = Room::Reserve(login("a"));
    bed.store(bed.view().plan().unwrap());
    let id = bed.turn().id;
    bed.seen.turn = Some(id);
    bed.now += MINUTE;
    for room in [
        Room::Empty { until: None },
        Room::Reserve(login("b")),
        Room::Free(login("a")),
    ] {
        bed.seen.room = room;
        assert!(bed.view().begin(id).is_none());
    }
    assert!(bed.manager.began.is_empty());
    assert_eq!(bed.manager.reserve_at, None);
    bed.seen.room = Room::Reserve(login("a"));
    bed.store(bed.view().begin(id).unwrap());
    assert_eq!(bed.manager.reserve_at, Some(bed.now));
    assert_eq!(bed.manager.began, [bed.now]);
    assert_eq!(bed.turn().since, bed.now);
    assert!(bed.view().begin(id).is_none());
}

#[test]
fn a_reserve_turn_still_counts_when_the_clock_is_restored() {
    let mut bed = Bed::checked();
    let first = bed.now;
    bed.now -= 8 * HOUR;
    bed.seen.room = Room::Reserve(login("a"));
    bed.write(Author::Vapor, EntryKind::Problem, "A check failed.");
    bed.look();
    assert!(bed.turn().reserve);
    bed.ends(Outcome::Limit);
    assert!(!bed.manager.may_use_reserve(bed.now - HOUR));
    bed.wait(8 * HOUR);
    assert_eq!(bed.manager.turn, None);
    assert_eq!(bed.mission.check_at, Some(first + 6 * HOUR));
    bed.wait(6 * HOUR);
    assert!(bed.turn().reserve);
}

#[test]
fn a_mission_uses_the_reserve_once_in_six_hours() {
    let mut bed = Bed::new();
    bed.seen.room = Room::Reserve(login("a"));
    bed.wait(120);
    assert!(bed.turn().reserve);
    bed.answer(0, false, Vec::new());
    assert_eq!(bed.mission.check_at, Some(bed.now + 5 * MINUTE));
    bed.wait(5 * MINUTE);
    assert_eq!(bed.manager.turn, None);
    assert_eq!(bed.mission.check_at, Some(T0 + 120 + 6 * HOUR));
    // Other room isn't held back.
    bed.seen.room = Room::Free(login("b"));
    bed.look();
    assert!(!bed.turn().reserve);
    bed.answer(0, false, Vec::new());
    bed.seen.room = Room::Reserve(login("a"));
    bed.wait(T0 + 120 + 6 * HOUR - bed.now);
    assert!(bed.turn().reserve);
}

#[test]
fn nothing_runs_while_every_login_is_empty() {
    let mut bed = Bed::new();
    let until = Some(T0 + 9 * HOUR);
    bed.seen.room = Room::Empty { until };
    bed.wait(120);
    assert_eq!(bed.manager.turn, None);
    assert_eq!(bed.mission.check_at, until);
    let state = bed.shown(false, SessionState::Done);
    assert_eq!(state, MissionState::WaitingForUsage { until });
    // The mission that waits longest goes first.
    bed.wait(HOUR);
    assert_eq!(bed.manager.empty.as_ref().unwrap().since, T0 + 120);
    bed.seen.room = Room::Free(login("a"));
    bed.look();
    assert!(bed.turn().id == 1 && bed.manager.empty.is_none());
}

#[test]
fn a_reset_that_nobody_knows_leaves_a_check_every_half_hour() {
    let mut bed = Bed::new();
    bed.seen.room = Room::Empty { until: None };
    bed.wait(120);
    bed.wait(600);
    assert_eq!(bed.mission.check_at, Some(T0 + 120 + HOUR / 2));
}

#[test]
fn a_worker_opens_under_one_key_until_it_is_settled() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    // A daemon that stops before it knows what came of this asks again under the same key.
    assert_eq!(bed.todo(), [open(W1, "w1", None)]);
    bed.wait(300);
    assert_eq!(bed.todo(), [open(W1, "w1", None)]);
    bed.does("s1", Doing::Opening);
    bed.opened(W1, Pane::Asked("s1".into()));
    bed.wait(119);
    assert!(bed.todo().is_empty());
    bed.wait(1);
    assert_eq!(bed.todo(), [settle(W1, Some("s1"))]);
    // Only now that it can't start any more is there another opening, of the same session.
    bed.opened(W1, Pane::Never("no client started".into()));
    assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some("s1"))]);
    assert_eq!(bed.manager.turn, None);
    bed.opened("m-1-w1-2", Pane::Never("no client started".into()));
    assert!(bed.todo().is_empty());
    assert_eq!(bed.last().kind, EntryKind::Problem);
    assert_eq!(bed.turn().why, "Something went wrong.");
    assert!(bed.asks.is_empty());
    assert!(bed.last().text.contains("no client started"));
}

#[test]
fn a_worker_without_a_login_waits_and_the_manager_hears_of_it_once() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    let idle = SessionState::Done;
    assert_eq!(bed.shown(false, idle), MissionState::Resting);
    let later = || Pane::Later("No login has room for Opus.".into());
    bed.opened(W1, later());
    let text = "w1 can't start yet: No login has room for Opus. Vapor keeps trying.";
    assert_eq!(
        (bed.last().kind, bed.last().text.as_str()),
        (EntryKind::Problem, text)
    );
    bed.wait(30);
    assert_eq!(bed.turn().why, "Something went wrong.");
    bed.answer(bed.now + DAY, false, Vec::new());
    let waiting = MissionState::WaitingForUsage { until: None };
    assert_eq!(bed.shown(false, idle), waiting);
    for _ in 0..20 {
        bed.wait(HOUR);
        assert_eq!(bed.todo(), [open(W1, "w1", None)]);
        bed.opened(W1, later());
    }
    assert_eq!(
        (bed.count(EntryKind::Problem), &bed.manager.turn),
        (1, &None)
    );
    bed.open("w1");
    bed.wait(60);
    assert_eq!(
        (bed.worker("w1").failed, bed.worker("w1").silent),
        (0, false)
    );
}

// [missions.recover]
#[test]
fn the_first_start_wait_is_safe_in_the_log_too() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.opened(W1, Pane::Stuck("No room.\nTOKEN=synthetic".into()));
    let problem = bed
        .log
        .iter()
        .find(|e| e.kind == EntryKind::Problem)
        .unwrap();
    assert!(problem.text.contains("No room. TOKEN=[redacted]"));
    assert!(!problem.text.contains("synthetic"));
    assert_eq!(problem.text.lines().count(), 1);
}

/// [missions.recover] The reason stays with the worker after its one notice leaves the log window.
#[test]
fn a_start_wait_keeps_the_latest_reason_until_the_worker_opens() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    let disk = "The worktree needs 20 MiB plus a 300 MiB reserve.";
    bed.opened(W1, Pane::Stuck(disk.into()));
    let saved = |bed: &Bed| serde_json::to_value(bed.worker("w1")).unwrap();
    assert_eq!(saved(&bed)["start_wait"], disk);
    bed.wait(30);
    bed.answer(bed.now + DAY, false, Vec::new());
    bed.manager = serde_json::from_value(serde_json::to_value(&bed.manager).unwrap()).unwrap();
    bed.wait(30);
    assert_eq!(saved(&bed)["start_wait"], disk);
    bed.opened(W1, Pane::Later("No login.\nTOKEN=hunter2".into()));
    assert_eq!(saved(&bed)["start_wait"], "No login. TOKEN=[redacted]");
    bed.opened(W1, Pane::Later("界".repeat(HEADLINE + 1)));
    let kept = saved(&bed);
    let reason = kept["start_wait"].as_str().unwrap();
    assert_eq!(reason.chars().count(), HEADLINE);
    assert!(reason.ends_with('…'));
    assert_eq!(bed.count(EntryKind::Problem), 1);
    assert_eq!(bed.worker("w1").failed, 0);
    bed.open("w1");
    assert!(saved(&bed).get("start_wait").is_none());
}

#[test]
fn a_failed_launch_does_not_repeat_an_old_start_wait() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.opened(W1, Pane::Later("No login has room.".into()));
    bed.opened(W1, Pane::Never("The client quit.".into()));
    assert_eq!(
        bed.worker("w1").failure.as_deref(),
        Some("The client quit.")
    );
    assert!(bed.worker("w1").start_wait.is_none());
}

#[test]
fn workers_that_git_holds_up_try_again_each_minute_and_look_at_the_folder_first() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.act(Author::Chat, start("Test it.")).unwrap();
    let both = [open(W1, "w1", None), open("m-1-w2", "w2", None)];
    let stuck = |bed: &mut Bed| {
        for key in [W1, "m-1-w2"] {
            bed.opened(key, Pane::Stuck("git worktree: fatal: it failed".into()));
        }
    };
    assert_eq!(bed.todo(), both);
    stuck(&mut bed);
    bed.wait(30);
    assert_eq!(bed.turn().why, "Something went wrong.");
    bed.answer(bed.now + DAY, false, Vec::new());
    for _ in 0..20 {
        // They don't lack usage, so the mission doesn't say that.
        let idle = SessionState::Done;
        assert_eq!(bed.shown(false, idle), MissionState::Resting);
        assert!(bed.todo().is_empty());
        bed.wait(60);
        assert_eq!(bed.todo(), both);
        stuck(&mut bed);
    }
    let problems = bed.count(EntryKind::Problem);
    assert_eq!((problems, &bed.manager.turn), (2, &None));
    assert_eq!(bed.worker("w1").failed, 0);

    // Git works again, and there is no commit that a copy could start from.
    bed.seen.folder = Folder::Shared { taken: false };
    bed.wait(60);
    assert_eq!(bed.todo(), both[..1]);

    // A daemon that stopped since then may have opened a pane for the other one.
    let stop = Act::Stop {
        session: "w2".into(),
    };
    bed.act(Author::Chat, stop).unwrap();
    assert!(bed.todo().contains(&settle("m-1-w2", None)));
    bed.does("m-1-w2", Doing::Working);
    bed.opened("m-1-w2", Pane::Started("m-1-w2".into()));
    assert!(bed.todo().contains(&close("m-1-w2")));
}

#[test]
fn a_chat_that_this_computer_holds_up_opens_a_minute_later() {
    let mut bed = Bed::checked();
    bed.does(CHAT, crashed());
    bed.look();
    let again = [open_chat("m-1-chat-2", Some(CHAT))];
    assert_eq!(bed.todo(), again);
    bed.opened("m-1-chat-2", Pane::Stuck("The disk is full".into()));
    assert!(bed.todo().is_empty());
    bed.wait(60);
    assert_eq!(bed.todo(), again);
}

#[test]
fn a_late_worker_that_runs_after_all_is_left_alone() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.does("s1", Doing::Opening);
    bed.opened(W1, Pane::Asked("s1".into()));
    bed.wait(120);
    bed.opened(W1, Pane::Started("s1".into()));
    assert_eq!(bed.worker("w1").stage, Stage::Open);
    assert!(bed.todo().is_empty());
}

// [missions.recover]
#[test]
fn a_crashed_worker_opens_again_once_and_then_the_manager_decides() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, crashed());
    bed.look();
    assert_eq!(bed.manager.turn, None);
    assert_eq!(bed.worker("w1").say.as_deref(), Some(CARRY_ON));
    bed.open("w1");
    assert_eq!(bed.worker("w1").say, None);
    bed.does(W1, crashed());
    bed.look();
    assert!(bed.todo().is_empty());
    assert!(bed.last().text.contains("it stopped with code 1"));
    assert_eq!(bed.turn().why, "Something went wrong.");
    // Its next failure counts from the start after it has finished something.
    bed.answer(
        bed.now + DAY,
        false,
        vec![tell("w1", "Try it with the old parser.")],
    );
    assert!(bed.todo().is_empty());
    bed.wait(30);
    bed.open("w1");
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    assert_eq!(bed.worker("w1").failed, 0);
}

// [missions.recover]
#[test]
fn failed_starts_and_resumes_give_the_manager_the_cause_and_wait_longer() {
    assert_eq!(retry_at(T0, u32::MAX), T0 + 6 * HOUR);
    for resume in [false, true] {
        let mut bed = Bed::checked();
        if resume {
            bed.hire();
            bed.does(W1, Doing::Closed(How::Lost));
            bed.look();
        } else {
            bed.act(Author::Chat, start("Fix it.")).unwrap();
            bed.wait(WRITING);
        }
        for attempt in 1..=3 {
            let key = bed.worker("w1").key.clone();
            bed.does(
                W1,
                Doing::Closed(How::LaunchFailed("Client missing".into())),
            );
            bed.opened(&key, Pane::Asked(W1.into()));
            assert_eq!(bed.worker("w1").failed, attempt);
            if attempt == 1 {
                assert!(bed.asks.is_empty());
                assert_eq!(bed.todo().len(), 1);
                continue;
            }
            assert!(bed.todo().is_empty());
            assert!(bed.asks.is_empty());
            let report = &bed.last().text;
            assert!(report.contains("w1") && report.contains("Client missing"));
            assert!(bed.turn().repair);
            bed.answer(bed.now + DAY, false, vec![tell("w1", "Try again.")]);
            let delay = if attempt == 2 { 30 } else { 60 };
            assert_eq!(bed.mission.check_at, Some(bed.now + delay));
            bed.wait(delay - 1);
            assert!(bed.todo().is_empty());
            bed.wait(1);
            assert_eq!(bed.todo().len(), 1);
        }
        bed.open("w1");
        bed.finishes(W1, "t1", "Done.");
        bed.wait(20);
        assert_eq!(bed.worker("w1").failed, 0);
        assert!(bed.asks.is_empty());
    }
}

#[test]
fn a_retry_waits_across_restart_without_holding_the_folder() {
    let mut bed = Bed::checked();
    bed.seen.folder = Folder::Shared { taken: false };
    bed.hire();
    bed.does(W1, crashed());
    bed.look();
    bed.opened("m-1-w1-2", Pane::Never("No client started.".into()));
    bed.answer(
        bed.now + DAY,
        false,
        vec![tell("w1", "Retry."), start("Other work.")],
    );
    let (manager, lost) = Manager::read(&bed.manager.json(), 0);
    assert!(lost.is_none());
    bed.manager = manager;
    assert_eq!(bed.todo(), [open("m-1-w2", "w2", None)]);
    bed.wait(30);
    assert_eq!(bed.worker("w1").stage, Stage::Queued);
}

#[test]
fn a_finished_turn_is_logged_once_and_wakes_the_manager() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "The page is right.");
    bed.wait(19);
    assert_eq!(bed.count(EntryKind::Result), 0, "it may go on by itself");
    bed.wait(1);
    assert_eq!(bed.last().text, "The page is right.");
    assert_eq!(bed.last().session.as_deref(), Some(W1));
    assert_eq!(bed.turn().why, "A worker finished.");
    bed.answer(bed.now + DAY, false, Vec::new());
    bed.wait(HOUR);
    assert_eq!(bed.count(EntryKind::Result), 1);
}

/// The filter wouldn't know half of a password, so it comes before each cut.
#[test]
fn a_cut_leaves_no_half_password_in_the_log() {
    let key = "Kf8sQz2LmX9vTb4R";
    let long = |most: usize| format!("{} {key} ends it.", "x".repeat(most - 10));
    let mut bed = Bed::checked();
    let name = bed.act(Author::Chat, start(&long(HEADLINE))).unwrap();
    bed.open(&name.unwrap());
    bed.wait(60);
    bed.finishes(W1, "t1", &long(RESULT));
    bed.wait(20);
    assert_eq!(bed.last().text.chars().count(), RESULT);
    bed.act(Author::Chat, tell("w1", &long(HEADLINE))).unwrap();
    let half = bed.log.iter().filter(|e| e.text.contains(&key[..6]));
    let half: Vec<_> = half.collect();
    assert!(half.is_empty(), "{half:#?}");
}

/// Every session can read the status of every mission.
#[test]
fn a_status_has_no_password() {
    let mut bed = Bed::new();
    bed.wait(120);
    let answer = ManagerAnswer {
        totals: Some(Default::default()),
        status: "It runs with TOKEN=hunter2.".into(),
        next_check: String::new(),
        done: false,
        actions: Vec::new(),
    };
    bed.ends(Outcome::Answer(answer, T0 + DAY));
    assert_eq!(bed.mission.status_line, "It runs with TOKEN=[redacted].");
}

// [missions.list] Keep the end of the update available if the manager
// exceeds the space on the list, without creating another log entry.
#[test]
fn mission_summary_keeps_the_next_step_in_the_log_after_a_long_update() {
    for size in [HEADLINE + 10, RESULT + 10] {
        let mut bed = Bed::new();
        bed.wait(120);
        let answer = ManagerAnswer {
            totals: Some(Default::default()),
            status: format!(
                "{}\nTOKEN=example-value\nVerify the upload.",
                "界".repeat(size)
            ),
            next_check: String::new(),
            done: false,
            actions: Vec::new(),
        };
        let notes = bed.count(EntryKind::Note);
        bed.ends(Outcome::Answer(answer, T0 + DAY));
        assert_eq!(bed.count(EntryKind::Note), notes + 1);
        assert_eq!(bed.mission.status_line.chars().count(), HEADLINE);
        assert!(bed.mission.status_line.ends_with('…'));
        let note = bed.last();
        assert_eq!(
            (note.author.clone(), note.kind),
            (Author::Manager, EntryKind::Note)
        );
        assert!(!note.text.contains("example-value"));
        if size < RESULT {
            assert!(note.text.ends_with("TOKEN=[redacted] Verify the upload."));
        } else {
            assert!(note.text.ends_with('…'));
            assert_eq!(note.text.chars().count(), RESULT);
        }
    }
}

// [missions.list] Two updates can share every visible character and
// disagree about the outcome after the cut.
#[test]
fn mission_summary_keeps_a_changed_conclusion_after_the_same_headline() {
    let mut bed = Bed::new();
    bed.wait(120);
    let prefix = "Output from the upload. ".repeat(12);
    let notes = bed.count(EntryKind::Note);
    for (i, conclusion) in ["Retry in an hour.", "The retry worked."]
        .iter()
        .enumerate()
    {
        let answer = ManagerAnswer {
            totals: Some(Default::default()),
            status: format!("{prefix}{conclusion}"),
            next_check: String::new(),
            done: false,
            actions: Vec::new(),
        };
        let next = bed.now + HOUR;
        bed.ends(Outcome::Answer(answer, next));
        assert_eq!(bed.mission.status_line, head(&prefix, HEADLINE));
        assert_eq!(bed.count(EntryKind::Note), notes + i + 1);
        assert!(bed.last().text.ends_with(conclusion));
        bed.wait(HOUR);
    }
}

/// The store writes a question and its answer as one entry, in the person's name. A worker
/// wrote the question.
#[test]
fn a_model_reads_only_the_passwords_that_the_person_or_the_chat_wrote() {
    use EntryKind::{Answer, Message, Note};
    for (author, kind, text) in [
        (Author::Person, Message, "Use TOKEN=theirs."),
        (Author::Chat, Note, "Use TOKEN=theirs."),
        (Author::Worker, Note, "It has TOKEN=hunter2."),
        (
            Author::Person,
            Answer,
            "Is it TOKEN=hunter2?\n\nAnswer: No, TOKEN=theirs.",
        ),
        // The worker's own words look like an answer.
        (
            Author::Person,
            Answer,
            "Right?\n\nAnswer: TOKEN=hunter2\n\nAnswer: No, TOKEN=theirs.",
        ),
        (
            Author::Person,
            Answer,
            "Right?\n\nAnswer: TOKEN=hunter2\n\n\
             The person closed this question without an answer.",
        ),
    ] {
        let entry = Entry {
            seq: 1,
            at: T0,
            author,
            kind,
            text: text.into(),
            session: None,
            key: None,
        };
        let read = for_a_model(&entry);
        assert!(!read.contains("hunter2"), "{read}");
        let theirs = |text: &str| text.contains("TOKEN=theirs");
        assert_eq!(theirs(&read), theirs(text), "{read}");
    }
}

/// A worker writes the options of its question, and the person can pick one. The worker gets the
/// answer itself.
#[test]
fn a_model_reads_no_password_in_the_answer_to_a_worker() {
    let picked = |session: Option<&str>| {
        for_a_model(&Entry {
            seq: 1,
            at: T0,
            author: Author::Person,
            kind: EntryKind::Answer,
            text: "Which login?\n\nAnswer: TOKEN=hunter2".into(),
            session: session.map(Into::into),
            key: None,
        })
    };
    let hidden = "Which login?\n\nAnswer: TOKEN=[redacted]";
    assert_eq!(picked(Some(W1)), hidden);
    // The manager asks for itself, and it wrote these options.
    assert!(picked(None).ends_with("TOKEN=hunter2"));
}

#[test]
fn the_result_that_a_worker_wrote_is_enough() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.write_about(
        Author::Worker,
        EntryKind::Result,
        "Two links fixed.",
        Some(W1.into()),
    );
    bed.look();
    assert_eq!(bed.manager.turn, None, "it still works");
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    assert_eq!(bed.count(EntryKind::Result), 1);
    assert_eq!(bed.turn().why, "A worker finished.");
}

#[test]
fn a_result_read_before_the_worker_rests_needs_no_second_turn() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.write_about(
        Author::Worker,
        EntryKind::Result,
        "Two links fixed.",
        Some(W1.into()),
    );
    let result = bed.last().seq;
    bed.finishes(W1, "t1", "Done.");
    bed.wait(2);
    assert_eq!(bed.turn().why, "A worker finished.");
    bed.answer(bed.now + DAY, false, Vec::new());
    assert_eq!(bed.mission.read_to, result);
    bed.wait(REST - 2);
    assert_eq!(bed.count(EntryKind::Result), 1);
    assert!(!bed.worker("w1").owes);
    assert!(bed.manager.turn.is_none());

    bed.act(Author::Chat, tell("w1", "Next page.")).unwrap();
    bed.delivered();
    bed.does(W1, Doing::Working);
    bed.look();
    bed.finishes(W1, "t2", "Next page done.");
    bed.wait(REST);
    assert_eq!(bed.count(EntryKind::Result), 2);
    assert_eq!(bed.last().text, "Next page done.");
}

#[test]
fn a_follow_up_before_rest_starts_with_no_result_of_its_own() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.write_about(Author::Worker, EntryKind::Result, "First.", Some(W1.into()));
    bed.finishes(W1, "t1", "Done.");
    bed.wait(2);
    bed.answer(bed.now + DAY, false, vec![tell("w1", "Next page.")]);
    bed.wait(REST);
    assert_eq!(bed.count(EntryKind::Result), 1);
    assert!(bed.worker("w1").owes);
    bed.delivered();
    bed.does(W1, Doing::Working);
    bed.look();
    bed.finishes(W1, "t2", "Second.");
    bed.wait(REST);
    assert_eq!(bed.count(EntryKind::Result), 2);
    assert_eq!(bed.last().text, "Second.");
}

#[test]
fn unread_results_of_earlier_turns_do_not_hide_the_next_answer() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.seen.room = Room::Empty { until: None };
    bed.write_about(Author::Worker, EntryKind::Result, "First.", Some(W1.into()));
    for (turn, answer) in [("t1", "Done."), ("t2", "Second."), ("t3", "Third.")] {
        bed.finishes(W1, turn, answer);
        bed.wait(REST);
        bed.does(W1, Doing::Working);
        bed.look();
    }
    assert_eq!(bed.count(EntryKind::Result), 3);
    assert_eq!(bed.last().text, "Third.");
}

#[test]
fn a_worker_that_ends_without_finishing_is_a_problem() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, Doing::Closed(How::Quit));
    bed.look();
    assert_eq!(bed.last().text, "w1 ended without finishing its work.");
    assert_eq!(bed.turn().why, "Something went wrong.");

    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.does(W1, Doing::Closed(How::Quit));
    bed.look();
    assert_eq!(bed.last().text, "Done.");
    assert_eq!(bed.count(EntryKind::Problem), 0);
}

// [missions.recover]
#[test]
fn a_silent_worker_is_reported_once() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.session(W1).silent = SILENT - 1;
    bed.look();
    assert_eq!(bed.count(EntryKind::Problem), 0);
    bed.session(W1).silent = SILENT;
    bed.look();
    assert_eq!(bed.turn().why, "Something went wrong.");
    bed.wait(60);
    assert_eq!(bed.count(EntryKind::Problem), 1);
    bed.session(W1).silent = 0;
    bed.look();
    bed.session(W1).silent = SILENT;
    bed.look();
    assert_eq!(bed.count(EntryKind::Problem), 2);
}

#[test]
fn a_worker_that_never_began_is_silent_too() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, Doing::Idle { since: bed.now });
    bed.session(W1).silent = SILENT;
    bed.look();
    assert_eq!(bed.count(EntryKind::Problem), 1);
}

#[test]
fn a_failed_check_is_reported_once() {
    let mut bed = Bed::checked();
    bed.hire();
    let (first, second) = (Some("7/1"), Some("7/2"));
    // The last one fails like the one before, and there was a fix in between.
    let cases = [(first, 1), (first, 1), (second, 2), (None, 2), (second, 3)];
    for (key, problems) in cases {
        bed.session(W1).landing = key.map(|key| (key.into(), "The build failed.".into()));
        bed.wait(60);
        assert_eq!(bed.count(EntryKind::Problem), problems);
    }
    assert_eq!(bed.last().text, "w1: The build failed.");
}

#[test]
fn text_is_typed_and_otherwise_opens_the_conversation_again() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    bed.answer(
        bed.now + DAY,
        false,
        vec![tell("w1", "Now the\nnext page.")],
    );
    let typed = Do::Type {
        session: W1.into(),
        key: "mission/m-1/1".into(),
        text: "Now the\nnext page.".into(),
    };
    assert_eq!(bed.todo(), [typed]);
    bed.wait(119);
    assert_eq!(bed.todo().len(), 1);
    // No turn started. Its pane closes first, so there are never two.
    bed.wait(1);
    assert_eq!(bed.todo(), [close(W1)]);
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
    assert_eq!(bed.worker("w1").say.as_deref(), Some("Now the\nnext page."));
    let person = |e: &&Entry| e.author == Author::Person;
    assert_eq!(bed.log.iter().filter(person).count(), 1, "nobody closed it");
}

#[test]
fn only_the_turn_after_delivery_finishes_an_instruction() {
    for lost in [false, true] {
        let mut bed = Bed::checked();
        bed.hire();
        bed.finishes(W1, "t1", "Done.");
        bed.wait(20);
        bed.answer(bed.now + DAY, false, vec![tell("w1", "Now the next page.")]);
        bed.delivered();
        bed.wait(300);
        assert!(bed.todo().is_empty());
        assert!(bed.worker("w1").owes);
        bed.finishes(W1, "t2", "Done again.");
        if lost {
            bed.does(W1, Doing::Closed(How::Lost));
        }
        bed.wait(REST);
        assert!(!bed.worker("w1").owes);
        assert_eq!((bed.worker("w1").tell.as_ref(), bed.todo()), (None, vec![]));
    }
}

// [missions.recover]
#[test]
fn a_persons_turn_cannot_take_an_instruction_that_never_reached_the_worker() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(REST);
    bed.act(Author::Chat, tell("w1", "Next page.")).unwrap();
    let pending = bed.todo();
    assert!(matches!(pending[..], [Do::Type { .. }]));
    bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    bed.does(W1, Doing::Working);
    bed.wait(TYPED + 1);
    bed.finishes(W1, "manual", "Other work.");
    bed.wait(REST);
    assert_eq!(bed.todo(), pending);
    bed.delivered();
    bed.does(W1, Doing::Working);
    bed.look();
    bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    bed.does(W1, Doing::Closed(How::Lost));
    bed.look();
    assert!(bed.worker("w1").owes);
    assert_eq!(bed.worker("w1").say.as_deref(), Some(CARRY_ON));
}

fn with_claimed_instruction() -> Bed {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "first", "Done.");
    bed.wait(REST);
    bed.act(Author::Chat, tell("w1", "Read the page.")).unwrap();
    assert!(matches!(bed.todo()[..], [Do::Type { .. }]));
    bed.manager.workers[0].tell.as_mut().unwrap().claimed = true;
    bed
}

// [missions.recover] A slow client can finish after its last frame showed the draft.
#[test]
fn an_uncertain_enter_never_repeats_the_instruction() {
    for after in [false, true] {
        let mut bed = with_claimed_instruction();
        if !after {
            let (step, _) = bed
                .view()
                .act(&Author::Chat, &tell("w1", "Check links."))
                .unwrap();
            save_during_claim(&mut bed, step);
        }
        // The receipt survives a daemon restart. It does not prove delivery.
        let mut saved: serde_json::Value = serde_json::from_str(&bed.manager.json()).unwrap();
        saved["workers"][0]["tell"]["uncertain"] = true.into();
        bed.manager = Manager::decode(&saved.to_string()).unwrap();
        bed.does(W1, Doing::Working);
        bed.look();
        assert!(bed.todo().is_empty());
        bed.finishes(W1, "next", "I read the page.");
        bed.wait(REST);
        if after {
            bed.wait(TYPED + 1);
            assert!(bed.todo().is_empty());
            assert!(bed.worker("w1").tell.is_none());
            bed.act(Author::Chat, tell("w1", "Check links.")).unwrap();
        }
        assert_eq!(bed.count(EntryKind::Problem), 1);
        assert!(bed.log.iter().any(|e| e.text == "I read the page."));
        assert_eq!(
            bed.todo(),
            [Do::Type {
                session: W1.into(),
                key: "mission/m-1/2".into(),
                text: "Check links.".into(),
            }]
        );
        bed.delivered();
        bed.wait(TYPED + 1);
        assert!(bed.todo().is_empty());
        assert_eq!(bed.count(EntryKind::Problem), 1);
    }
}

// [missions.recover] A late receipt can arrive as the old pane closes.
#[test]
fn an_uncertain_enter_while_closing_keeps_only_later_words() {
    for later in [false, true] {
        let mut bed = with_claimed_instruction();
        bed.manager.workers[0].tell.as_mut().unwrap().claimed = false;
        bed.wait(TYPED);
        assert_eq!(bed.todo(), [close(W1)]);
        if later {
            bed.act(Author::Chat, tell("w1", "Check links.")).unwrap();
        }
        bed.manager.workers[0].tell.as_mut().unwrap().uncertain = true;
        // Rex has the close request. The previous pane is visible for another look.
        bed.look();
        assert_eq!(bed.todo(), [close(W1)]);
        bed.finishes(W1, "next", "I read the page.");
        bed.does(W1, Doing::Closed(How::Person));
        bed.look();
        assert!(bed.log.iter().any(|e| e.text == "I read the page."));
        assert_eq!(bed.count(EntryKind::Problem), 1);
        if later {
            assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
            assert_eq!(bed.worker("w1").say.as_deref(), Some("Check links."));
        } else {
            assert!(bed.todo().is_empty());
            assert!(bed.worker("w1").say.is_none());
        }
    }
}

// Claims come from the wrapper on each read, not from the stored manager.
fn save_during_claim(bed: &mut Bed, mut step: Step) {
    step.manager = Manager::decode(&step.manager.json()).unwrap();
    bed.store(step);
    let pending = bed.manager.workers[0]
        .tell
        .as_mut()
        .expect("lost delivery key");
    assert_eq!(pending.key, "mission/m-1/1");
    pending.claimed = true;
}

// [missions.recover] A receipt can arrive after the timeout but before the old pane closes.
#[test]
fn worker_timeout_rechecks_the_receipt_before_reopening() {
    for delivered in [true, false] {
        for follow_up in [None, Some("before"), Some("during")] {
            let mut bed = with_claimed_instruction();
            if follow_up == Some("before") {
                let (step, _) = bed
                    .view()
                    .act(&Author::Chat, &tell("w1", "Check links."))
                    .unwrap();
                save_during_claim(&mut bed, step);
            }
            // The claim expired. No receipt was visible when the manager saved the close.
            bed.manager.workers[0].tell.as_mut().unwrap().claimed = false;
            bed.wait(TYPED);
            assert_eq!(bed.todo(), [close(W1)]);
            if follow_up == Some("during") {
                bed.act(Author::Chat, tell("w1", "Check links.")).unwrap();
            }
            bed.manager = Manager::decode(&bed.manager.json()).unwrap();
            let pending = bed.manager.workers[0]
                .tell
                .as_mut()
                .expect("lost delivery key");
            assert_eq!(pending.key, "mission/m-1/1");
            assert!(pending.at.is_some());
            pending.delivered = delivered;
            bed.does(W1, Doing::Closed(How::Person));
            bed.look();
            assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
            let expected = match (delivered, follow_up.is_some()) {
                (true, true) => "Check links.",
                (true, false) => CARRY_ON,
                (false, true) => "Read the page.\nCheck links.",
                (false, false) => "Read the page.",
            };
            assert_eq!(bed.worker("w1").say.as_deref(), Some(expected));
        }
    }
}

// [missions.recover]
#[test]
fn a_live_claim_keeps_a_second_instruction_separate_until_the_receipt() {
    for delivered in [true, false] {
        let mut bed = with_claimed_instruction();
        for next in ["Check links.", "Write back."] {
            let (step, _) = bed.view().act(&Author::Chat, &tell("w1", next)).unwrap();
            save_during_claim(&mut bed, step);
            assert!(bed.todo().is_empty());
        }
        let pending = bed.manager.workers[0].tell.as_mut().unwrap();
        pending.claimed = false;
        pending.delivered = delivered;
        bed.look();
        let expected = if delivered {
            "Check links.\nWrite back."
        } else {
            "Read the page.\nCheck links.\nWrite back."
        };
        assert_eq!(
            bed.todo(),
            [Do::Type {
                session: W1.into(),
                key: "mission/m-1/2".into(),
                text: expected.into(),
            }]
        );
    }
}

// [missions.recover] [missions.start-once]
#[test]
fn a_live_claim_follow_up_survives_a_schedule_tick_while_the_folder_is_taken() {
    for delivered in [true, false] {
        let mut bed = with_claimed_instruction();
        bed.manager.workers[0].scheduled = true;
        let (step, _) = bed
            .view()
            .act(&Author::Chat, &tell("w1", "Check links."))
            .unwrap();
        save_during_claim(&mut bed, step);
        let pending = bed.manager.workers[0].tell.as_mut().unwrap();
        pending.claimed = false;
        pending.delivered = delivered;
        // A turn finishes while another worker holds the shared directory.
        bed.seen.folder = Folder::Shared { taken: true };
        bed.mission.every_secs = Some(HOUR);
        bed.mission.run_at = Some(bed.now + REST);
        bed.finishes(W1, "second", "Done.");
        bed.wait(REST);
        assert_eq!(bed.manager.hired, 1, "replaced a worker with pending words");
        assert!(bed.todo().is_empty());
        bed.seen.folder = Folder::Shared { taken: false };
        bed.look();
        let words = if delivered {
            "Check links."
        } else {
            "Read the page.\nCheck links."
        };
        assert_eq!(
            bed.todo(),
            [Do::Type {
                session: W1.into(),
                key: "mission/m-1/2".into(),
                text: words.into(),
            }]
        );
    }
}

// [missions.recover]
#[test]
fn a_live_claim_result_from_the_archived_pane_cannot_finish_a_failed_reopen() {
    for crash in [crashed(), Doing::Closed(How::Lost)] {
        let mut bed = with_claimed_instruction();
        let (step, _) = bed
            .view()
            .act(&Author::Chat, &tell("w1", "Check links."))
            .unwrap();
        save_during_claim(&mut bed, step);
        bed.finishes(W1, "second", "Read the page.");
        bed.mission.status = Status::Archived;
        let step = bed.view().look().unwrap();
        save_during_claim(&mut bed, step);
        bed.does(W1, Doing::Closed(How::Person));
        bed.mission.status = Status::Active;
        if let Some(step) = bed.view().look() {
            save_during_claim(&mut bed, step);
        }
        let pending = bed.manager.workers[0].tell.as_mut().unwrap();
        pending.claimed = false;
        pending.delivered = true;
        bed.look();
        assert!(bed.todo().contains(&open("m-1-w1-2", "w1", Some(W1))));
        // The new pane died before it started its turn. The transcript
        // ends with the old pane's answer, which cannot settle the new work.
        bed.does(W1, crash);
        bed.opened("m-1-w1-2", Pane::Asked(W1.into()));
        assert!(bed.todo().contains(&open("m-1-w1-3", "w1", Some(W1))));
        assert_eq!(bed.worker("w1").say.as_deref(), Some("Check links."));
    }
}

// [missions.stop] [missions.recover]
#[test]
fn a_live_claim_can_settle_after_archiving_closes_the_pane() {
    for delivered in [true, false] {
        let mut bed = with_claimed_instruction();
        bed.mission.status = Status::Archived;
        let step = bed.view().look().unwrap();
        save_during_claim(&mut bed, step);
        assert_eq!(bed.todo(), [close(CHAT), close(W1)]);
        bed.does(CHAT, Doing::Closed(How::Person));
        bed.does(W1, Doing::Closed(How::Person));
        if let Some(step) = bed.view().look() {
            save_during_claim(&mut bed, step);
        }
        assert!(bed.busy);
        let pending = bed.manager.workers[0].tell.as_mut().unwrap();
        pending.claimed = false;
        pending.delivered = delivered;
        bed.look();
        assert!(bed.todo().is_empty());
        bed.set(Status::Active);
        assert!(bed.todo().contains(&open("m-1-w1-2", "w1", Some(W1))));
        let expected = if delivered {
            CARRY_ON
        } else {
            "Read the page."
        };
        assert_eq!(bed.worker("w1").say.as_deref(), Some(expected));
    }
}

// [missions.recover]
#[test]
fn a_live_claim_settles_before_another_instruction_or_a_reopen() {
    for delivered in [true, false] {
        for reopen in [true, false] {
            let mut bed = with_claimed_instruction();
            let (step, _) = bed
                .view()
                .act(&Author::Chat, &tell("w1", "Check links."))
                .unwrap();
            save_during_claim(&mut bed, step);
            if reopen {
                bed.mission.status = Status::Archived;
                let step = bed.view().look().unwrap();
                save_during_claim(&mut bed, step);
                bed.does(W1, Doing::Closed(How::Person));
                bed.mission.status = Status::Active;
                if let Some(step) = bed.view().look() {
                    save_during_claim(&mut bed, step);
                }
                // Only the worker has closed. The chat is still closing.
                assert_eq!(bed.todo(), [close(CHAT)]);
            }
            let pending = bed.manager.workers[0].tell.as_mut().unwrap();
            pending.claimed = false;
            pending.delivered = delivered;
            let words = if delivered {
                "Check links."
            } else {
                "Read the page.\nCheck links."
            };
            if reopen {
                bed.look();
                assert_eq!(bed.todo(), [close(CHAT), open("m-1-w1-2", "w1", Some(W1))]);
                assert_eq!(bed.worker("w1").say.as_deref(), Some(words));
            } else {
                bed.act(Author::Chat, tell("w1", "Write back.")).unwrap();
                assert_eq!(
                    bed.todo(),
                    [Do::Type {
                        session: W1.into(),
                        key: "mission/m-1/2".into(),
                        text: format!("{words}\nWrite back."),
                    }]
                );
            }
        }
    }
}

#[test]
fn a_result_can_reach_the_daemon_before_the_delivery_receipt() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "first", "Done.");
    bed.wait(REST);
    bed.act(Author::Chat, tell("w1", "Next page.")).unwrap();
    bed.manager.workers[0].tell.as_mut().unwrap().claimed = true;
    bed.finishes(W1, "next", "Done again.");
    bed.wait(REST);
    assert!(bed.todo().is_empty());
    let tell = bed.manager.workers[0].tell.as_mut().unwrap();
    assert_eq!(tell.after.as_deref(), Some("first"));
    tell.claimed = false;
    tell.delivered = true;
    bed.look();
    let worker = bed.worker("w1");
    assert!(!worker.owes && worker.tell.is_none());
}

#[test]
fn text_that_was_typed_right_after_a_turn_keeps_the_folder() {
    let mut bed = Bed::checked();
    bed.seen.folder = Folder::Shared { taken: false };
    bed.hire();
    bed.act(Author::Chat, tell("w1", "Now the next page."))
        .unwrap();
    bed.act(Author::Chat, start("Second.")).unwrap();
    bed.finishes(W1, "t1", "Done.");
    bed.look();
    assert!(matches!(bed.todo()[..], [Do::Type { .. }]));
    bed.wait(20);
    assert_eq!(bed.count(EntryKind::Result), 1);
    assert_eq!(bed.worker("w2").stage, Stage::Queued);
}

#[test]
fn text_that_cant_be_typed_opens_the_conversation_again_at_once() {
    for text in ["Look at @docs/install.md.", &"a".repeat(600)] {
        let mut bed = Bed::checked();
        bed.hire();
        bed.finishes(W1, "t1", "Done.");
        bed.wait(20);
        bed.act(Author::Chat, tell("w1", text)).unwrap();
        assert_eq!(bed.todo(), [close(W1)]);
    }
}

#[test]
fn text_waits_while_a_worker_works_and_survives_a_crash() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.act(Author::Chat, tell("w1", "Read the log first."))
        .unwrap();
    assert!(bed.todo().is_empty());
    bed.does(W1, crashed());
    bed.look();
    let say = bed.worker("w1").say.as_deref();
    assert_eq!(say, Some("Read the log first."));
}

#[test]
fn text_for_a_worker_whose_client_is_gone_opens_it_again() {
    for how in [How::Crashed("signal 9".into()), How::Quit, How::Lost] {
        let mut bed = Bed::checked();
        bed.hire();
        bed.finishes(W1, "t1", "Done.");
        bed.wait(20);
        bed.does(W1, Doing::Closed(how));
        bed.act(Author::Chat, tell("w1", "One more page.")).unwrap();
        assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
        assert_eq!(bed.worker("w1").say.as_deref(), Some("One more page."));
    }
}

#[test]
fn text_for_a_worker_that_never_ran_joins_its_brief() {
    let mut bed = Bed::checked();
    bed.seen.rex = false;
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.act(Author::Chat, tell("w1", "Both pages.")).unwrap();
    assert_eq!(bed.worker("w1").brief, "Fix it.\n\nBoth pages.");
}

#[test]
fn a_worker_that_is_told_something_while_it_closes_comes_back() {
    let mut bed = Bed::checked();
    bed.hire();
    let stop = Act::Stop {
        session: "w1".into(),
    };
    bed.act(Author::Chat, stop).unwrap();
    bed.act(Author::Chat, tell("w1", "One more page.")).unwrap();
    assert_eq!(bed.todo(), [close(W1)]);
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
}

#[test]
fn only_the_person_brings_back_what_the_person_closed() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    bed.wait(30);
    assert_eq!(bed.turn().why, "The person decided something.");
    bed.answer(bed.now + DAY, false, vec![tell("w1", "Go on.")]);
    let why = "The person closed w1. Ask before its work starts again.";
    assert_eq!(bed.manager.trouble.why, why);
    assert!(bed.todo().is_empty());
    bed.act(Author::Chat, tell("w1", "Go on.")).unwrap();
    assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
}

#[test]
fn a_worker_that_the_person_opens_again_is_a_worker_again() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    bed.does(W1, Doing::Working);
    bed.look();
    assert_eq!(bed.worker("w1").stage, Stage::Open);
}

#[test]
fn reopening_a_failed_worker_idle_leaves_the_folder_free() {
    let mut bed = Bed::checked();
    bed.seen.folder = Folder::Shared { taken: false };
    bed.hire();
    bed.does(W1, crashed());
    bed.look();
    bed.open("w1");
    bed.does(W1, crashed());
    bed.look();
    bed.answer(bed.now + DAY, false, Vec::new());

    // The person opened the pane without asking the worker to try again.
    bed.does(W1, Doing::Idle { since: bed.now });
    bed.look();
    assert_eq!(bed.worker("w1").stage, Stage::Open);
    assert_eq!(bed.worker("w1").failed, 2);
    assert!(!bed.in_folder());
    bed.act(Author::Chat, start("Other work.")).unwrap();
    assert_eq!(bed.todo(), [open("m-1-w2", "w2", None)]);
}

#[test]
fn a_stopped_worker_closes_also_while_its_pane_opens() {
    let mut bed = Bed::checked();
    let stop = || Act::Stop {
        session: "w1".into(),
    };
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.act(Author::Chat, stop()).unwrap();
    assert_eq!(bed.todo(), [settle(W1, None)]);
    bed.does("s1", Doing::Opening);
    bed.opened(W1, Pane::Asked("s1".into()));
    assert_eq!(bed.todo(), [close("s1")]);
    bed.does("s1", Doing::Closed(How::Person));
    bed.look();
    assert!(bed.todo().is_empty());
    assert_eq!(
        bed.act(Author::Chat, stop()),
        Err("That changes nothing.".into())
    );
}

#[test]
fn a_mission_has_so_many_workers_at_once() {
    let mut bed = Bed::checked();
    bed.mission.max_workers = 2;
    bed.hire();
    bed.hire();
    bed.act(Author::Chat, start("Third.")).unwrap();
    assert_eq!(bed.worker("w3").stage, Stage::Queued);
    bed.finishes(W1, "t1", "Done.");
    bed.wait(30);
    // The manager reads the result first. It may have more for this worker.
    assert_eq!(bed.worker("w1").stage, Stage::Open);
    bed.answer(bed.now + DAY, false, Vec::new());
    assert_eq!(bed.todo(), [close(W1)]);
    assert_eq!(bed.worker("w3").stage, Stage::Queued);
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    assert_eq!(bed.todo(), [open("m-1-w3", "w3", None)]);
}

#[test]
fn without_git_one_worker_at_a_time_uses_the_folder() {
    let mut bed = Bed::checked();
    bed.seen.folder = Folder::Shared { taken: true };
    bed.act(Author::Chat, start("First.")).unwrap();
    assert!(bed.todo().is_empty(), "another mission's worker is in it");
    bed.seen.folder = Folder::Shared { taken: false };
    bed.look();
    bed.open("w1");
    bed.act(Author::Chat, start("Second.")).unwrap();
    assert!(bed.todo().is_empty());
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    assert_eq!(bed.todo(), [open("m-1-w2", "w2", None)]);
    bed.act(Author::Chat, tell("w1", "One more page.")).unwrap();
    assert_eq!(bed.todo(), [open("m-1-w2", "w2", None)]);
}

#[test]
fn pending_starts_share_the_new_folder_one_at_a_time() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("First.")).unwrap();
    bed.act(Author::Chat, start("Second.")).unwrap();
    assert_eq!(bed.todo().len(), 2);
    bed.mission.folder = "/shared".into();
    bed.seen.folder = Folder::Shared { taken: false };
    assert_eq!(bed.todo(), [open("m-1-w1", "w1", None)]);
    bed.open("w1");
    assert!(bed.todo().is_empty());
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    assert_eq!(bed.todo(), [open("m-1-w2", "w2", None)]);
}

#[test]
fn a_follow_up_uses_the_workers_folder_after_a_move() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    bed.mission.folder = "/new".into();
    bed.seen.folder = Folder::Shared { taken: false };
    bed.session(W1).elsewhere = Some(("/work/docs".into(), true));
    bed.act(Author::Chat, tell("w1", "One more page.")).unwrap();
    assert!(bed.todo().is_empty());

    bed.seen.folder = Folder::Shared { taken: true };
    bed.session(W1).elsewhere = Some(("/work/docs".into(), false));
    bed.look();
    assert!(matches!(bed.todo()[..], [Do::Type { .. }]));
}

// [missions.start-once]
#[test]
fn shepherd_mission_leaves_healthy_checks_to_the_schedule() {
    let mut bed = Bed::new();
    bed.mission.effort = Some(Effort::Low);
    bed.mission.models = vec![Family::Sol];
    bed.mission.max_workers = 1;
    bed.mission.every_secs = Some(2 * HOUR);
    bed.mission.check_at = Some(T0);
    bed.mission.run_at = Some(T0);
    bed.look();
    assert_eq!(bed.mission.check_at, Some(T0 + 2 * HOUR));
    // Retire enough workers to evict a scheduled result's author. Each step
    // reloads the manager from its stored representation.
    let mut session = String::new();
    for n in 1..=REMEMBERED + 4 {
        if n > 1 {
            bed.wait(bed.mission.run_at.unwrap() - bed.now);
            bed.does(&session, Doing::Closed(How::Person));
            bed.look();
        }
        let name = format!("w{n}");
        session = format!("m-1-{name}");
        assert_eq!(bed.worker(&name).effort, Some(Effort::Low));
        bed.open(&name);
        bed.finishes(&session, "t1", "No change.");
        bed.wait(60);
        assert_eq!(bed.manager.turns, 0, "after run {n}");
    }
    assert!(bed.log.iter().any(|e| e.text.starts_with("Queued w1 ")));
    let first = bed
        .log
        .iter()
        .find(|e| e.kind == EntryKind::Result)
        .unwrap()
        .seq;
    bed.write_about(
        Author::Worker,
        EntryKind::Problem,
        "The check failed.",
        Some(session),
    );
    bed.wait(60);
    assert_eq!(bed.manager.turns, 1);
    assert!(bed.turn().shown.contains(&first));
    bed.answer(bed.now + DAY, false, Vec::new());
    assert!(bed.manager.scheduled_results.is_empty());
}

// [missions.any-client]
#[test]
fn deepseek_flash_cannot_start_or_redirect_a_scheduled_worker() {
    let mut bed = Bed::checked();
    bed.mission.every_secs = Some(HOUR);
    bed.mission.run_at = Some(T0 + HOUR);
    bed.mission.models = vec![Family::DeepSeek];
    bed.wait(T0 + HOUR - bed.now);
    assert!(bed.manager.workers.is_empty());
    assert_eq!(bed.mission.run_at, Some(T0 + 2 * HOUR));
    assert!(
        bed.log
            .iter()
            .any(|e| e.kind == EntryKind::Problem && e.text.contains("DeepSeek Flash"))
    );

    // A worker queued by an older release cannot switch to a subscription.
    let flash = Started::new(Family::DeepSeek, None);
    let ready = ModelRow {
        client: Client::Claude,
        models: vec![
            serde_json::from_value(serde_json::json!({"family":"opus","room":"ready"})).unwrap(),
        ],
    };
    let allowed = [Family::DeepSeek, Family::Opus];
    let actual = available_worker(&flash, Quality::Best, &flash, &[ready], &allowed);
    assert_eq!(actual.family, Family::DeepSeek);
}

#[test]
fn a_schedule_starts_workers_without_a_model() {
    let mut bed = Bed::checked();
    bed.mission.every_secs = Some(HOUR);
    bed.mission.run_at = Some(T0 + HOUR);
    bed.mission.models = vec![Family::Sol];
    bed.wait(T0 + HOUR - 1 - bed.now);
    assert!(bed.manager.workers.is_empty());
    assert_eq!(bed.mission.check_at, Some(T0 + HOUR));
    bed.wait(1);
    assert_eq!(bed.mission.run_at, Some(T0 + 2 * HOUR));
    assert_eq!(bed.worker("w1").brief, bed.mission.brief);
    assert_eq!(
        bed.worker("w1").model,
        Family::Sol,
        "the only one it may use"
    );
    bed.open("w1");
    bed.finishes(W1, "t1", "Nothing new.");
    bed.wait(20);
    assert_eq!(bed.count(EntryKind::Result), 1);
    assert_eq!(bed.manager.turn, None, "nobody has to read this at once");

    // Several missed times make one run, and the rhythm stays.
    bed.wait(T0 + 5 * HOUR + 10 - bed.now);
    assert_eq!(bed.mission.run_at, Some(T0 + 6 * HOUR));
    assert_eq!(bed.todo(), [close(W1), open("m-1-w2", "w2", None)]);
    bed.does(W1, Doing::Closed(How::Person));
    bed.open("w2");
    bed.wait(HOUR);
    assert_eq!(bed.manager.hired, 2, "the last run still works");
    assert_eq!(bed.mission.run_at, Some(T0 + 7 * HOUR));
}

// [missions.stop] [missions.turn]
#[test]
fn a_scheduled_result_can_finish_a_mission_before_the_next_run() {
    let mut bed = Bed::new();
    bed.mission.auto_stop = Some(Default::default());
    bed.mission.every_secs = Some(6 * HOUR);
    bed.mission.run_at = Some(T0 + 6 * HOUR);
    bed.mission.check_at = bed.mission.run_at;
    bed.manager.look_at = bed.mission.run_at;
    bed.wait(6 * HOUR);
    bed.open("w1");
    bed.write_about(
        Author::Worker,
        EntryKind::Result,
        "Approved.",
        Some(W1.into()),
    );
    let result = bed.last().seq;
    bed.look();
    assert!(bed.manager.turn.is_none(), "the worker is writing");
    bed.finishes(W1, "t1", "Approved.");
    bed.wait(20);
    assert!(bed.turn().shown.contains(&result));
    assert_eq!(bed.count(EntryKind::Result), 1);
    assert!(!bed.mission.done, "the manager must verify the result");

    // The daemon stopped after saving the turn but before receiving an answer.
    bed.seen.turn = None;
    bed.look();
    assert!(bed.turn().shown.contains(&result));
    bed.answer(bed.now + DAY, true, Vec::new());
    assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Finished));
    bed.wait(6 * HOUR);
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.manager.hired, 1);
}

// [missions.stop] [missions.turn]
#[test]
fn a_scheduled_recount_during_pause_invalidates_the_earlier_verdict() {
    for explicit in [true, false] {
        let mut bed = Bed::checked();
        bed.mission.auto_stop = Some(Default::default());
        bed.mission.every_secs = Some(HOUR);
        bed.mission.run_at = Some(T0 + HOUR);
        bed.wait(T0 + HOUR - bed.now);
        bed.open("w1");
        bed.write(Author::Person, EntryKind::Message, "Count the reports.");
        bed.wait(WRITING);
        bed.answer(bed.now + DAY, true, Vec::new());
        assert!(bed.mission.done);
        assert_eq!(bed.mission.status, Status::Active);

        bed.set(Status::Paused);
        if explicit {
            bed.write_about(
                Author::Worker,
                EntryKind::Result,
                "Recount found zero.",
                Some(W1.into()),
            );
        }
        bed.finishes(W1, "recount", "Recount found zero.");
        bed.wait(REST);
        bed.set(Status::Active);
        bed.wait(WRITING - 1);
        assert_eq!(bed.mission.status, Status::Active);
        assert!(bed.manager.turn.is_none());
        assert!(!bed.mission.done, "the list must drop the earlier verdict");
        assert_eq!(bed.manager.done, 0);
        assert!(bed.mission.status_line.is_empty());
        assert_eq!(bed.manager.stop.outcome, None);
        assert_eq!(bed.count(EntryKind::Result), 1);
        let seq = bed
            .log
            .iter()
            .find(|e| e.kind == EntryKind::Result)
            .unwrap()
            .seq;
        bed.wait(1);
        assert!(bed.turn().shown.contains(&seq));
        bed.answer(bed.now + DAY, true, Vec::new());
        assert_eq!(bed.mission.status, Status::Paused);
        assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Finished));
        assert!(bed.mission.read_to >= seq);
    }
}

// [missions.stop] [missions.turn]
#[test]
fn a_scheduled_result_withdraws_done_while_writing_without_spending_a_check() {
    let mut bed = Bed::checked();
    bed.mission.auto_stop = Some(vapor_proto::missions::StopPolicy {
        max_checks: Some(1),
        until: None,
    });
    bed.mission.every_secs = Some(HOUR);
    bed.mission.run_at = Some(T0 + HOUR);
    bed.wait(T0 + HOUR - bed.now);
    bed.open("w1");
    bed.write(Author::Person, EntryKind::Message, "Verify the count.");
    bed.wait(WRITING);
    bed.answer(bed.now + DAY, true, Vec::new());
    assert!(bed.mission.done);
    bed.write_about(
        Author::Worker,
        EntryKind::Result,
        "Count differs.",
        Some(W1.into()),
    );
    let result = bed.last().seq;
    bed.look();
    assert!(!bed.mission.done);
    assert!(bed.manager.turn.is_none());
    assert_eq!(bed.manager.stop.checks, 0);
    bed.finishes(W1, "recount", "Count differs.");
    bed.wait(REST);
    assert!(bed.turn().shown.contains(&result));
    bed.answer(bed.now + DAY, false, Vec::new());
    assert_eq!(bed.manager.stop.checks, 1);
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.manager.stop.outcome, None);
    assert!(bed.manager.stop.asked.is_some());
}

#[test]
fn a_schedule_lets_the_manager_rest_for_a_week() {
    let mut bed = Bed::new();
    bed.mission.every_secs = Some(DAY);
    bed.mission.run_at = Some(T0 + DAY);
    bed.wait(120);
    bed.answer(T0 + 5 * DAY, false, Vec::new());
    assert_eq!(bed.manager.look_at, Some(T0 + 5 * DAY));
    assert_eq!(bed.mission.check_at, Some(T0 + DAY));
}

#[test]
fn the_next_check_is_between_five_minutes_and_a_day_away() {
    for (asked, given) in [(0, 300), (HOUR, HOUR), (30 * DAY, DAY)] {
        let mut bed = Bed::new();
        bed.wait(120);
        bed.answer(bed.now + asked, false, Vec::new());
        assert_eq!(bed.mission.check_at, Some(bed.now + given));
    }
}

#[test]
fn checks_of_a_met_brief_move_out_and_a_new_brief_starts_over() {
    let mut bed = Bed::new();
    bed.wait(120);
    for days in [1, 2, 4, 7, 7] {
        bed.answer(bed.now + HOUR, true, Vec::new());
        assert_eq!(bed.mission.check_at, Some(bed.now + days * DAY));
        assert_eq!(bed.shown(false, SessionState::Done), MissionState::Done);
        bed.wait(days * DAY);
    }
    bed.edit("And the changelog.");
    bed.wait(30);
    bed.answer(bed.now + HOUR, true, Vec::new());
    assert_eq!(bed.mission.check_at, Some(bed.now + DAY));
}

#[test]
fn a_check_from_a_wrong_clock_is_due() {
    let mut bed = Bed::checked();
    bed.now = T0 - 30 * DAY;
    bed.look();
    assert_eq!(bed.turn().id, 2);
}

#[test]
fn a_manager_thinks_with_opus_or_astra_only() {
    for (client, best) in [
        (Client::Claude, Family::Opus),
        (Client::Codex, Family::Astra),
    ] {
        for repairs in 0..4 {
            let model = manager_model(client, repairs);
            assert_eq!(model, Some(best), "after {repairs} repairs");
        }
    }
}

#[test]
fn a_repair_keeps_the_model_and_a_scheduled_check_ends_the_run_of_repairs() {
    for client in [Client::Antigravity, Client::OpenCode] {
        assert_eq!(manager_model(client, 0), None);
        assert_eq!(manager_model(client, 2), None);
    }
    let mut bed = Bed::checked();
    for repairs in 0..3 {
        bed.write(Author::Vapor, EntryKind::Problem, "A check failed.");
        bed.look();
        assert_eq!(bed.turn().model, Family::Opus);
        assert!(bed.turn().repair);
        assert_eq!(bed.manager.repairs, repairs);
        bed.answer(bed.now + HOUR, false, Vec::new());
    }
    bed.wait(HOUR);
    assert!(!bed.turn().repair);
    assert_eq!(bed.turn().model, Family::Opus);
    bed.answer(bed.now + HOUR, false, Vec::new());
    assert_eq!(bed.manager.repairs, 0);
}

#[test]
fn a_mission_ends_a_minute_after_the_person_closes_its_chat() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.look();
    bed.wait(59);
    // Rex brought it back.
    bed.does(CHAT, Doing::Idle { since: bed.now });
    bed.look();
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.look();
    bed.wait(59);
    assert_eq!(bed.mission.status, Status::Active);
    bed.wait(1);
    assert_eq!(
        (bed.mission.status, bed.mission.check_at),
        (Status::Archived, None)
    );
    assert_eq!((bed.todo(), bed.busy), (vec![close(W1)], true));
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    assert_eq!((bed.todo(), bed.busy), (vec![], false));
}

#[test]
fn an_archived_mission_closes_and_a_reopened_one_gets_its_chat_back() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.set(Status::Archived);
    assert_eq!(bed.todo(), [close(CHAT), close(W1)]);
    // The person changes their mind while both still close.
    bed.set(Status::Active);
    assert_eq!(bed.todo(), [close(CHAT), close(W1)]);
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    assert_eq!(bed.todo(), [open_chat("m-1-chat-2", Some(CHAT))]);
    bed.does(CHAT, Doing::Working);
    bed.opened("m-1-chat-2", Pane::Asked(CHAT.into()));
    bed.wait(90);
    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.todo().is_empty());
}

#[test]
fn looking_at_an_archived_mission_doesnt_archive_it_again() {
    let mut bed = Bed::checked();
    bed.set(Status::Archived);
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.wait(DAY);
    // The person opens it from the list, which pauses it. Its chat takes a moment.
    bed.set(Status::Paused);
    bed.wait(90);
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(bed.todo().is_empty(), "the person opens this chat");
    bed.does(CHAT, Doing::Idle { since: bed.now });
    bed.look();
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.look();
    bed.wait(60);
    assert_eq!(bed.mission.status, Status::Archived);
}

#[test]
fn a_mission_without_a_chat_gets_one_when_it_is_reopened() {
    let mut bed = Bed::checked();
    bed.mission.chat = None;
    bed.set(Status::Archived);
    assert!(!bed.busy);
    bed.set(Status::Active);
    assert_eq!(bed.todo(), [open_chat("m-1-chat-2", None)]);
}

// [missions.recover] [missions.start-once]
#[test]
fn a_notification_only_watch_never_recovers_an_automatic_chat() {
    for replace in [false, true] {
        let mut bed = Bed::checked();
        let turns = bed.manager.turns;
        bed.mission.chat = None;
        bed.manager.plan.github_run = Some("sample/project#42".into());
        bed.manager.wake.poll_at = bed.now + MINUTE;
        bed.manager.plan.notify_only = !replace;
        bed.set(Status::Archived);
        bed.set(Status::Active);
        if replace {
            // A chat request can already be in the queue when the plan changes.
            assert_eq!(bed.todo(), [open_chat("m-1-chat-2", None)]);
            bed.manager.plan.notify_only = true;
        }
        assert!(bed.todo().is_empty());
        bed.look();
        assert!(bed.manager.chat.opening.is_none());
        assert!(bed.todo().is_empty());
        assert_eq!(bed.manager.turns, turns);
    }
}

#[test]
fn a_crashed_chat_comes_back_once_then_as_a_new_one() {
    let mut bed = Bed::checked();
    bed.does(CHAT, crashed());
    bed.look();
    assert_eq!(bed.todo(), [open_chat("m-1-chat-2", Some(CHAT))]);
    bed.does(CHAT, Doing::Opening);
    bed.opened("m-1-chat-2", Pane::Asked(CHAT.into()));
    assert!(bed.todo().is_empty());
    bed.does(CHAT, crashed());
    bed.look();
    assert!(bed.todo().is_empty());
    assert_eq!(bed.mission.check_at, Some(bed.now + 30));
    bed.wait(30);
    assert_eq!(bed.todo(), [open_chat("m-1-chat-3", None)]);
    bed.opened("m-1-chat-3", Pane::Never("no client started".into()));
    assert!(bed.todo().is_empty());
    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.asks.is_empty());
    assert!(bed.last().text.contains("no client started"));
    assert_eq!(bed.last().kind, EntryKind::Problem);
    assert!(bed.turn().repair);
    bed.wait(MINUTE - 1);
    assert!(bed.todo().is_empty());
    bed.wait(1);
    assert_eq!(bed.todo(), [open_chat("m-1-chat-4", None)]);
}

#[test]
fn settling_a_failed_chat_resume_counts_the_attempt_once() {
    let mut bed = Bed::checked();
    let failed = || Doing::Closed(How::LaunchFailed("Client missing".into()));
    bed.does(CHAT, failed());
    bed.look();
    bed.does(CHAT, Doing::Opening);
    bed.opened("m-1-chat-2", Pane::Asked(CHAT.into()));
    bed.wait(OPENING);
    bed.does(CHAT, failed());
    bed.opened("m-1-chat-2", Pane::Never("no client started".into()));
    assert_eq!(bed.manager.chat.tries, 2);
    assert!(bed.asks.is_empty());
    bed.wait(30);
    assert_eq!(bed.todo(), [open_chat("m-1-chat-3", None)]);
    bed.does(CHAT, Doing::Opening);
    bed.opened("m-1-chat-3", Pane::Asked(CHAT.into()));
    bed.does(CHAT, failed());
    bed.look();
    bed.wait(HOUR);
    assert_eq!(bed.todo(), [open_chat("m-1-chat-4", None)]);
    assert!(bed.asks.is_empty());
    assert!(bed.last().text.contains("Client missing"));
    bed.finishes(CHAT, "new", "Back.");
    bed.look();
    assert_eq!(bed.manager.chat.tries, 0);
    assert!(bed.todo().is_empty());
}

#[test]
fn an_old_chat_turn_cannot_reset_the_count_of_failed_resumes() {
    let mut bed = Bed::checked();
    bed.manager.chat.tries = 1;
    bed.does(
        CHAT,
        Doing::Closed(How::LaunchFailed("No client started".into())),
    );
    bed.session(CHAT).turn = Some(("old".into(), "Done.".into()));
    bed.look();
    assert_eq!(bed.manager.chat.tries, 2);
    assert!(bed.manager.chat.opening.as_ref().unwrap().fresh);
    // A manual reopen during the wait cancels the scheduled replacement.
    bed.does(CHAT, Doing::Working);
    bed.wait(30);
    assert!(bed.todo().is_empty());
    assert_eq!(bed.manager.chat.tries, 2);
    bed.does(CHAT, crashed());
    bed.look();
    assert!(bed.asks.is_empty());
    bed.finishes(CHAT, "new", "Back.");
    bed.look();
    assert_eq!(bed.manager.chat.tries, 0);
    assert!(bed.todo().is_empty());
}

#[test]
fn a_chat_that_the_person_quits_stays_closed() {
    for new_pane in [false, true] {
        let mut bed = Bed::checked();
        if new_pane {
            bed.does(CHAT, crashed());
            bed.look();
            bed.does(CHAT, Doing::Opening);
            bed.opened("m-1-chat-2", Pane::Asked(CHAT.into()));
        }
        bed.does(CHAT, Doing::Closed(How::Quit));
        bed.wait(HOUR);
        assert_eq!(bed.mission.status, Status::Active);
        assert!(bed.todo().is_empty());
    }
}

#[test]
fn sessions_that_went_away_with_rex_come_back() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, Doing::Closed(How::Lost));
    bed.does(CHAT, Doing::Closed(How::Lost));
    bed.seen.rex = false;
    bed.look();
    assert!(bed.todo().is_empty());
    bed.seen.rex = true;
    bed.look();
    let both = [
        open_chat("m-1-chat-2", Some(CHAT)),
        open("m-1-w1-2", "w1", Some(W1)),
    ];
    assert_eq!(bed.todo(), both);
    assert_eq!(bed.worker("w1").failed, 0);
}

// [missions.recover]
#[test]
fn a_codex_workspace_timeout_on_a_manual_reopen_cannot_restart_finished_work() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "done", "Done.");
    bed.wait(20);
    bed.does(W1, Doing::Closed(How::Quit));
    bed.look();
    bed.does(W1, Doing::Working);
    bed.look();
    bed.does(
        W1,
        Doing::Closed(How::StartTimedOut {
            why: "Workspace timeout".into(),
            unsent: None,
        }),
    );
    bed.wait(30);
    bed.wait(30);
    assert!(bed.todo().is_empty());
    assert_eq!(bed.worker("w1").failed, 0);
    assert!(bed.worker("w1").ended());
}

// [missions.recover]
#[test]
fn a_manual_reopen_after_a_codex_workspace_timeout_only_needs_the_follow_up() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(
        W1,
        Doing::Closed(How::StartTimedOut {
            why: "Workspace timeout".into(),
            unsent: None,
        }),
    );
    bed.look();
    bed.act(Author::Chat, tell("w1", "Include tests.")).unwrap();
    // With no conversation, a manual reopen gives the worker its saved brief.
    bed.does(W1, Doing::Working);
    bed.look();
    bed.finishes(W1, "done", "Fixed.");
    bed.wait(30);
    let actions = bed.todo();
    let [Do::Type { text, .. }] = actions.as_slice() else {
        panic!("expected only the follow-up");
    };
    assert_eq!(text, "Include tests.");
}

// [missions.recover]
#[test]
fn a_codex_workspace_timeout_before_the_first_turn_keeps_the_brief_through_a_pause() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.act(Author::Chat, tell("w1", "Include tests.")).unwrap();
    bed.does(
        W1,
        Doing::Closed(How::StartTimedOut {
            why: "Workspace timeout".into(),
            unsent: None,
        }),
    );
    bed.look();
    bed.wait(29);
    assert!(bed.todo().is_empty());
    bed.set(Status::Paused);
    bed.wait(60);
    assert!(bed.todo().is_empty());
    bed.set(Status::Active);
    let worker = bed.worker("w1");
    assert!(!worker.ran);
    assert_eq!(worker.brief, "Fix it.\n\nInclude tests.");
    assert_eq!(worker.say, None);
    assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", Some(W1))]);
}

#[test]
fn a_failed_resume_cannot_finish_work_with_an_old_turn() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.does(W1, Doing::Closed(How::Lost));
    bed.look();
    let key = bed.worker("w1").key.clone();
    bed.does(
        W1,
        Doing::Closed(How::LaunchFailed("No client started".into())),
    );
    bed.session(W1).turn = Some(("old".into(), "Done.".into()));
    bed.opened(&key, Pane::Asked(W1.into()));
    assert_eq!(bed.count(EntryKind::Result), 0);
    assert_eq!(bed.worker("w1").failed, 1);
    assert_eq!(bed.worker("w1").say.as_deref(), Some(CARRY_ON));

    // The reopened pane still shows the old answer when its client crashes.
    bed.open("w1");
    bed.does(W1, crashed());
    bed.look();
    assert_eq!(bed.count(EntryKind::Result), 0);
    assert_eq!(bed.worker("w1").failed, WORKER_FAILURES);
    assert!(bed.asks.is_empty());
    assert!(bed.turn().repair);
}

#[test]
fn a_worker_that_was_done_stays_closed_when_rex_comes_back() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    bed.does(W1, Doing::Closed(How::Lost));
    bed.look();
    assert!(bed.todo().is_empty());
}

// [missions.stop] The settings write precedes the manager's withdrawal of the old question.
#[test]
fn removing_a_check_limit_keeps_the_mission_paused_before_the_next_look() {
    let mut bed = Bed::new();
    bed.mission.auto_stop = Some(vapor_proto::missions::StopPolicy {
        max_checks: Some(1),
        until: None,
    });
    bed.wait(120);
    bed.answer(T0 + DAY, false, Vec::new());
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.shown(true, SessionState::Done), MissionState::NeedsYou);
    assert!(bed.manager.stop.asked.is_some());

    bed.mission.auto_stop = None;
    for asked in [true, false] {
        assert_eq!(bed.shown(asked, SessionState::Done), MissionState::Paused);
    }
    bed.look();
    assert!(bed.manager.stop.asked.is_none());
    assert_eq!(bed.shown(false, SessionState::Done), MissionState::Paused);
    assert_eq!(bed.mission.check_at, None);
}

// [missions.stop]
#[test]
fn a_paused_mission_starts_nothing() {
    for gone in [crashed(), Doing::Closed(How::Lost)] {
        let mut bed = Bed::checked();
        bed.hire();
        bed.set(Status::Paused);
        assert_eq!(bed.mission.check_at, None);
        bed.act(Author::Chat, start("Second.")).unwrap();
        bed.does(W1, gone);
        bed.write(Author::Person, EntryKind::Answer, "Ship?\n\nAnswer: Yes");
        bed.wait(DAY);
        assert_eq!((bed.todo(), bed.manager.turn.is_some()), (vec![], false));
        assert_eq!(bed.shown(true, SessionState::Working), MissionState::Paused);
        assert!(!bed.in_folder(), "another mission may use its folder");
        bed.set(Status::Active);
        let both = [open("m-1-w1-2", "w1", Some(W1)), open("m-1-w2", "w2", None)];
        assert_eq!(bed.todo(), both);
    }
}

// [missions.stop]
#[test]
fn an_archived_mission_starts_nothing() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.set(Status::Archived);
    for session in [CHAT, W1] {
        bed.does(session, crashed());
    }
    bed.write(Author::Person, EntryKind::Answer, "Ship?\n\nAnswer: Yes");
    bed.wait(DAY);
    assert_eq!((bed.todo(), bed.manager.turn.is_some()), (vec![], false));
    assert_eq!(bed.mission.check_at, None);
}

#[test]
fn an_opening_is_settled_when_its_mission_pauses() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.set(Status::Paused);
    assert_eq!(bed.todo(), [settle(W1, None)], "Rex may have the request");
    bed.opened(W1, Pane::Never("nothing opened".into()));
    assert!(bed.todo().is_empty() && !bed.in_folder());
    assert_eq!(bed.worker("w1").failed, 0, "nothing went wrong");
    bed.set(Status::Active);
    assert_eq!(bed.todo(), [open("m-1-w1-2", "w1", None)]);
}

#[test]
fn an_archived_start_can_go_ahead_only_if_the_pane_never_opened() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.set(Status::Archived);
    assert!(bed.todo().contains(&settle(W1, None)));
    bed.opened(W1, Pane::Never("nothing opened".into()));
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.look();
    assert!(bed.todo().is_empty());
    bed.set(Status::Active);
    assert!(bed.todo().contains(&open("m-1-w1-2", "w1", None)));
}

// [missions.stop]
#[test]
fn a_saved_instruction_waits_for_resume_and_uses_the_same_key() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    bed.act(Author::Chat, tell("w1", "One more page.")).unwrap();
    let pending = bed.todo();
    assert!(matches!(pending[..], [Do::Type { .. }]));
    bed.set(Status::Paused);
    bed.manager = Manager::read(&bed.manager.json(), 0).0;
    bed.wait(10);
    assert!(bed.todo().is_empty());
    bed.seen.folder = Folder::Shared { taken: true };
    bed.set(Status::Active);
    assert!(bed.todo().is_empty());
    bed.seen.folder = Folder::Shared { taken: false };
    bed.look();
    assert_eq!(bed.todo(), pending);

    bed.delivered();
    bed.set(Status::Paused);
    bed.finishes(W1, "t2", "Already done.");
    bed.wait(20);
    bed.set(Status::Active);
    assert!(bed.todo().is_empty());
    assert!(bed.worker("w1").tell.is_none());
}

// [missions.stop]
#[test]
fn archiving_an_opening_worker_keeps_its_follow_up() {
    let mut bed = Bed::checked();
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    bed.does(W1, Doing::Opening);
    bed.opened(W1, Pane::Asked(W1.into()));
    bed.act(Author::Chat, tell("w1", "Include tests.")).unwrap();
    bed.set(Status::Archived);
    assert_eq!(bed.todo(), [close(CHAT), close(W1)]);
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.does(W1, Doing::Closed(How::Person));
    bed.look();
    bed.set(Status::Active);
    assert!(bed.todo().contains(&open("m-1-w1-2", "w1", Some(W1))));
    assert_eq!(bed.worker("w1").brief, "Fix it.\n\nInclude tests.");
    assert!(bed.worker("w1").tell.is_none());
}

// [missions.stop]
#[test]
fn archiving_closes_the_pane_but_keeps_waiting_work_for_reopening() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    bed.act(Author::Chat, tell("w1", "One more page.")).unwrap();
    bed.set(Status::Paused);
    bed.act(Author::Chat, start("Check links.")).unwrap();
    bed.set(Status::Archived);
    assert_eq!(bed.todo(), [close(CHAT), close(W1)]);
    bed.does(CHAT, Doing::Closed(How::Person));
    bed.does(W1, Doing::Closed(How::Person));
    bed.wait(DAY);
    assert!(bed.todo().is_empty());
    bed.set(Status::Active);
    assert!(bed.todo().contains(&open("m-1-w1-2", "w1", Some(W1))));
    assert_eq!(bed.worker("w1").say.as_deref(), Some("One more page."));
    assert!(bed.todo().contains(&open("m-1-w2", "w2", None)));
}

#[test]
fn text_that_started_nothing_leaves_the_folder_while_its_mission_is_paused() {
    let mut bed = Bed::checked();
    bed.hire();
    bed.finishes(W1, "t1", "Done.");
    bed.wait(20);
    bed.act(Author::Chat, tell("w1", "One more page.")).unwrap();
    bed.set(Status::Paused);
    bed.wait(119);
    assert!(bed.todo().is_empty());
    assert!(bed.in_folder());
    bed.wait(1);
    assert!(!bed.in_folder());
    assert!(bed.todo().is_empty());
    bed.seen.folder = Folder::Shared { taken: true };
    bed.set(Status::Active);
    assert!(bed.todo().is_empty());
    bed.seen.folder = Folder::Shared { taken: false };
    bed.look();
    assert_eq!(bed.todo(), [close(W1)], "it opens again with the text");
}

/// What the daemon does after it looked at every mission.
fn together(beds: &mut [Bed]) {
    for _ in 0..8 {
        let steps = {
            let views: Vec<View<'_>> = beds.iter().map(Bed::view).collect();
            group(&views)
        };
        if steps.is_empty() {
            beds.iter_mut().for_each(Bed::look);
            return;
        }
        for (id, step) in steps {
            let bed = beds.iter_mut().find(|b| b.mission.id == id);
            bed.expect("such a mission").store(step);
        }
    }
    panic!("the group never settles");
}

#[test]
fn a_group_answer_survives_an_interrupted_save() {
    for (choice, status) in [(RESUME_ALL, Status::Active), (LEAVE_THEM, Status::Paused)] {
        let mut beds = [Bed::checked(), Bed::checked(), Bed::checked()];
        for (i, bed) in beds.iter_mut().enumerate() {
            bed.mission.id = format!("m-{i}");
        }
        beds[1].does(CHAT, Doing::Closed(How::Group));
        beds[1].look();
        together(&mut beds);
        assert_eq!(beds[0].asks[0].key, GROUP);
        beds[0].choose(GROUP, choice);

        // A concurrent write prevents the last mission's step from being saved.
        let steps = group(&beds.iter().map(Bed::view).collect::<Vec<_>>());
        beds[2].write(Author::Worker, EntryKind::Note, "Still working.");
        for (id, step) in steps {
            if id != beds[2].mission.id {
                beds.iter_mut()
                    .find(|b| b.mission.id == id)
                    .unwrap()
                    .store(step);
            }
        }
        assert_eq!(beds[1].mission.status, status);
        assert_eq!(beds[2].manager.group, Some(Group::Asked));
        assert_eq!(beds[0].manager.heard, 0);

        // The daemon restarts before it can retry the write.
        beds.iter_mut().for_each(Bed::look);
        together(&mut beds);
        assert!(beds.iter().all(|b| b.mission.status == status));
        assert!(beds.iter().all(|b| b.manager.group.is_none()));
        assert_eq!(beds.iter().map(|b| b.asks.len()).sum::<usize>(), 1);
        if status == Status::Active {
            assert!(beds[1].manager.chat.opening.is_some());
            for bed in &beds {
                let notes = bed
                    .log
                    .iter()
                    .filter(|e| e.author == Author::Person && e.kind == EntryKind::Note);
                assert_eq!(notes.count(), 2, "one pause and one resume");
            }
        }
    }
}

#[test]
fn closing_the_group_pauses_every_mission_and_asks_once() {
    for (answer, status) in [
        ("Resume all", Status::Active),
        ("Leave them paused", Status::Paused),
    ] {
        let mut beds = [Bed::checked(), Bed::checked(), Bed::checked()];
        for (i, bed) in beds.iter_mut().enumerate() {
            bed.mission.id = format!("m-{i}");
        }
        for round in 1..=2 {
            beds[1].does(CHAT, Doing::Closed(How::Group));
            beds[1].look();
            assert_eq!(beds[1].mission.status, Status::Paused);
            together(&mut beds);
            assert!(beds.iter().all(|b| b.mission.status == Status::Paused));
            assert_eq!(beds.iter().map(|b| b.asks.len()).sum::<usize>(), round);

            let asker = beds.iter_mut().find(|b| b.asks.len() == round).unwrap();
            asker.write(Author::Person, EntryKind::Answer, "Resume all");
            asker.choose("release", RESUME_ALL);
            asker.choose(GROUP, "Do not Resume all");
            asker.choose("release", LEAVE_THEM);
            together(&mut beds);
            assert!(beds.iter().all(|b| b.mission.status == Status::Paused));
            assert!(beds.iter().all(|b| b.manager.group == Some(Group::Asked)));
            let asker = beds.iter_mut().find(|b| b.asks.len() == round).unwrap();
            asker.choose(GROUP, answer);
            together(&mut beds);
            assert!(beds.iter().all(|b| b.mission.status == status));
            assert!(beds.iter().all(|b| b.manager.group.is_none()));
            if status == Status::Paused {
                break;
            }
            // The chat that was closed comes back.
            let chat = beds[1].manager.chat.opening.as_ref().unwrap();
            let key = chat.key.clone();
            beds[1].does(CHAT, Doing::Working);
            beds[1].opened(&key, Pane::Asked(CHAT.into()));
        }
    }
}

#[test]
fn the_list_shows_the_first_state_that_applies() {
    let mut bed = Bed::checked();
    let idle = SessionState::Done;
    assert_eq!(bed.shown(false, idle), MissionState::Resting);
    assert_eq!(bed.shown(true, idle), MissionState::NeedsYou);
    let asks = SessionState::NeedsYou;
    assert_eq!(bed.shown(false, asks), MissionState::NeedsYou);
    let works = SessionState::Working;
    assert_eq!(bed.shown(false, works), MissionState::Working);
    let until = Some(T0 + DAY);
    let waits = SessionState::WaitingForUsage { until };
    let waiting = MissionState::WaitingForUsage { until };
    assert_eq!(bed.shown(false, waits), waiting);
    bed.act(Author::Chat, start("Fix it.")).unwrap();
    assert_eq!(bed.shown(false, idle), MissionState::Resting);
    bed.opened(W1, Pane::Asked("s1".into()));
    assert_eq!(bed.shown(false, waits), MissionState::Working);
}

#[test]
fn a_manager_must_be_an_object_with_readable_workers() {
    for bad in ["{", "[]", r#"{"workers":5}"#, r#"{"workers":[{}]}"#] {
        assert!(Manager::decode(bad).is_err(), "{bad}");
    }
    assert_eq!(Manager::decode("{}").unwrap(), Manager::default());
    // Fields from a later version don't matter.
    let manager = Manager::decode(r#"{"turns":4,"later":true}"#).unwrap();
    assert_eq!(manager.turns, 4);
}

// [missions.start-once] Every serializer must prevent a rollback from losing a plan.
#[test]
fn all_manager_snapshots_mark_a_plan_and_preserve_the_turn() {
    let mut bed = Bed::checked();
    bed.hire();
    let manager = &mut bed.manager;
    manager.turns = u64::MAX;
    manager.read_ahead.insert(5);
    manager.scheduled_results.push(9);
    for target in [None, Some(80)] {
        manager.plan.target = target;
        let snapshot = serde_json::to_value(&*manager).unwrap();
        let expected = serde_json::to_value(manager.plan.turns(manager.turns)).unwrap();
        assert_eq!(snapshot["turns"], expected);
        assert_eq!(Manager::decode(&manager.json()).unwrap(), *manager);
        assert_eq!(Manager::decode(&snapshot.to_string()).unwrap(), *manager);
    }
}

#[test]
fn old_workers_leave_the_record() {
    let mut bed = Bed::checked();
    for _ in 0..20 {
        bed.hire();
        let name = bed.manager.workers.last().unwrap().name.clone();
        let session = bed.worker(&name).session.clone().unwrap();
        bed.act(Author::Chat, Act::Stop { session: name }).unwrap();
        bed.does(&session, Doing::Closed(How::Person));
        bed.look();
    }
    assert_eq!(bed.manager.workers.len(), REMEMBERED);
    assert_eq!(bed.manager.hired, 20);
}

#[path = "missions/watch_tests.rs"]
mod watch_tests;

// [missions.list] A live watch and blocked objectives explain a wait.
// Running work and questions always keep their existing state.
#[test]
fn mission_summary_explains_only_the_wait_it_can_confirm() {
    use MissionActivity::*;
    let mut bed = Bed::checked();
    let activity =
        |b: &Bed, state, landing| summary(&b.mission, &b.manager, state, landing, &[]).activity;
    let waiting = |b: &Bed| activity(b, MissionState::Resting, false);
    assert_eq!(waiting(&bed), None);
    bed.mission.every_secs = Some(DAY);
    bed.mission.run_at = bed.mission.check_at;
    assert_eq!(waiting(&bed), Some(Scheduled));
    bed.mission.check_at = Some(T0 + HOUR);
    assert_eq!(waiting(&bed), None);
    // Tracking an objective schedules another look. Exercise the
    // objective states independently of the recurring run above.
    let mut bed = Bed::checked();
    let track = |bed: &mut Bed, key: &str, state: &str| {
        bed.act(
            Author::Chat,
            Act::Track {
                key: key.into(),
                state: state.into(),
                evidence: "Read the report.".into(),
                next: "Check the release.".into(),
            },
        )
        .unwrap();
    };
    track(&mut bed, "docs", "blocked");
    assert_eq!(waiting(&bed), Some(ManagerReview));
    for state in ["open", "working"] {
        track(&mut bed, "code", state);
        assert_eq!(waiting(&bed), None);
    }
    track(&mut bed, "code", "uncertain");
    assert_eq!(waiting(&bed), Some(ManagerReview));
    track(&mut bed, "code", "done");
    assert_eq!(waiting(&bed), Some(ManagerReview));
    assert_eq!(activity(&bed, MissionState::Resting, true), Some(Landing));
    for state in [
        MissionState::NeedsYou,
        MissionState::Working,
        MissionState::Paused,
        MissionState::Archived,
        MissionState::Done,
        MissionState::WaitingForUsage { until: None },
    ] {
        assert_eq!(activity(&bed, state, true), None);
    }
}

// [missions.turn] A gap can leave a report beyond read_to even after a
// successful manager turn consumed it. No retry may bring it back.
#[test]
fn mission_summary_respects_a_read_ahead_on_restart_and_redacts_before_cutting() {
    let mut bed = Bed::checked();
    let mut entry = Entry {
        at: T0,
        seq: bed.mission.read_to + 2,
        author: Author::Worker,
        session: Some("m-1-w3-2".into()),
        key: None,
        kind: EntryKind::Result,
        text: format!(
            "{}\nPASSWORD={}\u{1b}{}",
            "調".repeat(204),
            "hidden".repeat(50),
            " words".repeat(40)
        ),
    };
    bed.mission.last_line = entry.seq;
    let report = |manager: &Manager, e: &Entry| {
        summary(
            &bed.mission,
            manager,
            MissionState::Resting,
            false,
            std::slice::from_ref(e),
        )
        .latest
    };
    let latest = report(&bed.manager, &entry).unwrap();
    assert_eq!(latest.by, "w3");
    assert_eq!(latest.text.chars().count(), HEADLINE);
    assert!(latest.text.ends_with('…') && latest.text.contains("[redacted]"));
    assert!(!latest.text.contains("hidden") && !latest.text.contains(char::is_control));
    // A nonempty log entry can have no printable text. Keep the evidence
    // pointer and any earlier problem visible through a wire round trip.
    entry.text = "\u{7} \u{1b}".into();
    let earlier = Entry {
        kind: EntryKind::Problem,
        seq: entry.seq - 1,
        text: "Read the logs.".into(),
        ..entry.clone()
    };
    let shown = summary(
        &bed.mission,
        &bed.manager,
        MissionState::Resting,
        false,
        &[entry.clone(), earlier],
    );
    let shown: MissionSummary =
        serde_json::from_value(serde_json::to_value(shown).unwrap()).unwrap();
    assert_eq!(
        shown.latest.unwrap().text,
        format!("See log entry {}.", entry.seq)
    );
    assert_eq!(shown.earlier.unwrap().seq, entry.seq - 1);
    entry.kind = EntryKind::Problem;
    let problem = report(&bed.manager, &entry).unwrap();
    assert_eq!(problem.text, format!("See log entry {}.", entry.seq));
    bed.manager.read_ahead.insert(entry.seq);
    let restored = Manager::decode(&bed.manager.json()).unwrap();
    assert_eq!(report(&restored, &entry), None);
    entry.seq = bed.mission.read_to;
    assert_eq!(report(&bed.manager, &entry), None);
}

// [missions.list] A later note can advance the mission's updated time,
// but cannot change the answer's date, scope, log entry, or read cursor.
#[test]
fn mission_summary_preserves_only_a_review_of_this_brief() {
    let mut b = Bed::new();
    b.wait(120);
    let now = b.now;
    let check = |b: &Bed| {
        let value = summary(&b.mission, &b.manager, MissionState::Resting, false, &[]);
        serde_json::to_value(value).unwrap()["review"].clone()
    };
    assert!(check(&b).is_null());
    b.answer(
        now + DAY,
        false,
        vec![Act::Track {
            key: "release".into(),
            state: "blocked".into(),
            evidence: "Tests failed. PASSWORD=private-sample".into(),
            next: "Check the test.".into(),
        }],
    );
    let review = check(&b);
    assert_eq!(review["at"], now);
    assert_eq!(review["brief_revision"], b.mission.brief_revision);
    assert_eq!(review["read_through"], b.mission.read_to);
    assert_eq!(review["headline"], b.mission.status_line);
    assert_eq!(review["seq"], b.last().seq);
    let displayed = serde_json::to_value(summary(
        &b.mission,
        &b.manager,
        MissionState::Resting,
        false,
        &[],
    ))
    .unwrap();
    assert_eq!(
        displayed["objectives"]["step"]["evidence"],
        "Tests failed. PASSWORD=[redacted]"
    );
    b.manager = Manager::decode(&b.manager.json()).unwrap();
    b.mission.updated += 100;
    assert_eq!(check(&b), review);
    b.mission.brief_revision += 1;
    assert!(check(&b).is_null());
    let mut data = serde_json::to_value(&b.manager).unwrap();
    data["review"] = serde_json::json!({"at":"future", "headline": false});
    b.manager = Manager::decode(&data.to_string()).unwrap();
    assert!(check(&b).is_null());
}

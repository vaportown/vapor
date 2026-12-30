// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A week of missions in virtual time. Workers crash, panes open late or never, logins run
//! empty, and the manager's answers come back broken. The person changes things. Rex, the
//! daemon, and the computer go away and come back. Through all of it, the rules in
//! `vapor_core::missions` have to keep every active mission going, and start nothing twice.

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use vapor_core::missions::{
    self, Count, Do, Doing, FUEL, Folder, How, Login, Manager, Outcome, Pane, Room, Seen,
    SeenSession, Stage, Step, Tell, View, Worker, group,
};
use vapor_proto::AccountId;
use vapor_proto::home::{Client, Family, Secs};
use vapor_proto::missions::{
    Act, Author, Entry, EntryKind, Limit, ManagerAnswer, MissionRecord, Status, short_name,
};

const T0: Secs = 1_800_000_000;
const MINUTE: Secs = 60;
const HOUR: Secs = 60 * MINUTE;
const DAY: Secs = 24 * HOUR;

/// A session, and the program in its pane.
struct Session {
    chat: bool,
    /// The directory in which this worker actually started.
    folder: Option<String>,
    doing: Doing,
    turn: Option<(String, String)>,
    turns: u32,
    /// A program runs in it.
    alive: bool,
    /// No program may start in it.
    stopped: bool,
    /// When it goes on by itself.
    next: Option<Secs>,
    /// Since when it does this, and whether it shows no sign of life meanwhile.
    since: Secs,
    mute: bool,
}

struct Mission {
    record: MissionRecord,
    manager: Manager,
    busy: bool,
    log: Vec<Entry>,
    questions: BTreeMap<String, Vec<String>>,
    /// Git gives every worker a folder of its own.
    own: bool,
    /// The turn that runs in this daemon, and when it ends.
    run: Option<(u64, Secs)>,
    /// When its turns began, and those on the reserve.
    began: Vec<Secs>,
    /// Log boundary at the previous start, even if the daemon stopped mid-turn.
    last_start: u64,
    reserve: Option<Secs>,
    /// How long news waited for a turn although a login had room.
    waited: Secs,
    /// The fuel that it used on each day.
    used: BTreeMap<Secs, u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Free,
    /// Only what is held back for managers is left.
    Low,
    Empty(Secs),
}

struct Week {
    rng: ChaCha8Rng,
    now: Secs,
    missions: Vec<Mission>,
    sessions: BTreeMap<String, Session>,
    /// The session of each key that Rex was asked for.
    asked: BTreeMap<String, String>,
    /// When Rex opens a pane, and for which session.
    coming: Vec<(Secs, String)>,
    typed: BTreeSet<String>,
    /// The session in which each worker ran.
    ran: BTreeMap<String, String>,
    logins: Vec<(Login, Level)>,
    /// Rex and the daemon are away until then.
    rex: Secs,
    daemon: Secs,
    /// From when to when nobody can count what the missions used.
    blind: (Secs, Secs),
    /// When something goes wrong again.
    trouble: Secs,
    faults: bool,
    /// A program that starts asks whether it may. Without this, two of them could run.
    gate: bool,
    /// What happened at least once.
    kinds: BTreeSet<&'static str>,
    /// The last things that happened, when a week that failed runs again.
    trace: Option<VecDeque<String>>,
}

impl Session {
    fn new(chat: bool, now: Secs) -> Self {
        Self {
            chat,
            folder: None,
            doing: Doing::Opening,
            turn: None,
            turns: 0,
            alive: false,
            stopped: false,
            next: None,
            since: now,
            mute: false,
        }
    }

    fn closed(&self) -> bool {
        matches!(self.doing, Doing::Closed(_))
    }

    fn does(&mut self, doing: Doing, now: Secs, next: Option<Secs>) {
        (self.doing, self.since) = (doing, now);
        (self.next, self.mute) = (next.map(|next| now + next), false);
    }

    fn seen(&self, now: Secs) -> SeenSession {
        let silent = self.mute || self.doing != Doing::Working;
        SeenSession {
            elsewhere: None,
            doing: self.doing.clone(),
            turn: self.turn.clone(),
            silent: if silent { now - self.since } else { 0 },
            landing: None,
        }
    }
}

impl Mission {
    fn active(&self) -> bool {
        self.record.status == Status::Active
    }

    fn view<'a>(&'a self, seen: &'a Seen, now: Secs) -> View<'a> {
        View {
            mission: &self.record,
            manager: &self.manager,
            unread: &self.log[self.record.read_to as usize..],
            seen,
            now,
        }
    }

    fn write(&mut self, at: Secs, author: Author, kind: EntryKind, text: String) -> &mut Entry {
        let seq = self.log.len() as u64 + 1;
        (self.record.last_line, self.record.revision) = (seq, self.record.revision + 1);
        let entry = Entry {
            seq,
            at,
            author,
            kind,
            text,
            session: None,
            key: None,
        };
        self.log.push(entry);
        self.log.last_mut().expect("the entry")
    }

    fn week(&self, now: Secs) -> missions::Week {
        let day = |ago| {
            let day = now / DAY - ago;
            let used = self.used.get(&day).copied().unwrap_or(0);
            (u128::from(used) * FUEL, (day + 7) * DAY)
        };
        missions::Week {
            days: [0, 1, 2, 3, 4, 5, 6].map(day),
            at_least: false,
            unsure: false,
            utc_offset: 0,
        }
    }

    /// Whether it may start nothing, as the person would count it.
    fn at_limit(&self, now: Secs) -> bool {
        let week = self.used.range(now / DAY - 6..);
        let used: u32 = week.map(|(_, used)| used).sum();
        self.record.limit.is_some_and(|limit| used >= limit)
    }

    fn permission(&mut self, at: Secs, session: &str) {
        let key = format!("permission/{}", self.record.revision);
        let entry = self.write(
            at,
            Author::Person,
            EntryKind::Decision,
            "The person allowed the permission request.".into(),
        );
        entry.session = Some(session.into());
        entry.key = Some(key);
    }

    /// A rule waits for a minute or two to go by.
    fn soon(&self) -> bool {
        let opens = |stage: &Stage| matches!(stage, Stage::Opening { asked: true, .. });
        let typed = |tell: &Tell| tell.at.is_some();
        let chat = &self.manager.chat;
        let mut workers = self.manager.workers.iter();
        workers.any(|w| opens(&w.stage) || w.tell.as_ref().is_some_and(typed))
            || chat.opening.as_ref().is_some_and(|pane| pane.asked)
            || (chat.closed.is_some() && !chat.dealt && self.active())
    }
}

impl Week {
    fn new(seed: u64, gate: bool) -> Self {
        let logins = [("a", Client::Claude), ("b", Client::Claude)];
        let logins = logins.into_iter().chain([("c", Client::Codex)]);
        let login = |(id, client): (&str, _)| Login {
            id: AccountId(id.into()),
            client,
        };
        let mut week = Self {
            rng: ChaCha8Rng::seed_from_u64(seed),
            now: T0,
            missions: Vec::new(),
            sessions: BTreeMap::new(),
            asked: BTreeMap::new(),
            coming: Vec::new(),
            typed: BTreeSet::new(),
            ran: BTreeMap::new(),
            logins: logins.map(|l| (login(l), Level::Free)).collect(),
            rex: T0,
            daemon: T0,
            blind: (T0, T0),
            trouble: T0 + HOUR,
            faults: true,
            gate,
            kinds: BTreeSet::new(),
            trace: None,
        };
        // The last two share a folder without git, and one of them has a schedule. The second
        // and the fourth have a limit.
        for (n, limit) in [None, Some(150), None, Some(60)].into_iter().enumerate() {
            week.add(n < 2, (n == 3).then_some(8 * HOUR), limit);
        }
        week
    }

    fn add(&mut self, own: bool, every: Option<Secs>, limit: Option<u32>) {
        let id = format!("m-{}", self.missions.len());
        let chat = format!("{id}-chat");
        let record = MissionRecord {
            id,
            title: "Docs".into(),
            brief: "Keep the docs right.".into(),
            folder: "/work".into(),
            status: Status::Active,
            status_line: String::new(),
            done: false,
            check_at: Some(T0 + 120),
            every_secs: every,
            run_at: every.map(|every| T0 + every / 2),
            chat: Some(chat.clone()),
            max_workers: 3,
            effort: None,
            models: Vec::new(),
            limit,
            checks: None,
            auto_stop: None,
            read_to: 0,
            last_line: 0,
            revision: 1,
            brief_revision: 1,
            created: T0,
            updated: T0,
        };
        let mut mission = Mission {
            record,
            manager: Manager::default(),
            busy: true,
            log: Vec::new(),
            questions: BTreeMap::new(),
            own,
            run: None,
            began: Vec::new(),
            last_start: 0,
            reserve: None,
            waited: 0,
            used: BTreeMap::new(),
        };
        let brief = mission.record.brief.clone();
        mission.write(T0, Author::Person, EntryKind::Brief, brief);
        self.missions.push(mission);
        let mut session = Session::new(true, T0);
        session.alive = true;
        session.does(Doing::Idle { since: T0 }, T0, None);
        self.sessions.insert(chat, session);
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.within(0, 99) < percent
    }

    fn within(&mut self, from: u64, to: u64) -> u64 {
        self.rng.random_range(from..=to)
    }

    fn happened(&mut self, what: &'static str) {
        self.kinds.insert(what);
        self.note(|| what.into());
    }

    fn note(&mut self, what: impl FnOnce() -> String) {
        if let Some(trace) = &mut self.trace {
            if trace.len() == 40 {
                trace.pop_front();
            }
            trace.push_back(format!("{} {}", clock(self.now), what()));
        }
    }

    // ---- Time ----

    fn run(&mut self, days: u64) -> Result<(), String> {
        let end = self.now + days * DAY;
        while self.now < end {
            // While the computer sleeps, nobody waits.
            let since = self.next_time() - self.now;
            self.now += since;
            self.happens()?;
            if self.now >= self.daemon {
                self.thinks()?;
                if self.keeps()? {
                    self.check(since)?;
                }
            }
        }
        Ok(())
    }

    /// When something happens next. The daemon looks every 30 seconds, and most of the time
    /// it finds nothing to do.
    fn next_time(&self) -> Secs {
        let now = self.now;
        let rests = |s: &Session| matches!(s.doing, Doing::Idle { since } if now < since + MINUTE);
        let soon = self.missions.iter().any(Mission::soon) || self.sessions.values().any(rests);
        let step = if soon { 30 } else { 10 * MINUTE };
        let missions = self.missions.iter();
        let checks = missions.flat_map(|m| [m.record.check_at, m.run.map(|(_, ends)| ends)]);
        let sessions = self.sessions.values().filter_map(|s| s.next);
        let panes = self.coming.iter().map(|(at, _)| *at);
        let others = [self.trouble, self.rex, self.daemon, now + step];
        let all = checks.flatten().chain(sessions).chain(panes).chain(others);
        all.filter(|at| *at > now).min().unwrap_or(now + step)
    }

    fn happens(&mut self) -> Result<(), String> {
        let now = self.now;
        for (_, level) in &mut self.logins {
            if matches!(level, Level::Empty(until) if *until <= now) {
                *level = Level::Free;
            }
        }
        let due: Vec<_> = self
            .coming
            .extract_if(.., |(at, _)| *at <= now)
            .map(|(_, id)| id)
            .collect();
        for id in due {
            self.starts(&id)?;
        }
        let due = |s: &Session| s.next.is_some_and(|at| at <= now);
        let due = self.sessions.iter().filter(|(_, s)| due(s));
        for id in due.map(|(id, _)| id.clone()).collect::<Vec<_>>() {
            self.goes_on(&id);
        }
        if self.faults && self.trouble <= now {
            self.goes_wrong();
            self.trouble = self.now + self.within(MINUTE, 2 * HOUR);
        }
        Ok(())
    }

    /// A pane opens, and a program starts in it.
    fn starts(&mut self, id: &str) -> Result<(), String> {
        let (now, work) = (self.now, self.within(MINUTE, 3 * HOUR));
        let session = self.sessions.get_mut(id).ok_or("A pane has no session.")?;
        if self.gate && (session.alive || session.stopped) {
            self.happened("late pane");
            return Ok(());
        }
        if session.alive {
            return Err(format!("two programs run in {id}"));
        }
        session.alive = true;
        if session.chat {
            session.does(Doing::Idle { since: now }, now, None);
            return Ok(());
        }
        session.does(Doing::Working, now, Some(work));
        self.happened("start");
        let mission = id.rsplit_once("-w").map_or(id, |(mission, _)| mission);
        let worker = short_name(mission, id).ok_or("A worker has no name.")?;
        let ran = self.ran.insert(format!("{mission}-{worker}"), id.into());
        match ran.filter(|ran| ran != id) {
            Some(ran) => Err(format!("{worker} ran in {ran} and in {id}")),
            None => Ok(()),
        }
    }

    /// What a session does next by itself.
    fn goes_on(&mut self, id: &str) {
        let roll = if self.faults { self.within(0, 99) } else { 0 };
        let (short, long) = (self.within(0, 90), self.within(MINUTE, 3 * HOUR));
        let (now, fuel) = (self.now, self.within(1, 12) as u32);
        let session = self.sessions.get_mut(id).expect("such a session");
        if session.closed() {
            // The program around a client ends a little later.
            (session.alive, session.next) = (false, None);
            return;
        }
        let works = session.doing == Doing::Working;
        let (doing, next, what) = match roll {
            _ if !works => (Doing::Working, Some(long), "next turn"),
            0..=59 => {
                session.turns += 1;
                session.turn = Some((format!("t{}", session.turns), "It is done.".into()));
                (Doing::Idle { since: now }, None, "result")
            }
            60..=71 => {
                let why = How::Crashed("signal 9".into());
                (Doing::Closed(why), Some(short), "crash")
            }
            72..=76 => (Doing::Closed(How::Quit), Some(short), "exit"),
            77..=83 => (Doing::Working, Some(long), "silence"),
            84..=90 => (Doing::Asking, Some(long), "question"),
            _ => (Doing::WaitingForUsage, Some(long), "worker's limit"),
        };
        session.does(doing, now, next);
        session.mute = what == "silence";
        if works {
            let its = |m: &&mut Mission| id.starts_with(&format!("{}-", m.record.id));
            let mission = self.missions.iter_mut().find(its).expect("its mission");
            *mission.used.entry(now / DAY).or_default() += fuel;
        }
        self.happened(what);
    }

    // ---- What goes wrong ----

    fn goes_wrong(&mut self) {
        let now = self.now;
        let i = self.within(0, self.missions.len() as u64 - 1) as usize;
        let long = self.within(MINUTE, 8 * HOUR);
        if !self.missions[i].active() && self.chance(50) {
            return self.switches(i);
        }
        match self.within(0, 99) {
            0..=7 => {
                self.happened("Rex goes away");
                self.rex = now + long / 4;
                self.coming.clear();
                for s in self.sessions.values_mut().filter(|s| s.alive) {
                    if !s.closed() {
                        s.does(Doing::Closed(How::Lost), now, None);
                    }
                    s.alive = false;
                }
            }
            8..=17 => self.stops(),
            18..=25 => self.sleeps(long),
            26..=47 => {
                let login = self.within(0, 2) as usize;
                let until = now + self.within(HOUR, 40 * HOUR);
                self.logins[login].1 = match self.within(0, 9) {
                    0..=4 => Level::Empty(until),
                    5..=6 => Level::Low,
                    _ => Level::Free,
                };
            }
            48..=54 => {
                // The person changes the brief.
                let m = &mut self.missions[i];
                m.write(now, Author::Person, EntryKind::Brief, "Do more.".into());
                m.record.brief_revision = m.record.revision;
                m.record.check_at = m.active().then_some(now);
                m.record.done = false;
            }
            55..=64 => self.asks(i, &start()),
            65..=71 => {
                let workers = &self.missions[i].manager.workers;
                if let Some(worker) = workers.last().map(|w| w.name.clone()) {
                    let act = if long.is_multiple_of(3) {
                        Act::Stop { session: worker }
                    } else {
                        tell(&worker)
                    };
                    self.asks(i, &act);
                }
            }
            72..=75 => self.switches(i),
            76..=87 => {
                // The person closes a pane, or its client crashes.
                let how = if long.is_multiple_of(4) {
                    How::Crashed("signal 9".into())
                } else {
                    How::Person
                };
                let mine = format!("m-{i}-");
                let open = |(id, s): &(&String, &Session)| s.alive && id.starts_with(&mine);
                let open: Vec<_> = self.sessions.iter().filter(open).collect();
                let one = open.get(long as usize % open.len().max(1));
                if let Some(id) = one.map(|(id, _)| (*id).clone()) {
                    let ends = self.within(0, 90);
                    let session = self.sessions.get_mut(&id).expect("such a session");
                    if !session.closed() {
                        session.does(Doing::Closed(how), now, Some(ends));
                        self.happened("closed pane");
                    }
                }
            }
            88..=92 => {
                // The person opens a closed worker again.
                let m = &self.missions[i];
                let all = m.manager.workers.iter().filter_map(|w| w.session.clone());
                let all: Vec<_> = all.filter(|_| m.active() && self.rex <= now).collect();
                let one = all.get(long as usize % all.len().max(1));
                let session = one.and_then(|id| self.sessions.get_mut(id));
                if let Some(session) = session.filter(|s| s.closed() && !s.alive) {
                    (session.alive, session.stopped) = (true, false);
                    session.does(Doing::Idle { since: now }, now, None);
                    self.happened("worker opened by the person");
                }
            }
            93..=94 => {
                self.happened("closed group");
                for s in self.sessions.values_mut().filter(|s| s.alive) {
                    if !s.closed() {
                        s.does(Doing::Closed(How::Group), now, Some(3));
                    }
                }
            }
            _ => self.answers(),
        }
    }

    /// The person pauses a mission, or lets one go on.
    fn switches(&mut self, i: usize) {
        self.happened("pause or reopening");
        let m = &mut self.missions[i];
        m.record.status = match m.record.status {
            Status::Active => Status::Paused,
            Status::Paused | Status::Archived => Status::Active,
        };
        m.record.check_at = m.active().then_some(self.now + 120);
        m.write(self.now, Author::Person, EntryKind::Note, "Changed.".into());
    }

    /// The person answers every open question.
    fn answers(&mut self) {
        let now = self.now;
        for i in 0..self.missions.len() {
            let pick = self.within(0, 7) as usize;
            let mission = &mut self.missions[i];
            for (key, choices) in std::mem::take(&mut mission.questions) {
                let choice = choices.get(pick % choices.len().max(1));
                let words = choice.map_or("Yes.", String::as_str);
                let text = format!("{key}? {words}");
                let entry = mission.write(now, Author::Person, EntryKind::Answer, text);
                entry.key = choice.map(|value| serde_json::json!([key, value]).to_string());
            }
        }
    }

    /// The daemon stops, and with it every turn. Another one starts within ten minutes.
    fn stops(&mut self) {
        self.happened("daemon stops");
        self.daemon = self.now + self.within(1, 600);
        if self.faults {
            // The next one has to count first, and now and then it can't for hours.
            let hours = self.daemon.is_multiple_of(4);
            let counted = self.daemon + if hours { 20 * HOUR } else { MINUTE };
            self.blind = (self.daemon, counted);
        }
        for mission in &mut self.missions {
            if mission.run.take().is_some() {
                self.kinds.insert("daemon stops in a turn");
            }
        }
    }

    /// Everything on the computer stands still, and the time goes on.
    fn sleeps(&mut self, long: Secs) {
        self.happened("sleep");
        self.now += long;
        for s in self.sessions.values_mut() {
            s.since += long;
            s.next = s.next.map(|at| at + long);
            if let Doing::Idle { since } = &mut s.doing {
                *since += long;
            }
        }
        self.coming.iter_mut().for_each(|(at, _)| *at += long);
        for mission in &mut self.missions {
            mission.run = mission.run.map(|(id, ends)| (id, ends + long));
        }
        (self.rex, self.daemon) = (self.rex + long, self.daemon + long);
        self.blind = (self.blind.0 + long, self.blind.1 + long);
    }

    /// Whether nobody can count now, and whether that has lasted for minutes.
    fn blind(&self) -> (bool, bool) {
        let (from, until) = self.blind;
        let blind = (from..until).contains(&self.now);
        (blind, blind && self.now >= from + 2 * MINUTE)
    }

    /// The chat asks for something. The daemon answers without a look at the sessions.
    fn asks(&mut self, i: usize, act: &Act) {
        let (blind, count_fails) = self.blind();
        let seen = Seen {
            sessions: BTreeMap::new(),
            turn: None,
            room: Room::Empty { until: None },
            rex: false,
            folder: Folder::Own,
            usual: Family::Opus,
            week: (!blind).then(|| self.missions[i].week(self.now)),
            count_fails,
        };
        let step = self.missions[i].view(&seen, self.now);
        if let Ok((step, _)) = step.act(&Author::Chat, act) {
            self.store(i, step).expect("a step that fits");
        }
    }

    // ---- The daemon ----

    fn seen(&self, i: usize) -> Seen {
        let mission = &self.missions[i];
        let sessions = |mission: &Mission| -> BTreeMap<_, _> {
            let workers = mission.manager.workers.iter();
            let all = workers.filter_map(Worker::observed_session);
            let all = all.chain(mission.record.chat.as_deref());
            all.filter_map(|id| Some((id.to_owned(), self.sessions.get(id)?.seen(self.now))))
                .collect()
        };
        let mut seen = sessions(mission);
        let mut occupied = BTreeSet::new();
        if !mission.own {
            for (other, m) in self.missions.iter().enumerate() {
                if other == i || m.own || !(m.active() || m.busy) {
                    continue;
                }
                let observed = sessions(m);
                for worker in m
                    .manager
                    .workers
                    .iter()
                    .filter(|w| w.uses_folder(&observed))
                {
                    let folder = worker
                        .observed_session()
                        .and_then(|id| self.sessions.get(id))
                        .and_then(|s| s.folder.as_ref())
                        .unwrap_or(&m.record.folder);
                    occupied.insert(folder);
                }
            }
            for (id, session) in &mut seen {
                if let Some(folder) = &self.sessions[id].folder
                    && folder != &mission.record.folder
                {
                    session.elsewhere = Some((folder.into(), occupied.contains(folder)));
                }
            }
        }
        let (blind, count_fails) = self.blind();
        Seen {
            sessions: seen,
            turn: mission.run.map(|(id, _)| id),
            room: self.room(&mission.manager),
            rex: self.rex <= self.now,
            folder: if mission.own {
                Folder::Own
            } else {
                Folder::Shared {
                    taken: occupied.contains(&mission.record.folder),
                }
            },
            usual: Family::Opus,
            week: (!blind).then(|| mission.week(self.now)),
            count_fails,
        }
    }

    fn room(&self, manager: &Manager) -> Room {
        let free = |fresh: bool| {
            let fits = |l: &Login| manager.avoid().contains(&l.id) != fresh;
            let mut logins = self.logins.iter();
            logins.find(|(l, level)| *level == Level::Free && fits(l))
        };
        let low = || self.logins.iter().find(|(_, level)| *level == Level::Low);
        let until = self.logins.iter().filter_map(|(_, level)| match level {
            Level::Empty(until) => Some(*until),
            _ => None,
        });
        match (free(true).or_else(|| free(false)), low()) {
            (Some((login, _)), _) => Room::Free(login.clone()),
            (None, Some((login, _))) => Room::Reserve(login.clone()),
            // Now and then nobody knows when the first one resets.
            (None, None) => Room::Empty {
                until: until.min().filter(|until| until % 4 > 0),
            },
        }
    }

    /// Looks at every mission and carries out what it asks for, until nothing is left. Says
    /// no when the daemon stopped in the middle of it.
    fn keeps(&mut self) -> Result<bool, String> {
        let mut tried = Vec::new();
        for _ in 0..200 {
            let mut rests = true;
            let mut refresh = 0;
            let mut snapshots = Vec::with_capacity(self.missions.len());
            for i in 0..self.missions.len() {
                let mut looks = 0;
                loop {
                    let (changed, seen) = self.look(i, |view| view.look())?;
                    if !changed {
                        snapshots.push(seen);
                        break;
                    }
                    (rests, looks) = (false, looks + 1);
                    // Only earlier missions were observed before this change.
                    refresh = i;
                    if looks > 32 {
                        return Err(format!("m-{i} doesn't come to rest"));
                    }
                }
            }
            for (i, seen) in snapshots[..refresh].iter_mut().enumerate() {
                *seen = self.seen(i);
            }
            // Groups and pending actions see the same state until something changes.
            let mut current = !self.groups(&snapshots)?;
            rests &= current;
            for (i, seen) in snapshots.into_iter().enumerate() {
                let seen = if current { seen } else { self.seen(i) };
                for what in self.missions[i].view(&seen, self.now).todo() {
                    if tried.contains(&what) {
                        continue;
                    }
                    let mission = &self.missions[i];
                    let waived = mission.manager.limit.count == Count::Waived;
                    let held = match self.blind().0 {
                        true => mission.record.limit.is_some() && !waived,
                        false => mission.at_limit(self.now),
                    };
                    if held && self.is_work(&what) {
                        return Err(format!("m-{i} may be at its limit, and wants {what:?}"));
                    }
                    tried.push(what.clone());
                    rests = false;
                    current = false;
                    if self.faults && self.chance(1) {
                        self.stops();
                        return Ok(false);
                    }
                    let news = self.carries_out(i, what);
                    if self.faults && self.chance(2) {
                        self.stops();
                        return Ok(false);
                    }
                    if let Some((key, pane)) = news {
                        self.look(i, |view| view.opened(&key, pane))?;
                    }
                }
            }
            if rests {
                return Ok(true);
            }
        }
        Err("the missions don't come to rest".into())
    }

    /// Whether something would use fuel that isn't used yet.
    fn is_work(&self, what: &Do) -> bool {
        match what {
            Do::Type { .. } => true,
            // Rex may have the request already, or the person opened the session.
            Do::Open { key, session, .. } => {
                let session = self.sessions.get(session.as_ref().unwrap_or(key));
                !self.asked.contains_key(key) && session.is_none_or(Session::closed)
            }
            Do::OpenChat { .. } | Do::Settle { .. } | Do::Close { .. } => false,
        }
    }

    fn look(
        &mut self,
        i: usize,
        rule: impl FnOnce(View) -> Option<Step>,
    ) -> Result<(bool, Seen), String> {
        let seen = self.seen(i);
        let mission = &self.missions[i];
        if (mission.active() || mission.busy)
            && let Some(step) = rule(mission.view(&seen, self.now))
        {
            self.store(i, step)?;
            return Ok((true, seen));
        }
        Ok((false, seen))
    }

    fn groups(&mut self, seen: &[Seen]) -> Result<bool, String> {
        if self.missions.iter().all(|m| m.manager.group.is_none()) {
            return Ok(false);
        }
        let views = self.missions.iter().zip(seen);
        let views = views.filter(|(m, _)| m.active() || m.busy);
        let views: Vec<_> = views.map(|(m, seen)| m.view(seen, self.now)).collect();
        let steps = group(&views);
        let any = !steps.is_empty();
        for (id, step) in steps {
            let its = |m: &Mission| m.record.id == id;
            let i = self.missions.iter().position(its).ok_or("no mission")?;
            self.store(i, step)?;
        }
        Ok(any)
    }

    /// Stores a step as the database does, and lets only the turn in the record run.
    fn store(&mut self, i: usize, step: Step) -> Result<(), String> {
        let (now, long) = (self.now, self.within(5, 600));
        self.note(|| {
            let lines: Vec<_> = step.lines.iter().map(|l| &l.text).collect();
            let (next, turn) = (step.check_at.map(clock), &step.manager.turn);
            format!(
                "m-{i} {:?}, next {next:?}, {lines:?}, {turn:?}",
                step.status
            )
        });
        let mission = &mut self.missions[i];
        let (manager, lost) = Manager::read(&step.manager.json(), 0);
        if lost.is_some() || manager != step.manager {
            return Err("the manager can't be read back".into());
        }
        mission.busy = step.busy();
        let full = |manager: &Manager| manager.limit.full.is_some();
        match (full(&mission.manager), full(&manager), step.limit) {
            (false, true, _) => self.kinds.insert("limit reached"),
            (true, false, Some(_)) => self.kinds.insert("limit raised"),
            (true, false, None) if step.status == Status::Active => {
                self.kinds.insert("below the limit again")
            }
            _ => false,
        };
        match (mission.manager.limit.count, manager.limit.count) {
            (Count::Works, Count::Fails) => self.kinds.insert("nobody can count"),
            (Count::Fails, Count::Waived) => self.kinds.insert("goes on without a count"),
            _ => false,
        };
        mission.manager = manager;
        for line in step.lines {
            if line.key.is_some() && mission.log.iter().any(|e| e.key == line.key) {
                return Err(format!("the log has {:?} twice", line.key));
            }
            let entry = mission.write(now, line.author, line.kind, line.text);
            (entry.session, entry.key) = (line.session, line.key);
        }
        let record = &mut mission.record;
        record.status = step.status;
        record.status_line = step.status_line;
        record.done = step.done;
        record.check_at = step.check_at;
        record.run_at = step.run_at;
        record.read_to = record.read_to.max(step.read_to);
        record.limit = step.limit.map_or(record.limit, Limit::fuel);
        record.revision += 1;
        for key in step.withdraw {
            mission.questions.remove(&key);
        }
        for question in step.asks {
            let vapors = question.key.starts_with("fuel-");
            let open = mission.questions.insert(question.key, question.choices);
            if vapors && open.is_some() {
                return Err("it asked about its limit or its count twice".into());
            }
        }
        let turn = mission.manager.turn.as_ref();
        if mission.run.map(|(id, _)| id) == turn.map(|turn| turn.id) {
            return Ok(());
        }
        mission.run = turn.map(|turn| (turn.id, now + long));
        let Some(turn) = turn else {
            return Ok(());
        };
        if !matches!(turn.model, Family::Opus | Family::Astra) {
            return Err(format!("The manager chose {:?}.", turn.model));
        }
        let new = &mission.log[mission.last_start as usize..turn.read as usize];
        let requested = new.iter().any(|entry| {
            entry.author == Author::Person
                && matches!(entry.kind, EntryKind::Answer | EntryKind::Message)
        });
        mission.last_start = turn.read;
        *mission.used.entry(now / DAY).or_default() += 1;
        mission.began.retain(|at| now < at + HOUR);
        mission.began.push(now);
        if mission.began.len() > 6 && !requested {
            return Err("it exceeded six turns in an hour without a new answer or message".into());
        }
        if turn.reserve {
            let before = mission.reserve.replace(now);
            if before.is_some_and(|at| now < at + 6 * HOUR) {
                return Err("it used the reserve twice in six hours".into());
            }
            self.happened("turn on the reserve");
        }
        self.happened("turn");
        Ok(())
    }

    /// Asks Rex. Nothing comes back when Vapor has nothing to note, or has to ask again.
    fn carries_out(&mut self, i: usize, what: Do) -> Option<(String, Pane)> {
        let now = self.now;
        self.note(|| format!("m-{i} {what:?}"));
        match what {
            Do::Open { key, session, .. } => self.opens(i, key, session, false),
            Do::OpenChat { key, session } => self.opens(i, key, session, true),
            Do::Settle { key, session } => {
                let never = Pane::Never("no program started".into());
                let again = session.is_some();
                let id = session.unwrap_or_else(|| key.clone());
                let session = self.sessions.get_mut(&id);
                // Nobody asked for this pane.
                let Some(session) = session.filter(|s| !(again && s.closed())) else {
                    return Some((key, never));
                };
                if session.alive || (session.closed() && !session.stopped) {
                    return Some((key, Pane::Started(id)));
                }
                session.stopped = true;
                let failed = How::Crashed("no program started".into());
                session.does(Doing::Closed(failed), now, None);
                self.happened("pane given up");
                Some((key, never))
            }
            Do::Close { session } => {
                let session = self.sessions.get_mut(&session)?;
                if !session.alive || self.rex <= now {
                    (session.alive, session.stopped) = (false, true);
                    if !session.closed() {
                        session.does(Doing::Closed(How::Person), now, None);
                    }
                    session.next = None;
                }
                None
            }
            Do::Type { session, key, .. } => {
                let (hears, next) = (self.chance(85), now + self.within(1, 100));
                let target = self.sessions.get_mut(&session)?;
                let idle = matches!(target.doing, Doing::Idle { .. });
                let workers = &mut self.missions[i].manager.workers;
                let tell = workers
                    .iter_mut()
                    .find(|w| w.session.as_ref() == Some(&session))
                    .and_then(|w| w.tell.as_mut())
                    .expect("a saved instruction");
                assert_eq!(tell.key, key);
                assert!(!tell.delivered, "a confirmed instruction went out again");
                if self.typed.insert(key) && idle && (hears || !self.faults) {
                    tell.delivered = true;
                    target.next = Some(next);
                }
                None
            }
        }
    }

    fn opens(
        &mut self,
        i: usize,
        key: String,
        session: Option<String>,
        chat: bool,
    ) -> Option<(String, Pane)> {
        let now = self.now;
        if self.rex > now {
            return None;
        }
        // The worker's copy comes before Rex, also when Rex has the request already.
        if self.faults && self.chance(3) {
            self.happened("failing Git");
            return Some((key, Pane::Stuck("git worktree: it failed".into())));
        }
        if let Some(id) = self.asked.get(&key) {
            // A daemon that stopped since then asked for it.
            return Some((key, Pane::Asked(id.clone())));
        }
        let new = session.is_none();
        let id = session.unwrap_or_else(|| key.clone());
        if let Some(known) = self.sessions.get(&id) {
            if !known.closed() {
                // The person opened it.
                return Some((key, Pane::Asked(id)));
            }
            if known.alive {
                return None;
            }
        }
        if new && self.logins.iter().all(|(_, level)| *level != Level::Free) {
            self.happened("start without a login");
            return Some((key, Pane::Later("no login has room".into())));
        }
        if self.faults && self.chance(3) {
            return Some((key, Pane::Never("Rex refused".into())));
        }
        let after = match self.within(0, 99) {
            _ if !self.faults => Some(5),
            0..=79 => Some(self.within(1, 20)),
            80..=91 => Some(self.within(60, 900)),
            _ => None,
        };
        let known = self.sessions.entry(id.clone());
        let session = known.or_insert_with(|| {
            let mut session = Session::new(chat, now);
            if !chat {
                session.folder = Some(self.missions[i].record.folder.clone());
            }
            session
        });
        session.stopped = false;
        session.does(Doing::Opening, now, None);
        if chat {
            self.missions[i].record.chat = Some(id.clone());
        }
        self.asked.insert(key.clone(), id.clone());
        self.coming
            .extend(after.map(|after| (now + after, id.clone())));
        Some((key, Pane::Asked(id)))
    }

    /// Turns of the manager that end now.
    fn thinks(&mut self) -> Result<(), String> {
        for i in 0..self.missions.len() {
            let Some((id, _)) = self.missions[i].run.filter(|(_, ends)| *ends <= self.now) else {
                continue;
            };
            let roll = if self.faults { self.within(0, 99) } else { 99 };
            let outcome = match roll {
                0..=11 => {
                    self.happened("broken answer");
                    Outcome::Failed("It gave no answer.".into())
                }
                12..=19 => {
                    self.happened("limit in a turn");
                    let until = self.now + self.within(HOUR, 30 * HOUR);
                    let turn = self.missions[i].manager.turn.as_ref();
                    let its = turn.map(|turn| turn.login.clone());
                    for (login, level) in &mut self.logins {
                        if Some(&login.id) == its.as_ref() {
                            *level = Level::Empty(until);
                        }
                    }
                    Outcome::Limit
                }
                20..=24 => {
                    self.happened("answer that doesn't fit");
                    let session = "w99".into();
                    self.answer(vec![start(), Act::Stop { session }])
                }
                _ if self.faults => {
                    let acts = self.plan(i);
                    self.answer(acts)
                }
                _ => self.answer(Vec::new()),
            };
            self.look(i, |view| view.ended(id, outcome))?;
        }
        Ok(())
    }

    fn answer(&mut self, actions: Vec<Act>) -> Outcome {
        let answer = ManagerAnswer {
            totals: Some(Default::default()),
            status: format!("It goes on, says turn {}.", self.within(0, 9)),
            next_check: String::new(),
            done: self.faults && self.chance(20),
            actions,
        };
        let next = if self.faults {
            self.within(MINUTE, 30 * HOUR)
        } else {
            DAY
        };
        Outcome::Answer(answer, self.now + next)
    }

    /// What a manager could want.
    fn plan(&mut self, i: usize) -> Vec<Act> {
        let workers = &self.missions[i].manager.workers;
        let open = |stage: &Stage| matches!(stage, Stage::Open);
        let open = workers.iter().filter(|w| open(&w.stage));
        let open: Vec<_> = open.map(|w| w.name.clone()).collect();
        let few = open.len() < 2;
        let mut acts = Vec::new();
        for session in open {
            match self.within(0, 9) {
                0..=2 => acts.push(tell(&session)),
                3..=4 => acts.push(Act::Stop { session }),
                _ => {}
            }
        }
        if few && self.chance(70) {
            acts.push(start());
        }
        if self.chance(10) {
            acts.push(Act::Ask {
                key: "color".into(),
                question: "Which color?".into(),
                choices: Vec::new(),
            });
        }
        acts
    }

    // ---- What has to hold ----

    /// Holds whenever the daemon has nothing left to do. `since` is how long ago that was
    /// the last time.
    fn check(&mut self, since: Secs) -> Result<(), String> {
        let now = self.now;
        let free = self.logins.iter().any(|(_, level)| *level == Level::Free);
        let (blind, fails) = self.blind();
        let works = |id: &&String| {
            let doing = self.sessions.get(*id).filter(|s| s.alive).map(|s| &s.doing);
            matches!(
                doing,
                Some(Doing::Working | Doing::Asking | Doing::WaitingForUsage)
            )
        };
        let shared = self.missions.iter().filter(|m| !m.own);
        let workers = shared.flat_map(|m| &m.manager.workers);
        let in_it = workers.filter_map(|w| w.session.as_ref());
        let mut writing = BTreeMap::new();
        for id in in_it.filter(works) {
            let folder = self.sessions[id]
                .folder
                .as_ref()
                .ok_or("a worker has no folder")?;
            if let Some(other) = writing.insert(folder, id) {
                return Err(format!("{other} and {id} work in {folder}"));
            }
        }
        for m in &mut self.missions {
            let id = &m.record.id;
            let turn = m.run.map(|(id, _)| id);
            if turn != m.manager.turn.as_ref().map(|turn| turn.id) {
                return Err(format!("another turn of {id} runs than the record says"));
            }
            let active = m.record.status == Status::Active;
            if turn.is_some() && !active {
                return Err(format!("{id} isn't active and thinks"));
            }
            let full = m.manager.limit.full;
            let past = full.is_some_and(|full| full.until <= now);
            let wrong = match blind {
                true => fails && past,
                false => past || full.is_some() != m.at_limit(now),
            };
            if active && wrong {
                return Err(format!("{id} is wrong about its limit: {full:?}"));
            }
            // One that is done has nothing to ask for.
            let count = m.manager.limit.count;
            let limited = blind && m.record.limit.is_some();
            let silent = fails && full.is_none() && !m.record.done && count == Count::Works;
            if active && (limited && silent || !limited && count != Count::Works) {
                return Err(format!("{id} is wrong about its count: {count:?}"));
            }
            let next = m.record.check_at.is_some_and(|at| at > now);
            if active && !next && turn.is_none() {
                return Err(format!("{id} stands still"));
            }
            let unread = &m.log[m.record.read_to as usize..];
            let sessions = &self.sessions;
            let news = |e: &Entry| match e.kind {
                // The rules carry out what the person answers about the limit and the count.
                EntryKind::Answer => !e.text.starts_with("fuel-"),
                EntryKind::Problem => true,
                EntryKind::Result => {
                    let its = e.session.as_ref().and_then(|id| sessions.get(id));
                    m.record.every_secs.is_none() && its.is_some_and(|s| s.doing != Doing::Working)
                }
                _ => false,
            };
            if turn.is_some() || !unread.iter().any(news) {
                m.waited = 0;
            } else if active && free {
                m.waited += since;
            }
            // After failures, the next try waits for up to six hours.
            if m.waited > 7 * HOUR {
                return Err(format!("news for {id} waited for hours"));
            }
        }
        Ok(())
    }

    /// Holds after three days without trouble.
    fn recovered(&self) -> Result<(), String> {
        // Where Git gives no copies, the others wait for the worker that works.
        let works = |(i, m): (usize, &Mission)| !m.own && m.manager.works(&self.seen(i).sessions);
        let taken = self.missions.iter().enumerate().any(works);
        for (i, m) in self.missions.iter().enumerate() {
            let (id, mine) = (&m.record.id, format!("m-{i}-"));
            match m.record.status {
                Status::Active => {
                    let unread = &m.log[m.record.read_to as usize..];
                    let old = unread.iter().find(|e| e.at + 26 * HOUR < self.now);
                    // The manager of a mission that is done rests for up to a week.
                    if let Some(old) = old.filter(|_| !m.record.done) {
                        return Err(format!("nobody read this in {id}: {old:?}"));
                    }
                    let may_wait = m.at_limit(self.now) || (taken && !m.own);
                    let waits = |stage: &Stage| match stage {
                        Stage::Opening { since, .. } => since + 15 * MINUTE < self.now,
                        stage => *stage == Stage::Queued && !may_wait,
                    };
                    if let Some(w) = m.manager.workers.iter().find(|w| waits(&w.stage)) {
                        return Err(format!("{id} never opened {w:?}"));
                    }
                    if m.manager.trouble.failed > 0 {
                        return Err(format!("{id} never got over its trouble"));
                    }
                }
                Status::Archived => {
                    let mut sessions = self.sessions.iter();
                    let left = sessions.find(|(id, s)| s.alive && id.starts_with(&mine));
                    if m.busy || left.is_some() {
                        let left = left.map(|(id, _)| id);
                        return Err(format!("{id} is archived, and {left:?} runs"));
                    }
                }
                Status::Paused => {}
            }
        }
        Ok(())
    }
}

fn start() -> Act {
    Act::Start {
        client: Client::Claude,
        model: Family::Opus,
        effort: None,
        brief: "Fix the page.".into(),
    }
}

fn tell(worker: &str) -> Act {
    Act::Tell {
        session: worker.into(),
        text: "Fix the next page too.".into(),
    }
}

fn clock(at: Secs) -> String {
    let at = at.saturating_sub(T0);
    let (hour, minute) = (at % DAY / HOUR, at % HOUR / MINUTE);
    format!("day {} {hour:02}:{minute:02}:{:02}", at / DAY, at % MINUTE)
}

/// A week with trouble, and three days without. Returns what happened in it.
fn week(seed: u64, gate: bool, trace: bool) -> Result<BTreeSet<&'static str>, String> {
    let mut week = Week::new(seed, gate);
    week.trace = trace.then(VecDeque::new);
    let say = |week: &Week, why| {
        let before = week.trace.iter().flatten().cloned();
        let left = week.missions.iter().filter(|_| week.trace.is_some());
        let left = left.flat_map(|m| {
            let status = format!("{} {:?}", m.record.id, m.record.status);
            let live = |w: &&Worker| w.holds_place() || w.stage == Stage::Queued;
            let workers = m.manager.workers.iter().filter(live).map(|w| {
                let doing = w.session.as_ref().and_then(|id| week.sessions.get(id));
                let doing = doing.map(|s| (&s.doing, s.alive));
                format!(
                    "{} {:?}, owes {}, tell {:?}, {doing:?}",
                    w.name, w.stage, w.owes, w.tell
                )
            });
            std::iter::once(status).chain(workers)
        });
        let all: String = before.chain(left).map(|line| line + "\n").collect();
        format!("{all}Test failed: seed {seed}, {}: {why}", clock(week.now))
    };
    week.run(7).map_err(|why| say(&week, why))?;
    week.faults = false;
    (week.rex, week.daemon) = (week.now, week.now);
    week.blind = (week.now, week.now);
    week.logins.iter_mut().for_each(|(_, l)| *l = Level::Free);
    week.run(3).map_err(|why| say(&week, why))?;
    week.recovered().map_err(|why| say(&week, why))?;
    Ok(week.kinds)
}

// [missions.stop]
#[test]
fn archiving_again_finds_a_chat_reopened_while_a_worker_was_closing() -> Result<(), String> {
    let mut week = Week::new(0, true);
    week.faults = false;
    week.asks(0, &start());
    week.keeps()?;
    week.now += 5;
    week.happens()?;
    week.keeps()?;
    let chat = "m-0-chat";
    week.missions[0].record.status = Status::Archived;
    week.look(0, |view| view.look())?;
    assert!(
        week.carries_out(
            0,
            Do::Close {
                session: chat.into()
            }
        )
        .is_none()
    );
    week.look(0, |view| view.look())?;
    assert!(week.missions[0].busy);
    assert!(!week.missions[0].manager.chat.closing);

    // The person visits the chat and archives the mission again between looks.
    week.missions[0].record.status = Status::Paused;
    let session = week.sessions.get_mut(chat).unwrap();
    session.alive = true;
    session.stopped = false;
    session.does(Doing::Idle { since: week.now }, week.now, None);
    week.missions[0].record.status = Status::Archived;
    week.keeps()?;
    assert!(!week.sessions[chat].alive);
    assert!(!week.sessions["m-0-w1"].alive);
    assert!(!week.missions[0].busy);
    Ok(())
}

// [missions.turn]
// [missions.stop] An earlier manager's verdict cannot close work the
// chat accepted during its turn, even after a crash and a lost reply.
#[test]
fn a_restarted_manager_must_verify_the_new_finding() -> Result<(), String> {
    use vapor_proto::missions::{Disposition, FindingTotals, Priority};
    let mut week = Week::new(8421, true);
    week.faults = false;
    week.missions.truncate(1);
    week.missions[0].record.auto_stop = Some(Default::default());
    week.now += 2 * MINUTE;
    week.keeps()?;
    let (first, _) = week.missions[0].run.expect("initial review");
    let finding = |state, detail: &str| Act::Finding {
        key: "upload".into(),
        priority: Some(Priority::P1),
        title: Some("Two uploads on retry".into()),
        state,
        detail: detail.into(),
    };
    week.asks(0, &finding(Disposition::Open, "Reproduce the duplicate."));
    week.stops();
    week.now = week.daemon;
    week.keeps()?;
    let (retry, _) = week.missions[0].run.expect("repeat the lost review");
    assert_ne!(first, retry);
    let complete = |actions, next| {
        Outcome::Answer(
            ManagerAnswer {
                totals: Some(FindingTotals { p0: 0, p1: 1 }),
                status: "Review finished.".into(),
                next_check: String::new(),
                done: true,
                actions,
            },
            next,
        )
    };
    let stale = complete(
        vec![finding(Disposition::Verified, "Earlier run.")],
        week.now + HOUR,
    );
    assert!(!week.look(0, |v| v.ended(first, stale))?.0);
    let premature = complete(vec![], week.now + HOUR);
    week.look(0, |v| v.ended(retry, premature))?;
    week.keeps()?;
    let m = &week.missions[0];
    assert!(m.active() && !m.record.done);
    assert_eq!(m.manager.findings["upload"].state, Disposition::Open);
    week.now += HOUR;
    week.keeps()?;
    let (last, _) = week.missions[0].run.expect("check again");
    let verified = complete(
        vec![finding(Disposition::Verified, "One upload in run 42.")],
        week.now + DAY,
    );
    week.look(0, |v| v.ended(last, verified))?;
    week.stops();
    week.now = week.daemon + DAY;
    week.keeps()?;
    let m = &week.missions[0];
    assert_eq!(m.record.status, Status::Paused);
    assert!(m.record.done && m.record.check_at.is_none() && m.run.is_none());
    assert_eq!(m.manager.findings["upload"].detail, "One upload in run 42.");
    Ok(())
}

// [missions.stop] The daemon loses the manager turn after a scheduled run.
#[test]
fn a_scheduled_result_survives_a_restart_without_repeating_the_job() -> Result<(), String> {
    let mut week = Week::new(42, true);
    week.faults = false;
    let mission = &mut week.missions[0];
    mission.record.every_secs = Some(6 * HOUR);
    mission.record.auto_stop = Some(Default::default());
    mission.record.run_at = Some(T0);
    mission.record.check_at = Some(T0);
    mission.manager.look_at = Some(T0);
    week.keeps()?;
    week.now += 5;
    week.happens()?;
    week.keeps()?;
    week.goes_on("m-0-w1");
    week.now += MINUTE;
    week.keeps()?;
    let (first, _) = week.missions[0].run.expect("review the worker result");
    week.stops();
    week.now = week.daemon;
    week.keeps()?;
    let (retry, _) = week.missions[0].run.expect("retry the review");
    assert_ne!(first, retry);
    let answer = ManagerAnswer {
        totals: Some(Default::default()),
        status: "Approved.".into(),
        next_check: String::new(),
        done: true,
        actions: Vec::new(),
    };
    let outcome = Outcome::Answer(answer, week.now + DAY);
    week.look(0, |view| view.ended(retry, outcome))?;
    week.keeps()?;
    week.now += 6 * HOUR;
    week.keeps()?;
    assert_eq!(week.missions[0].record.status, Status::Paused);
    assert_eq!(week.missions[0].manager.hired, 1);
    Ok(())
}

#[test]
fn a_withdrawal_cancels_only_earlier_asks_for_its_key() -> Result<(), String> {
    let mut week = Week::new(0, true);
    week.faults = false;
    week.now += 120;
    week.keeps()?;
    let (turn, _) = week.missions[0].run.unwrap();
    let ask = |key: &str| Act::Ask {
        key: key.into(),
        question: "Release today?".into(),
        choices: Vec::new(),
    };
    let withdraw = |key: &str| Act::Withdraw { key: key.into() };
    let answer = week.answer(vec![ask("a"), withdraw("b"), ask("b"), withdraw("a")]);
    week.look(0, |view| view.ended(turn, answer))?;
    let questions = &week.missions[0].questions;
    assert_eq!(questions.len(), 1);
    assert!(questions.contains_key("b"));
    Ok(())
}

#[test]
fn a_failed_replay_keeps_the_folder_of_a_worker_rex_already_accepted() -> Result<(), String> {
    for retry in [false, true] {
        let mut week = Week::new(9, true);
        week.faults = false;
        let id = "m-3-w1";
        week.asks(3, &start());
        if retry {
            week.keeps()?;
            week.now += 5;
            week.happens()?;
            week.keeps()?;
            let worker = week.sessions.get_mut(id).unwrap();
            worker.alive = false;
            worker.does(
                Doing::Closed(How::Crashed("signal 9".into())),
                week.now,
                None,
            );
        }
        week.look(3, |view| view.look())?;
        let seen = week.seen(3);
        let open = week.missions[3].view(&seen, week.now).todo().pop().unwrap();
        let (key, reply) = week.carries_out(3, open).unwrap();
        assert_eq!(reply, Pane::Asked(id.into()));
        // The daemon stops before storing the reply. On the first start
        // the pane is still opening. On retry it is already at work.
        week.stops();
        week.daemon = week.now;
        if retry {
            week.now += 5;
            week.happens()?;
        }
        week.asks(2, &start());
        week.look(3, |view| {
            view.opened(&key, Pane::Stuck("Git failed".into()))
        })?;
        // The other mission gets the first look after the failure.
        assert_eq!(week.seen(2).folder, Folder::Shared { taken: true });
        week.keeps()?;
        week.now += 5;
        week.happens()?;
        week.keeps()?;
        let worker = &week.missions[3].manager.workers[0];
        assert_eq!(worker.stage, Stage::Open);
        assert_eq!(worker.session.as_deref(), Some(id));
        assert!(worker.owes && worker.tell.is_none());
        assert_eq!(week.missions[2].manager.workers[0].stage, Stage::Queued);
        week.check(5)?;
    }
    Ok(())
}

#[test]
fn moving_a_mission_leaves_its_first_worker_in_the_original_folder() -> Result<(), String> {
    let mut week = Week::new(0, true);
    week.faults = false;
    week.asks(2, &start());
    week.keeps()?;
    week.now += 5;
    week.happens()?;
    week.keeps()?;
    week.missions[2].record.folder = "/other".into();
    week.asks(2, &start());
    week.asks(3, &start());
    week.keeps()?;
    week.now += 5;
    week.happens()?;
    week.keeps()?;
    assert_eq!(week.sessions["m-2-w2"].doing, Doing::Working);
    assert_eq!(week.missions[3].manager.workers[0].stage, Stage::Queued);
    week.check(5)?;
    let first = week.sessions.get_mut("m-2-w1").unwrap();
    first.alive = false;
    first.does(Doing::Closed(How::Person), week.now, None);
    week.keeps()?;
    week.now += 5;
    week.happens()?;
    week.keeps()?;
    assert_eq!(week.sessions["m-3-w1"].doing, Doing::Working);
    week.check(5)
}

// [missions.turn]
#[test]
fn a_permission_decision_invalidates_a_pending_stop() -> Result<(), String> {
    let mut week = Week::new(0, true);
    week.faults = false;
    week.keeps()?; // Set the first scheduled check before the chat hires a worker.
    week.asks(0, &start());
    week.keeps()?;
    week.now += 5;
    week.happens()?;
    week.missions[0].permission(week.now, "m-0-w1");
    week.now += 31;
    week.keeps()?;
    assert!(week.missions[0].run.is_none());
    week.sessions
        .get_mut("m-0-w1")
        .unwrap()
        .does(Doing::Asking, week.now, None);
    week.missions[0].write(
        week.now,
        Author::Person,
        EntryKind::Message,
        "Check progress.".into(),
    );
    week.now += 31;
    week.keeps()?;
    let (turn, _) = week.missions[0]
        .run
        .expect("a turn about the blocked worker");
    let answer = week.answer(vec![Act::Stop {
        session: "w1".into(),
    }]);
    week.missions[0].permission(week.now, "m-0-w1");
    week.look(0, |view| view.ended(turn, answer))?;
    assert_eq!(week.missions[0].manager.workers[0].stage, Stage::Open);
    week.keeps()?;
    assert!(week.sessions["m-0-w1"].alive);
    Ok(())
}

// [missions.recover]
#[test]
fn a_follow_up_survives_an_unrelated_turn_and_finishes_only_once() -> Result<(), String> {
    let mut week = Week::new(0, true);
    week.faults = false;
    let id = "m-0-w1";
    week.asks(0, &start());
    week.keeps()?;
    week.now += 5;
    week.happens()?;
    week.goes_on(id);
    week.keeps()?;
    week.asks(0, &tell("w1"));
    week.look(0, |view| view.look())?;
    let key = week.missions[0].manager.workers[0]
        .tell
        .as_ref()
        .unwrap()
        .key
        .clone();
    // The daemon stopped before queuing. The person starts a turn instead.
    week.stops();
    week.goes_on(id);
    week.now = week.daemon;
    week.keeps()?;
    assert!(week.typed.is_empty());
    week.goes_on(id);
    week.keeps()?;
    assert_eq!(week.typed, BTreeSet::from([key]));
    // The wrapper delivers, the follow-up finishes, and Rex disappears
    // before the next daemon sees any of them.
    week.stops();
    week.goes_on(id);
    week.goes_on(id);
    let session = week.sessions.get_mut(id).unwrap();
    session.alive = false;
    session.does(Doing::Closed(How::Lost), week.now, None);
    week.now = week.daemon;
    week.keeps()?;
    let worker = &week.missions[0].manager.workers[0];
    assert!(!worker.owes && worker.tell.is_none());
    assert_eq!(worker.panes, 1);
    Ok(())
}

#[test]
fn a_queued_retry_reaches_the_pane_the_person_reopened() -> Result<(), String> {
    let mut week = Week::new(0, true);
    week.faults = false;
    week.asks(2, &start());
    for _ in 0..2 {
        week.keeps()?;
        week.now += 5;
        week.happens()?;
        week.keeps()?;
        let session = week.sessions.get_mut("m-2-w1").unwrap();
        assert_eq!(session.doing, Doing::Working);
        session.alive = false;
        session.does(
            Doing::Closed(How::Crashed("signal 9".into())),
            week.now,
            None,
        );
    }
    week.keeps()?;
    week.asks(2, &tell("w1"));
    let session = week.sessions.get_mut("m-2-w1").unwrap();
    session.alive = true;
    session.does(Doing::Idle { since: week.now }, week.now, None);
    week.now += 29;
    week.keeps()?;
    assert!(week.typed.is_empty());
    assert_eq!(week.seen(3).folder, Folder::Shared { taken: false });
    week.now += 1;
    week.keeps()?;
    week.keeps()?;
    assert_eq!(week.typed.len(), 1);
    let worker = &week.missions[2].manager.workers[0];
    assert_eq!(worker.panes, 2);
    assert!(
        worker
            .tell
            .as_ref()
            .unwrap()
            .text
            .contains("Fix the next page too.")
    );
    assert_eq!(week.seen(3).folder, Folder::Shared { taken: true });
    Ok(())
}

#[test]
fn a_jumping_clock_cannot_refill_the_mission_budget() -> Result<(), String> {
    for (level, limit, window) in [(Level::Free, 6, HOUR), (Level::Low, 1, 6 * HOUR)] {
        let mut week = Week::new(0, true);
        for (_, room) in &mut week.logins {
            *room = level;
        }
        let start = T0 + 120;
        week.missions[0].write(
            start,
            Author::Vapor,
            EntryKind::Problem,
            "A check failed.".into(),
        );
        // Only the manager sees the clock jump. The simulation measures elapsed time.
        for minute in 0..16 {
            week.now = start + minute * MINUTE;
            let wall = if minute % 2 == 0 {
                week.now
            } else {
                week.now - 8 * HOUR
            };
            week.look(0, |view| View { now: wall, ..view }.look())?;
            if let Some((id, _)) = week.missions[0].run {
                week.look(0, |view| {
                    View { now: wall, ..view }.ended(id, Outcome::Limit)
                })?;
            }
        }
        assert_eq!(week.missions[0].manager.turns, limit);
        week.now = start + window;
        week.look(0, |view| view.look())?;
        assert_eq!(week.missions[0].manager.turns, limit + 1);
    }
    Ok(())
}

// [missions.turn] [missions.recover] [missions.start-once]
#[test]
fn a_replaced_wait_survives_two_crashes_and_consumes_one_result() -> Result<(), String> {
    use vapor_core::contracts::Sample;
    use vapor_proto::watches::Rule;

    let mut week = Week::new(872, true);
    week.faults = false;
    week.missions.truncate(1);
    week.missions[0].record.auto_stop = Some(Default::default());
    week.missions[0].manager.plan.watches = Some(
        serde_json::from_value(serde_json::json!({
            "sources":{"event":{"kind":"event","target":"release.created"}},
            "wait":[{"key":"upload","any":["event"]}]
        }))
        .unwrap(),
    );
    let batch = |position: &str, found| {
        BTreeMap::from([(
            "event".into(),
            Sample {
                matched: Some(found),
                stamp: position.into(),
                cursor: Some(position.into()),
                summary: "Release event.".into(),
            },
        )])
    };
    let track = |state: &str, evidence: &str| Act::Track {
        key: "publish".into(),
        state: state.into(),
        evidence: evidence.into(),
        next: "Verify the release.".into(),
    };
    week.keeps()?;
    week.asks(0, &track("uncertain", "The reply was lost."));
    let revision = week.missions[0].record.revision;
    assert!(
        week.look(0, |v| v.sampled(
            revision,
            "upload",
            &batch("events:10", false)
        ))?
        .0
    );

    // A read was in flight during the edit. Retain its cursor, but make
    // the returning evidence prove that it belongs to the new wait.
    week.now += MINUTE;
    let old = week.missions[0].record.revision;
    week.asks(
        0,
        &Act::Wait {
            rule: Box::new(Rule {
                key: "upload".into(),
                any: vec!["event".into()],
                after_secs: HOUR,
                ..Default::default()
            }),
        },
    );
    week.asks(
        0,
        &Act::Wait {
            rule: Box::new(Rule {
                key: "retry".into(),
                after_secs: MINUTE,
                ..Default::default()
            }),
        },
    );
    week.asks(
        0,
        &Act::Cancel {
            key: "retry".into(),
        },
    );
    week.stops();
    week.now = week.daemon + MINUTE;
    week.keeps()?;
    let state = &week.missions[0].manager.watches;
    assert_eq!(state.cursor("upload", "event"), Some("events:10"));
    assert_eq!(state.rule("upload").unwrap().after_secs, HOUR);
    assert!(state.rule("retry").is_none());
    assert_eq!(state.objectives["publish"].state, "uncertain");
    assert!(week.missions[0].run.is_none());
    let result = batch("events:11", true);
    assert!(!week.look(0, |v| v.sampled(old, "upload", &result))?.0);
    let current = week.missions[0].record.revision;
    assert!(week.look(0, |v| v.sampled(current, "upload", &result))?.0);

    // The matched event is durable before a manager starts. A replay
    // after restart cannot consume another turn or stop the mission.
    week.stops();
    week.now = week.daemon + MINUTE;
    week.keeps()?;
    assert!(!week.look(0, |v| v.sampled(current, "upload", &result))?.0);
    let (id, _) = week.missions[0].run.expect("one review");
    let answer = week.answer(vec![track("done", "Release verified.")]);
    week.look(0, |v| v.ended(id, answer))?;
    week.now += HOUR;
    week.keeps()?;
    let mission = &week.missions[0];
    assert!(mission.active() && !mission.record.done && mission.questions.is_empty());
    assert_eq!(mission.manager.turns, 1);
    assert!(mission.manager.watches.rules.is_empty());
    assert_eq!(mission.manager.watches.objectives["publish"].state, "done");
    assert_eq!(
        mission
            .log
            .iter()
            .filter(|e| e.text.starts_with("Watch upload matched."))
            .count(),
        1
    );
    Ok(())
}

// [missions.wait] [missions.start-once]
#[test]
fn a_week_of_trouble_stops_no_mission_and_starts_nothing_twice() {
    let weeks: Vec<_> = std::thread::scope(|scope| {
        let run = |seed| scope.spawn(move || week(seed, true, false));
        let threads: Vec<_> = (0..16).map(run).collect();
        let weeks = threads.into_iter().map(|week| week.join());
        weeks.map(|week| week.expect("a week")).collect()
    });
    let mut happened = BTreeSet::new();
    for (seed, kinds) in weeks.into_iter().enumerate() {
        match kinds {
            Ok(kinds) => happened.extend(kinds),
            // Once more, to show the last things that happened in it.
            Err(_) => panic!("\n{}", week(seed as u64, true, true).expect_err("the same")),
        }
    }
    let expected = [
        "answer that doesn't fit",
        "below the limit again",
        "broken answer",
        "closed group",
        "closed pane",
        "crash",
        "daemon stops in a turn",
        "exit",
        "failing Git",
        "goes on without a count",
        "late pane",
        "limit in a turn",
        "limit raised",
        "limit reached",
        "nobody can count",
        "pane given up",
        "pause or reopening",
        "Rex goes away",
        "silence",
        "sleep",
        "start without a login",
        "turn on the reserve",
    ];
    for what in expected {
        assert!(happened.contains(what), "{what} never happened");
    }
}

/// Without the question whether it may start, a pane that opens late would start a second
/// program. The simulated weeks have such panes, and notice it.
#[test]
fn the_week_notices_a_program_that_starts_twice() {
    let twice = |seed| week(seed, false, false).is_err_and(|why| why.contains("two programs run"));
    assert!((0..20).any(twice));
}

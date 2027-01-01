// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The most fuel that a mission may use in seven days, if somebody set one.
//!
//! At its limit, a mission starts no worker and gives none more work. Turns that run come to
//! their end. The chat goes on, and so does the manager, which can say what is left to do. The
//! person can choose to raise the limit, wait, or pause. Paced missions wait without asking.
//! When enough of the seven days is over, the mission goes on by itself.
//!
//! Without a count, a mission may be at its limit, so nothing new starts. When Vapor can't count
//! at all, a mission without a target asks once whether to go on without it.

use super::*;

/// The key of the question about the limit.
pub(super) const LIMIT: &str = "fuel-limit";
/// The key of the question that Vapor asks when it can't count.
pub(super) const COUNT: &str = "fuel-count";
const RAISE: &str = "Raise it to ";
const TAKE_AWAY: &str = "Take the limit away";
const KEEP: &str = "Keep ";
const WAIT: &str = "Wait";
const GO_ON: &str = "Go on without the count";

/// One fuel in the parts that [`Week`] counts. No price of a token is finer than one of them.
pub const FUEL: u128 = 100_000_000_000;

/// What a mission used in the last seven days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Week {
    /// What it used on each day, today first, and when that day no longer counts.
    pub days: [(u128, Secs); 7],
    /// Some of it has no price, so it is the least that the mission used.
    pub at_least: bool,
    /// Trail hasn't answered yet what some of it costs.
    pub unsure: bool,
    /// How far the person's clock is from UTC, in seconds.
    pub utc_offset: i32,
}

impl Week {
    pub fn fuel(&self) -> u32 {
        whole(self.newest(self.days.len()))
    }

    /// What the newest `n` of these days add up to.
    fn newest(&self, n: usize) -> u128 {
        self.days[..n].iter().map(|(used, _)| used).sum()
    }

    /// When a mission at this limit is below it again. Nothing if it is below it now.
    pub(super) fn until(&self, limit: u32) -> Option<Secs> {
        let mut days = (0..=self.days.len()).rev();
        // A part of a fuel isn't a whole one yet.
        let below = days.find(|&n| self.newest(n) < u128::from(limit) * FUEL)?;
        Some(self.days.get(below)?.1)
    }

    /// `512`, or `at least 512`.
    pub fn used(&self) -> String {
        let least = if self.at_least { "at least " } else { "" };
        format!("{least}{}", grouped(self.fuel()))
    }
}

/// So many parts in whole fuel. It is rounded up, so whatever was used is at least 1.
pub fn whole(used: u128) -> u32 {
    u32::try_from(used.div_ceil(FUEL)).unwrap_or(u32::MAX)
}

/// What the rules remember about the limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Held {
    pub full: Option<Full>,
    /// The limit that the last question named. Under another one, that question is over.
    pub asked: Option<u32>,
    /// The person chose to wait at this limit, so nobody asks about it again.
    pub waits_at: Option<u32>,
    /// The newest answer that was carried out.
    pub heard: u64,
    pub count: Count,
}

/// Whether anybody can say what the mission used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Count {
    #[default]
    Works,
    /// Vapor can't count, and has asked the person about it.
    Fails,
    /// The person lets the mission go on all the same.
    Waived,
}

impl Count {
    /// What the list says before the manager's own words.
    pub fn words(self) -> Option<&'static str> {
        match self {
            Self::Works => None,
            Self::Fails => Some("Vapor can't count its fuel, so nothing new starts."),
            Self::Waived => Some("Goes on without a count of its fuel."),
        }
    }
}

/// The mission is at its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Full {
    pub limit: u32,
    /// When it goes on, if it uses nothing more until then.
    pub until: Secs,
}

impl Full {
    /// What the list says before the manager's own words.
    pub fn words(&self, now: Secs, utc_offset: i32) -> String {
        let day = weekday(self.until, now, utc_offset);
        format!("At its limit of {} fuel until {day}.", grouped(self.limit))
    }
}

/// `1,840`
pub fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let mut words = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            words.push(',');
        }
        words.push(digit);
    }
    words
}

/// The day that begins at this time: `Saturday`, or `30 Dec` when it has the name of today.
pub fn weekday(at: Secs, now: Secs, utc_offset: i32) -> String {
    const DAYS: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    let number = |at: Secs| at.saturating_add_signed(utc_offset.into()) / DAY;
    // The clocks may change before that, and then its midnight is an hour off.
    let at = at.saturating_add(2 * HOUR);
    if number(at) - number(now).min(number(at)) >= 7 {
        return usage_outlook::day(at, utc_offset);
    }
    DAYS[(number(at) % 7) as usize].into()
}

/// The person's answer to a question about the limit or the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reply {
    Raise(Limit),
    Keep,
    Wait,
    Pause,
    /// A number that the person typed.
    Set(u32),
    GoOn,
}

/// Reads an answer. The rules get a choice as [`raise`] and [`keep`] write it.
pub(super) fn reply(entry: &Entry) -> Option<Reply> {
    if entry.author != Author::Person || entry.kind != EntryKind::Answer {
        return None;
    }
    let said: Vec<Option<String>> = serde_json::from_str(entry.key.as_deref()?).ok()?;
    match &said[..] {
        [Some(key), Some(choice)] if key == LIMIT => Some(match choice.as_str() {
            TAKE_AWAY => Reply::Raise(Limit::Off),
            WAIT => Reply::Wait,
            PAUSE => Reply::Pause,
            choice => match choice.strip_prefix(RAISE) {
                Some(fuel) => Reply::Raise(Limit::Fuel(Limit::read(fuel)?)),
                None => choice.strip_prefix(KEEP).map(|_| Reply::Keep)?,
            },
        }),
        [Some(key), None, Some(typed)] if key == LIMIT => {
            Limit::read(amount(typed)).map(Reply::Set)
        }
        [Some(key), Some(choice)] if key == COUNT => match choice.as_str() {
            GO_ON => Some(Reply::GoOn),
            WAIT => Some(Reply::Keep),
            PAUSE => Some(Reply::Pause),
            _ => None,
        },
        _ => None,
    }
}

fn amount(typed: &str) -> &str {
    let typed = typed.trim();
    typed.strip_suffix("fuel").unwrap_or(typed).trim()
}

/// What to say when nobody could carry out what the person typed. The manager reads any other
/// answer in words.
pub fn unclear(question: &str, answer: &str) -> Option<&'static str> {
    if question.rsplit('/').next() == Some(COUNT) {
        return Some("Choose one of the three answers.");
    }
    if question.rsplit('/').next() == Some(super::stop::STOP_LIMIT) {
        return Some("Choose one of the two answers.");
    }
    let typed = amount(answer);
    let is_number = typed.contains(|c: char| c.is_ascii_digit())
        && !typed.contains(|c: char| c.is_alphabetic());
    let asked = question.rsplit('/').next() == Some(LIMIT);
    let unclear = asked && is_number && Limit::read(typed).is_none();
    unclear.then_some("Write the limit as a whole number of fuel, such as 500 or 1,500.")
}

/// Whether the person or the chat set another limit with the command.
fn edits(entry: &Entry) -> bool {
    entry.kind == EntryKind::Decision
        && matches!(entry.author, Author::Person | Author::Chat)
        && Limit::is_logged(&entry.text)
}

/// Whether the rules did what an entry asks for, so that the manager needn't.
pub(super) fn settles(entry: &Entry) -> bool {
    reply(entry).is_some()
}

pub(super) fn raise(limit: Limit) -> String {
    match limit {
        Limit::Off => TAKE_AWAY.into(),
        Limit::Fuel(fuel) => format!("{RAISE}{}", grouped(fuel)),
    }
}

fn keep(limit: u32) -> String {
    format!("{KEEP}{}", grouped(limit))
}

/// The next multiple of the limit that leaves room for half of it.
pub(super) fn more(limit: u32, used: u32) -> u32 {
    let (limit, used) = (u64::from(limit), u64::from(used));
    let times = (used + limit / 2) / limit.max(1) + 1;
    u32::try_from(limit * times).unwrap_or(u32::MAX)
}

impl View<'_> {
    /// Nobody can say now whether the mission is at its limit, and the person hasn't let it go
    /// on all the same.
    pub(super) fn uncounted(&self, manager: &Manager) -> bool {
        if manager.plan.target.is_some() {
            return manager.pace.waiting || self.seen.week.is_none_or(|week| week.unsure);
        }
        let waived = manager.limit.count == Count::Waived;
        self.mission.limit.is_some() && self.seen.week.is_none() && !waived
    }

    /// A session asks for more than the person allows. Only the person can say yes.
    pub fn wish(self, limit: Limit) -> Result<Step, String> {
        let old = match self.mission.limit {
            Some(old) if limit.raises(Some(old)) => old,
            _ => return Err("That is no higher limit.".into()),
        };
        if self.mission.status == Status::Archived {
            return Err("This mission is archived. Reopen it first.".into());
        }
        let wish = match limit {
            Limit::Off => "to work without a limit".into(),
            Limit::Fuel(fuel) => format!("for a limit of {} fuel in seven days", grouped(fuel)),
        };
        let used = self.seen.week.map_or(String::new(), |week| {
            format!(", and it used {} in the last seven days", week.used())
        });
        let mut work = Work::new(self);
        work.step.manager.limit.asked = Some(old);
        work.step.asks.push(Question {
            key: LIMIT.into(),
            question: format!(
                "The chat of this mission asks {wish}. The limit is {} fuel{used}. You can also \
                 answer with another number.",
                grouped(old)
            ),
            choices: vec![raise(limit), keep(old)],
            expires: None,
        });
        let text = format!("Asked the person {wish}.");
        work.line(Author::Chat, EntryKind::Question, text, None);
        work.finish().ok_or("That changes nothing.".into())
    }
}

impl Work<'_> {
    /// Carries out what the person answered about the limit, and holds the mission back while
    /// it is at it.
    pub(super) fn limit(&mut self) {
        let limit = self.answers();
        let active = self.active();
        if self.pace(limit) {
            self.hold_openings();
        }
        let limited = limit.filter(|_| active);
        let held = &mut self.step.manager.limit;
        if held.asked.is_some_and(|asked| limit != Some(asked)) {
            held.asked = None;
            self.step.withdraw.push(LIMIT.into());
        }
        held.waits_at = held.waits_at.filter(|at| limit == Some(*at));
        if (limited.is_none() || self.view.seen.week.is_some())
            && std::mem::take(&mut held.count) != Count::Works
        {
            self.step.withdraw.push(COUNT.into());
        }
        // Without a count or prices, what held the mission back still does, unless its time is
        // over or somebody has raised the limit.
        let now = self.view.now;
        let holds = |full: Full| limited.is_some_and(|its| its <= full.limit) && now < full.until;
        let stays = held.full.is_some_and(holds);
        let full = match (limited, self.view.seen.week) {
            (Some(_), None) => return self.without_a_count(stays),
            (Some(limit), Some(week)) => {
                if week.unsure && stays {
                    return;
                }
                let until = week.until(limit);
                until.map(|until| (Full { limit, until }, week))
            }
            (None, _) => None,
        };
        let before = std::mem::replace(&mut held.full, full.map(|(full, _)| full));
        let Some((full, week)) = full else {
            if before.is_some() {
                self.below(active);
            }
            return;
        };
        self.hold_openings();
        let text = format!(
            "This mission used {} of its {} fuel in the last seven days. No worker starts or gets \
             more work before {}.",
            week.used(),
            grouped(full.limit),
            weekday(full.until, self.view.now, week.utc_offset)
        );
        if before.is_none() {
            self.step.manager.limit.asked = None;
            self.about_the_limit(text.clone());
        }
        self.ask_for_more(full, &week, &text);
    }

    /// After a start, Vapor still counts for a moment. When it can't, the person may let the
    /// mission go on. Until then, nothing new starts.
    fn without_a_count(&mut self, stays: bool) {
        let held = &mut self.step.manager.limit;
        if held.count == Count::Waived {
            return;
        }
        if self.view.seen.count_fails && !stays {
            if held.full.take().is_some() && held.asked.take().is_some() {
                self.step.withdraw.push(LIMIT.into());
            }
            if self.step.manager.plan.target.is_none()
                && held.count == Count::Works
                && !self.step.done
            {
                held.count = Count::Fails;
                self.step.asks.push(Question {
                    key: COUNT.into(),
                    question: "Vapor can't count what this mission used, so it may be at its \
                               limit. No worker starts or gets more work until Vapor can count \
                               again. Go on without the count, wait, or pause?"
                        .into(),
                    choices: vec![GO_ON.into(), WAIT.into(), PAUSE.into()],
                    expires: None,
                });
            }
        }
        self.hold_openings();
    }

    /// Takes over what the person answered, and says which limit counts from here on.
    fn answers(&mut self) -> Option<u32> {
        let old = self.view.mission.limit;
        let mut limit = old;
        let edits = self.view.unread.iter().filter(|entry| edits(entry));
        let edited = edits.map(|entry| entry.seq).max().unwrap_or_default();
        for entry in self.view.unread {
            let Some(reply) = reply(entry) else { continue };
            if entry.seq <= self.step.manager.limit.heard {
                continue;
            }
            self.step.manager.limit.heard = entry.seq;
            match reply {
                Reply::Pause if self.active() => self.step.status = Status::Paused,
                Reply::GoOn => self.step.manager.limit.count = Count::Waived,
                // Somebody has set another limit since, and that one counts.
                _ if entry.seq < edited => {}
                Reply::Raise(new) if new.raises(limit) => limit = new.fuel(),
                Reply::Set(new) if limit.is_some() => limit = Some(new),
                Reply::Wait => self.step.manager.limit.waits_at = limit,
                // Somebody changed the limit or paused the mission before the answer came.
                Reply::Raise(_) | Reply::Set(_) | Reply::Pause | Reply::Keep => {}
            }
        }
        self.step.limit = (limit != old).then(|| limit.map_or(Limit::Off, Limit::Fuel));
        limit
    }

    /// Asks the person once. A mission that is done has nothing to ask for.
    fn ask_for_more(&mut self, full: Full, week: &Week, text: &str) {
        let held = &mut self.step.manager.limit;
        if self.step.manager.plan.target.is_some()
            || self.step.done
            || held.asked.is_some()
            || held.waits_at.is_some()
        {
            return;
        }
        held.asked = Some(full.limit);
        let more = more(full.limit, week.fuel());
        self.step.asks.push(Question {
            key: LIMIT.into(),
            question: format!(
                "{text} Raise the limit, wait, or pause? You can also answer with another number."
            ),
            choices: vec![raise(Limit::Fuel(more)), WAIT.into(), PAUSE.into()],
            expires: None,
        });
    }

    /// Enough of the seven days is over, or the limit is another one.
    fn below(&mut self, active: bool) {
        if self.step.manager.limit.asked.take().is_some() {
            self.step.withdraw.push(LIMIT.into());
        }
        if active {
            let text = "The limit holds nothing back any more. What waited goes on.";
            self.about_the_limit(text.into());
        }
    }

    /// Wakes the manager, so that it can say what is left to do, or go on with it.
    fn about_the_limit(&mut self, text: String) {
        let kind = if self.step.done {
            EntryKind::Note
        } else {
            EntryKind::Message
        };
        self.line(Author::Vapor, kind, text, None);
    }

    /// Openings that Vapor has yet to ask for wait too, and leave the folder to others. Rex may
    /// have the request after all, so the next one has the same key.
    fn hold_openings(&mut self) {
        let sessions = &self.view.seen.sessions;
        for worker in &mut self.step.manager.workers {
            let session = worker.observed_session().and_then(|id| sessions.get(id));
            let runs = session.is_some_and(|s| !matches!(s.doing, Doing::Closed(_)));
            // An optional opening must settle under this key, never queue.
            if matches!(worker.stage, Stage::Opening { asked: false, .. })
                && !runs
                && !self.view.manager.optional_start(worker)
            {
                worker.stage = Stage::Queued;
                worker.panes = worker.panes.saturating_sub(1);
            }
        }
    }
}

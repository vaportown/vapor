// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.live] [missions.fuel] A mission already has daily totals. A
//! session's token counts share one meter with every other session, so read
//! its own timings only while the person has it open. These cursors live in
//! memory and never advance the cursors that account for usage or limits.

use super::*;
use std::sync::Arc;
use vapor_proto::home::{self as wire, FuelEvent, FuelHistory};
use vapor_proto::missions::mission_of;
use vapor_proto::work::Subject;
use vapor_store::used::FuelMark;

#[path = "reuse.rs"]
mod reuse;
pub(super) use reuse::Saved;
use reuse::Stamp;

const WEEK: Secs = 7 * DAY;
const MAX_ANSWERS: usize = 65_536;
const MAX_MODELS: usize = pricing::MODELS;

/// Preserve the meter's total across the reduction in precision. Rounding
/// each bar up independently can add a whole fuel to the displayed sum.
fn microfuel(costs: impl Iterator<Item = u128>) -> Vec<u64> {
    let scale = FUEL / 1_000_000;
    let mut total = 0u128;
    costs
        .map(|cost| {
            let before = total.div_ceil(scale);
            total = total.saturating_add(cost);
            u64::try_from(total.div_ceil(scale) - before).unwrap_or(u64::MAX)
        })
        .collect()
}

pub(super) fn mission(id: &str, week: &Week, now: Secs) -> FuelHistory {
    let today = day(now, week.utc_offset);
    let midnight = (today - 6) * DAY as i64 - i64::from(week.utc_offset);
    FuelHistory {
        subject: Subject::Mission(id.into()),
        start: midnight.max(0) as u64,
        step: DAY,
        microfuel: microfuel(week.days.iter().rev().map(|&(used, _)| used)),
        partial: week.at_least || week.unsure,
        events: Vec::new(),
    }
}

#[derive(Default)]
pub(super) struct Session {
    files: HashMap<PathBuf, Cursor>,
    past: Option<Past>,
    answers: HashMap<u64, UsedAnswer>,
    partial: bool,
    truncated: bool,
    /// Future timestamps or changes to a file during the read require
    /// a fresh scan on the next visit.
    reread_on_open: bool,
    since: Secs,
}

/// When the meter hasn't reached a file or the session predates the
/// token window, discover the missing files for the open reader alone.
#[derive(Default)]
struct Past {
    sources: Sources,
    files: Vec<Followed>,
}

impl Past {
    fn watch(
        &mut self,
        task: &TaskRecord,
        at: &At<'_>,
        since: Secs,
        through: Secs,
        transcripts: &mut Transcripts,
    ) {
        let mut files = Listing::new(&mut self.files);
        self.sources.watch(task, at, &mut files, transcripts);
        self.sources.rollouts(files.rows.iter(), through, since);
        let mut next = 0;
        while next < files.rows.len() {
            self.sources.follow_helpers(&mut files, next);
            next += 1;
        }
    }
}

struct Cursor {
    reader: Reader,
    owner: Owner,
    stamp: Stamp,
    complete: bool,
}

// A reopened session can use the original conversation's files.
// Match the native ID and login before restricting answers to this run.
fn roots(task: &TaskRecord) -> impl Iterator<Item = Option<(&str, &str)>> {
    let earlier = task.facets.get(EARLIER).and_then(|all| all.as_array());
    task.facets
        .get(NATIVE_SESSION_FACET)
        .into_iter()
        .chain(earlier.into_iter().flatten())
        .map(|native| {
            let login = native["account_id"]
                .as_str()
                .or_else(|| task.account_id.as_ref().map(|id| id.0.as_str()));
            native["id"].as_str().zip(login)
        })
}

struct Input<'a> {
    file: &'a Followed,
    owner: &'a Owner,
    stamp: Stamp,
}

/// The meter and the private search can discover the same helper. Use
/// its first occurrence so deduplication keeps the same timestamps.
fn inputs<'a>(
    task: &TaskRecord,
    files: impl Iterator<Item = &'a Followed>,
    mut inspect: impl FnMut(&Path) -> Option<std::fs::Metadata>,
) -> (Vec<Input<'a>>, bool) {
    let mut incomplete = false;
    let mut wanted = HashSet::new();
    for root in roots(task) {
        if let Some(key) = root {
            wanted.insert(key);
        } else {
            incomplete = true;
        }
    }
    let mut missing = wanted.clone();
    let mut paths = HashSet::new();
    let mut found = Vec::new();
    for file in files {
        let Some(owner) = &file.owner else { continue };
        let key = (owner.root.as_str(), owner.login.0.as_str());
        if !wanted.contains(&key) || !paths.insert(&file.path) {
            continue;
        }
        let Some(meta) = inspect(&file.path).filter(|m| m.is_file()) else {
            incomplete = true;
            continue;
        };
        if owner.root == file.reader.own {
            missing.remove(&key);
        }
        found.push(Input {
            file,
            owner,
            stamp: Stamp::of(&meta),
        });
    }
    (found, incomplete || !missing.is_empty())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Finished,
    Appending,
    Rebuilding,
}

impl Session {
    /// Check for interruption between batches. A second copy can finish
    /// an answer, but never moves it to a later time.
    pub(super) fn read(
        &mut self,
        files: &[Followed],
        task: &TaskRecord,
        window: std::ops::RangeInclusive<Secs>,
        budget: &mut u64,
        mut again: impl FnMut() -> bool,
    ) -> Progress {
        let since = task.created_at_secs.max(*window.start());
        let now = *window.end();
        let older = self.past.iter().flat_map(|p| &p.files);
        let (found, incomplete) =
            inputs(task, files.iter().chain(older), |path| path.metadata().ok());
        // Deduplication folds copies from multiple files together. Rebuild
        // if a source vanished or changed in place, or the window grew back.
        let retained = found
            .iter()
            .filter(|input| {
                let Some(old) = self.files.get(&input.file.path) else {
                    return false;
                };
                old.owner == *input.owner
                    && old.reader.own == input.file.reader.own
                    && old.reader.writer == input.file.reader.writer
                    && (old.stamp == input.stamp
                        || old.stamp.grew_to(input.stamp)
                            && old.reader.can_resume(&input.file.path))
            })
            .count();
        if retained != self.files.len() || since < self.since {
            self.files.clear();
            self.answers.clear();
            self.truncated = false;
            self.reread_on_open = false;
        }
        let continuing = !self.files.is_empty() && self.files.len() == found.len();
        self.since = since;
        self.answers.retain(|_, a| a.at >= since);
        self.partial = self.truncated || incomplete;
        for Input { file, owner, stamp } in found {
            let cursor = self
                .files
                .entry(file.path.clone())
                .or_insert_with(|| Cursor {
                    reader: Reader::new(file.reader.writer, &file.reader.own),
                    owner: owner.clone(),
                    stamp,
                    complete: false,
                });
            if cursor.complete && cursor.stamp == stamp {
                continue;
            }
            // The cursor checks the tail of the previous read to follow
            // growth. Only a full read can vouch for the earlier bytes.
            self.reread_on_open |= cursor.stamp != stamp;
            cursor.stamp = stamp;
            cursor.complete = false;
            let reader = &mut cursor.reader;
            loop {
                if *budget == 0 {
                    if !again() {
                        let keep = continuing && !self.partial;
                        self.partial = true;
                        return if keep {
                            Progress::Appending
                        } else {
                            Progress::Rebuilding
                        };
                    }
                    *budget = MOST;
                }
                let before = reader.at();
                let Ok((answers, more)) = reader.read_usage(&file.path, PART.min(*budget)) else {
                    self.partial = true;
                    break;
                };
                let bytes = reader
                    .at()
                    .checked_sub(before)
                    .unwrap_or(reader.at())
                    .max(1);
                *budget = budget.saturating_sub(bytes);
                // A client can append while we read. Keep it for the next
                // chart if its timestamp has just passed the scan time.
                self.reread_on_open |= answers.iter().any(|a| a.at > now);
                for mut answer in answers
                    .into_iter()
                    .filter(|a| (since..=now.saturating_add(60)).contains(&a.at))
                {
                    if answer.model.len() > 128 {
                        answer.model = String::new();
                    }
                    let tokens = answer.tokens.as_ref().map(numbers);
                    if let Some(old) = self.answers.get_mut(&answer.id) {
                        if let Some(tokens) = tokens {
                            let previous = old.tokens.unwrap_or_default();
                            old.tokens = Some(std::array::from_fn(|i| previous[i].max(tokens[i])));
                            if old.model.is_empty() {
                                old.model = answer.model;
                            }
                        }
                    } else if self.answers.len() < MAX_ANSWERS {
                        self.answers.insert(
                            answer.id,
                            UsedAnswer {
                                id: answer.id,
                                at: answer.at,
                                day: 0,
                                client: reader.writer.client(),
                                model: answer.model,
                                tokens,
                            },
                        );
                    } else {
                        self.truncated = true;
                        self.partial = true;
                    }
                }
                // Stop at the length we saw on entry. A busy writer can
                // append faster than we read. Its new stamp prompts a retry.
                if !more || reader.at() >= stamp.len {
                    cursor.complete = true;
                    break;
                }
            }
        }
        Progress::Finished
    }

    pub(super) fn totals(&self, began: Secs, now: Secs) -> Option<Totals> {
        if self.answers.is_empty() {
            return None;
        }
        let (start, step, count) = interval(began, now);
        let mut partial = self.partial;
        let mut sums = std::collections::BTreeMap::new();
        for answer in self
            .answers
            .values()
            .filter(|a| (start..=now).contains(&a.at))
        {
            let Some(tokens) = answer.tokens else {
                partial = true;
                continue;
            };
            let key = (answer.client, answer.model.as_str());
            if sums.len() == MAX_MODELS && !sums.contains_key(&key) {
                partial = true;
                continue;
            }
            let (longest, readings) = sums
                .entry(key)
                .or_insert_with(|| (0, vec![[0u64; 5]; count]));
            let largest = tokens[..4].iter().copied().fold(0, u64::saturating_add);
            *longest = largest.max(*longest);
            let bin = &mut readings[((answer.at - start) / step) as usize];
            for (sum, n) in bin.iter_mut().zip(tokens) {
                *sum = sum.saturating_add(n);
            }
        }
        let models = sums
            .into_iter()
            .map(|((client, model), (largest, readings))| {
                let row = UsedDay {
                    client: client.to_owned(),
                    model: model.to_owned(),
                    largest,
                    ..UsedDay::default()
                };
                (row, readings)
            })
            .collect();
        Some(Totals {
            start,
            step,
            count,
            partial,
            models,
        })
    }
}

fn interval(began: Secs, now: Secs) -> (Secs, Secs, usize) {
    let span = now.saturating_sub(began).min(WEEK);
    let step = [60, 300, 900, 1_800, 3_600, 10_800]
        .into_iter()
        .find(|s| span / s < 64)
        .unwrap_or(21_600);
    // Keep the boundaries steady as an older session moves through the week.
    let start = if span == WEEK {
        (now - span).div_ceil(step) * step
    } else {
        now - span
    };
    (start, step, ((now - start) / step + 1) as usize)
}

pub(super) struct Totals {
    start: Secs,
    step: Secs,
    count: usize,
    partial: bool,
    models: Vec<(UsedDay, Vec<Tokens>)>,
}

impl Totals {
    pub(super) fn chart(&self, id: &str, mut price: impl FnMut(&UsedDay) -> Price) -> FuelHistory {
        let mut bins = vec![0_u128; self.count];
        let mut partial = self.partial;
        for (row, readings) in &self.models {
            let rates = price(row);
            let mut row = UsedDay {
                largest: row.largest,
                ..UsedDay::default()
            };
            for (bin, &tokens) in bins.iter_mut().zip(readings) {
                row.tokens = tokens;
                let (cost, gap) = amount(&row, &rates);
                partial |= gap || rates.silent;
                *bin = bin.saturating_add(cost);
            }
        }
        FuelHistory {
            subject: Subject::Session(id.into()),
            start: self.start,
            step: self.step,
            partial,
            microfuel: microfuel(bins.into_iter()),
            events: Vec::new(),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Charts {
    pub(super) missions: HashMap<String, FuelHistory>,
    sessions: HashMap<String, FuelHistory>,
}

impl Board {
    pub(in crate::home) fn has_chart(&self, id: &str) -> bool {
        !self.fails()
            && self
                .charts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .sessions
                .contains_key(id)
    }

    /// An expanded Rex pane needs a chart but is not a Home screen.
    /// Only the validated long poll holds a strong reference. Cancellation
    /// drops it without marking a question seen or claiming an editor.
    pub(in crate::home) fn pane_reader(&self, id: &str) -> Arc<()> {
        let mut panes = self.panes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(open) = panes.get(id).and_then(|reader| reader.upgrade()) {
            return open;
        }
        let open = Arc::new(());
        // A new poll normally resumes before the next scan. Wake the
        // meter only when it hasn't already seen this session.
        if panes.insert(id.into(), Arc::downgrade(&open)).is_none() {
            self.wake.notify_one();
        }
        open
    }

    pub(in crate::home) fn add_panes(&self, readers: &mut Vec<String>) {
        let mut panes = self.panes.lock().unwrap_or_else(|e| e.into_inner());
        if panes.is_empty() {
            return;
        }
        panes.retain(|id, reader| {
            if reader.strong_count() == 0 {
                return false;
            }
            readers.push(id.clone());
            true
        });
        readers.sort_unstable();
        readers.dedup();
    }

    pub(in crate::home) fn charts(
        &self,
        missions: &[wire::Mission],
        sessions: &[wire::Session],
    ) -> Vec<FuelHistory> {
        if self.fails() {
            // The meter has also withdrawn the week's totals. Do not keep
            // showing the last good chart as if we could still read it.
            return Vec::new();
        }
        let charts = self.charts.lock().unwrap_or_else(|e| e.into_inner());
        let missions = missions.iter().filter_map(|m| charts.missions.get(&m.id));
        let sessions = sessions.iter().filter_map(|s| charts.sessions.get(&s.id));
        missions.chain(sessions).cloned().collect()
    }
}

fn open_readers(state: &DaemonState) -> Vec<String> {
    let mut readers = state.home_signal().looks.readers();
    state.used().add_panes(&mut readers);
    readers
}

impl Books {
    pub(super) fn charts(
        &mut self,
        state: &DaemonState,
        db: &VaporStore,
        at: &At<'_>,
        meter: Meter,
        mut time_left: impl FnMut() -> bool,
        ask: &mut Ask<'_>,
    ) -> bool {
        let readers = open_readers(state);
        let mut charts = Charts::default();
        let backlog = meter == Meter::CatchingUp;
        if !backlog {
            for (id, shown) in &self.shown {
                if let Some(week) = &shown.week
                    && week.fuel() > 0
                {
                    charts
                        .missions
                        .insert(id.clone(), mission(id, week, at.now));
                }
            }
        }
        self.readers.retain(|id, _| readers.contains(id));
        if self
            .recent
            .as_ref()
            .is_some_and(|saved| !saved.recent(at.now))
        {
            self.recent = None;
        }
        if readers.is_empty() {
            // Keep at most one chart's worth of rates across visits.
            // Unknown models get another chance on the next open.
            let keep = self.chart_prices.len() <= MAX_MODELS;
            self.chart_prices
                .retain(|_, price| keep && price.rates != [None; 5]);
        }
        let mut budget = MOST;
        let mut pending = Vec::new();
        let mut prices = true;
        let mut transcripts = Transcripts::default();
        for id in readers {
            let Some(task) = state
                .get_task(&id)
                .filter(|t| super::super::sessions::is_here(state, t) && !t.uses_connection())
            else {
                continue;
            };
            let mission = mission_of(&task);
            let files = match mission {
                Some((mission, _)) => self
                    .files
                    .get(mission)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                None => &self.sessions,
            };
            let mut reader = self.readers.remove(&id).unwrap_or_default();
            let status = super::super::sessions::state_of(&task);
            let last = task.updated_at_secs.max(task.created_at_secs).min(at.now);
            let closed = status == wire::SessionState::Closed
                || super::super::finish::receipt(&task).is_some();
            let through = if closed { last } else { at.now };
            // An idle prompt also says Done. A helper can still be working.
            // Read the week before the prompt as well as anything the helper
            // added since. Only then do we know when the chart should end.
            let idle = !closed && status == wire::SessionState::Done;
            let since = if idle { last } else { through }
                .saturating_sub(WEEK)
                .max(task.created_at_secs);
            // Look for files over the same period as the meter. A helper
            // can answer today in a rollout it opened before this week.
            let cutoff = if mission.is_some() {
                0
            } else {
                at.now.saturating_sub(vapor_store::token_rates::HISTORY)
            };
            if meter != Meter::Current || since < cutoff {
                let past = reader.past.get_or_insert_with(Past::default);
                if since < cutoff {
                    past.watch(&task, at, since, last.min(cutoff), &mut transcripts);
                }
                // A helper can start after the last prompt. Search recent
                // days too, skipping the gap for a long-idle session.
                if meter != Meter::Current && through >= cutoff {
                    past.watch(&task, at, cutoff, through, &mut transcripts);
                }
            } else if let Some(past) = &mut reader.past {
                // Release the directory index. Keep the files with this
                // reader so an interrupted helper can finish its scan.
                past.sources = Sources::default();
            }
            let mut render = |totals: &Totals| {
                Price::load(
                    &mut self.chart_prices,
                    Some(&self.prices),
                    totals.models.iter().map(|(row, _)| row),
                    at.now,
                    &mut prices,
                    ask,
                );
                totals.chart(&id, |row| Price::lookup(&self.chart_prices, row))
            };
            let saved = self
                .recent
                .as_ref()
                .filter(|_| reader.files.is_empty())
                .and_then(|saved| {
                    let older = reader.past.iter().flat_map(|past| &past.files);
                    saved.get(
                        &task,
                        through,
                        idle.then_some(last),
                        files.iter().chain(older),
                    )
                });
            if meter == Meter::Current
                && let Some(totals) = saved
            {
                charts.sessions.insert(id.clone(), render(totals));
                self.readers.insert(id, reader);
                continue;
            }
            // [sessions.live] Fill one chart before pricing or publishing it.
            // Recheck demand between batches and give accounting the same
            // chance to run as it gets during a meter backlog.
            let again = || time_left() && open_readers(state).contains(&id);
            let progress = reader.read(files, &task, since..=through, &mut budget, again);
            if !open_readers(state).contains(&id) {
                continue;
            }
            if progress != Progress::Finished {
                self.readers.insert(id.clone(), reader);
                // A changed or missing input invalidates even the last
                // finished chart. An unchanged saved chart can stay visible
                // while the meter checks its own discovery.
                pending.push((id, progress == Progress::Appending || saved.is_some()));
                continue;
            }
            let end = if idle {
                reader
                    .answers
                    .values()
                    .fold(last, |last, answer| last.max(answer.at))
                    .min(at.now)
            } else {
                through
            };
            if let Some(totals) = reader.totals(task.created_at_secs, end) {
                let chart = render(&totals);
                if !chart.partial
                    && let Some(saved) = Saved::save(&task, through, at.now, &reader, totals)
                {
                    self.recent = Some(saved);
                }
                charts.sessions.insert(id.clone(), chart);
            }
            self.readers.insert(id, reader);
        }
        for (since, through) in charts.windows(at.now) {
            let _ = db.fuel_events(since, through, |marks| {
                // A mission bar is a local day. Its marks follow the
                // answers onto that day even when the clocks changed.
                let today = i64::from((at.offset)(at.now));
                charts.mark(state, marks, |time| {
                    time.saturating_add_signed(i64::from((at.offset)(time)) - today)
                });
            });
        }
        let mut old = state
            .used()
            .charts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Leave a finished chart in place while a long append catches up.
        for (id, keep) in &pending {
            if *keep && let Some(previous) = old.sessions.get(id) {
                charts.sessions.insert(id.clone(), previous.clone());
            }
        }
        // During catch-up, Board::put has withdrawn missions whose
        // totals changed. Leave every other mission chart in place.
        if old.sessions != charts.sessions || (!backlog && old.missions != charts.missions) {
            old.sessions = charts.sessions;
            if !backlog {
                old.missions = charts.missions;
            }
            drop(old);
            super::super::touch(state);
        }
        !pending.is_empty()
    }
}

impl Charts {
    /// Read only the visible weeks. Don't scan the months between a long
    /// finished session and today. Allow for a change of clock at the first
    /// local midnight of a mission.
    fn windows(&self, now: Secs) -> Vec<(Secs, Secs)> {
        let missions = self
            .missions
            .values()
            .map(|h| h.start)
            .min()
            .map(|start| (start.saturating_sub(DAY), now));
        let mut spans = self
            .sessions
            .values()
            .map(|h| {
                let width = h.step * h.microfuel.len() as u64;
                (
                    h.start,
                    h.start.saturating_add(width.saturating_sub(1)).min(now),
                )
            })
            .chain(missions)
            .collect::<Vec<_>>();
        spans.sort_unstable();
        let mut windows = Vec::<(Secs, Secs)>::new();
        for (start, end) in spans {
            if let Some((_, until)) = windows.last_mut()
                && start <= until.saturating_add(1)
            {
                *until = end.max(*until);
            } else {
                windows.push((start, end));
            }
        }
        windows
    }

    fn mark(&mut self, state: &DaemonState, marks: Vec<FuelMark>, local: impl Fn(Secs) -> Secs) {
        if marks.is_empty() {
            return;
        }
        let mut wrappers = HashMap::new();
        let mut jobs = HashMap::new();
        state.with_tasks(|tasks| {
            for task in tasks.records() {
                if let Some((mission, _)) =
                    mission_of(task).filter(|(id, _)| self.missions.contains_key(*id))
                {
                    jobs.insert(task.id.clone(), mission.to_owned());
                } else if !self.sessions.contains_key(&task.id) {
                    continue;
                }
                if let Some(wrapper) = &task.session_id {
                    wrappers.insert(wrapper.0.clone(), task.id.clone());
                }
            }
        });
        for mark in marks {
            let (task, mission, kind, at) = match mark {
                FuelMark::TaskSwitch { task, at } => (Some(task), None, FuelEvent::Switched, at),
                FuelMark::Switch { wrapper, at } => (
                    wrappers
                        .get(&wrapper)
                        .cloned()
                        .or_else(|| state.event_log().session_record(&wrapper)),
                    None,
                    FuelEvent::Switched,
                    at,
                ),
                FuelMark::Request { task, mission, at } => (task, mission, FuelEvent::NeedsYou, at),
            };
            let task = task.as_deref();
            let mission = mission
                .as_ref()
                .or_else(|| task.and_then(|id| jobs.get(id)));
            let session = task
                .and_then(|id| self.sessions.get_mut(id))
                .map(|h| (h, at));
            let job = mission
                .and_then(|id| self.missions.get_mut(id))
                .map(|h| (h, local(at)));
            for (chart, at) in session.into_iter().chain(job) {
                if at >= chart.start
                    && (at - chart.start) / chart.step < chart.microfuel.len() as u64
                {
                    chart.events.push((at, kind));
                }
            }
        }
        for chart in self.sessions.values_mut().chain(self.missions.values_mut()) {
            // Each interval can show both events. One busy run of switches
            // mustn't crowd a request or an earlier day out of the history.
            chart.events.sort_by_key(|e| e.0);
            let mut seen = HashSet::new();
            chart.events.retain(|(at, kind)| {
                seen.insert((
                    (at - chart.start) / chart.step,
                    *kind == FuelEvent::Switched,
                ))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::missions::{FACET, facet};

    // [sessions.live] Retrying a poll and opening a second screen
    // never create extra chart cursors. A closed pane leaves no reader.
    #[test]
    fn only_open_readers_ask_for_their_own_chart() {
        let board = Board::default();
        let readers = || {
            let mut ids = vec!["in Home".into()];
            board.add_panes(&mut ids);
            ids
        };
        let home = board.pane_reader("in Home");
        let first = board.pane_reader("in Rex");
        let second = board.pane_reader("in Rex");
        assert_eq!(readers(), ["in Home", "in Rex"]);
        drop((home, first));
        assert_eq!(readers(), ["in Home", "in Rex"]);
        drop(second);
        let next = board.pane_reader("in Rex");
        assert_eq!(readers(), ["in Home", "in Rex"]);
        drop(next);
        assert_eq!(readers(), ["in Home"]);
    }

    // [sessions.live] A transcript can be replaced after discovery. Never
    // try to read a directory or a pipe on the shared meter thread.
    #[test]
    fn a_non_file_cannot_open_a_chart_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let mut task = crate::missions::bench::task("worker");
        task.facets.insert(
            NATIVE_SESSION_FACET.into(),
            serde_json::json!({
                "id": "root", "account_id": "login"
            }),
        );
        let file = Followed {
            path: dir.path().into(),
            owner: Some(Owner {
                login: AccountId("login".into()),
                root: "root".into(),
            }),
            since: 0,
            reader: Reader::new(Writer::Codex, "root"),
            done: None,
        };
        let mut budget = MOST;
        let mut reader = Session::default();
        assert_eq!(
            reader.read(&[file], &task, 0..=DAY, &mut budget, || false),
            Progress::Finished
        );
        assert!(reader.partial);
        assert!(reader.files.is_empty());
        assert_eq!(budget, MOST);
    }

    // [missions.fuel] [sessions.live] The total must agree with the meter
    // when fractions in adjacent bars add up to exactly one fuel.
    #[test]
    fn two_partial_bars_never_round_one_fuel_up_to_two() {
        let mut week = Week {
            days: [(0, 0); 7],
            at_least: false,
            unsure: false,
            utc_offset: 0,
        };
        week.days[0].0 = FUEL / 2 + 1;
        week.days[1].0 = FUEL / 2 - 1;
        let chart = mission("job", &week, 10 * DAY);
        assert_eq!(week.fuel(), 1);
        assert_eq!(chart.microfuel.iter().sum::<u64>(), 1_000_000);
    }

    // [missions.fuel] A second pass can be needed to finish a backlog.
    // Withdraw changed bars until they agree with the new total.
    #[test]
    fn a_new_weekly_total_withdraws_the_old_chart() {
        let board = Board::default();
        let now = 20 * DAY;
        let week = Week {
            days: [(FUEL, 0); 7],
            at_least: false,
            unsure: false,
            utc_offset: 0,
        };
        let mut shown = HashMap::new();
        for id in ["updated", "unchanged"] {
            shown.insert(
                id.into(),
                Shown {
                    week: Some(week),
                    ..Shown::default()
                },
            );
        }
        board.put(&shown);
        for id in ["updated", "unchanged"] {
            board
                .charts
                .lock()
                .unwrap()
                .missions
                .insert(id.into(), mission(id, &week, now));
        }
        shown
            .get_mut("updated")
            .unwrap()
            .week
            .as_mut()
            .unwrap()
            .days[0]
            .0 += FUEL;
        assert!(board.put(&shown));
        let charts = board.charts.lock().unwrap();
        assert!(!charts.missions.contains_key("updated"));
        assert!(charts.missions.contains_key("unchanged"));
    }

    // [missions.fuel] [sessions.live] Reopening a worker gives it a new
    // wrapper. A trusted commitment still names the original task.
    #[test]
    fn a_switch_before_reopening_survives_on_both_charts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vapor.db");
        drop(VaporStore::open(&path, "host").unwrap());
        let start = 20 * DAY;
        {
            let db = vapor_store::sqlite_ffi::open_raw_for_tests(&path).unwrap();
            for (source, trust, seconds) in [
                ("daemon", "internal", 60),
                ("client", "internal", 120),
                ("daemon", "legacy", 180),
            ] {
                let at = (start + seconds) * 1000;
                db.execute_batch(&format!(
                    "INSERT INTO events(source,type,class,time,received,host,subject,session,trust,data)
                     VALUES ('{source}','session.switch.committed','fact',{at},{at},'host',
                       'session/worker','worker','{trust}','{{\"wrapper_session\":\"old\"}}')"
                )).unwrap();
            }
        }
        let state = DaemonState::new(Default::default(), None, None);
        let mut worker = crate::missions::bench::task("worker");
        worker.session_id = Some(vapor_proto::SessionId("new".into()));
        worker
            .facets
            .insert(FACET.into(), facet("job", wire::Role::Worker));
        state.hold_tasks().upsert(worker);
        let mut charts = Charts::default();
        let mut h = FuelHistory {
            subject: Subject::Mission("job".into()),
            start,
            step: DAY,
            microfuel: vec![1; 7],
            partial: false,
            events: Vec::new(),
        };
        charts.missions.insert("job".into(), h.clone());
        h.subject = Subject::Session("worker".into());
        h.step = 60;
        charts.sessions.insert("worker".into(), h);
        let db = VaporStore::open(&path, "host").unwrap();
        db.fuel_events(start, start + 240, |page| {
            charts.mark(&state, page, |at| at)
        })
        .unwrap();
        for chart in [&charts.sessions["worker"], &charts.missions["job"]] {
            assert_eq!(chart.events, [(start + 60, FuelEvent::Switched)]);
        }
    }

    // [missions.fuel] [sessions.live]
    #[test]
    fn switches_and_requests_belong_to_the_worker_and_its_mission() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut worker = crate::missions::bench::task("worker");
        worker.session_id = Some(vapor_proto::SessionId("wrapper".into()));
        worker
            .facets
            .insert(FACET.into(), facet("job", wire::Role::Worker));
        state.hold_tasks().upsert(worker);
        let mut charts = Charts::default();
        let start = 20 * DAY;
        let week = Week {
            days: [(0, 0); 7],
            at_least: false,
            unsure: false,
            utc_offset: 0,
        };
        let mut h = mission("job", &week, start + 6 * DAY);
        charts.missions.insert("job".into(), h.clone());
        h.subject = Subject::Session("worker".into());
        h.step = 60;
        charts.sessions.insert("worker".into(), h);
        let switched = |at| FuelMark::Switch {
            wrapper: "wrapper".into(),
            at,
        };
        let mut marks = (0..100).map(|i| switched(start + i)).collect::<Vec<_>>();
        marks.extend([
            switched(start - 1),
            FuelMark::Request {
                task: Some("unrelated".into()),
                mission: None,
                at: start + 20,
            },
            FuelMark::Request {
                task: Some("worker".into()),
                mission: None,
                at: start + 30,
            },
            FuelMark::Request {
                task: None,
                mission: Some("job".into()),
                at: start + DAY,
            },
        ]);
        charts.mark(&state, marks, |at| at);
        let switch = (start, FuelEvent::Switched);
        let request = (start + 30, FuelEvent::NeedsYou);
        assert_eq!(
            charts.sessions["worker"].events,
            [switch, request, (start + 60, FuelEvent::Switched)]
        );
        assert_eq!(
            charts.missions["job"].events,
            [switch, request, (start + DAY, FuelEvent::NeedsYou)]
        );
        charts.mark(&state, vec![switched(start + 2 * DAY - 900)], |at| {
            at + 3600
        });
        assert_eq!(
            charts.missions["job"].events.last(),
            Some(&(start + 2 * DAY + 2700, FuelEvent::Switched))
        );
        let now = start + 6 * DAY;
        assert_eq!(charts.windows(now), [(start - DAY, now)]);
        let old = start - 5 * DAY;
        charts.sessions.get_mut("worker").unwrap().start = old;
        assert_eq!(
            charts.windows(now),
            [(old, old + 7 * 60 - 1), (start - DAY, now)]
        );
    }

    // [sessions.live] Use the longest input on the model for the price
    // check even when a shorter answer came first. Don't invent a rate.
    #[test]
    fn one_price_per_model_and_unpriced_work_is_a_gap() {
        let mut reader = Session::default();
        let start = 8 * DAY;
        for (id, size) in [1, 300_000, 2].into_iter().enumerate() {
            reader.answers.insert(
                id as u64,
                UsedAnswer {
                    id: id as u64,
                    at: start + 60 * id as u64,
                    day: 8,
                    client: "codex",
                    model: "model".into(),
                    tokens: Some([size, 0, 0, 0, 1]),
                },
            );
        }
        let mut calls = 0;
        let h = reader
            .totals(start, start + 120)
            .unwrap()
            .chart("s", |row| {
                assert_eq!(row.largest, 300_000);
                calls += 1;
                Price {
                    usual: 300_000,
                    rates: [Some(PROBE), None, None, None, None],
                    ..Price::default()
                }
            });
        assert!(h.partial);
        assert_eq!(h.microfuel, [1, 300_000, 2]);
        assert_eq!(calls, 1);
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Sessions, their chapters, and their places in Rex.
//!
//! The feed reads all of this again after every change. So the records and Rex's layout come
//! from memory, and a chapter is read from the database once.

use super::actions::{self, Ended, Started};
use super::{No, Reply};
use crate::approvals::checked_out_branch;
use crate::rex_link::{self, Layout, Pane};
use crate::state::rex_panes::{NAMED, chosen_label};
use crate::state::{DaemonState, TaskControlError, TitleFrom, base_title, named_by_chapter};
use crate::trail::trail_session_id;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use vapor_core::find::{CLOSED, Query};
use vapor_core::naming::title_from_intent;
use vapor_proto::dispatch::Launched;
use vapor_proto::home::{
    Chapter, Client, Effort, Family, Group, HomeReply, Need, Place, Refusal, Role, SUMMARY_FUEL,
    Secs, Session, SessionState, TurnEnd,
};
use vapor_proto::missions::mission_of;
use vapor_proto::settings::{SummaryReaders, SummarySources};
use vapor_proto::{NATIVE_SESSION_FACET, TaskOrigin, TaskRecord, TaskState};
use vapor_providers::{model_cache, opencode::routing::valid_model};
use vapor_search::SearchIndex;
use vapor_search::history::{self, DigestTurn};
use vapor_store::locks::{Mutex, MutexGuard};

/// The group of every session in Rex until Rex reports its layout.
const SOMEWHERE: &str = "";

const WAITS: SessionState = SessionState::WaitingForUsage { until: None };

/// How long a folder's branch counts as known while no session reports anything there.
const BRANCH_HOLDS: Duration = Duration::from_secs(60);

/// Rex's groups, open sessions and chapters, [`Home::closed`], and the recent count.
///
/// [`Home::closed`]: vapor_proto::home::Home::closed
type Open = (Vec<Group>, Vec<Session>, Vec<Chapter>, u64, u32);

const WEEK: Secs = 7 * 86400;

/// `needs` holds what waits for the person.
pub(crate) fn read(state: &DaemonState, needs: &[Need]) -> Open {
    let mut open = open(state, rex_link::layout(state).as_deref());
    wait_for_answers(needs, &mut open.1);
    open
}

fn open(state: &DaemonState, layout: Option<&Layout>) -> Open {
    open_at(state, layout, DaemonState::now_secs())
}

fn open_at(state: &DaemonState, layout: Option<&Layout>, now: Secs) -> Open {
    let mut recent = 0;
    let panes = Panes::of(layout);
    let kept = state.home_kept();
    let mut closed = kept.rewritten.load(Ordering::SeqCst);
    let (mut sessions, sources): (Vec<_>, Vec<_>) = state
        .with_tasks(|tasks| {
            let here = tasks.records().filter(|task| is_here(state, task));
            let mut live = HashSet::new();
            let mut ended_here = HashSet::new();
            // One pass, so that a session which ends now is either in the list or in the number.
            let open = here.filter(|&task| {
                let ended = state_of(task) == SessionState::Closed;
                let native = || {
                    task.facets
                        .get(NATIVE_SESSION_FACET)?
                        .get("id")?
                        .as_str()
                        .filter(|id| !id.is_empty())
                };
                if ended {
                    closed = closed.wrapping_add(kept.number(task, &panes));
                    if mission_of(task).is_none()
                        && can_reopen(task)
                        && now.saturating_sub(task.updated_at_secs) < WEEK
                    {
                        if let Some(id) = native() {
                            ended_here.insert(id);
                        } else {
                            recent += 1;
                        }
                    }
                } else if let Some(id) = native() {
                    live.insert(id);
                }
                !ended
            });
            let rows = open
                .map(|task| {
                    let mut row = session(task, &panes);
                    if matches!(row.place, Place::Rex { .. }) {
                        row.archive_revision = kept.archive_revision(task);
                    }
                    (row, Source::of(task))
                })
                .unzip();
            // The list shows a resumed conversation only once, under its newest record.
            recent += ended_here.difference(&live).count() as u32;
            rows
        })
        .unwrap_or_default();

    let stories = kept.stories(state, &sources);
    let mut chapters = Vec::new();
    for (session, story) in sessions.iter_mut().zip(&stories) {
        if !session.finished() {
            session.updated = kept.since(&session.id, session.state, session.updated);
        }
        checkout(state, session);
        story.fill(session, &mut chapters);
    }
    say_until(state, sessions.iter_mut());
    mark_landings(state, &mut sessions);
    (
        groups(layout, &sessions),
        sessions,
        chapters,
        closed,
        recent,
    )
}

/// Reading a session blocks automatic closure. A manual close may come
/// from the reader itself, but must keep drafts and background commands.
pub(crate) fn busy_for_archive(state: &DaemonState, task: &TaskRecord) -> bool {
    let signal = state.home_signal();
    signal.looks.has_draft(&task.id)
        || task
            .session_id
            .as_ref()
            .is_none_or(|s| signal.sights.busy(&s.0))
}

/// [sessions.open] Only the pane the person saw, and never a request to stop work.
pub(super) async fn archive(state: &DaemonState, id: &str, seen: u64) -> Reply {
    let layout = rex_link::layout(state);
    let task = state.get_task(id).filter(|task| {
        is_here(state, task)
            && state.home_kept().archive_revision(task) == Some(seen)
            && layout.as_ref().is_none_or(|layout| {
                task.rex_block
                    .as_deref()
                    .is_some_and(|block| layout.pane(block).is_some())
            })
    });
    let Some(task) = task else {
        return Err(No::new(
            Refusal::Changed,
            "Session changed. Check it before archiving.",
        ));
    };
    if busy_for_archive(state, &task) {
        return Err(No::new(
            Refusal::Changed,
            "Check for an unsent reply or a running command before archiving.",
        ));
    }
    match state.archive_from_detail(task).await {
        Ok(()) => Ok(HomeReply::Done),
        Err(TaskControlError::Conflict(say)) => Err(No::new(Refusal::Changed, say)),
        Err(TaskControlError::Rex(_)) => Err(No::new(
            Refusal::Rex,
            "Check Rex to see if the pane closed.",
        )),
        Err(TaskControlError::Store(_)) => Err(No::new(
            Refusal::Failed,
            "Vapor couldn’t confirm the archive.",
        )),
    }
}

/// Closed sessions that can be reopened: the best matches for these words, or the newest ones
/// without any words.
pub(crate) async fn find_closed(state: &DaemonState, words: String) -> Reply {
    let state = state.clone();
    crate::blocking::run(move || matching(&state, &words, false))
        .await
        .map(|(sessions, chapters)| HomeReply::Found { sessions, chapters })
        .map_err(|_| No::new(Refusal::Failed, "Vapor couldn't read the closed sessions."))
}

#[cfg(test)]
pub(crate) fn search(state: &DaemonState, words: &str) -> (Vec<Session>, Vec<Chapter>) {
    search_project(state, words, "")
}

/// The best open and closed sessions in the requested folder, or all folders if empty.
pub(crate) fn search_project(
    state: &DaemonState,
    words: &str,
    project: &str,
) -> (Vec<Session>, Vec<Chapter>) {
    let (mut sessions, chapters) = matching_in(state, words, true, project);
    wait_for_answers(&super::needs::read(state), &mut sessions);
    (sessions, chapters)
}

fn matching(state: &DaemonState, words: &str, open_too: bool) -> (Vec<Session>, Vec<Chapter>) {
    matching_in(state, words, open_too, "")
}

fn matching_in(
    state: &DaemonState,
    words: &str,
    open_too: bool,
    project: &str,
) -> (Vec<Session>, Vec<Chapter>) {
    let query = Query::new(words);
    let layout = rex_link::layout(state);
    let panes = Panes::of(layout.as_deref());
    let is_closed = |session: &Session| session.state == SessionState::Closed;
    let mut rows = searchable(state, open_too, |task| {
        let mut session = session(task, &panes);
        if open_too {
            // It can repeat a client's question, and every program can read what this finds.
            session.summary = vapor_core::activity::shorten_message(&session.summary);
        }
        session
    });
    rows.retain(|(session, _)| {
        (open_too || is_closed(session))
            && (project.is_empty() || Path::new(&session.folder).ends_with(project))
    });

    say_until(state, rows.iter_mut().map(|(session, _)| session));
    let mut found = Vec::new();
    // A few at a time, so that a feed never waits until all of them are read.
    for some in rows.chunks(16) {
        let sources = some.iter().map(|(_, source)| source);
        let stories = state.home_kept().stories(state, sources);
        let chapters: Vec<_> = stories.iter().map(Story::chapters).collect();
        let page = some.iter().zip(&stories).zip(&chapters);
        let hits = query.find_many(page.map(|(((session, _), story), lines)| {
            let texts = lines.iter().rev().map(|ch| (&*ch.title, &*ch.summary));
            (&*session.title, texts, story.newest())
        }));
        for (((session, _), story), hit) in some.iter().zip(stories).zip(hits) {
            if let Some(hit) = hit {
                found.push((hit.rank(), session, story));
            }
        }
        if query.is_empty() && found.len() >= CLOSED {
            break;
        }
    }
    // Of two equal ones, the newer session stays first.
    found.sort_by_key(|(rank, ..)| *rank);
    let mut chapters = Vec::new();
    let best = found.into_iter().take(CLOSED);
    let sessions = best.map(|(_, session, story)| {
        let mut session = session.clone();
        // Check old files only for the rows going to the screen, outside the task lock.
        if session.uses_current_settings {
            session.uses_current_settings = state
                .get_task(&session.id)
                .is_some_and(|task| matches!(actions::older_options(state, &task, None), Ok(None)));
        }
        story.fill(&mut session, &mut chapters);
        session
    });
    let mut sessions: Vec<_> = sessions.collect();
    if open_too {
        mark_landings(state, &mut sessions);
    }
    (sessions, chapters)
}

/// The open session stands for a resumed conversation, or else the newest.
/// Choose it before filtering by project. A second folder may have an old record.
fn searchable<T>(
    state: &DaemonState,
    open_too: bool,
    row: impl Fn(&TaskRecord) -> T,
) -> Vec<(T, Source)> {
    let mut rows = Vec::new();
    state.with_tasks(|tasks| {
        for task in tasks.records().filter(|task| is_here(state, task)) {
            let source = Source::of(task);
            let closed = state_of(task) == SessionState::Closed;
            // Older records can name a conversation to search without its login to reopen it.
            let history = open_too && mission_of(task).is_none() && source.conversation.is_some();
            if !closed || history || can_reopen(task) {
                let order = (closed, Reverse(updated(task, closed)));
                rows.push((order, row(task), source));
            }
        }
    });
    rows.sort_by_key(|(order, ..)| *order);
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter(|(_, _, source)| {
            source
                .conversation
                .as_ref()
                .is_none_or(|id| seen.insert(id.clone()))
        })
        .map(|(_, row, source)| (row, source))
        .collect()
}

/// A mission lists its workers itself. Its chat can lead back to the mission.
fn can_reopen(task: &TaskRecord) -> bool {
    match mission_of(task) {
        Some((_, role)) => role != Role::Worker,
        None => {
            actions::conversation(task).is_some()
                || super::connections::unreported(task)
                || !task.prompt.trim().is_empty()
        }
    }
}

/// Search only the summaries that belong to this project. Leave the task lock
/// before resolving folders and never copy the prompt or the client output.
/// Borrow the text while matching. Number every chapter before filtering.
pub(crate) fn project_chapters(
    state: &DaemonState,
    session: Option<&str>,
    mut belongs: impl FnMut(&str) -> bool,
    mut visit: impl FnMut(&str, u32, &Written),
) {
    let sources: Vec<_> = searchable(state, true, |task| task.cwd.clone())
        .into_iter()
        .filter(|(folder, source)| session.is_none_or(|id| id == source.session) && belongs(folder))
        .map(|(_, source)| source)
        .collect();
    for batch in sources.chunks(16) {
        let stories = state.home_kept().read_stories(state, batch, false);
        for (source, story) in batch.iter().zip(stories) {
            for (chapter, number) in story.chapters().into_iter().zip(1..) {
                visit(&source.session, number, chapter);
            }
        }
    }
}

/// Every chapter of these sessions, closed ones too.
pub(crate) fn chapters_of(state: &DaemonState, tasks: &[TaskRecord]) -> Vec<Chapter> {
    let sources: Vec<_> = tasks.iter().map(Source::of).collect();
    let stories = state.home_kept().stories(state, &sources);
    let each = tasks.iter().zip(&stories);
    each.flat_map(|(task, story)| story.numbered(&task.id))
        .collect()
}

/// The title that people read for this session, wherever it appears.
pub(crate) fn title(state: &DaemonState, task: &TaskRecord) -> String {
    Panes::of(rex_link::layout(state).as_deref()).title(task)
}

/// A worker can stop between committing the summary and saving the session title.
/// Check both on its next visit. Reuse the screen's verified turns, but never
/// advance from a stale read. The writer verifies the whole prefix before publishing.
pub(crate) async fn summarized_turns(state: &DaemonState, id: &str, source: &str) -> Option<usize> {
    let (reader, session) = (state.clone(), source.to_owned());
    let lane = crate::blocking::run(move || {
        let mut shelf = lock(&reader.home_kept().shelf);
        shelf.check(&reader);
        let lane = shelf.lane(&reader.host_id().0, &session);
        shelf.current(&session).then_some(lane)
    })
    .await
    .ok()??;
    if let Some(chapter) = lane.chapters.last()
        && is_written(&chapter.title)
        && state.with_approval_task(id, |task| {
            !named_by_chapter(task, source, chapter.first)
                && !task.facets.contains_key(NAMED)
                && mission_of(task).is_none()
                && current_source(task, source)
        }) == Some(true)
    {
        refresh_title(state, id).await;
    }
    Some(lane.turns)
}

pub(crate) async fn summarized(state: &DaemonState, id: &str) {
    let ended = |task: TaskRecord| state_of(&task) == SessionState::Closed;
    if state.get_task(id).is_some_and(ended) {
        rewritten(state);
    } else {
        super::touch(state);
    }
    refresh_title(state, id).await;
}

async fn refresh_title(state: &DaemonState, id: &str) {
    let _guard = state.home_kept().titles.lock().await;
    let (reader, record) = (state.clone(), id.to_owned());
    let titles = crate::blocking::run(move || {
        let layout = rex_link::layout(&reader);
        chapter_title(&reader, layout.as_deref(), &record)
    });
    if let Ok(Some(title)) = titles.await {
        let from = TitleFrom::Chapter {
            source: &title.source,
            first: title.first,
        };
        state
            .retitle_from(id, &title.old, title.new, Some(from))
            .await;
    }
}

/// Whether a session that a person started is still called like its folder.
fn is_unnamed(task: &TaskRecord) -> bool {
    task.origin == TaskOrigin::Terminal
        && task.title == base_title(task)
        && !task.facets.contains_key(DaemonState::CHAPTER_TITLE)
        && !task.facets.contains_key(NAMED)
        && mission_of(task).is_none()
}

/// The start of the first request names such a session until it has a chapter. Its client's
/// record is read when the session begins to work, to wait, or to rest, and when it ends. One
/// that ends without any request goes, because there is nothing to reopen.
pub(crate) fn name(state: &DaemonState, task: &TaskRecord) {
    if !is_unnamed(task) {
        return;
    }
    let Some(source) = conversation(task) else {
        return;
    };
    let now = (state_of(task), source);
    let ended = now.0 == SessionState::Closed;
    let mut looked = lock(&state.home_kept().looked);
    if looked.get(&task.id) == Some(&now) {
        return;
    }
    looked.insert(task.id.clone(), now.clone());
    drop(looked);
    let (state, id) = (state.clone(), task.id.clone());
    crate::spawn_background(async move {
        // The client often writes its first request just after it reports work.
        // Allow for a slow write, without polling an idle terminal.
        let offsets: &[u64] = match now.0 {
            SessionState::Working => &[0, 250, 2_000, 6_000],
            SessionState::Closed => &[0],
            _ => &[0, 2_000],
        };
        let start = tokio::time::Instant::now();
        for &ms in offsets {
            tokio::time::sleep_until(start + Duration::from_millis(ms)).await;
            let _guard = state.home_kept().titles.lock().await;
            if lock(&state.home_kept().looked).get(&id) != Some(&now) {
                return;
            }
            let (reader, record) = (state.clone(), id.clone());
            let read = crate::blocking::run(move || first_request(&reader, &record)).await;
            if let Ok(Some((source, old, new))) = read {
                let from = TitleFrom::Request(&source);
                state.retitle_from(&id, &old, new, Some(from)).await;
                return;
            }
            if ended {
                let (reader, record) = (state.clone(), id.clone());
                let unused = move || super::recent::is_unused(&reader, &record);
                if let Ok(true) = crate::blocking::run(unused).await {
                    let same =
                        |task: &_| is_unnamed(task) && state_of(task) == SessionState::Closed;
                    let _ = state.dismiss_if(&id, same).await;
                }
                return;
            }
        }
    });
}

fn first_request(state: &DaemonState, id: &str) -> Option<(String, String, String)> {
    let task = state.get_task(id).filter(is_unnamed)?;
    let layout = rex_link::layout(state);
    if Panes::of(layout.as_deref()).named(&task).is_some() {
        return None;
    }
    let source = conversation(&task)?;
    // What the person made Vapor forget doesn't come back as a title.
    let path = history::path(&state.database_path()?);
    if path.exists() {
        let index = SearchIndex::open_history(&path, false).ok()?;
        let forgotten = index.history_session_has_exclusions(&state.host_id().0, &source);
        if forgotten != Ok(false) {
            return None;
        }
    }
    let words = super::recent::first_request(state, id, &source)?;
    let words = history::scrub(&words);
    // `@` names a file here, and not a project.
    let title = title_from_intent(words.trim_start().trim_start_matches('@'))?;
    (title != task.title).then_some((source, task.title, title))
}

/// Restore the records first. If a write fails or the daemon stops between databases,
/// the history is still there and the person can repeat the request.
pub(crate) async fn withdraw(
    state: &DaemonState,
    session: String,
    exchange: Option<String>,
) -> Result<usize, String> {
    let path = state.database_path().ok_or("Missing history path")?;
    let guard = state.home_kept().titles.clone().lock_owned().await;
    state
        .restore_titles(&session)
        .await
        .map_err(|e| e.to_string())?;
    let state = state.clone();
    crate::blocking::run(move || {
        // The write can outlive the request.
        let _guard = guard;
        let index = SearchIndex::open_history(&history::path(&path), true)?;
        let host = &state.host_id().0;
        let removed = match exchange {
            Some(id) => {
                index.history_withhold(host, &session, &id)?;
                0
            }
            None => index.history_forget(host, &session)?,
        };
        // A later read error must not bring the cached chapter back.
        lock(&state.home_kept().shelf).lanes.remove(&session);
        rewritten(&state);
        Ok(removed)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The feed carries closed sessions only as a number. A screen that shows one of them asks
/// again when the number changes.
fn rewritten(state: &DaemonState) {
    state.home_kept().rewritten.fetch_add(1, Ordering::SeqCst);
    super::touch(state);
}

#[cfg(test)]
fn better_title(
    state: &DaemonState,
    layout: Option<&Layout>,
    id: &str,
) -> Option<(String, String)> {
    chapter_title(state, layout, id).map(|title| (title.old, title.new))
}

struct ChapterTitle {
    source: String,
    first: u64,
    old: String,
    new: String,
}

/// Name the session once per chapter. Follow the work across client switches, even
/// when a summary from an earlier conversation arrives last.
fn chapter_title(state: &DaemonState, layout: Option<&Layout>, id: &str) -> Option<ChapterTitle> {
    let task = state.get_task(id).filter(|task| is_here(state, task))?;
    // A mission names its own sessions, and a person may name a pane in Rex.
    let named = task.facets.contains_key(NAMED) || Panes::of(layout).named(&task).is_some();
    if named || mission_of(&task).is_some() {
        return None;
    }
    let kept = state.home_kept();
    let talks = Source::of(&task).talks(state, &mut lock(&kept.past));
    let mut shelf = lock(&kept.shelf);
    shelf.check(state);
    shelf.index.as_ref()?;
    let mut newest = None;
    for source in talks {
        let lane = shelf.lane(&state.host_id().0, &source);
        if !shelf.current(&source) {
            return None;
        }
        if let Some(chapter) = lane.chapters.last()
            && is_written(&chapter.title)
            && newest
                .as_ref()
                .is_none_or(|(at, _, _)| chapter.opened >= *at)
        {
            newest = Some((chapter.opened, source, lane));
        }
    }
    let (_, source, lane) = newest?;
    let chapter = lane.chapters.last()?;
    // Record the boundary even when the model chose the provisional title.
    (!named_by_chapter(&task, &source, chapter.first)).then(|| ChapterTitle {
        source,
        first: chapter.first,
        old: task.title,
        new: chapter.title.clone(),
    })
}

/// Remembers when a session began to work, to wait, or to rest. It may have changed its
/// branch, too.
pub(crate) fn note(state: &DaemonState, task: &TaskRecord) {
    let kept = state.home_kept();
    if let Some(checkout) = lock(&kept.checkouts).get_mut(&task.cwd) {
        checkout.read = None;
    }
    match state_of(task) {
        SessionState::Closed => {
            lock(&kept.since).remove(&task.id);
        }
        now => {
            kept.since(&task.id, now, crate::tasks::state_since(task));
        }
    }
}

/// The database knows now which conversation this session went on with, and which came before.
pub(crate) fn moved(state: &DaemonState, id: &str) {
    lock(&state.home_kept().past).remove(id);
    super::touch(state);
}

/// [sessions.chapters] Reuse the branch lookup for the badge. Neither waits for a drive.
fn checkout(state: &DaemonState, session: &mut Session) {
    let folder = &session.folder;
    let mut checkouts = lock(&state.home_kept().checkouts);
    let known = checkouts.entry(folder.to_owned()).or_default();
    let holds = known.read.is_some_and(|at| at.elapsed() < BRANCH_HOLDS);
    if !holds && !known.reading && tokio::runtime::Handle::try_current().is_ok() {
        known.read = Some(Instant::now());
        known.reading = true;
        let (state, folder) = (state.clone(), folder.to_owned());
        drop(crate::blocking::run(move || {
            let path = Path::new(&folder);
            let branch = checked_out_branch(path);
            let repository = vapor_providers::folder_trust::repository_roots(path)
                .last()
                .and_then(|root| root.file_name()?.to_str())
                .map(str::trim)
                .filter(|name| !name.is_empty() && !name.contains(char::is_control))
                .map(str::to_owned);
            let mut checkouts = lock(&state.home_kept().checkouts);
            let known = checkouts.entry(folder).or_default();
            known.reading = false;
            // Without `read`, a session reported something meanwhile.
            let more =
                known.branch != branch || known.repository != repository || known.read.is_none();
            known.branch = branch;
            known.repository = repository;
            drop(checkouts);
            if more {
                super::touch(&state);
            }
        }));
    }
    if session.repository.is_none() {
        session.repository.clone_from(&known.repository);
    }
    // A pull request can name a different repository from the launch folder.
    if session.repository == known.repository {
        session.branch.clone_from(&known.branch);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the feed would otherwise work out again after every change.
#[derive(Default)]
pub(crate) struct Kept {
    /// A title read just before a withdrawal must not land after it. Only what changes a title
    /// here and a withdrawal take this lock, never the model call or the feed.
    pub(crate) titles: Arc<tokio::sync::Mutex<()>>,
    since: Mutex<HashMap<String, (SessionState, Secs)>>,
    /// What each session did, and in which conversation, when its first request was looked for.
    looked: Mutex<HashMap<String, (SessionState, String)>>,
    /// The conversations that each session has had, oldest first.
    past: Mutex<HashMap<String, Vec<String>>>,
    shelf: Mutex<Shelf>,
    checkouts: Mutex<HashMap<String, Checkout>>,
    /// How often something written about a closed session changed.
    rewritten: AtomicU64,
    /// Every daemon counts from another number, so a screen that was away asks again.
    numbers: RandomState,
}

/// What is known about the branch of a folder.
#[derive(Default)]
struct Checkout {
    repository: Option<String>,
    branch: Option<String>,
    /// When it was read, unless a session there has reported something since.
    read: Option<Instant>,
    reading: bool,
}

impl Kept {
    /// When the session came to this state. Its record's own time moves with every line that
    /// the client reports, and a list sorted by that would never hold still.
    fn since(&self, id: &str, state: SessionState, at: Secs) -> Secs {
        let mut since = lock(&self.since);
        match since.get(id) {
            Some((same, since)) if *same == state => *since,
            _ => {
                since.insert(id.to_owned(), (state, at));
                at
            }
        }
    }

    /// What a closed session adds to the number, whichever place it has among them.
    fn number(&self, task: &TaskRecord, panes: &Panes) -> u64 {
        let title = panes.named(task).unwrap_or(&task.title);
        self.numbers
            .hash_one((&task.id, title, task.updated_at_secs))
    }

    /// The time on screen dates the state, so it can outlive a change of wrapper or pane.
    fn archive_revision(&self, task: &TaskRecord) -> Option<u64> {
        if state_of(task) != SessionState::Done
            || actions::ended(task).is_some()
            || client(task) == Client::OpenCode
            || turn_end(task).is_some()
            || mission_of(task).is_some()
            || task.id.starts_with("mission-")
            || crate::tasks::cut_off(task)
            || !can_reopen(task)
        {
            return None;
        }
        Some(self.numbers.hash_one((
            &task.id,
            &task.host_id,
            task.origin,
            task.session_id.as_ref()?,
            task.pid?,
            task.created_at_secs,
            task.updated_at_secs,
            &task.rex_session,
            &task.rex_window,
            task.rex_block.as_ref().filter(|b| !b.trim().is_empty())?,
        )))
    }

    /// What was written about each of these sessions.
    fn stories<'a>(
        &self,
        state: &DaemonState,
        sources: impl IntoIterator<Item = &'a Source>,
    ) -> Vec<Story> {
        self.read_stories(state, sources, true)
    }

    fn read_stories<'a>(
        &self,
        state: &DaemonState,
        sources: impl IntoIterator<Item = &'a Source>,
        allow_stale: bool,
    ) -> Vec<Story> {
        let mut past = lock(&self.past);
        let talks = sources.into_iter().map(|of| of.talks(state, &mut past));
        let talks: Vec<_> = talks.collect();
        drop(past);
        let mut shelf = lock(&self.shelf);
        shelf.check(state);
        let host = &state.host_id().0;
        let stories = talks.iter().map(|talks| {
            let lanes = talks.iter().map(|id| shelf.lane(host, id)).collect();
            // A screen can keep its last view if a read fails. A citation needs
            // a current summary and the complete sequence for its chapter number.
            if allow_stale || talks.iter().all(|id| shelf.current(id)) {
                Story(lanes)
            } else {
                Story(Vec::new())
            }
        });
        stories.collect()
    }
}

/// What the chapters of a session are found by.
struct Source {
    session: String,
    wrapper: Option<String>,
    conversation: Option<String>,
}

impl Source {
    fn of(task: &TaskRecord) -> Self {
        Self {
            session: task.id.clone(),
            wrapper: task.session_id.as_ref().map(|wrapper| wrapper.0.clone()),
            conversation: conversation(task),
        }
    }

    /// The conversations that the session has had, oldest first. Every switch to another
    /// client starts a new one, and a switch to another login may do so too.
    fn talks(&self, state: &DaemonState, past: &mut HashMap<String, Vec<String>>) -> Vec<String> {
        let known = past.get(&self.session);
        // Until the next client starts, the session has no conversation.
        let Some(now) = &self.conversation else {
            return known.cloned().unwrap_or_default();
        };
        if let Some(known) = known.filter(|known| known.last() == Some(now)) {
            return known.clone();
        }
        let (host, wrapper) = (&state.host_id().0, self.wrapper.as_deref());
        let earlier = state.vapor_store().ok().and_then(|db| {
            db.earlier_chapter_sources(host, &self.session, wrapper.unwrap_or_default(), now)
                .ok()
        });
        // What can't be read now is read again next time.
        let Some(mut talks) = earlier else {
            return vec![now.clone()];
        };
        talks.push(now.clone());
        past.insert(self.session.clone(), talks.clone());
        talks
    }
}

/// The chapters read so far. The index stays open, because opening it costs more than reading.
#[derive(Default)]
struct Shelf {
    index: Option<SearchIndex>,
    /// Rises with every change to the index.
    revision: u64,
    lanes: HashMap<String, Shelved>,
    #[cfg(test)]
    reads: usize,
}

#[derive(Default)]
struct Shelved {
    /// The index's revision when this lane was last compared with it.
    checked: u64,
    /// Names the lane's newest turn. It is absent when nothing may be shown.
    tip: Option<u64>,
    lane: Arc<Lane>,
}

impl Shelf {
    fn check(&mut self, state: &DaemonState) {
        let path = state.database_path().map(|db| history::path(&db));
        let Some(path) = path.filter(|path| path.exists()) else {
            *self = Self::default();
            return;
        };
        if self.index.is_none() {
            self.index = SearchIndex::open_history(&path, false).ok();
        }
        match self.index.as_ref().map(SearchIndex::history_revision) {
            Some(Ok(revision)) => self.revision = revision,
            // It can't be read now. Show what is known, and open it again next time.
            _ => self.index = None,
        }
    }

    fn current(&self, id: &str) -> bool {
        self.index.is_some()
            && self
                .lanes
                .get(id)
                .is_some_and(|lane| lane.checked == self.revision)
    }

    fn lane(&mut self, host: &str, id: &str) -> Arc<Lane> {
        let Some(index) = &self.index else {
            let known = self.lanes.get(id).map(|known| known.lane.clone());
            return known.unwrap_or_default();
        };
        let known = self.lanes.entry(id.to_owned()).or_default();
        if known.checked == self.revision {
            return known.lane.clone();
        }
        // What can't be read stays as it was, and is read again next time.
        let Ok(tip) = index.digest_tip(host, id) else {
            return known.lane.clone();
        };
        if tip.is_none() {
            // Forgotten, withdrawn, or never written.
            known.lane = Arc::default();
        } else if tip != known.tip {
            #[cfg(test)]
            {
                self.reads += 1;
            }
            let Ok(turns) = index.digest_lane(host, id) else {
                return known.lane.clone();
            };
            known.lane = Arc::new(Lane::of(id, turns.unwrap_or_default()));
        }
        known.tip = tip;
        known.checked = self.revision;
        known.lane.clone()
    }
}

/// What was written about one conversation.
#[derive(Default)]
struct Lane {
    turns: usize,
    chapters: Vec<Written>,
    /// When the newest turn started, and what it did in one line.
    newest: (Secs, String),
}

pub(crate) struct Written {
    pub(crate) source: String,
    /// The first digest revision and start time identify and order chapters.
    first: u64,
    opened: Secs,
    pub(crate) title: String,
    pub(crate) summary: String,
    /// When its last turn started.
    pub(crate) at: Secs,
}

impl Written {
    pub(crate) fn numbered(&self, session: &str, number: u32) -> Chapter {
        Chapter {
            session: session.to_owned(),
            number,
            title: self.title.clone(),
            summary: self.summary.clone(),
            at: self.at,
        }
    }
}

/// Vapor writes a note where a summary would be when a turn failed or was too long.
fn is_written(text: &str) -> bool {
    !text.is_empty() && !text.starts_with("Summary unavailable")
}

impl Lane {
    fn of(conversation: &str, turns: Vec<DigestTurn>) -> Self {
        let mut lane = Self {
            turns: turns.len(),
            ..Self::default()
        };
        let mut turns = turns.into_iter().peekable();
        let mut opening = (0, 0);
        while let Some(mut turn) = turns.next() {
            if turn.starts_chapter {
                opening = (turn.revision, turn.started_at_secs);
            }
            // [sessions.chapters] An unavailable turn also retires the
            // preceding result, even if it came from another conversation.
            let summary = if is_written(&turn.short_turn) {
                std::mem::take(&mut turn.short_turn)
            } else {
                String::new()
            };
            lane.newest = (turn.started_at_secs, summary);
            // Only the last turn of a chapter has its title and summary.
            if turns.peek().is_some_and(|next| !next.starts_chapter) {
                continue;
            }
            // [sessions.chapters] The writer needs its placeholder for continuity,
            // but it is neither a chapter to read nor a search result.
            if turn.chapter_so_far == crate::summary_writer::NO_CHAPTER {
                continue;
            }
            let source = crate::field::chapter_source(conversation, &turn);
            let title = turn.chapter_title;
            lane.chapters.push(Written {
                source,
                first: opening.0,
                opened: opening.1,
                title: title
                    .or_else(|| title_from_intent(&turn.chapter_so_far))
                    .unwrap_or_default(),
                summary: turn.chapter_so_far,
                at: turn.started_at_secs,
            });
        }
        lane
    }
}

/// What was written about a session: a lane for each conversation that it has had, oldest
/// first.
struct Story(Vec<Arc<Lane>>);

impl Story {
    /// All chapters, oldest first. A copy for another login doesn't repeat any, because Trail
    /// passes over the turns that a client copied.
    fn chapters(&self) -> Vec<&Written> {
        let mut all: Vec<_> = self.0.iter().flat_map(|lane| &lane.chapters).collect();
        // A session may go back to a client, and goes on with its first conversation there.
        all.sort_by_key(|chapter| chapter.at);
        all
    }

    fn latest(&self) -> Option<&(Secs, String)> {
        self.0
            .iter()
            .map(|lane| &lane.newest)
            .max_by_key(|(at, _)| *at)
    }

    /// The newest turn, in one line.
    fn newest(&self) -> &str {
        self.latest().map_or("", |(_, line)| line)
    }

    fn fill(&self, session: &mut Session, chapters: &mut Vec<Chapter>) {
        if let Some((at, line)) = self.latest().filter(|(_, line)| !line.is_empty()) {
            session.summary.clone_from(line);
            session.summary_at = Some(*at);
        }
        chapters.extend(self.numbered(&session.id));
    }

    fn numbered<'a>(&'a self, session: &'a str) -> impl Iterator<Item = Chapter> + 'a {
        self.chapters()
            .into_iter()
            .zip(1..)
            .map(move |(chapter, number)| chapter.numbered(session, number))
    }

    #[cfg(test)]
    fn find(&self, query: &Query, title: &str) -> Option<vapor_core::find::Found> {
        let chapters = self.chapters();
        let chapters = chapters.iter().rev();
        let chapters = chapters.map(|chapter| (&*chapter.title, &*chapter.summary));
        query.find(title, chapters, self.newest())
    }
}

/// Where Rex shows each pane, by its block. It is absent before Rex's first report.
struct Panes<'a>(Option<HashMap<&'a str, &'a Pane>>);

impl<'a> Panes<'a> {
    fn of(layout: Option<&'a Layout>) -> Self {
        Self(layout.map(|layout| {
            let panes = layout.panes.iter();
            panes.map(|pane| (pane.block.as_str(), pane)).collect()
        }))
    }

    fn pane(&self, task: &TaskRecord) -> Option<&'a Pane> {
        let block = task.rex_block.as_deref()?;
        self.0.as_ref()?.get(block).copied()
    }

    /// The name that a person gave the session in Rex.
    fn named(&self, task: &TaskRecord) -> Option<&'a str> {
        let pane = self.pane(task)?;
        // A closed session keeps its saved title even if Rex reuses the block.
        if matches!(
            actions::ended(task),
            Some(Ended::Closed | Ended::GroupClosed)
        ) {
            return None;
        }
        chosen_label(task, pane)
    }

    fn title(&self, task: &TaskRecord) -> String {
        let named = self.named(task).unwrap_or_default();
        [named, &task.title, &task.project]
            .into_iter()
            .map(str::trim)
            .find(|name| !name.is_empty())
            .unwrap_or("Untitled session")
            .to_owned()
    }

    fn place(&self, task: &TaskRecord) -> Place {
        let Some(block) = &task.rex_block else {
            return Place::Elsewhere;
        };
        match self.pane(task) {
            Some(pane) => Place::Rex {
                group: pane.group.clone(),
                tab: pane.tab.clone(),
                order: pane.order,
            },
            None if self.0.is_none() => Place::Rex {
                group: SOMEWHERE.into(),
                tab: task.rex_window.as_ref().unwrap_or(block).clone(),
                order: u32::MAX,
            },
            // Another Rex server shows it.
            None => Place::Elsewhere,
        }
    }
}

/// The groups that hold a session, in Rex's order.
fn groups(layout: Option<&Layout>, sessions: &[Session]) -> Vec<Group> {
    let used: HashSet<_> = sessions
        .iter()
        .filter_map(|session| match &session.place {
            Place::Rex { group, .. } => Some(group.as_str()),
            Place::Elsewhere | Place::Nowhere => None,
        })
        .collect();
    let somewhere = used.contains(SOMEWHERE).then(|| Group {
        id: SOMEWHERE.into(),
        name: "Rex".into(),
        ours: false,
    });
    layout
        .into_iter()
        .flat_map(|layout| &layout.groups)
        .filter(|group| used.contains(group.id.as_str()))
        .cloned()
        .chain(somewhere)
        .collect()
}

/// A session that ran `vapor ask` looks busy in its own record. So the list goes by the queue,
/// and shows the same time.
fn wait_for_answers(needs: &[Need], sessions: &mut [Session]) {
    // Finished work can wait, and a session without usage already says so.
    for need in needs
        .iter()
        .filter(|need| need.kind.waits_for_person() && !need.waiting_for_info())
    {
        let asks = |session: &&mut Session| need.session.as_ref() == Some(&session.id);
        if let Some(session) = sessions.iter_mut().find(asks) {
            session.state = SessionState::NeedsYou;
            session.turn_end = None;
            session.archive_revision = None;
            session.updated = session.updated.max(need.since);
        }
    }
}

/// Whether a session waits until a login has room.
pub(crate) fn any_waits(state: &DaemonState) -> bool {
    let waits = |task: &TaskRecord| is_here(state, task) && state_of(task) == WAITS;
    let found = state.with_tasks(|tasks| tasks.records().any(waits));
    found.unwrap_or(false)
}

/// The table may hold records of another machine.
pub(super) fn is_here(state: &DaemonState, task: &TaskRecord) -> bool {
    task.host_id
        .as_ref()
        .is_none_or(|host| host == state.host_id())
}

pub(crate) fn state_of(task: &TaskRecord) -> SessionState {
    // The program in a closed pane runs on for a minute, so that Rex can bring the pane back.
    if super::finish::receipt(task).is_some() {
        return SessionState::Done;
    }
    if actions::ended(task).is_some() {
        return SessionState::Closed;
    }
    match (task.state, &task.attention) {
        (TaskState::Exited | TaskState::Failed, _) => SessionState::Closed,
        (_, Some(attention)) if attention.waits_for_usage() => WAITS,
        (_, Some(_)) | (TaskState::Waiting, None) => SessionState::NeedsYou,
        (TaskState::Launching | TaskState::Working, None) => SessionState::Working,
        (TaskState::Idle, None) => SessionState::Done,
    }
}

/// The ID that a session's chapters are stored under. It names the conversation, because one
/// conversation can run in several sessions.
fn conversation(task: &TaskRecord) -> Option<String> {
    // A private conversation has no shared chapter source, even if a login
    // elsewhere has a transcript with the same native ID.
    if task.uses_connection() {
        return None;
    }
    let native = task.facets.get(NATIVE_SESSION_FACET)?;
    trail_session_id(native["provider"].as_str()?, native["id"].as_str()?)
}

/// A switch can change the client before the next conversation is registered.
pub(crate) fn current_source(task: &TaskRecord, source: &str) -> bool {
    task.facets
        .get(NATIVE_SESSION_FACET)
        .is_some_and(|native| native["provider"] == task.provider.as_str())
        && conversation(task).as_deref() == Some(source)
}

/// The client for the wrapper command, including the way back to the preferred model.
pub(crate) fn client(task: &TaskRecord) -> Client {
    client_for(task, started(task).as_ref())
}

fn client_for(task: &TaskRecord, model: Option<&Started>) -> Client {
    model.map_or_else(|| runs(task), |model| model.family.client())
}

/// The client that the record names. For an OpenCode session it names the one that Vapor wraps
/// it as, and the login tells.
fn runs(task: &TaskRecord) -> Client {
    match &task.account_id {
        Some(login) if login.0 == super::models::OPENCODE => Client::OpenCode,
        _ => model_cache::client(task.provider),
    }
}

/// The model that a session started with, unless it moved to another client since.
pub(super) fn started(task: &TaskRecord) -> Option<Started> {
    if task.uses_connection() {
        return None;
    }
    let runs = runs(task);
    let chosen = Started::of(task)
        .filter(|started| [runs, Client::OpenCode].contains(&started.family.client()));
    chosen.or_else(|| {
        // A session started at the shell has no board choice.
        let saved = task.facets.get(vapor_providers::session_options::FACET)?;
        let model = saved["model"].as_str()?;
        let family = match runs {
            Client::OpenCode if !valid_model(model) => Family::Local,
            Client::OpenCode => family(model, runs).filter(|f| *f != Family::Local)?,
            _ => family(model, runs)?,
        };
        let effort = Effort::ALL
            .into_iter()
            .find(|e| saved["effort"] == e.name());
        Some(Started::new(family, effort))
    })
}

fn updated(task: &TaskRecord, closed: bool) -> Secs {
    if closed {
        task.updated_at_secs
    } else {
        crate::tasks::state_since(task)
    }
}

/// The first registration can name the login before the wrapper reports the model.
/// Keep the preview only while that login and client agree with the launch plan.
fn stand_in(task: &TaskRecord) -> Option<Started> {
    let value = task.facets.get(crate::tasks::STAND_IN)?;
    if task.uses_connection() || task.facets.contains_key(Launched::FACET) {
        return None;
    }
    let shown = serde_json::from_value::<Started>(value.clone()).ok()?;
    match task.state {
        TaskState::Launching if task.session_id.is_none() && task.account_id.is_none() => {
            Some(shown)
        }
        TaskState::Working if runs(task) == shown.family.client() => {
            let first = task.facets.get(vapor_proto::FIRST_LOGIN)?.as_str()?;
            (task.account_id.as_ref()?.0 == first).then_some(shown)
        }
        _ => None,
    }
}

fn turn_end(task: &TaskRecord) -> Option<TurnEnd> {
    [TurnEnd::Checking, TurnEnd::Input]
        .into_iter()
        .find(|end| task.headline == end.label())
}

/// [sessions.live] [missions.stop] The prompt is idle while Vapor checks
/// whether to continue. The result must wait for that choice too.
pub(crate) fn mission_activity(state: SessionState, end: Option<TurnEnd>) -> SessionState {
    match (state, end) {
        (SessionState::Done, Some(TurnEnd::Checking)) => SessionState::Working,
        _ => state,
    }
}

pub(crate) fn mission_activity_of(task: &TaskRecord) -> SessionState {
    mission_activity(state_of(task), turn_end(task))
}

fn session(task: &TaskRecord, panes: &Panes) -> Session {
    let started = stand_in(task).or_else(|| started(task));
    let client = client_for(task, started.as_ref());
    let launch = task
        .facets
        .get(Launched::FACET)
        .and_then(|v| serde_json::from_value::<Launched>(v.clone()).ok())
        .filter(|ran| ran.client == client);
    // A client can get less than what was chosen. Codex has Ultra among its levels, and Claude
    // Code's report has only its level. It gets Ultra whenever the session's choice has it.
    let ultra = match &launch {
        Some(_) if client == Client::Claude && Started::is_kept_up(task) => {
            Started::of(task).is_some_and(|choice| choice.ultra == Some(true))
        }
        Some(ran) if ran.changed || client == Client::Codex => ran.effort == Some(Effort::Ultra),
        _ => started.as_ref().is_some_and(|s| s.ultra == Some(true)),
    };
    let state = state_of(task);
    let (mission, role) = mission_of(task).unzip();
    Session {
        id: task.id.clone(),
        title: panes.title(task),
        client,
        family: match &launch {
            Some(ran) if client != Client::OpenCode => family(&ran.model, client),
            _ => started
                .as_ref()
                .map(|s| s.family)
                .or_else(|| family(task.model.as_deref().unwrap_or_default(), client)),
        },
        effort: match &launch {
            Some(ran) => ran.effort,
            None => started.as_ref().and_then(Started::choice_effort),
        },
        ultra,
        launch,
        cut_off: crate::tasks::cut_off(task),
        turn_end: turn_end(task).filter(|_| state == SessionState::Done),
        summary_at: None,
        uses_current_settings: state == SessionState::Closed && actions::missing_options(task),
        archive_revision: None,
        folder: task.cwd.clone(),
        state,
        place: match state {
            SessionState::Closed => Place::Nowhere,
            _ if super::finish::receipt(task).is_some() => Place::Nowhere,
            _ => panes.place(task),
        },
        started: task.created_at_secs,
        updated: super::finish::receipt(task).map_or_else(
            || updated(task, state == SessionState::Closed),
            |(at, _)| at,
        ),
        summary: said(task).into(),
        mission: mission.map(str::to_owned),
        role,
        login: task
            .account_id
            .as_ref()
            .filter(|_| !task.uses_connection())
            .map(|login| login.0.clone()),
        repository: task
            .facets
            .get(vapor_proto::LANDING_FACET)
            .and_then(|landing| landing["repo"].as_str())
            .filter(|repo| vapor_core::landing::valid_repo(repo))
            .and_then(|repo| repo.split_once('/'))
            .map(|(_, name)| name.to_owned()),
        branch: None,
    }
}

/// What the wrapper reports about a session, unless the mark before its title and its login say
/// so already. Then there is room for more of a long title.
fn said(task: &TaskRecord) -> &str {
    use vapor_proto::LiveActivity::*;
    if matches!(task.state, TaskState::Exited | TaskState::Failed) {
        if crate::tasks::is_closed(task) && runs(task) == Client::OpenCode {
            // The closed list already identifies the pane's state. Leave
            // the summary to the screen that can see the saved answer.
            return "";
        }
        if task.headline == "Cut off"
            || task
                .headline
                .starts_with("Interrupted: resume with `vapor sessions resume ")
        {
            // A lost Rex pane can have finished its work. The row's mark already
            // distinguishes interrupted turns and requests from idle sessions.
            return if actions::lost_pane(task).is_some() || crate::tasks::cut_off(task) {
                ""
            } else {
                "Cut off"
            };
        }
        if let Some(code) = crate::tasks::exit_code(task)
            && !crate::tasks::is_closed(task)
        {
            return vapor_proto::dispatch::exit_message(code);
        }
    }
    let marks = [
        Working,
        Thinking,
        ReadingFiles,
        EditingFiles,
        RunningCommands,
        Searching,
        CallingTools,
        Compacting,
    ];
    match vapor_proto::home::session_message(&task.headline) {
        "Ready" => "",
        said if said.starts_with("Running on ") => "",
        // The live row names the next login as soon as there is one.
        said if said == vapor_proto::SWITCHING_LOGIN || said.starts_with("Switching harness: ") => {
            vapor_proto::SWITCHING_LOGIN
        }
        said if marks.iter().any(|mark| mark.label() == said) => "",
        said => said,
    }
}

/// The family that a model's name mentions, such as `claude-opus-5-6`.
pub(super) fn family(model: &str, client: Client) -> Option<Family> {
    vapor_core::choice::family_for(client, model)
}

/// Use the same resets as the screen, without reading chapters or asking Rex for a layout.
pub(crate) fn reset_times(state: &DaemonState, tasks: &[TaskRecord]) -> impl Iterator<Item = Secs> {
    let mut waiting: Vec<_> = tasks
        .iter()
        .filter(|task| state_of(task) == WAITS)
        .map(|task| session(task, &Panes(None)))
        .collect();
    say_until(state, waiting.iter_mut());
    waiting
        .into_iter()
        .filter_map(|session| match session.state {
            SessionState::WaitingForUsage { until } => until,
            _ => None,
        })
}

fn say_until<'a>(state: &DaemonState, rows: impl Iterator<Item = &'a mut Session>) {
    let mut waiting = rows.filter(|session| session.state == WAITS).peekable();
    if waiting.peek().is_none() {
        return;
    }
    use vapor_proto::settings::Setting;
    let switch = crate::settings::is_on(state, Setting::SwitchLogins);
    let cross = switch && crate::settings::is_on(state, Setting::OtherClients);
    let (resets, separate) = super::models::resets(state);
    let is_separate = |login: &str| separate.iter().any(|id| id.0 == login);
    for session in waiting {
        let own = session.login.as_deref();
        let stays = !switch || own.is_some_and(is_separate);
        let allowed = |reset: &&super::models::Reset| {
            let to = reset.login.0.as_str();
            if own != Some(to) && (stays || is_separate(to)) {
                return false;
            }
            if reset.family.client() == session.client {
                session.family.is_none_or(|own| own == reset.family)
            } else {
                cross && session.client != Client::OpenCode
            }
        };
        // If a retry can come first, no meter can tell us when work will resume.
        let first = resets.iter().filter(allowed).min_by_key(|r| r.at);
        let until = first.filter(|r| r.known).map(|r| r.at);
        session.state = SessionState::WaitingForUsage { until };
    }
}

/// A no is stored too, so revision 0 means that nobody answered.
pub(crate) fn summary_choice(state: &DaemonState) -> Result<Option<bool>, String> {
    let (host, now) = (&state.host_id().0, DaemonState::now_secs());
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let setting = db.auto_summary_status(host, now)?;
    Ok((setting.revision() != 0).then_some(setting.enabled))
}

/// Sync `Fallback::Opencode` into `vapor.db` when automatic summaries are already enabled
/// with the default scope and model choice. Never turns summaries on while they are off.
pub(crate) async fn sync_local_summaries(state: &DaemonState, local_on: bool) -> Reply {
    use vapor_store::summaries::automatic::{Choice, Fallback, Settings};

    let writer = state.clone();
    let changed = crate::blocking::run(move || {
        let db = writer.vapor_store().ok()?;
        let (host, now) = (&writer.host_id().0, DaemonState::now_secs());
        let previous = db.auto_summary_status(host, now).ok()?;
        if !previous.enabled
            || !SummarySources::multiple(&previous.source)
            || previous.choice != Choice::default()
        {
            return Some(false);
        }
        let mut next = previous.fallbacks.clone();
        if local_on {
            if !next.contains(&Fallback::Opencode) {
                next.push(Fallback::Opencode);
                next.sort();
            }
        } else {
            next.retain(|&fallback| fallback != Fallback::Opencode);
        }
        if next == previous.fallbacks {
            return Some(false);
        }
        db.configure_summary_destinations(
            host,
            Settings {
                source: &previous.source,
                daily: previous.daily_microfuel / 1_000_000,
                turn: previous.per_turn_microfuel / 1_000_000,
                choice: Choice::default(),
                expected_revision: Some(previous.revision()),
            },
            Some(&next),
            now,
        )
        .ok()?;
        Some(true)
    });
    match changed.await {
        Ok(Some(true)) => {
            super::touch(state);
            Ok(HomeReply::Done)
        }
        Ok(Some(false)) => Ok(HomeReply::Done),
        _ => Err(No::new(
            Refusal::Failed,
            "Vapor couldn't save that. Try again.",
        )),
    }
}

/// Stores the person's yes or no.
#[cfg(test)]
pub(crate) async fn set_summaries(state: &DaemonState, on: bool) -> Reply {
    save_summaries(state, on.then_some(SummaryReaders::Claude)).await
}

#[cfg(test)]
pub(crate) async fn save_summaries(state: &DaemonState, readers: Option<SummaryReaders>) -> Reply {
    save_summaries_with_local(state, readers, None).await
}

pub(crate) async fn save_summaries_with_local(
    state: &DaemonState,
    readers: Option<SummaryReaders>,
    local_override: Option<bool>,
) -> Reply {
    use vapor_proto::settings::Setting;
    use vapor_store::summaries::automatic::{Choice, Fallback, Settings};

    let writer = state.clone();
    let stored = crate::blocking::run(move || {
        let db = writer.vapor_store().ok()?;
        let (host, now) = (&writer.host_id().0, DaemonState::now_secs());
        let on = readers.is_some();
        let backups = matches!(
            readers,
            Some(SummaryReaders::ClaudeCodexAntigravity | SummaryReaders::IncludingGrokSessions)
        );
        if !backups && summary_choice(&writer).ok()? == Some(on) {
            return Some(());
        }
        let (source, daily, turn) = match readers {
            Some(SummaryReaders::IncludingGrokSessions) => {
                (SummarySources::INCLUDING_GROK, u64::from(SUMMARY_FUEL), 2)
            }
            Some(_) => ("all", u64::from(SUMMARY_FUEL), 2),
            None => ("off", 0, 0),
        };
        let saved_local = on && crate::settings::is_on(&writer, Setting::LocalSummaries);
        let local_on = on && local_override.unwrap_or(saved_local);
        let stored = if backups {
            let previous = db.auto_summary_status(host, now).ok()?;
            // [settings.on] A separate answer can add Grok sessions after
            // the person has approved the three readers. Keep custom plans.
            let with_local = saved_local || local_on;
            let standard = previous.fallbacks.is_empty()
                || (with_local && previous.fallbacks == [Fallback::Opencode])
                || (readers == Some(SummaryReaders::IncludingGrokSessions)
                    && (previous.fallbacks == Fallback::SESSION_WRITERS
                        || (with_local
                            && previous.fallbacks == Fallback::SESSION_WRITERS_WITH_LOCAL)));
            if previous.enabled
                && (previous.choice != Choice::default()
                    || previous.daily_microfuel != daily * 1_000_000
                    || previous.per_turn_microfuel != turn * 1_000_000
                    || !standard)
            {
                return Some(());
            }
            let destinations: &[Fallback] = if local_on {
                &Fallback::SESSION_WRITERS_WITH_LOCAL
            } else {
                &Fallback::SESSION_WRITERS
            };
            db.configure_summary_destinations(
                host,
                Settings {
                    source,
                    daily,
                    turn,
                    choice: Choice::default(),
                    expected_revision: Some(previous.revision()),
                },
                Some(destinations),
                now,
            )
        } else if local_on {
            let previous = db.auto_summary_status(host, now).ok()?;
            if previous.enabled {
                return Some(());
            }
            db.configure_summary_destinations(
                host,
                Settings {
                    source,
                    daily,
                    turn,
                    choice: Choice::default(),
                    expected_revision: Some(previous.revision()),
                },
                Some(&[Fallback::Opencode]),
                now,
            )
        } else {
            db.set_auto_summary(host, source, daily, turn, now)
        };
        stored.ok().map(drop)
    });
    if let Ok(Some(())) = stored.await {
        super::touch(state);
        return Ok(HomeReply::Done);
    }
    Err(No::new(
        Refusal::Failed,
        "Vapor couldn't save that. Try again.",
    ))
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
pub(crate) mod tests;

// [sessions.live] A session's last facet can belong to a completed watch.
// Read current recipients together, after releasing the task lock. A question,
// a review of the turn, or a running client takes priority.
fn mark_landings(state: &DaemonState, sessions: &mut [Session]) {
    let idle = |row: &Session| {
        row.state == SessionState::Done && !row.finished() && row.turn_end.is_none() && !row.cut_off
    };
    if !sessions.iter().any(idle) {
        return;
    }
    let Some(store) = state.vapor_store_if_open() else {
        return;
    };
    let Ok(watches) = store.session_landings(&state.host_id().0) else {
        return;
    };
    let mut current: HashMap<String, Vec<String>> = HashMap::new();
    for watch in watches {
        let Some(line) = super::live::landing_line(&watch) else {
            continue;
        };
        current.entry(watch.session).or_default().push(line);
    }
    for row in sessions.iter_mut().filter(|row| idle(row)) {
        if let Some(lines) = current.get(&row.id) {
            row.turn_end = Some(TurnEnd::Landing);
            row.archive_revision = None;
            row.summary = lines.join(" · ");
            row.summary_at = None;
        }
    }
}

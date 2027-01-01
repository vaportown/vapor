// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One open connection to Rex. It always holds the current layout, and it brings a pane
//! forward without starting a program.
//!
//! The script `rex_link.lua` runs under `rex do` for as long as the daemon does. It prints the
//! layout after each change, and carries out the commands that it reads from a named pipe. One
//! thread starts the script, reads what it prints, and starts it again after it ends.

use crate::home::No;
use crate::state::DaemonState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};
use tokio::time;
use vapor_os::private_file;
use vapor_proto::home::{Group, Refusal, Rex};
use vapor_providers::antigravity::parse_rfc3339_to_unix_secs;
use vapor_store::locks::{Mutex, MutexGuard};

mod screen;
mod shell;
mod typed;
pub(crate) use screen::{show, show_need};
pub(crate) use shell::clear as clear_shell;
pub(crate) use typed::run;
pub(crate) use vapor_proto::home::OurGroup;

/// The API revision of the oldest Rex with the required methods.
const OLDEST: u32 = 26;

/// How long a jump may take before Vapor says that Rex didn't answer.
const JUMP: Duration = Duration::from_secs(6);
/// Rex starts a login shell for a new pane, which can be slow.
const OPEN: Duration = Duration::from_secs(20);
/// How long a request waits for a connection that is on its way.
const SOON: Duration = Duration::from_secs(3);

/// How long to show a personal error or wait for a new block's first layout.
pub(crate) const KEEP_ERROR_SECS: u64 = 5 * 60;

/// A pane that Rex reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pane {
    pub(crate) block: String,
    /// The Rex session it belongs to, which is a [`Group::id`].
    pub(crate) group: String,
    pub(crate) tab: String,
    /// Sorts the panes of a group: by tab, then top to bottom and left to right.
    pub(crate) order: u32,
    /// The label that a person gave the pane or its tab. Absent when Vapor or Rex wrote it.
    pub(crate) named: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    /// In the order of Rex's sidebar.
    pub(crate) groups: Vec<Group>,
    pub(crate) panes: Vec<Pane>,
}

impl Layout {
    pub(crate) fn pane(&self, block: &str) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.block == block)
    }

    fn name(&self, group: &str) -> &str {
        let mut groups = self.groups.iter();
        groups
            .find(|known| known.id == group)
            .map_or("", |known| known.name.as_str())
    }
}

/// What to run in a new pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewPane {
    /// The same key never opens two panes.
    pub(crate) key: String,
    pub(crate) group: OurGroup,
    pub(crate) title: String,
    pub(crate) folder: String,
    pub(crate) command: Vec<String>,
    /// The new pane takes the place of this one, if the program there has ended.
    pub(crate) instead: Option<String>,
    pub(crate) closes: Closes,
}

/// When Rex closes a pane by itself, once its program has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Closes {
    /// Vapor keeps errors readable and collects the pane after the session ends.
    Never,
    /// Nobody needs the pane of a finished sign-in. Why one failed stays readable.
    AfterSuccess,
    /// Vapor's screen leaves nothing to read when it quits.
    Always,
}

/// What came of a new pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Opened {
    Pane {
        group: String,
        block: String,
    },
    /// Rex got the request, and nobody knows what it did. The pane may still appear.
    Unsure,
}

pub(crate) fn status(state: &DaemonState) -> Rex {
    *state.rex_link().rex.borrow()
}

/// When the Rex that Vapor is connected to started, in seconds since 1970.
pub(crate) fn started(state: &DaemonState) -> Option<u64> {
    let connected = status(state) == Rex::Connected;
    state.rex_link().now().started.filter(|_| connected)
}

/// The layout that Rex reported last, or none before the first report.
pub(crate) fn layout(state: &DaemonState) -> Option<Arc<Layout>> {
    state.rex_link().now().layout.clone()
}

/// The labels in Rex, by the block of their pane.
pub(crate) fn shown(state: &DaemonState) -> Arc<HashMap<String, Shown>> {
    Arc::clone(&state.rex_link().now().shown)
}

/// Refuses in words when Rex can't take a request.
pub(crate) async fn ready(state: &DaemonState) -> Result<(), No> {
    let link = state.rex_link();
    let mut rex = link.rex.subscribe();
    if *rex.borrow() != Rex::Connected
        && let Some(hurry) = &link.now().hurry
    {
        // It may be full, and then the thread is awake.
        let _ = hurry.try_send(());
    }
    let settled = rex.wait_for(|rex| *rex != Rex::Connecting);
    let rex = match time::timeout(SOON, settled).await {
        Ok(Ok(rex)) => *rex,
        _ => {
            link.now().check();
            Rex::Connecting
        }
    };
    let say = match rex {
        Rex::Connected => return Ok(()),
        Rex::Connecting => return Err(silent()),
        Rex::NotRunning => "Rex isn't running. Open Rex, then try again.",
        Rex::NotInstalled => {
            "Rex isn't installed. Get it from superlogical.com/rex, then try again."
        }
        Rex::TooOld => "This Rex is too old for Vapor. Update Rex, then try again.",
    };
    Err(No::new(Refusal::Rex, say))
}

/// Brings a session's pane forward. `from` is the block that shows Vapor's screen.
pub(crate) async fn focus(state: &DaemonState, block: &str, from: Option<&str>) -> Result<(), No> {
    let elsewhere = bring(state, block, from, true, "The session").await?;
    elsewhere.map_or(Ok(()), Err)
}

/// Brings the pane of a sign-in forward, in the app that shows Vapor's screen.
pub(crate) async fn focus_sign_in(state: &DaemonState, block: &str) -> Result<(), No> {
    if layout(state).is_none_or(|seen| seen.pane(block).is_none()) {
        return Err(uncertain_sign_in());
    }
    let from = state.rex_link().now().screen.clone();
    let elsewhere = bring(state, block, from.as_deref(), true, "The sign-in").await?;
    elsewhere.map_or(Ok(()), Err)
}

/// Makes a pane the active one of its group. With `follow`, the app that shows the block `from`
/// goes there too, and the words say why it didn't. `who` is in the pane.
async fn bring(
    state: &DaemonState,
    block: &str,
    from: Option<&str>,
    follow: bool,
    who: &str,
) -> Result<Option<No>, No> {
    ready(state).await?;
    let link = state.rex_link();
    let gone = || No::new(Refusal::Gone, format!("{who}'s pane is closed."));
    let layout = layout(state).unwrap_or_default();
    let pane = layout.pane(block).ok_or_else(gone)?;
    // Within a group, Rex's app follows by itself.
    let here = from
        .and_then(|from| layout.pane(from))
        .is_some_and(|from| from.group == pane.group);
    let show = follow && !here;
    let ask = json!({"group": pane.group, "block": block, "show": show, "from": from});
    let done = match link.ask(JUMP, "focus", ask).await {
        Ok(done) => done,
        Err(Miss::No(why)) if missing(&why) => return Err(gone()),
        Err(Miss::No(why)) => {
            eprintln!("vapord: Rex didn't focus a pane: {why}");
            return Err(No::new(
                Refusal::Rex,
                "Rex couldn't bring that pane forward.",
            ));
        }
        Err(Miss::Unsent | Miss::Lost) => return Err(silent()),
    };
    let shown = done["shown"] == true;
    if shown || !show {
        return Ok(None);
    }
    let place = format!("{who} is in the group \"{}\".", layout.name(&pane.group));
    let why = done["why"].as_str().unwrap_or_default();
    if why.contains("code=refused") {
        let say = format!(
            "{place} To let Vapor switch groups, turn on Remote Control in Rex under \
             Settings > General."
        );
        return Ok(Some(No::new(Refusal::RemoteControl, say)));
    }
    if !why.is_empty() {
        eprintln!("vapord: Rex didn't switch groups: {why}");
    }
    let say = if from.is_none() && why.is_empty() {
        // No app is open. The next one goes there.
        place
    } else {
        format!("Rex didn't switch groups. {place}")
    };
    Ok(Some(No::new(Refusal::Rex, say)))
}

/// Opens a pane in the background, in a tab of its own. An error means that nothing opened and
/// nothing will. Hold [`DaemonState::session_turn`] around it.
pub(crate) async fn open(state: &DaemonState, pane: NewPane) -> Result<Opened, No> {
    open_if(state, pane, |send| send()).await
}

/// Check the pane on the Rex that ran the command, including after a daemon restart.
/// The caller holds the same turn as the code that opens a new pane.
pub(crate) async fn waiting_sign_in(
    state: &DaemonState,
    login: &str,
) -> Result<Option<String>, No> {
    let earlier = state.rex_link().now().marks.sign_ins.get(login).cloned();
    let Some((rex, block)) = earlier else {
        return Ok(None);
    };
    if matches!(status(state), Rex::NotRunning | Rex::NotInstalled) {
        return Ok(None);
    }
    ready(state).await?;
    if rex == started(state) && shell::runs_vapor(state, &block).await? {
        return Ok(Some(block));
    }
    Ok(None)
}

/// Opens the sign-in of `login`, or finds the pane in which an earlier one still waits. One that
/// failed makes room for it.
///
/// The caller holds the opening turn and has checked that Rex is ready.
/// A sign-in has no session wrapper to report its pane. Rex returns the original
/// answer when we promptly repeat the same opening key on the same server.
pub(crate) async fn open_sign_in(
    state: &DaemonState,
    login: String,
    mut pane: NewPane,
) -> Result<String, No> {
    let link = state.rex_link();
    let server = started(state);
    // A sign-in ends with its Rex. What runs in that pane later is the person's.
    if let Some(block) = waiting_sign_in(state, &login).await? {
        return Ok(block);
    }
    pane.instead = link
        .now()
        .marks
        .sign_ins
        .get(&login)
        .map(|(_, block)| block.clone());
    let block = match open(state, pane.clone()).await? {
        Opened::Pane { block, .. } => Some(block),
        Opened::Unsure => {
            let retry = async {
                let mut rex = link.rex.subscribe();
                // A lost reply can wake us before the old connection reports its end.
                rex.wait_for(|status| *status == Rex::Connected && link.now().commands.is_some())
                    .await
                    .ok()?;
                if started(state)? != server? {
                    return None;
                }
                match open(state, pane).await.ok()? {
                    Opened::Pane { block, .. } => Some(block),
                    Opened::Unsure => None,
                }
            };
            time::timeout(JUMP, retry).await.ok().flatten()
        }
    };
    let block = block.ok_or_else(uncertain_sign_in)?;
    let file = marks_file(&state.effective_home_dir());
    link.mark(&file, |marks| {
        marks.sign_ins.insert(login, (server, block.clone()));
    });
    // Keep the opening turn until other sign-in paths can see this pane.
    appears(state, &block).await;
    Ok(block)
}

fn uncertain_sign_in() -> No {
    No::new(
        Refusal::Rex,
        "Vapor couldn't tell whether Rex opened the sign-in. Check Rex before trying again.",
    )
}

impl NewPane {
    // Share request construction between unconditional opens and mission
    // workers, whose permission to send is checked at the last moment.
    async fn request(
        &self,
        state: &DaemonState,
        group: &str,
        before: &Layout,
        waiting: Option<&[u32]>,
    ) -> Value {
        let instead = self.instead.as_ref().and_then(|old| before.pane(old));
        // Keep the name the person gave the old pane.
        let title = instead
            .and_then(|old| old.named.as_deref())
            .unwrap_or(&self.title);
        let mut ask = json!({
            "group": group, "kind": self.group.name(), "key": self.key,
            "title": label(title), "folder": self.folder,
            "command": self.command, "closes": self.closes,
        });
        if let Some(old) = instead {
            ask["instead"] = json!({"group": old.group, "block": old.block});
        }
        if self.group == OurGroup::Screen {
            let pids = crate::home::screen_pids(state, waiting.unwrap_or_default(), SOON).await;
            ask["screens"] = pids.into();
            ask["recheck"] = waiting.is_some().into();
        }
        ask
    }
}

/// Like [`open`], but `wanted` gets the function that sends the request, and calls it only when
/// the pane is still wanted at that moment.
pub(crate) async fn open_if(
    state: &DaemonState,
    pane: NewPane,
    wanted: impl Fn(&mut dyn FnMut()),
) -> Result<Opened, No> {
    ready(state).await?;
    let link = state.rex_link();
    let file = marks_file(&state.effective_home_dir());
    let before = layout(state).unwrap_or_default();
    let mut waiting: Option<Vec<u32>> = None;
    // The person may have closed the group a moment ago. Then Vapor makes another.
    for _ in 0..3 {
        let group = link.our_group(&file, pane.group).await.map_err(unopened)?;
        let mut ask = pane
            .request(state, &group, &before, waiting.as_deref())
            .await;
        let mut sent = None;
        wanted(&mut || sent = Some(link.send(OPEN, "open", ask.take())));
        let done = match sent {
            Some(Ok(due)) => link.answer(due).await,
            Some(Err(miss)) => Err(miss),
            // An earlier request with this key may have opened it.
            None => return Ok(Opened::Unsure),
        };
        match done {
            Ok(done) => {
                // A screen that survived an upgrade may be reconnecting.
                // Check the pane again with fresh feeds and the same opening key.
                if pane.group == OurGroup::Screen
                    && waiting.is_none()
                    && let Some(pids) = done["waiting"].as_array()
                {
                    let pids = pids.iter().map(|pid| u32::try_from(pid.as_u64()?).ok());
                    waiting = Some(pids.collect::<Option<_>>().ok_or_else(silent)?);
                    continue;
                }
                let text = |key: &str| done[key].as_str().map(str::to_owned);
                let opened = text("group").zip(text("block"));
                return Ok(
                    opened.map_or(Opened::Unsure, |(group, block)| Opened::Pane {
                        group,
                        block,
                    }),
                );
            }
            Err(Miss::No(why)) if missing(&why) => {
                link.mark(&file, |marks| *marks.of(pane.group) = Made::default());
            }
            Err(Miss::No(why)) if full(&why) => {
                let layout = layout(state).unwrap_or_default();
                let name = match layout.name(&group) {
                    "" => pane.group.name(),
                    name => name,
                };
                let say = format!(
                    "The group {name} has as many tabs as Rex takes. Close some, then try again."
                );
                return Err(No::new(Refusal::Rex, say));
            }
            Err(Miss::Lost) => return Ok(Opened::Unsure),
            Err(miss) => return Err(unopened(miss)),
        }
    }
    Err(unopened(Miss::No("each new group was gone again".into())))
}

/// Waits until Rex reports a pane that it just opened.
pub(crate) async fn appears(state: &DaemonState, block: &str) {
    let link = state.rex_link();
    let mut rex = link.rex.subscribe();
    let there = || layout(state).is_some_and(|layout| layout.pane(block).is_some());
    let _ = tokio::time::timeout(SOON, rex.wait_for(|_| there())).await;
}

/// What came of closing a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closing {
    Closed,
    /// It stays. After a restart Rex has a shell in it, and the person may use that.
    Shell,
    /// Rex doesn't show such a pane.
    Unknown,
}

/// Closes a pane that Vapor opened, and Vapor's own group with its last pane.
pub(crate) async fn close(state: &DaemonState, block: &str) -> Result<Closing, No> {
    ready(state).await?;
    let layout = layout(state).unwrap_or_default();
    let Some(pane) = layout.pane(block) else {
        return Ok(Closing::Unknown);
    };
    // A group that the person renamed is theirs.
    let name = layout.name(&pane.group);
    let tidy = state
        .rex_link()
        .now()
        .marks
        .kind(&pane.group)
        .is_some_and(|kind| name == kind.label());
    let ask = json!({"group": pane.group, "block": block, "tidy": tidy});
    match state.rex_link().ask(JUMP, "close", ask).await {
        Ok(done) if done["stays"] == true => Ok(Closing::Shell),
        Ok(_) => Ok(Closing::Closed),
        // The person was faster.
        Err(Miss::No(why)) if missing(&why) => Ok(Closing::Closed),
        Err(Miss::No(why)) => {
            eprintln!("vapord: Rex didn't close a pane: {why}");
            Err(No::new(Refusal::Rex, "Rex couldn't close that pane."))
        }
        Err(Miss::Unsent | Miss::Lost) => Err(silent()),
    }
}

/// Only the program's exit, confirmed in Rex at the point of close, can free
/// this block. Leave the group in place for the next start.
pub(crate) async fn close_ended(state: &DaemonState, pane: &Pane) {
    let ask = json!({"group": pane.group, "block": pane.block, "ended_only": true});
    // An unanswered close is retried only if Rex reports the block again.
    let _ = state.rex_link().ask(JUMP, "close", ask).await;
}

/// [sessions.open] A completed session can give up only its original pane.
/// The clock and the request must reach the same connection and layout.
/// Silence, an unconfirmed close, or a busy pipe leaves the decision open.
pub(crate) async fn finish(
    state: &DaemonState,
    block: &str,
    pid: u32,
    current: impl Fn() -> bool,
) -> bool {
    const FRESH: Duration = Duration::from_millis(250);
    let link = state.rex_link();
    let Some(snapshot) = layout(state) else {
        return false;
    };
    let mut matching = snapshot.panes.iter().filter(|pane| pane.block == block);
    let Some(pane) = matching.next() else {
        return false;
    };
    if matching.next().is_some()
        || pid == 0
        || block.is_empty()
        || pane.group.is_empty()
        || pane.tab.is_empty()
    {
        return false;
    }
    let send = |limit, ask| {
        if !current() || status(state) != Rex::Connected {
            return None;
        }
        let mut now = link.now();
        let (group, _) = now.marks.session_panes.get(block)?;
        if group != &pane.group || !Arc::ptr_eq(now.layout.as_ref()?, &snapshot) {
            return None;
        }
        Link::send_to(&mut now, limit, "finish", ask).ok()
    };
    let start = time::Instant::now();
    let Some(clock) = send(FRESH, json!({"clock": true})) else {
        return false;
    };
    let Ok(stamp) = link.answer(clock).await else {
        return false;
    };
    let Some(at) = stamp["at"].as_f64() else {
        return false;
    };
    if at < 0.0 || start.elapsed() > FRESH {
        return false;
    }
    let ask = json!({"at":at, "group":pane.group, "tab":pane.tab, "block":block, "pid":pid});
    let Some(due) = send(Duration::from_secs(1), ask) else {
        return false;
    };
    matches!(link.answer(due).await, Ok(done) if done["closed"] == true)
}

/// [missions.recover] Keep the original group even when Rex answers a
/// repeated request after the person has moved the pane.
pub(crate) fn remember_session_pane(state: &DaemonState, group: &str, block: &str) {
    let link = state.rex_link();
    if block.is_empty() || group.is_empty() || link.now().marks.session_panes.contains_key(block) {
        return;
    }
    link.mark(&marks_file(&state.effective_home_dir()), |marks| {
        marks
            .session_panes
            .entry(block.to_owned())
            .or_insert_with(|| (group.to_owned(), DaemonState::now_secs()));
    });
}

/// Take a single connected snapshot. An opening can precede its first layout.
/// Forget old receipts for absent blocks, including ones closed while offline.
pub(crate) fn session_panes(
    state: &DaemonState,
    at: u64,
) -> Option<(Arc<Layout>, HashMap<String, String>)> {
    let link = state.rex_link();
    if status(state) != Rex::Connected {
        return None;
    }
    let mut now = link.now();
    if now.commands.is_none() || now.waiting.contains_key(&0) {
        return None;
    }
    let layout = now.layout.clone()?;
    let visible: std::collections::HashSet<_> = layout.panes.iter().map(|p| &p.block).collect();
    let Marks {
        missions,
        session_panes: panes,
        ..
    } = &mut now.marks;
    let before = panes.len();
    let mut owned = HashMap::new();
    panes.retain(|block, (group, opened)| {
        let recent = at.saturating_sub(*opened) < KEEP_ERROR_SECS;
        if !visible.contains(block) {
            return recent;
        }
        // A rejected or superseded opening can have no task left. In the
        // Missions group its manager handles errors from the first sweep.
        if !recent || missions.id.as_ref() == Some(group) {
            owned.insert(block.clone(), group.clone());
        }
        true
    });
    if panes.len() != before
        && let Err(error) = now.marks.write(&marks_file(&state.effective_home_dir()))
    {
        eprintln!("vapord: could not save Rex pane IDs: {error}");
    }
    Some((layout, owned))
}

/// Writes a label. Rex leaves it alone while a program other than `pid` is in front.
pub(crate) async fn write_label(state: &DaemonState, block: &str, pid: u32, change: &Relabel) {
    let layout = layout(state).unwrap_or_default();
    let Some(pane) = layout.pane(block) else {
        return;
    };
    let mut ask = json!({
        "group": pane.group, "block": block, "pid": pid, "label": change.label,
    });
    if let Some(tab) = &change.tab {
        ask["tab"] = tab.as_str().into();
    }
    if let Err(Miss::No(why)) = state.rex_link().ask(JUMP, "label", ask).await
        && !missing(&why)
    {
        eprintln!("vapord: Rex didn't label a pane: {why}");
    }
}

fn unopened(miss: Miss) -> No {
    let Miss::No(why) = miss else {
        return silent();
    };
    eprintln!("vapord: Rex didn't open a pane: {why}");
    No::new(Refusal::Rex, "Rex couldn't open a pane for this session.")
}

fn silent() -> No {
    No::new(Refusal::Rex, "Rex didn't answer. Try again.")
}

/// Whether Rex said that the pane, or the group around it, is gone.
fn missing(why: &str) -> bool {
    why.contains("code=not_found") || why.contains("code=session_not_found")
}

/// Only a conflict from `session.new_window` means the group has run out of tabs.
fn full(why: &str) -> bool {
    why.split_ascii_whitespace()
        .any(|word| word == "code=conflict")
}

/// Whether nobody chose this label for its pane or tab. Rex gives most of these. Vapor's screen
/// calls its own pane `Vapor`, and Vapor marks what it brings back after a crash of Rex.
fn is_default(label: &str) -> bool {
    let id = label.strip_prefix("Window ");
    let id = id.or_else(|| label.strip_prefix("Block "));
    let numbered = id.is_some_and(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    numbered
        || label.starts_with("Recovered · ")
        || matches!(label, "" | "shell" | "main" | "Vapor")
}

/// Rex refuses control characters, and labels of more than 128.
pub(crate) fn label(title: &str) -> String {
    let words: Vec<_> = title
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    words.join(" ").chars().take(128).collect()
}

/// What Rex calls a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    label: String,
    /// The ID and the label of its tab, when the pane has the tab for itself.
    tab: Option<(String, String)>,
}

/// Rex can keep showing a previous title across a restart or a lost reply. Recognize
/// it without keeping a second copy of words the person can ask Vapor to forget.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LabelId {
    sha256: String,
}

impl LabelId {
    pub(crate) fn of(label: &str) -> Self {
        Self {
            sha256: format!("{:x}", Sha256::digest(label.as_bytes())),
        }
    }

    pub(crate) fn read(value: &Value) -> Option<Self> {
        // Older versions stored the label itself.
        value
            .as_str()
            .map(Self::of)
            .or_else(|| Self::deserialize(value).ok())
    }
}

/// What to write so that a pane shows a title.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Relabel {
    label: String,
    /// The tab that Vapor opened for the pane. It shows the title too.
    tab: Option<String>,
    /// Vapor's own labels that Rex shows before or after the change.
    pub(crate) known: Vec<LabelId>,
}

impl Shown {
    fn labels(&self) -> impl Iterator<Item = &String> {
        let tab = self.tab.as_ref().map(|(_, label)| label);
        [Some(&self.label), tab].into_iter().flatten()
    }

    /// The label that a person chose. Vapor gave those in `given`.
    fn named(&self, given: &[LabelId]) -> Option<&String> {
        let mut labels = self.labels();
        labels.find(|label| !is_default(label) && !given.contains(&LabelId::of(label)))
    }

    /// Nothing when the pane shows `label` already, or when the person named it or its tab.
    pub(crate) fn relabel(&self, label: String, given: &[LabelId]) -> Option<Relabel> {
        if self.named(given).is_some() {
            return None;
        }
        // A tab that the person opened keeps the label that Rex gave it.
        let old =
            |(_, shown): &&(String, String)| *shown != label && given.contains(&LabelId::of(shown));
        let tab = self.tab.as_ref().filter(old).map(|(id, _)| id.clone());
        if self.label == label && tab.is_none() {
            return None;
        }
        let mut known = vec![LabelId::of(&label)];
        for shown in self.labels().map(|s| LabelId::of(s)) {
            if given.contains(&shown) && !known.contains(&shown) {
                known.push(shown);
            }
        }
        Some(Relabel { label, tab, known })
    }
}

/// Why a command didn't work.
#[derive(Debug, PartialEq, Eq)]
enum Miss {
    /// Rex said no, in its own words.
    No(String),
    /// Rex never got it.
    Unsent,
    /// Rex got it. Nobody knows what it did.
    Lost,
}

pub(crate) struct Link {
    rex: watch::Sender<Rex>,
    now: Mutex<Now>,
    /// Only starting and stopping the helper wait for a process launch.
    starting: Mutex<()>,
    /// Held while Vapor looks for its screen or opens it.
    screen_turn: tokio::sync::Mutex<()>,
}

/// A command that the script has, and the time by which it answers.
struct Due {
    until: time::Instant,
    answer: oneshot::Receiver<Result<Value, String>>,
}

struct Waiting {
    until: time::Instant,
    optional: bool,
    tell: oneshot::Sender<Result<Value, String>>,
}

#[derive(Default)]
struct Now {
    layout: Option<Arc<Layout>>,
    shown: Arc<HashMap<String, Shown>>,
    /// The script's commands go in here. Dropping it ends the script.
    commands: Option<File>,
    /// The program that runs the script.
    program: Option<Arc<Mutex<Child>>>,
    asked: u64,
    /// Zero stands for the first report.
    waiting: HashMap<u64, Waiting>,
    marks: Marks,
    /// When this Rex started, in seconds since 1970.
    started: Option<u64>,
    /// The pane in which Vapor's screen runs.
    screen: Option<String>,
    /// What the file for Rex's key says. Absent before the first report.
    noted: Option<String>,
    /// Ends the thread's wait for the next try. Dropping it ends the thread.
    hurry: Option<SyncSender<()>>,
}

impl Default for Link {
    fn default() -> Self {
        Self {
            rex: watch::Sender::new(Rex::Connecting),
            now: Mutex::default(),
            starting: Mutex::default(),
            screen_turn: tokio::sync::Mutex::default(),
        }
    }
}

impl Now {
    /// Ends a script that has kept somebody waiting for too long.
    fn check(&mut self) {
        let now = time::Instant::now();
        // A slow automatic switch or cleanup never interrupts the shared connection.
        self.waiting
            .retain(|_, w| !w.optional || (w.until > now && !w.tell.is_closed()));
        if self.waiting.values().any(|w| w.until <= now) {
            self.give_up();
        }
    }

    /// Ends the script. The thread starts another, and nobody knows what came of the commands
    /// whose answer is due.
    fn give_up(&mut self) {
        if self.commands.take().is_none() {
            return;
        }
        eprintln!("vapord: Rex doesn't answer. Vapor connects again.");
        // The thread holds it only to end it.
        if let Some(mut program) = self.program.as_ref().and_then(|p| p.try_lock().ok()) {
            let _ = program.kill();
        }
    }
}

fn locked<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Link {
    fn now(&self) -> MutexGuard<'_, Now> {
        locked(&self.now)
    }

    /// Stop only the daemon's `rex do` child. A replacement daemon must be
    /// able to open its pipe even if this child never read the script.
    pub(crate) fn close(&self) {
        let program = {
            let _start = locked(&self.starting);
            let mut now = self.now();
            now.hurry = None;
            now.commands = None;
            now.waiting.clear();
            now.program.take()
        };
        if let Some(program) = program {
            stop(&program);
        }
    }

    async fn ask(&self, limit: Duration, run: &str, ask: Value) -> Result<Value, Miss> {
        let due = self.send(limit, run, ask)?;
        self.answer(due).await
    }

    /// Gives the script a command. It never waits, because others wait for the lock.
    fn send(&self, limit: Duration, run: &str, ask: Value) -> Result<Due, Miss> {
        Self::send_to(&mut self.now(), limit, run, ask)
    }

    fn send_to(now: &mut Now, limit: Duration, run: &str, mut ask: Value) -> Result<Due, Miss> {
        // Whoever asked last may have stopped waiting.
        now.check();
        let optional =
            matches!(run, "review" | "finish") || (run == "close" && ask["ended_only"] == true);
        if optional && !now.waiting.is_empty() {
            return Err(Miss::Unsent);
        }
        let commands = now.commands.as_mut().ok_or(Miss::Unsent)?;
        now.asked += 1;
        ask["id"] = now.asked.into();
        ask["run"] = run.into();
        let line = format!("{ask}\n");
        match commands.write(line.as_bytes()) {
            Ok(written) if written == line.len() => {}
            // The pipe is full, which on a Mac takes 8 KiB.
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(Miss::Unsent),
            // The script can't tell where the next command begins.
            _ => {
                now.give_up();
                return Err(Miss::Unsent);
            }
        }
        let until = time::Instant::now() + limit;
        let (tell, answer) = oneshot::channel();
        now.waiting.insert(
            now.asked,
            Waiting {
                until,
                optional,
                tell,
            },
        );
        Ok(Due { until, answer })
    }

    async fn answer(&self, due: Due) -> Result<Value, Miss> {
        match time::timeout_at(due.until, due.answer).await {
            Ok(Ok(answer)) => answer.map_err(Miss::No),
            // The connection ended.
            Ok(Err(_)) => Err(Miss::Lost),
            Err(_) => {
                self.now().check();
                Err(Miss::Lost)
            }
        }
    }

    /// The group that Vapor opens in. It makes one when it has none.
    async fn our_group(&self, file: &Path, kind: OurGroup) -> Result<String, Miss> {
        let (mut made, layout) = {
            let mut now = self.now();
            let made = now.marks.of(kind).clone();
            (made, now.layout.clone().unwrap_or_default())
        };
        if let Some(id) = made.id {
            return Ok(id);
        }
        // A retry keeps the label that went with that key, even across an upgrade.
        let fresh = made.asked.is_none();
        if fresh {
            made.label = Some(kind.label());
        }
        let asked = made.asked.get_or_insert_with(|| Asked {
            key: random(),
            before: layout.groups.iter().map(|g| g.id.clone()).collect(),
        });
        // Rex may have made it without Vapor hearing so, and it forgets a key within minutes.
        let expected = made.label.as_deref().unwrap_or_else(|| kind.name());
        let mut matches = layout
            .groups
            .iter()
            .filter(|g| g.name == expected && !asked.before.contains(&g.id));
        let id = if let (Some(group), None) = (matches.next(), matches.next()) {
            group.id.clone()
        } else {
            let ask = json!({"name": kind.name(), "key": asked.key, "label": expected});
            if fresh {
                self.mark(file, |marks| *marks.of(kind) = made.clone());
            }
            let done = self.ask(OPEN, "group", ask).await;
            if matches!(done, Err(Miss::No(_))) || (fresh && done == Err(Miss::Unsent)) {
                self.mark(file, |marks| *marks.of(kind) = Made::default());
            }
            done?["group"].as_str().ok_or(Miss::Lost)?.to_owned()
        };
        made.id = Some(id.clone());
        made.asked = None;
        self.mark(file, |marks| *marks.of(kind) = made);
        Ok(id)
    }

    fn mark(&self, file: &Path, change: impl FnOnce(&mut Marks)) {
        let mut now = self.now();
        change(&mut now.marks);
        if let Err(error) = now.marks.write(file) {
            eprintln!("vapord: could not remember Vapor's groups in Rex: {error}");
        }
    }
}

pub(crate) fn random() -> String {
    let mut bytes = [0; 16];
    // Without randomness, the time still sets this key apart from every other.
    if vapor_os::secrets::fill_random(&mut bytes).is_err() {
        bytes[..8].copy_from_slice(&DaemonState::now_secs().to_le_bytes());
    }
    format!("{:032x}", u128::from_le_bytes(bytes))
}

/// Rex keeps nothing of ours with a group, and the person may rename it or have one with the
/// same name. So Vapor writes down the IDs of the groups it made, and of a few panes.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Marks {
    screen: Made,
    sessions: Made,
    missions: Made,
    /// The pane of Vapor's screen.
    pane: Made,
    /// The pane of the last sign-in for each login, after the start of the Rex that has it.
    sign_ins: HashMap<String, (Option<u64>, String)>,
    /// The original group and opening time of each session block. A retry
    /// can replace a task's block, and a typed command may leave no task.
    session_panes: HashMap<String, (String, u64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Made {
    id: Option<String>,
    /// The label Vapor asked for. Absent for panes and groups from before icons.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    /// Present while Rex's answer is due. If it is lost, a group with the right name that
    /// wasn't there `before` is the one.
    asked: Option<Asked>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Asked {
    key: String,
    before: Vec<String>,
}

impl Made {
    fn is(id: &str) -> Self {
        Self {
            id: Some(id.into()),
            ..Self::default()
        }
    }

    fn due(asked: Asked) -> Self {
        Self {
            asked: Some(asked),
            ..Self::default()
        }
    }
}

impl Marks {
    fn read(file: &Path) -> Self {
        let bytes = fs::read(file).unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    fn write(&self, file: &Path) -> io::Result<()> {
        vapor_telemetry::fsutil::write_private_atomic(file, &serde_json::to_vec(self)?)
    }

    fn of(&mut self, kind: OurGroup) -> &mut Made {
        match kind {
            OurGroup::Screen => &mut self.screen,
            OurGroup::Sessions => &mut self.sessions,
            OurGroup::Missions => &mut self.missions,
        }
    }

    /// The order in Rex, including places for groups that haven't opened yet.
    fn groups(&self) -> [(OurGroup, &Made); 3] {
        [
            (OurGroup::Screen, &self.screen),
            (OurGroup::Sessions, &self.sessions),
            (OurGroup::Missions, &self.missions),
        ]
    }

    fn kind(&self, id: &str) -> Option<OurGroup> {
        self.groups()
            .into_iter()
            .find_map(|(kind, group)| (group.id.as_deref() == Some(id)).then_some(kind))
    }
}

fn marks_file(home: &Path) -> PathBuf {
    home.join(".local/state/vapor/rex-groups.json")
}

// ---- What the script prints ----

/// One line. Rex's own errors arrive between them and aren't JSON.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Said {
    up: Option<Up>,
    too_old: bool,
    /// Rex has finished the one-time label update for this group.
    labeled: Option<String>,
    layout: Option<Seen>,
    session_pane: Option<SessionPane>,
    /// The command that `done` or `no` answers.
    to: Option<u64>,
    done: Option<Value>,
    no: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SessionPane {
    group: String,
    block: String,
}

#[derive(Debug, Deserialize)]
struct Up {
    socket: Option<PathBuf>,
    started: Option<String>,
}

/// Every group, tab, and pane. An empty list is left out.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Seen {
    groups: Vec<SeenGroup>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SeenGroup {
    id: String,
    name: String,
    tabs: Vec<SeenTab>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SeenTab {
    id: String,
    name: String,
    panes: Vec<SeenPane>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SeenPane {
    block: String,
    label: String,
    layer: u32,
    x: f64,
    y: f64,
}

fn labels(seen: &Seen) -> HashMap<String, Shown> {
    let mut shown = HashMap::new();
    for tab in seen.groups.iter().flat_map(|group| &group.tabs) {
        let alone = tab.panes.len() == 1;
        for pane in &tab.panes {
            let tab = alone.then(|| (tab.id.clone(), tab.name.clone()));
            let label = pane.label.clone();
            shown.insert(pane.block.clone(), Shown { label, tab });
        }
    }
    shown
}

/// `named` tells which label of a pane a person chose.
fn arrange(
    seen: &Seen,
    ours: impl Fn(&str) -> bool,
    named: impl Fn(&str) -> Option<String>,
) -> Layout {
    let mut layout = Layout::default();
    for group in &seen.groups {
        layout.groups.push(Group {
            id: group.id.clone(),
            name: group.name.clone(),
            ours: ours(&group.id),
        });
        let mut order = 0;
        for tab in &group.tabs {
            let mut panes: Vec<_> = tab.panes.iter().collect();
            panes.sort_by(|a, b| {
                (a.layer.cmp(&b.layer))
                    .then(a.y.total_cmp(&b.y))
                    .then(a.x.total_cmp(&b.x))
            });
            for pane in panes {
                layout.panes.push(Pane {
                    block: pane.block.clone(),
                    group: group.id.clone(),
                    tab: tab.id.clone(),
                    order,
                    named: named(&pane.block),
                });
                order += 1;
            }
        }
    }
    layout
}

// ---- The thread ----

/// How a connection ended.
#[derive(Debug, Default)]
struct Ended {
    /// It worked for a while.
    was_up: bool,
    too_old: bool,
    socket: Option<PathBuf>,
    /// The last line that wasn't the script's.
    words: String,
}

/// Connects to Rex, and again whenever the connection ends, for as long as the daemon runs.
pub(crate) fn keep_open(state: &DaemonState) {
    let (hurry, hurried) = sync_channel(1);
    let marks = marks_file(&state.effective_home_dir());
    if let Some(folder) = marks.parent().filter(|folder| !folder.is_dir())
        && let Err(error) = private_file::create_dir(folder, true)
    {
        eprintln!("vapord: could not make {}: {error}", folder.display());
    }
    {
        let mut now = state.rex_link().now();
        now.marks = Marks::read(&marks);
        now.hurry = Some(hurry);
    }
    let find = state.weak();
    // What the daemon publishes from this thread may start a task.
    let runtime = tokio::runtime::Handle::current();
    let spawned = std::thread::Builder::new()
        .name("rex-link".into())
        .spawn(move || {
            let _runtime = runtime.enter();
            // A person waits for this thread when they jump to a session.
            vapor_os::process::raise_priority();
            let mut pause = Pause::default();
            while let Some(state) = find() {
                let rex = pause.after(connect(state, &find));
                let Some(state) = find() else { return };
                let link = state.rex_link();
                {
                    let mut now = link.now();
                    if now.hurry.is_none() {
                        return;
                    }
                    now.commands = None;
                    now.program = None;
                    now.waiting.clear();
                }
                if link.rex.send_replace(rex) != rex {
                    crate::home::touch(&state);
                }
                drop(state);
                if !pause.wait(&hurried) {
                    return;
                }
            }
        });
    if let Err(error) = spawned {
        eprintln!("vapord: could not start the connection to Rex: {error}");
    }
}

/// How long to wait before the next try.
#[derive(Debug, Default)]
struct Pause {
    next: Duration,
    /// Where Rex listens.
    socket: Option<PathBuf>,
}

impl Pause {
    /// Returns what to tell the person in the meantime.
    fn after(&mut self, ended: io::Result<Ended>) -> Rex {
        let rest = (self.next * 2).clamp(Duration::from_millis(250), Duration::from_secs(30));
        let ended = match ended {
            Ok(ended) => ended,
            Err(error) => {
                self.next = rest;
                if error.kind() == io::ErrorKind::NotFound {
                    return Rex::NotInstalled;
                }
                eprintln!("vapord: could not connect to Rex: {error}");
                return Rex::NotRunning;
            }
        };
        self.socket = ended.socket.or(self.socket.take());
        if ended.was_up {
            self.next = Duration::ZERO;
            return Rex::Connecting;
        }
        self.next = rest;
        // An old program refuses the options that it doesn't know.
        let unknown = ["unexpected argument", "unrecognized subcommand"];
        if ended.too_old || unknown.iter().any(|words| ended.words.contains(words)) {
            return Rex::TooOld;
        }
        Rex::NotRunning
    }

    /// Ends early when Rex appears, or when somebody asks for something. False: the daemon is
    /// gone.
    fn wait(&self, hurried: &Receiver<()>) -> bool {
        // A server that starts makes its socket anew.
        let made = || fs::metadata(self.socket.as_ref()?).ok()?.modified().ok();
        let (began, before) = (Instant::now(), made());
        while let Some(left) = self.next.checked_sub(began.elapsed()) {
            match hurried.recv_timeout(left.min(Duration::from_secs(2))) {
                Ok(()) => return true,
                Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) => {
                    if made().is_some_and(|made| Some(made) != before) {
                        return true;
                    }
                }
            }
        }
        true
    }
}

fn stop(program: &Mutex<Child>) {
    let mut rex = locked(program);
    let _ = rex.kill();
    let _ = rex.wait();
}

/// Runs the script once and reads what it prints until it ends.
fn connect(state: DaemonState, find: &impl Fn() -> Option<DaemonState>) -> io::Result<Ended> {
    let program = state.rex_client().program();
    let program = program.ok_or(io::ErrorKind::NotFound)?;
    let source = crate::embedded_scripts::LINK.text()?;
    let pipe = named_pipe(&state.effective_home_dir())?;
    let commands = private_file::open_pipe(&pipe)?;
    let (lines, out) = io::pipe()?;
    let groups = state.rex_link().now().marks.groups().map(|(kind, group)| {
        // The original releases used the bare name. Later ones recorded their own label.
        let previous = group.label.as_deref().unwrap_or_else(|| kind.name());
        json!({"id": group.id, "name": kind.name(), "label": kind.label(), "previous": previous})
    });
    // As an argument, the script would fill every list of processes.
    let link = state.rex_link();
    let start = locked(&link.starting);
    if link.now().hurry.is_none() {
        return Ok(Ended::default());
    }
    let mut rex = Command::new(program)
        .args(["--autostart=false", "do", "-", "--all", "--args"])
        .arg(json!({"pipe": pipe, "oldest": OLDEST, "groups": groups}).to_string())
        // A daemon that was started from a Rex pane must not act as that pane.
        .env_remove("REX_BLOCK")
        .env_remove("REX_SESSION")
        .env_remove("REX_WINDOW")
        .stdin(Stdio::piped())
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()?;
    let script = rex.stdin.take();
    let rex = Arc::new(Mutex::new(rex));
    {
        let mut now = link.now();
        let (tell, _) = oneshot::channel();
        now.waiting.insert(
            0,
            Waiting {
                until: time::Instant::now() + OPEN,
                optional: false,
                tell,
            },
        );
        now.commands = Some(commands);
        now.program = Some(Arc::clone(&rex));
    }
    drop(start);
    // The write can block. Shutdown can already kill and reap the reader.
    if let Some(mut script) = script {
        let _ = script.write_all(source.as_bytes());
    }
    // The daemon has to be free to end while this waits for a line.
    drop(state);
    let mut ended = Ended::default();
    for line in BufReader::new(lines).lines() {
        let (Ok(line), Some(state)) = (line, find()) else {
            break;
        };
        match serde_json::from_str(&line) {
            Ok(said) => heard(&state, said, &mut ended),
            Err(_) => ended.words = line,
        }
    }
    stop(&rex);
    if ended.socket.is_none() {
        ended.socket = socket_in(&ended.words);
    }
    Ok(ended)
}

fn heard(state: &DaemonState, said: Said, ended: &mut Ended) {
    let link = state.rex_link();
    if let Some(id) = said.to {
        let waiting = link.now().waiting.remove(&id);
        if let Some(waiting) = waiting {
            // Whoever asked may have stopped waiting.
            let _ = waiting.tell.send(match said.no {
                Some(why) => Err(why),
                None => Ok(said.done.unwrap_or_default()),
            });
        }
    }
    if let Some(up) = said.up {
        ended.socket = up.socket;
        link.now().started = up.started.as_deref().and_then(parse_rfc3339_to_unix_secs);
    }
    ended.too_old |= said.too_old;
    if let Some(pane) = said.session_pane {
        remember_session_pane(state, &pane.group, &pane.block);
    }
    if let Some(id) = said.labeled {
        link.mark(&marks_file(&state.effective_home_dir()), |marks| {
            if let Some(kind) = marks.kind(&id) {
                marks.of(kind).label = Some(kind.label());
            }
        });
    }
    if let Some(seen) = said.layout {
        let shown = labels(&seen);
        let given = state.pane_labels(&shown);
        let named = |block: &str| {
            let given = given.get(block).map_or(&[][..], Vec::as_slice);
            shown.get(block)?.named(given).cloned()
        };
        let (before, layout) = {
            let now = link.now();
            let layout = arrange(&seen, |group| now.marks.kind(group).is_some(), named);
            (now.layout.clone(), Arc::new(layout))
        };
        // The panes that are missing after a new connection may have gone with the server.
        let before = before.filter(|_| ended.was_up);
        // First the records, so that no list shows a closed session without its pane.
        state.note_panes(before.as_deref(), &layout);
        {
            let mut now = link.now();
            now.waiting.remove(&0);
            now.layout = Some(layout);
            now.shown = Arc::new(shown);
        }
        let first = !std::mem::replace(&mut ended.was_up, true);
        screen::reported(state, first);
        link.rex.send_replace(Rex::Connected);
        crate::home::touch(state);
        state.wake_titles();
        if first {
            crate::home::actions::finish_starts(state);
        }
    }
}

/// A fresh named pipe that only this user can open.
fn named_pipe(home: &Path) -> io::Result<PathBuf> {
    let pipe = home.join(".local/state/vapor/rex.pipe");
    match fs::remove_file(&pipe) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let made = Command::new("mkfifo").arg("-m600").arg(&pipe).status()?;
    if !made.success() {
        return Err(io::Error::other("mkfifo failed"));
    }
    Ok(pipe)
}

/// The path in "no Rex server is running at PATH, and autostart is disabled".
fn socket_in(words: &str) -> Option<PathBuf> {
    let (_, rest) = words.split_once("no Rex server is running at ")?;
    let (path, _) = rest.split_once(", and ")?;
    Some(path.trim_start_matches("unix://").into())
}

// [sessions.rex-untouched] A full group keeps its tabs and the name the person gave it.
#[cfg(test)]
#[tokio::test]
async fn a_full_group_keeps_its_tabs_and_reports_its_current_name() {
    use crate::home::actions::{self, NewSession};
    use vapor_proto::home::Family;

    let fake = tests::FakeRex::new();
    let state = actions::tests::daemon(&fake).await;
    let tabs: Vec<_> = (0..64)
        .map(|i| tests::tab(&format!("w-{i}"), &format!("b-{i}")))
        .collect();
    let groups = json!([{"id": "s-1", "name": "Build work", "tabs": tabs}]);
    let rex = fake.serve(groups, |ask| {
        if ask["run"] != "open" {
            return tests::willing(ask);
        }
        if ask["key"] == "other" {
            return Some(json!({"no": "code=refused status=409"}));
        }
        Some(json!({"no": "too many windows code=conflict status=409"}))
    });
    tests::until(&state, Rex::Connected).await;
    let session = |key: &str| NewSession {
        openrouter_model: None,
        key: key.into(),
        prompt: "Fix the build".into(),
        title: None,
        family: Family::Fable,
        effort: None,
        ultra: false,
        folder: "/".into(),
        mission_folder: None,
        login: None,
        mission: None,
    };
    // Rex may not have reported the new group's label yet.
    for (id, name) in [("s-1", "Build work"), ("s-2", "Sessions")] {
        state.rex_link().now().marks.sessions = Made::is(id);
        let no = actions::begin(&state, session(id)).await.unwrap_err();
        let words =
            format!("The group {name} has as many tabs as Rex takes. Close some, then try again.");
        assert_eq!(no, No::new(Refusal::Rex, words));
    }
    let no = actions::begin(&state, session("other")).await.unwrap_err();
    assert_eq!(no.1, "Rex couldn't open a pane for this session.");
    let asked = tests::list(&rex);
    assert_eq!(tests::runs(&asked), ["open", "open", "open"]);
    assert!(asked.iter().all(|ask| ask["closes"] == "never"));
}

#[cfg(test)]
#[path = "rex_link_tests.rs"]
pub(crate) mod tests;

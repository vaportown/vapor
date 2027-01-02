// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Formal property and reference-model tests for daemon feed coalescing, `Lines`, and `Looks`.

use super::feed::{self, Feed};
use super::live::{Facts, Lines};
use super::recent::{Looks, View, tests::Bed};
use super::sessions::tests::{shown, task};
use super::{read, touch};
use crate::http::Peer;
use crate::state::DaemonState;
use axum::http::HeaderValue;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;
use tokio::time::Instant;
use vapor_core::RoutingPolicy;
use vapor_proto::home::{
    Chapter, Home, HomeEvent, Live, Missed, Mission, MissionState, Need, NeedKind, Reply, Rex,
    Secs, Session, SessionState,
};
use vapor_proto::{AttentionKind, TaskAttention};
use vapor_providers::recent::Doing;

const BASE_CLOCK: Secs = 1_800_000_000;
const STANDS: Duration = Duration::from_secs(1);
const PACE: Duration = Duration::from_secs(2);
const AFTER: Secs = 10;

// ---- Reference Model for `Lines` (stateless delta oracle) ----

#[derive(Default, Clone)]
struct RefCalm {
    shown: Option<String>,
    changed: Option<Instant>,
    next: Option<(Option<String>, Instant)>,
}

impl RefCalm {
    fn show(&mut self, doing: Option<&Doing>, now: Instant, clock: Secs) -> Option<String> {
        let over = |d: &Doing| d.ended.is_some_and(|ended| clock >= ended + AFTER);
        let what = doing.filter(|d| !over(d)).map(|d| &d.what);
        if self
            .next
            .as_ref()
            .is_none_or(|(next, _)| next.as_ref() != what)
        {
            let stood = doing.is_some_and(|d| clock >= d.since + 2);
            let from = if stood { now } else { now + STANDS };
            self.next = Some((what.cloned(), from));
        }
        if let Some((next, from)) = &self.next
            && *next != self.shown
            && now >= *from
            && self.changed.is_none_or(|changed| now >= changed + PACE)
        {
            self.shown.clone_from(next);
            self.changed = Some(now);
        }
        self.shown.clone()
    }
}

#[derive(Default, Clone)]
struct RefLine {
    facts: Option<Facts>,
    calm: RefCalm,
}

impl RefLine {
    fn rest(&mut self) {
        self.calm = RefCalm::default();
        if let Some(facts) = &mut self.facts {
            (facts.runs, facts.doing) = (None, None);
            facts.output = None;
        }
    }

    fn expected(&mut self, working: bool, now: Instant, clock: Secs) -> Option<Vec<Live>> {
        let facts = self.facts.as_ref()?;
        let doing = facts.runs.as_ref().or(facts.doing.as_ref());
        let mut live = if working {
            facts.steps.clone()
        } else {
            Vec::new()
        };
        if working {
            let shown = self.calm.show(doing, now, clock);
            live.extend(shown.map(Live::Doing));
            live.extend(facts.output.clone());
            live.extend((facts.beside > 0).then_some(Live::Beside(facts.beside)));
        } else {
            self.rest();
        }
        Some(live)
    }
}

/// Pure oracle tracking what the screen must display for every visible row,
/// with no `sent` cache: used to catch any dropped re-send after coalesced looks,
/// session removals, or `forget` calls.
#[derive(Default)]
struct RefLinesOracle {
    visible: BTreeSet<String>,
    lines: HashMap<String, RefLine>,
    working: HashMap<String, bool>,
    look: u64,
}

impl RefLinesOracle {
    fn look(&mut self, view: &View) {
        if self.look == view.count {
            return;
        }
        self.look = view.count;
        self.visible = view.all().cloned().collect();
        self.lines.retain(|id, _| self.visible.contains(id));
        for id in &self.visible {
            self.lines.entry(id.clone()).or_default();
        }
    }

    fn sessions(&mut self, sessions: &[Session]) {
        self.working = sessions
            .iter()
            .map(|s| (s.id.clone(), s.state == SessionState::Working))
            .collect();
    }

    fn read(&mut self, id: &str, facts: Facts) {
        if let Some(line) = self.lines.get_mut(id) {
            line.facts = Some(facts);
        }
    }

    fn forget(&mut self, ids: &[String]) {
        for id in ids {
            if let Some(line) = self.lines.get_mut(id) {
                line.facts = None;
                line.calm = RefCalm::default();
            }
        }
    }

    /// Evaluates the exact expected live line for every row that is both visible and
    /// present in `working`, mirroring `Lines::news` without `sent` suppression.
    fn expected_visible(&mut self, now: Instant, clock: Secs) -> BTreeMap<String, Vec<Live>> {
        let mut out = BTreeMap::new();
        for (id, line) in &mut self.lines {
            let Some(&working) = self.working.get(id) else {
                line.rest();
                continue;
            };
            if let Some(live) = line.expected(working, now, clock) {
                out.insert(id.clone(), live);
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
enum LinesOp {
    /// One look that changes visible rows; the screen drops hidden rows locally.
    Look(u8),
    /// Two looks that coalesce in the daemon watch channel before `Lines::look` runs:
    /// the screen drops rows from the intermediate look, then brings the final rows back.
    CoalescedLook { mid_mask: u8, final_mask: u8 },
    /// Re-sends the exact same `View.count` (must be a no-op).
    DuplicateLookCount,
    /// Updates the set of active sessions and whether each is working.
    Sessions { present_mask: u8, working_mask: u8 },
    /// Supplies a fresh reading of `Facts` for one session.
    Read {
        row: usize,
        doing: Option<(u8, bool)>,
        steps: bool,
        beside: u32,
    },
    /// Forgets one session (conversation changed).
    Forget(usize),
    /// Advances time and drains incremental `Lines::news`.
    DrainNews(u64),
    /// Advances time and drains full `Lines::all` (midstream re-snapshot).
    DrainAll(u64),
}

fn mask_to_ids(mask: u8) -> Vec<String> {
    ["a", "b", "c"]
        .iter()
        .enumerate()
        .filter(|(i, _)| (mask & (1 << i)) != 0)
        .map(|(_, id)| (*id).to_owned())
        .collect()
}

fn arb_lines_op() -> impl Strategy<Value = LinesOp> {
    prop_oneof![
        3 => (0u8..8).prop_map(LinesOp::Look),
        3 => (0u8..8, 0u8..8).prop_map(|(mid_mask, final_mask)| LinesOp::CoalescedLook { mid_mask, final_mask }),
        1 => Just(LinesOp::DuplicateLookCount),
        2 => (0u8..8, 0u8..8).prop_map(|(present_mask, working_mask)| LinesOp::Sessions { present_mask, working_mask }),
        4 => (
            0usize..3,
            prop::option::of((0u8..4, any::<bool>())),
            any::<bool>(),
            0u32..3,
        ).prop_map(|(row, doing, steps, beside)| LinesOp::Read { row, doing, steps, beside }),
        1 => (0usize..3).prop_map(LinesOp::Forget),
        4 => (0u64..2_500).prop_map(LinesOp::DrainNews),
        2 => (0u64..2_500).prop_map(LinesOp::DrainAll),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Compares incremental `Lines` + screen `Home::apply` state against a stateless
    /// oracle across randomized sequences of coalesced looks, session changes, reads,
    /// forgets, and full snapshots.
    #[test]
    fn lines_incremental_delta_matches_stateless_oracle(ops in prop::collection::vec(arb_lines_op(), 1..50)) {
        let mut lines = Lines::default();
        let mut oracle = RefLinesOracle::default();
        let start = Instant::now();
        let mut elapsed_ms: u64 = 0;
        let mut view_count: u64 = 0;
        let mut current_view = View::default();

        // Client's displayed live map (`Home.live`). Empty rows are absent.
        let mut client_live: BTreeMap<String, Vec<Live>> = BTreeMap::new();
        // Rows that had `forget` called without a subsequent `read` or `all` reset.
        let mut awaiting_read_after_forget: BTreeSet<String> = BTreeSet::new();

        let make_sessions = |present_mask: u8, working_mask: u8| -> Vec<Session> {
            ["a", "b", "c"]
                .iter()
                .enumerate()
                .filter(|(i, _)| (present_mask & (1 << i)) != 0)
                .map(|(i, id)| {
                    let mut s = shown(id);
                    s.state = if (working_mask & (1 << i)) != 0 {
                        SessionState::Working
                    } else {
                        SessionState::Done
                    };
                    s
                })
                .collect()
        };

        // Start with all three sessions present and working.
        let init_sessions = make_sessions(0b111, 0b111);
        lines.sessions(&init_sessions);
        oracle.sessions(&init_sessions);

        for op in ops {
            match op {
                LinesOp::Look(mask) => {
                    let rows = mask_to_ids(mask);
                    // Screen drops live lines for rows leaving view (`Screen::send_look`).
                    client_live.retain(|id, _| rows.contains(id));
                    view_count += 1;
                    current_view = View {
                        drafts: Vec::new(),
                        detail: false,
                        tiles: Vec::new(),
                        rows,
                        count: view_count,
                    };
                    lines.look(&current_view);
                    oracle.look(&current_view);
                }
                LinesOp::CoalescedLook { mid_mask, final_mask } => {
                    // Screen sends `mid_mask` (dropping rows not in `mid_mask`), then
                    // immediately sends `final_mask` before `Lines::look` wakes up.
                    let mid_rows = mask_to_ids(mid_mask);
                    client_live.retain(|id, _| mid_rows.contains(id));
                    view_count += 1;

                    let final_rows = mask_to_ids(final_mask);
                    client_live.retain(|id, _| final_rows.contains(id));
                    view_count += 1;

                    current_view = View {
                        drafts: Vec::new(),
                        detail: false,
                        tiles: Vec::new(),
                        rows: final_rows,
                        count: view_count,
                    };
                    // Daemon only ever sees the coalesced final view with `count = old + 2`.
                    lines.look(&current_view);
                    oracle.look(&current_view);
                }
                LinesOp::DuplicateLookCount => {
                    // Re-passing the same `View.count` must not alter state.
                    lines.look(&current_view);
                    oracle.look(&current_view);
                }
                LinesOp::Sessions { present_mask, working_mask } => {
                    let sessions = make_sessions(present_mask, working_mask);
                    let present: BTreeSet<String> = sessions.iter().map(|s| s.id.clone()).collect();
                    let now = start + Duration::from_millis(elapsed_ms);
                    let clock = BASE_CLOCK + elapsed_ms / 1000;
                    // Mirrors `Eyes::sessions(&home.sessions)`: update `working`, run `news()`,
                    // and emit `change.gone` together with `change.live` to the client.
                    lines.sessions(&sessions);
                    let delta = lines.news(now, clock);
                    oracle.sessions(&sessions);
                    let _ = oracle.expected_visible(now, clock);

                    client_live.retain(|id, _| present.contains(id));
                    for item in delta {
                        if item.live.is_empty() {
                            client_live.remove(&item.id);
                        } else {
                            client_live.insert(item.id, item.live);
                        }
                    }
                }
                LinesOp::Read { row, doing, steps, beside } => {
                    let id = ["a", "b", "c"][row];
                    let clock = BASE_CLOCK + elapsed_ms / 1000;
                    let doing = doing.map(|(cmd, stood)| Doing {
                        what: format!("cmd-{cmd}"),
                        since: if stood { clock.saturating_sub(3) } else { clock },
                        ended: None,
                    });
                    let facts = Facts {
                        steps: if steps {
                            vec![Live::Steps {
                                name: "check".into(),
                                done: 1,
                                of: 2,
                            }]
                        } else {
                            Vec::new()
                        },
                        doing,
                        beside,
                        ..Facts::default()
                    };
                    awaiting_read_after_forget.remove(id);
                    lines.read(id, facts.clone());
                    oracle.read(id, facts);
                }
                LinesOp::Forget(row) => {
                    let id = ["a", "b", "c"][row].to_owned();
                    awaiting_read_after_forget.insert(id.clone());
                    lines.forget(std::slice::from_ref(&id));
                    oracle.forget(std::slice::from_ref(&id));
                }
                LinesOp::DrainNews(dt_ms) => {
                    elapsed_ms += dt_ms;
                    let now = start + Duration::from_millis(elapsed_ms);
                    let clock = BASE_CLOCK + elapsed_ms / 1000;

                    let delta = lines.news(now, clock);
                    for item in delta {
                        if item.live.is_empty() {
                            client_live.remove(&item.id);
                        } else {
                            client_live.insert(item.id, item.live);
                        }
                    }

                    let expected = oracle.expected_visible(now, clock);
                    // Every visible row with known facts must exactly match the stateless oracle.
                    for (id, exp_live) in &expected {
                        let got = client_live.get(id).map_or(&[][..], Vec::as_slice);
                        prop_assert_eq!(got, exp_live.as_slice(), "row {} diverged after news", id);
                    }
                    // No row outside view or absent from sessions may remain on the client.
                    for id in client_live.keys() {
                        prop_assert!(oracle.visible.contains(id), "hidden row {} leaked", id);
                        prop_assert!(oracle.working.contains_key(id), "gone row {} leaked", id);
                        if !awaiting_read_after_forget.contains(id) {
                            let exp = expected.get(id).map_or(&[][..], Vec::as_slice);
                            prop_assert_eq!(client_live[id].as_slice(), exp);
                        }
                    }
                }
                LinesOp::DrainAll(dt_ms) => {
                    elapsed_ms += dt_ms;
                    let now = start + Duration::from_millis(elapsed_ms);
                    let clock = BASE_CLOCK + elapsed_ms / 1000;

                    let all = lines.all(now, clock);
                    // `Lines::all` never emits empty rows.
                    prop_assert!(all.iter().all(|n| !n.live.is_empty()));
                    client_live.clear();
                    awaiting_read_after_forget.clear();
                    for item in all {
                        client_live.insert(item.id, item.live);
                    }

                    let expected = oracle.expected_visible(now, clock);
                    let expected_non_empty: BTreeMap<String, Vec<Live>> = expected
                        .into_iter()
                        .filter(|(_, live)| !live.is_empty())
                        .collect();
                    prop_assert_eq!(&client_live, &expected_non_empty);
                }
            }
        }
    }
}

// ---- Reference Model for `Looks` (monotonicity & feed-id isolation) ----

#[derive(Debug, Clone)]
enum LooksOp {
    OpenFeed {
        peer: u8,
        feed_id: u8,
    },
    UpdateNumbered {
        peer: u8,
        feed_id: u8,
        seq: u64,
        rows_mask: u8,
    },
    UpdateLegacy {
        peer: u8,
        rows_mask: u8,
    },
}

fn arb_looks_op() -> impl Strategy<Value = LooksOp> {
    prop_oneof![
        2 => (0u8..2, 0u8..4).prop_map(|(peer, feed_id)| LooksOp::OpenFeed { peer, feed_id }),
        5 => (0u8..2, 0u8..4, 0u64..8, 0u8..8).prop_map(|(peer, feed_id, seq, rows_mask)| {
            LooksOp::UpdateNumbered { peer, feed_id, seq, rows_mask }
        }),
        2 => (0u8..2, 0u8..8).prop_map(|(peer, rows_mask)| LooksOp::UpdateLegacy { peer, rows_mask }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Compares `Looks::open` and `Looks::update` against a pure reference model across
    /// reordered headers, duplicate retries, stale feed IDs after reconnect, legacy unnumbered
    /// requests, and multiple concurrent peers.
    #[test]
    fn looks_monotonic_and_feed_isolated_against_reference_model(ops in prop::collection::vec(arb_looks_op(), 1..40)) {
        #[derive(Clone)]
        struct RefSlot {
            feed: String,
            last: Option<u64>,
            view: View,
        }

        let looks = Looks::default();
        let mut receivers: HashMap<u8, tokio::sync::watch::Receiver<View>> = HashMap::new();
        let mut ref_slots: HashMap<u8, RefSlot> = HashMap::new();

        for op in ops {
            match op {
                LooksOp::OpenFeed { peer, feed_id } => {
                    let feed = format!("feed-{feed_id}");
                    let rx = looks.open(Some(Peer::Process(u32::from(peer) + 100)), feed.clone());
                    receivers.insert(peer, rx);
                    ref_slots.insert(
                        peer,
                        RefSlot {
                            feed,
                            last: None,
                            view: View::default(),
                        },
                    );
                }
                LooksOp::UpdateNumbered { peer, feed_id, seq, rows_mask } => {
                    let rows = mask_to_ids(rows_mask);
                    let raw = format!("feed-{feed_id}.{seq}");
                    let header = HeaderValue::from_str(&raw).unwrap();
                    let req = View {
                        drafts: Vec::new(),
                        detail: false,
                        tiles: Vec::new(),
                        rows: rows.clone(),
                        count: 0,
                    };
                    looks.update(Some(Peer::Process(u32::from(peer) + 100)), req, Some(&header));

                    if let Some(slot) = ref_slots.get_mut(&peer)
                        && slot.feed == format!("feed-{feed_id}")
                        && slot.last.is_none_or(|last| seq > last)
                    {
                        slot.last = Some(seq);
                        slot.view = View {
                            drafts: Vec::new(),
                            detail: false,
                            tiles: Vec::new(),
                            rows,
                            count: slot.view.count + 1,
                        };
                    }
                }
                LooksOp::UpdateLegacy { peer, rows_mask } => {
                    let rows = mask_to_ids(rows_mask);
                    let req = View {
                        drafts: Vec::new(),
                        detail: false,
                        tiles: Vec::new(),
                        rows: rows.clone(),
                        count: 0,
                    };
                    looks.update(Some(Peer::Process(u32::from(peer) + 100)), req, None);

                    if let Some(slot) = ref_slots.get_mut(&peer)
                        && slot.last.is_none()
                    {
                        slot.view = View {
                            drafts: Vec::new(),
                            detail: false,
                            tiles: Vec::new(),
                            rows,
                            count: slot.view.count + 1,
                        };
                    }
                }
            }

            // Assert exact equivalence for every open peer.
            for (peer, slot) in &ref_slots {
                let actual = receivers[peer].borrow().clone();
                prop_assert_eq!(actual, slot.view.clone(), "peer {} diverged", peer);
            }
        }
    }
}

// ---- Reference Model for `feed::event` + `Home::apply` Coalescing ----

#[derive(Debug, Clone)]
enum HomeMutation {
    UpsertSession {
        id: usize,
        title_rev: u8,
        working: bool,
    },
    RemoveSession(usize),
    AddChapter {
        session: usize,
        number: u32,
        rev: u8,
    },
    WithdrawChapter {
        session: usize,
        number: u32,
    },
    SetRex(u8),
    SetNeed(Option<u8>),
    SetMission(Option<u8>),
    SetClosed(u64, u32),
}

fn arb_home_mutation() -> impl Strategy<Value = HomeMutation> {
    prop_oneof![
        3 => (0usize..3, 0u8..4, any::<bool>()).prop_map(|(id, title_rev, working)| {
            HomeMutation::UpsertSession { id, title_rev, working }
        }),
        2 => (0usize..3).prop_map(HomeMutation::RemoveSession),
        3 => (0usize..3, 1u32..4, 0u8..3).prop_map(|(session, number, rev)| {
            HomeMutation::AddChapter { session, number, rev }
        }),
        2 => (0usize..3, 1u32..4).prop_map(|(session, number)| {
            HomeMutation::WithdrawChapter { session, number }
        }),
        1 => (0u8..4).prop_map(HomeMutation::SetRex),
        2 => prop::option::of(0u8..3).prop_map(HomeMutation::SetNeed),
        2 => prop::option::of(0u8..3).prop_map(HomeMutation::SetMission),
        1 => (0u64..4, 0u32..3).prop_map(|(c, rc)| HomeMutation::SetClosed(c, rc)),
    ]
}

fn apply_mutation(home: &mut Home, m: &HomeMutation) {
    let names = ["s0", "s1", "s2"];
    match *m {
        HomeMutation::UpsertSession {
            id,
            title_rev,
            working,
        } => {
            let sid = names[id];
            let mut s = shown(sid);
            s.title = format!("Title {title_rev}");
            s.state = if working {
                SessionState::Working
            } else {
                SessionState::Done
            };
            match home.sessions.iter_mut().find(|old| old.id == sid) {
                Some(old) => *old = s,
                None => home.sessions.push(s),
            }
        }
        HomeMutation::RemoveSession(id) => {
            let sid = names[id];
            home.sessions.retain(|s| s.id != sid);
            home.chapters.retain(|c| c.session != sid);
        }
        HomeMutation::AddChapter {
            session,
            number,
            rev,
        } => {
            let sid = names[session];
            if home.sessions.iter().any(|s| s.id == sid) {
                let ch = Chapter {
                    session: sid.into(),
                    number,
                    title: format!("Ch {number}.{rev}"),
                    summary: String::new(),
                    at: 1,
                };
                match home
                    .chapters
                    .iter_mut()
                    .find(|c| c.session == sid && c.number == number)
                {
                    Some(old) => *old = ch,
                    None => home.chapters.push(ch),
                }
            }
        }
        HomeMutation::WithdrawChapter { session, number } => {
            let sid = names[session];
            home.chapters
                .retain(|c| !(c.session == sid && c.number == number));
        }
        HomeMutation::SetRex(kind) => {
            home.rex = match kind {
                0 => Rex::Connecting,
                1 => Rex::Connected,
                2 => Rex::NotRunning,
                _ => Rex::TooOld,
            };
        }
        HomeMutation::SetNeed(rev) => {
            home.needs = match rev {
                None => Vec::new(),
                Some(r) => vec![Need {
                    decision: None,
                    id: format!("n-{r}"),
                    kind: NeedKind::Question,
                    from: "Task".into(),
                    client: None,
                    session: Some("s0".into()),
                    mission: None,
                    text: format!("Question {r}?"),
                    detail: None,
                    held: None,
                    care: false,
                    unchecked: false,
                    failed: false,
                    reply: Reply::Text,
                    since: 1,
                    until: None,
                    seen: format!("{r}"),
                }],
            };
        }
        HomeMutation::SetMission(rev) => {
            home.missions = match rev {
                None => Vec::new(),
                Some(r) => vec![Mission {
                    id: "m0".into(),
                    title: format!("Mission {r}"),
                    brief: "Verify".into(),
                    folder: "/work".into(),
                    state: if r % 2 == 0 {
                        MissionState::Working
                    } else {
                        MissionState::Done
                    },
                    status: String::new(),
                    next_check: None,
                    chat: None,
                    workers: Vec::new(),
                    waiting: Vec::new(),
                    findings: Vec::new(),
                    log: Vec::new(),
                    updated: u64::from(r),
                    code: String::new(),
                    fuel: None,
                    limit: None,
                    models: Vec::new(),
                    every: None,
                    auto_stop: None,
                    checks: None,
                    failed: r == 2,
                    summary: Default::default(),
                    report_pause: None,
                }],
            };
        }
        HomeMutation::SetClosed(c, rc) => {
            home.closed = c;
            home.recently_closed = rc;
        }
    }
}

fn normalized(mut h: Home) -> Home {
    h.sessions.sort_by(|a, b| a.id.cmp(&b.id));
    h.chapters
        .sort_by(|a, b| a.session.cmp(&b.session).then(a.number.cmp(&b.number)));
    h
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Exercises `feed::event` and `Home::apply` across randomized batches of slow-reader
    /// coalesced mutations, chapter withdrawals, and out-of-sequence `Missed` checks.
    #[test]
    fn feed_event_coalescing_and_chapter_withdrawal_match_reference_model(
        batches in prop::collection::vec(prop::collection::vec(arb_home_mutation(), 1..6), 1..15)
    ) {
        let mut daemon_truth = Home::empty();
        let mut feed_sent: Option<Home> = None;
        let mut client_home = Home::empty();
        let mut client_has_snap = false;

        for batch in batches {
            for m in &batch {
                apply_mutation(&mut daemon_truth, m);
            }

            let mut candidate = daemon_truth.clone();
            let ev = feed::event(feed_sent.as_ref(), &mut candidate);

            // Detect whether an open session lost an existing chapter since `feed_sent`.
            let expected_chapter_loss = feed_sent.as_ref().is_some_and(|last| {
                let open: BTreeSet<&str> = candidate.sessions.iter().map(|s| s.id.as_str()).collect();
                let kept: BTreeSet<(&str, u32)> = candidate
                    .chapters
                    .iter()
                    .map(|c| (c.session.as_str(), c.number))
                    .collect();
                last.chapters.iter().any(|c| {
                    open.contains(c.session.as_str())
                        && !kept.contains(&(c.session.as_str(), c.number))
                })
            });

            match ev {
                None => {
                    // Nothing may be suppressed if initial snapshot wasn't sent or chapter was lost.
                    prop_assert!(feed_sent.is_some());
                    prop_assert!(!expected_chapter_loss);
                    let mut exp = daemon_truth.clone();
                    exp.version = client_home.version;
                    prop_assert_eq!(normalized(client_home.clone()), normalized(exp));
                }
                Some(HomeEvent::All(all)) => {
                    let expected_ver = feed_sent.as_ref().map_or(0, |s| s.version) + 1;
                    prop_assert_eq!(all.version, expected_ver);
                    client_home = *all;
                    client_has_snap = true;
                    feed_sent = Some(candidate);
                }
                Some(HomeEvent::Change(change)) => {
                    prop_assert!(feed_sent.is_some());
                    prop_assert!(client_has_snap);
                    prop_assert!(!expected_chapter_loss, "chapter withdrawal must force All");
                    let expected_ver = client_home.version + 1;
                    prop_assert_eq!(change.version, expected_ver);

                    // Out-of-sequence delta (+1 skipped) must fail with `Missed` without mutating client.
                    let mut gapped = (*change).clone();
                    gapped.version += 1;
                    let snapshot_before = client_home.clone();
                    prop_assert_eq!(client_home.apply(gapped), Err(Missed));
                    prop_assert_eq!(&client_home, &snapshot_before);

                    // Applying the exact consecutive change succeeds and matches daemon truth.
                    prop_assert_eq!(client_home.apply(*change), Ok(()));
                    feed_sent = Some(candidate);
                }
            }

            // Client state matches daemon truth modulo version and ordering.
            let mut exp = daemon_truth.clone();
            exp.version = client_home.version;
            prop_assert_eq!(normalized(client_home.clone()), normalized(exp));
        }
    }
}

// ---- Multi-Client Async Paused-Clock Feed & Coalesced Look Equivalence ----

#[tokio::test(start_paused = true)]
async fn multi_client_feed_slow_reader_coalescing_and_coalesced_look_sync() {
    let bed = Bed::new().await;
    let state = &bed.state;

    // Open two concurrent feeds (fast client A and slow client B).
    let mut fast_feed = Feed::new(state.clone(), Some(Peer::Process(1001)));
    let mut slow_feed = Feed::new(state.clone(), Some(Peer::Process(1002)));

    let Some(HomeEvent::All(fast_home)) = fast_feed.next().await else {
        panic!("fast feed must start with All");
    };
    let mut fast_home = *fast_home;
    let Some(HomeEvent::All(slow_home)) = slow_feed.next().await else {
        panic!("slow feed must start with All");
    };
    let mut slow_home = *slow_home;
    assert_eq!((fast_home.version, slow_home.version), (1, 1));
    assert_eq!(normalized(fast_home.clone()), normalized(slow_home.clone()));

    // Burst 15 mutations while fast_feed reads periodically and slow_feed does not read at all.
    for round in 0..15u32 {
        let mut t = task(&format!("s{}", round % 3));
        t.title = format!("Work round {round}");
        if round == 14 {
            t.attention = Some(TaskAttention {
                kind: AttentionKind::Permission,
                message: "Approve?".into(),
                since_secs: 1,
            });
            crate::notifications_v2::session_changed(state, &t);
        }
        state.hold_tasks().upsert(t);
        touch(state);

        if round % 5 == 4 {
            match fast_feed.next().await.unwrap() {
                HomeEvent::All(h) => fast_home = *h,
                HomeEvent::Change(c) => fast_home.apply(*c).unwrap(),
            }
        }
    }

    // Drain fast_feed to quiescence.
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(2), fast_feed.next()).await {
        match ev {
            HomeEvent::All(h) => fast_home = *h,
            HomeEvent::Change(c) => fast_home.apply(*c).unwrap(),
        }
    }

    // Slow feed wakes once and gets a SINGLE coalesced Change covering all 15 rounds!
    let Some(HomeEvent::Change(coalesced)) = slow_feed.next().await else {
        panic!("slow feed must receive one coalesced change");
    };
    assert_eq!(coalesced.version, 2);
    slow_home.apply(*coalesced).unwrap();

    // Both clients must now match each other and `home::read(state)` exactly (modulo version).
    let truth = read(state);
    let mut exp_fast = truth.clone();
    exp_fast.version = fast_home.version;
    let mut exp_slow = truth.clone();
    exp_slow.version = slow_home.version;
    assert_eq!(normalized(fast_home.clone()), normalized(exp_fast));
    assert_eq!(normalized(slow_home.clone()), normalized(exp_slow));
    assert_eq!(slow_home.version, 2);
    assert!(fast_home.version > slow_home.version);

    // Reconnect slow client on a fresh Feed: first event MUST be All(version = 1).
    drop(slow_feed);
    let mut reconnected = Feed::new(state.clone(), Some(Peer::Process(1002)));
    let Some(HomeEvent::All(fresh)) = reconnected.next().await else {
        panic!("reconnected feed must start with a fresh All snapshot");
    };
    assert_eq!(fresh.version, 1);
    let mut exp_fresh = read(state);
    exp_fresh.version = 1;
    assert_eq!(normalized(*fresh), normalized(exp_fresh));

    // Coalesced look test: attach a live Sight to "a" so its live line is non-empty,
    // look at ["a"], receive live/recent, then coalesce [] -> ["a"] while client drops
    // local live lines; daemon must re-send "a"'s non-empty live line.
    let mut a_task = state.get_task("a").unwrap();
    a_task.session_id = Some(vapor_proto::SessionId("wrapper-a".into()));
    state.hold_tasks().upsert(a_task);
    let sight_status = super::sight(
        axum::extract::State(state.clone()),
        axum::extract::Path("wrapper-a".into()),
        axum::Json(vapor_proto::home::Sight {
            beside: 2,
            runs: Some("cargo test".into()),
        }),
    )
    .await;
    assert_eq!(sight_status, axum::http::StatusCode::NO_CONTENT);

    let mut peer_feed = Feed::new(state.clone(), Some(Peer::Process(1003)));
    let Some(HomeEvent::All(mut peer_home)) = peer_feed.next().await else {
        panic!("peer feed must start with All");
    };
    bed.look(Some(Peer::Process(1003)), &["a"]);
    let Some(HomeEvent::Change(c1)) =
        tokio::time::timeout(Duration::from_secs(5), peer_feed.next())
            .await
            .unwrap()
    else {
        panic!("expected initial look change");
    };
    peer_home.apply(*c1).unwrap();
    assert!(!peer_home.recent("a").unwrap().moments.is_empty());
    let expected_live = vec![Live::Doing("cargo test".into()), Live::Beside(2)];
    assert_eq!(peer_home.live("a"), expected_live.as_slice());

    // Simulate client scrolling away from "a" (dropping local live lines) and immediately back
    // before the feed reads the intermediate empty look.
    peer_home.live.clear();
    bed.look(Some(Peer::Process(1003)), &[]);
    bed.look(Some(Peer::Process(1003)), &["a"]);
    // Wait past transcript pace (500ms); feed must still emit a change re-syncing "a"'s live line.
    let mut got_live_after_coalesced_look = false;
    while let Ok(Some(HomeEvent::Change(c))) =
        tokio::time::timeout(Duration::from_secs(3), peer_feed.next()).await
    {
        let resent = c
            .live
            .iter()
            .any(|n| n.id == "a" && n.live == expected_live);
        peer_home.apply(*c).unwrap();
        if resent {
            got_live_after_coalesced_look = true;
            break;
        }
    }
    assert!(
        got_live_after_coalesced_look,
        "coalesced look must re-send non-empty live line for row 'a'"
    );
    assert_eq!(peer_home.live("a"), expected_live.as_slice());
}

#[tokio::test(start_paused = true)]
async fn quiet_feed_emits_nothing_after_spurious_touches() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let mut feed = Feed::new(state.clone(), None);
    let Some(HomeEvent::All(home)) = feed.next().await else {
        panic!("expected initial All");
    };
    assert_eq!(home.version, 1);
    for _ in 0..10 {
        touch(&state);
    }
    assert!(
        tokio::time::timeout(Duration::from_secs(30), feed.next())
            .await
            .is_err()
    );
}

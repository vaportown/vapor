// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.live] A wrapper reads one pane. A separate held request
//! keeps a long summary or a busy Home feed out of the path of an answer.

use super::{feed::Reading, live, needs::below::caller};
use crate::{events_v2::HostRule, http::Peer, state::DaemonState, tokens::Writer};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::StatusCode,
};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};
use vapor_proto::{
    TaskState,
    below::{Details, HOLD_SECS, Limit, Member, Pane, PaneRead},
    home::{Home, Live, Role, SessionState, WorkStatus},
    settings::Setting,
    work::Subject,
};

const PACE: Duration = Duration::from_secs(1);
const QUIET: Duration = Duration::from_secs(5);

/// POST /v2/session/details. Only the local wrapper holding this pane
/// can ask. The request cannot name a task, mission, or other subject.
pub(crate) async fn read(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    Extension(rule): Extension<HostRule>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    body: Bytes,
) -> Result<Json<Pane>, StatusCode> {
    let (id, pid) = caller(&state, &writer, &rule, peer, &body).await?;
    let request: PaneRead = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut wake = state.home_signal().subscribe();
    let mut closing = state.event_log().closing();
    let until = Instant::now() + Duration::from_secs(HOLD_SECS);
    let mut activity = live::Pane::default();
    let mut chart = None;
    // Hold the shared snapshot through the next lookup. Otherwise the
    // last quiet pane drops the weakly cached Home on every timer tick.
    let mut reading = Reading::shared(&state, &mut wake, None)
        .await
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    loop {
        let began = Instant::now();
        let home = &reading.home;
        let enabled = home
            .settings
            .row(Setting::SessionDetails)
            .is_some_and(|row| row.on);
        let expanded = request.expanded;
        // Recheck the binding after each wait. The same task can reopen
        // under a new wrapper while the old connection is draining.
        let source = state.clone();
        let (pane, next) = crate::blocking::run({
            let session = request.session_id.clone();
            let id = id.clone();
            let reading = reading.clone();
            move || {
                let info = enabled
                    .then(|| project(&reading.home, &id, expanded))
                    .flatten();
                let details = info.and_then(|mut data| {
                    if !current(&source, &session, pid, &data) {
                        return None;
                    }
                    data.live = activity.read(&source, &data.session);
                    if expanded {
                        whole(&source, &mut data, request.log_through, &reading.home);
                    }
                    let row = &mut data.session;
                    if row.state == SessionState::Done
                        && row.turn_end.is_none()
                        && !data
                            .live
                            .iter()
                            .any(|item| matches!(item, Live::Changing(_)))
                    {
                        data.answered = activity.answer.summarize(&source, row, expanded);
                    }
                    current(&source, &session, pid, &data).then_some(data)
                });
                let hash = Sha256::digest(serde_json::to_vec(&details).unwrap_or_default());
                let version = u64::from_be_bytes(hash[..8].try_into().unwrap());
                (Pane { version, details }, activity)
            }
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        activity = next;
        if request.have != Some(pane.version) || Instant::now() >= until {
            return Ok(Json(pane));
        }
        let first_chart = if expanded && let Some(data) = &pane.details {
            chart.get_or_insert_with(|| state.used().pane_reader(&data.session.id));
            let missing = !data
                .fuel
                .iter()
                .any(|h| matches!(&h.subject, Subject::Session(_)));
            missing.then_some(|| state.used().has_chart(&data.session.id))
        } else {
            None
        };
        // Sights and completed checks can change without waking Home.
        let refresh = if enabled {
            (began + QUIET).min(until)
        } else {
            until
        };
        tokio::select! {
            biased;
            _ = async { let _ = closing.wait_for(|closing| *closing).await; } => return Err(StatusCode::SERVICE_UNAVAILABLE),
            _ = sleep_until(refresh) => {}
            () = changed(&mut wake, reading.rested, (began + PACE).min(until), first_chart) => {}
        }
        reading = Reading::shared(&state, &mut wake, None)
            .await
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    }
}

async fn changed(
    wake: &mut tokio::sync::watch::Receiver<u64>,
    rested: Instant,
    due: Instant,
    first_chart: Option<impl Fn() -> bool>,
) {
    let _ = wake.changed().await;
    // [sessions.live] The meter can finish between two unrelated updates.
    // Wait for this pane's bars, respecting the shared snapshot's deadline.
    if let Some(ready) = first_chart
        && rested < due
        && matches!(
            tokio::time::timeout_at(due, wake.wait_for(|_| ready())).await,
            Ok(Ok(_))
        )
    {
        sleep_until(rested).await;
        return;
    }
    sleep_until(due).await;
}

fn current(state: &DaemonState, wrapper: &str, pid: u32, data: &Details) -> bool {
    let row = &data.session;
    state
        .with_tasks(|tasks| {
            tasks.by_id(&row.id).is_some_and(|task| {
                task.session_id.as_ref().is_some_and(|id| id.0 == wrapper)
                    && task.host_id.as_ref() == Some(state.host_id())
                    && task.pid == Some(pid)
                    && task.created_at_secs == row.started
                    && !task.uses_connection()
                    && task
                        .rex_block
                        .as_deref()
                        .is_some_and(|block| !block.is_empty())
                    && !matches!(task.state, TaskState::Exited | TaskState::Failed)
                    && vapor_proto::missions::mission_of(task)
                        == row.mission.as_deref().zip(row.role)
            })
        })
        .unwrap_or(false)
}

// [sessions.live] A change to an unrelated pane can arrive before the chart.
// Neither should force Home to read the same snapshot twice.
#[tokio::test(start_paused = true)]
async fn the_first_chart_can_interrupt_the_pane_pause() {
    use std::cell::Cell;
    use tokio::time::timeout;

    let (tx, mut wake) = tokio::sync::watch::channel(0);
    let start = Instant::now();
    let tick = Duration::from_millis(20);
    let ready = Cell::new(false);
    let mut wait = Box::pin(changed(
        &mut wake,
        start + tick * 3,
        start + PACE,
        Some(|| ready.get()),
    ));
    tx.send_replace(1);
    assert!(timeout(tick, &mut wait).await.is_err());
    ready.set(true);
    tx.send_replace(2);
    assert!(timeout(tick, &mut wait).await.is_err());
    timeout(tick * 2, &mut wait).await.expect("first chart");
    drop(wait);
    let start = Instant::now();
    tx.send_replace(3);
    changed(&mut wake, start, start + PACE, Some(|| false)).await;
    assert!(start.elapsed() >= PACE);
}

/// Home limits the size of each mission in its shared feed. Read the
/// complete brief for this pane only, at the same revision as the preview.
fn whole(state: &DaemonState, data: &mut Details, log_through: Option<u64>, home: &Home) {
    let Some(m) = &mut data.mission else { return };
    let Ok(db) = state.vapor_store() else { return };
    data.log = super::missions::complete(&db, m, log_through, home, |id, brief| {
        // Use only assignments whose sessions Home associated with
        // this mission in both directions. Names need not be unique.
        if id == data.session.id && data.session.role == Some(Role::Worker) {
            data.assignment = Some(brief.to_owned());
        } else if let Some(member) = data.members.iter_mut().find(|s| !s.chat && s.id == id) {
            member.assignment = Some(brief.to_owned());
        }
    });
}

pub(super) fn project(home: &Home, id: &str, expanded: bool) -> Option<Details> {
    let mut session = home.session(id)?.clone();
    if session.finished() || session.cut_off || session.state == SessionState::Closed {
        return None;
    }
    let login = session.login.take();
    let login = home
        .usage
        .logins
        .iter()
        .find(|l| login.as_ref() == Some(&l.id) && l.client == session.client);
    let login_code = login.map(|l| l.code.clone()).unwrap_or_default();
    let limits = login
        .into_iter()
        .flat_map(|l| &l.windows)
        .filter(|w| {
            (w.only.is_none() || w.only == session.family)
                && (w.families.is_empty()
                    || session.family.is_some_and(|f| w.families.contains(&f)))
        })
        .map(|w| Limit {
            name: w.name.clone(),
            left: w.left,
            resets: w.resets,
        })
        .collect();
    session.archive_revision = None;

    let mut matching = home.chapters.iter().rev().filter(|c| c.session == id);
    let count = if expanded { usize::MAX } else { 1 };
    let chapters = matching.by_ref().take(count).cloned().collect();
    let earlier = matching.count();

    // Check both directions. A previous chat or worker can outlive its
    // assignment. Its own summary stays, the mission's records do not.
    let mission = home.missions.iter().find(|m| {
        session.mission.as_ref() == Some(&m.id)
            && match session.role {
                Some(Role::Chat) => m.chat.as_deref() == Some(id),
                Some(Role::Worker) => m.workers.contains(&session.id),
                None => false,
            }
    });
    let members = mission
        .into_iter()
        .flat_map(|m| {
            m.chat.iter().chain(&m.workers).filter_map(move |other| {
                let member = home.session(other)?;
                let chat = m.chat.as_ref() == Some(other);
                let role = if chat { Role::Chat } else { Role::Worker };
                (member.id != id
                    && member.mission.as_ref() == Some(&m.id)
                    && member.role == Some(role))
                .then(|| Member {
                    id: member.id.clone(),
                    title: member.title.clone(),
                    assignment: None,
                    client: member.client,
                    state: member.state,
                    chat,
                })
            })
        })
        .collect();
    let own = |subject: &Subject| match subject {
        Subject::Session(key) => key == id,
        Subject::Mission(key) => mission.is_some_and(|m| &m.id == key),
    };
    let fuel = home
        .fuel
        .iter()
        .filter(|h| expanded && own(&h.subject))
        .cloned()
        .collect();
    let work_unavailable = !matches!(home.work_status, WorkStatus::Current);
    let work = home
        .work
        .iter()
        .filter(|c| !work_unavailable && own(&c.owner))
        .cloned()
        .collect();
    Some(Details {
        session,
        answered: false,
        login_code,
        agents: login.and_then(|login| login.agents),
        fuel,
        limits,
        live: Vec::new(),
        chapters,
        earlier,
        mission: mission.cloned(),
        mission_needs_you: mission.is_some_and(|m| m.request(&home.needs).is_some()),
        log: None,
        assignment: None,
        members,
        work,
        work_unavailable,
    })
}

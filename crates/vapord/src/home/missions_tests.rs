// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use axum::body::{Body, to_bytes};
use axum::http::StatusCode;
use serde_json::json;
use tower::ServiceExt;
use vapor_core::missions::{Folder, Full, Login, Outcome, Room, Seen, View};
use vapor_proto::home::Client;
use vapor_proto::home::NeedKind;
use vapor_proto::missions::{Edit, FACET, ManagerAnswer, Reply as Said, Request, Schedule, facet};
use vapor_proto::{
    AccountId, AdoptSessionRequest, AttachTaskRequest, EmitEventRequest, PoolEvent, ProviderKind,
    SessionId,
};

fn state() -> (tempfile::TempDir, DaemonState) {
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    state.set_local_token("person".into());
    (home, state)
}

/// A folder that is there.
fn folder(state: &DaemonState) -> String {
    state.effective_home_dir().to_str().unwrap().into()
}

async fn new_mission(state: &DaemonState, key: &str) -> String {
    let prompt = "\n## Ship 0.8\nShip it on Friday.".into();
    match start(state, key.into(), prompt, Some(folder(state))).await {
        Ok(HomeReply::Started { id }) => id,
        other => panic!("{other:?}"),
    }
}

// [sessions.live] Don't join records by folder or by a one-sided
// association. A replaced worker doesn't inherit other workers' panes.
#[tokio::test]
async fn a_pane_gets_its_chapters_and_only_its_current_missions_records() {
    use crate::home::pane::project;
    use vapor_proto::{
        home::{Chapter, FuelHistory, WorkStatus},
        work::{self, Subject},
    };

    let (_home, state) = state();
    let id = new_mission(&state, "first").await;
    let (chat, _) = session(&state, "manager", Some((&id, Role::Chat))).await;
    let (worker, _) = session(&state, "worker", Some((&id, Role::Worker))).await;
    let (other, _) = session(&state, "other", None).await;
    let mut home = crate::home::read(&state);
    let m = home.missions.iter_mut().find(|m| m.id == id).unwrap();
    m.chat = Some(chat.clone());
    m.workers = vec![worker.clone(), other.clone()];
    home.work_status = WorkStatus::Current;
    for (n, subject) in [
        Subject::Session(worker.clone()),
        Subject::Mission(id.clone()),
        Subject::Session(chat.clone()),
        Subject::Session(other.clone()),
        Subject::Mission("unrelated".into()),
    ]
    .into_iter()
    .enumerate()
    {
        home.fuel.push(FuelHistory {
            subject: subject.clone(),
            start: 1,
            step: 60,
            microfuel: vec![n as u64],
            partial: false,
            events: vec![],
        });
        home.work.push(work::Card {
            id: n as u64,
            owner: subject,
            title: n.to_string(),
            status: String::new(),
            next: String::new(),
        });
    }
    for (n, session) in [&worker, &other, &worker, &chat].into_iter().enumerate() {
        home.chapters.push(Chapter {
            session: session.clone(),
            number: n as u32 + 1,
            title: n.to_string(),
            summary: n.to_string(),
            at: n as u64,
        });
    }
    let compact = project(&home, &worker, false).unwrap();
    assert!(compact.fuel.is_empty());
    assert_eq!(compact.chapters.len(), 1);
    assert_eq!(compact.chapters[0].number, 3);
    assert_eq!(compact.earlier, 1);
    let full = project(&home, &worker, true).unwrap();
    assert_eq!(full.fuel.len(), 2);
    assert_eq!(full.fuel[0].subject, Subject::Session(worker.clone()));
    assert_eq!(full.fuel[1].subject, Subject::Mission(id.clone()));
    assert_eq!(full.chapters.len(), 2);
    assert_eq!(full.earlier, 0);
    assert_eq!(full.mission.unwrap().id, id);
    assert_eq!(full.members.len(), 1);
    assert!(full.members[0].chat);
    assert_eq!(full.work.iter().map(|c| c.id).collect::<Vec<_>>(), [0, 1]);

    home.missions
        .iter_mut()
        .find(|m| m.id == id)
        .unwrap()
        .workers
        .clear();
    let detached = project(&home, &worker, true).unwrap();
    assert!(detached.mission.is_none() && detached.members.is_empty());
    assert_eq!(detached.work.len(), 1);
    assert_eq!(detached.fuel.len(), 1);
    assert_eq!(detached.fuel[0].subject, Subject::Session(worker));
    assert_eq!(detached.chapters.len(), 2);
}

// [missions.stop] Exercise the public requests through the daemon and
// retry a lost acceptance after a different mission tries to claim the key.
#[tokio::test]
async fn a_report_links_to_one_owner_without_starting_or_reopening_work() {
    use wire::{Disposition, Priority};
    let (_home, state) = state();
    let source = new_mission(&state, "report").await;
    let owner = new_mission(&state, "fix").await;
    let other = new_mission(&state, "other").await;
    let (_, chat) = session(&state, "fix-chat", Some((&owner, Role::Chat))).await;
    let (_, worker) = session(&state, "fix-w1", Some((&owner, Role::Worker))).await;
    let finding = |mission: &String, state, detail: &str| Request::Arrange {
        mission: Some(mission.clone()),
        action: Act::Finding {
            key: "restart".into(),
            title: Some("Resume the upload".into()),
            priority: Some(Priority::P1),
            state,
            detail: detail.into(),
        },
    };
    let add = finding(&source, Disposition::Reported, "Reproduce with one retry.");
    assert!(matches!(
        ask(&state, "person", &add).await,
        Said::Mission { .. }
    ));
    for mission in [&source, &owner] {
        let pause = Request::Set {
            mission: Some(mission.clone()),
            act: MissionAct::Pause,
        };
        assert!(matches!(
            ask(&state, "person", &pause).await,
            Said::Mission { .. }
        ));
    }
    let accept = |mission: &String, keys: &[&str]| Request::Take {
        mission: Some(mission.clone()),
        from: source.clone(),
        replace_owner: None,
        keys: keys.iter().map(|s| (*s).into()).collect(),
    };
    let take = accept(&owner, &["restart"]);
    for (actor, request) in [
        (&worker[..], &take),
        (&chat, &accept(&other, &["restart"])),
        ("person", &accept(&owner, &["restart", "missing"])),
    ] {
        assert!(matches!(
            ask(&state, actor, request).await,
            Said::Refused { .. }
        ));
    }
    let Said::Mission { mission: taken } = ask(&state, &chat, &take).await else {
        panic!()
    };
    assert_eq!(taken.state, MissionState::Paused);
    assert_eq!(taken.findings["restart"].state, Disposition::Open);
    assert_eq!(taken.findings["restart"].from.as_ref(), Some(&source));
    assert!(taken.mission.check_at.is_none());
    let conflict = accept(&other, &["restart"]);
    assert!(matches!(
        ask(&state, "person", &conflict).await,
        Said::Refused { .. }
    ));
    let verified = finding(
        &owner,
        Disposition::Verified,
        "One upload after restart in run 31.",
    );
    let Said::Mission { mission: done } = ask(&state, &chat, &verified).await else {
        panic!()
    };
    assert_eq!(
        ask(&state, &chat, &take).await,
        Said::Mission { mission: done }
    );
    let show = Request::Show {
        mission: Some(source.clone()),
        log: 0,
    };
    let Said::Mission { mission: report } = ask(&state, "person", &show).await else {
        panic!()
    };
    assert_eq!(report.state, MissionState::Paused);
    assert_eq!(report.findings["restart"].to.as_ref(), Some(&owner));
    assert_eq!(report.findings["restart"].state, Disposition::Verified);
    assert!(report.findings["restart"].detail.contains("run 31"));
    let transfer = Request::Take {
        mission: Some(other.clone()),
        from: source.clone(),
        replace_owner: Some(owner.clone()),
        keys: vec!["restart".into()],
    };
    // A verified finding is not waiting for a new owner.
    assert!(matches!(
        ask(&state, "person", &transfer).await,
        Said::Refused { .. }
    ));
    let reopen = finding(&owner, Disposition::Open, "Run 32 exposed a second retry.");
    assert!(matches!(
        ask(&state, &chat, &reopen).await,
        Said::Mission { .. }
    ));
    let (_, other_chat) = session(&state, "other-chat", Some((&other, Role::Chat))).await;
    assert!(matches!(
        ask(&state, &other_chat, &transfer).await,
        Said::Refused { .. }
    ));
    let set_owner = |act| Request::Set {
        mission: Some(owner.clone()),
        act,
    };
    assert!(matches!(
        ask(&state, "person", &set_owner(MissionAct::Resume)).await,
        Said::Mission { .. }
    ));
    assert!(matches!(
        ask(&state, "person", &transfer).await,
        Said::Refused { .. }
    ));
    assert!(matches!(
        ask(&state, "person", &set_owner(MissionAct::Pause)).await,
        Said::Mission { .. }
    ));
    // Accepting new work while paused for a report must expire the
    // previous Resume action without removing the report deadline.
    pause_for_report(&state, &other);
    let before = state
        .vapor_store()
        .unwrap()
        .mission_record(&other)
        .unwrap()
        .unwrap();
    assert_eq!(before.status, Status::Paused);
    let Said::Mission { mission: moved } = ask(&state, "person", &transfer).await else {
        panic!()
    };
    assert_eq!(moved.state, MissionState::Paused);
    assert!(moved.mission.check_at.is_none());
    assert!(moved.mission.revision > before.revision);
    assert!(
        act(
            &state,
            other.clone(),
            MissionAct::ResumeAfterReport {
                revision: before.revision
            }
        )
        .await
        .is_err()
    );
    let screen = read(&state, &[], &[]);
    let card = screen.iter().find(|m| m.id == other).unwrap();
    assert_eq!(
        card.report_pause,
        Some(vapor_proto::home::ReportPause::Resume {
            revision: moved.mission.revision
        })
    );
    assert_eq!(moved.findings["restart"].from.as_ref(), Some(&source));
    assert!(moved.findings["restart"].detail.contains("Run 32"));
    assert_eq!(
        ask(&state, "person", &transfer).await,
        Said::Mission { mission: moved }
    );
    assert!(matches!(
        ask(&state, &chat, &verified).await,
        Said::Refused { .. }
    ));
    assert!(matches!(
        ask(&state, &chat, &take).await,
        Said::Refused { .. }
    ));
    let Said::Mission { mission: previous } = ask(
        &state,
        "person",
        &Request::Show {
            mission: Some(owner.clone()),
            log: 0,
        },
    )
    .await
    else {
        panic!()
    };
    assert_eq!(previous.findings["restart"].state, Disposition::Transferred);
    assert_eq!(previous.findings["restart"].to.as_ref(), Some(&other));
    let verify = finding(
        &other,
        Disposition::Verified,
        "Run 33 passed after recovery.",
    );
    assert!(matches!(
        ask(&state, &other_chat, &verify).await,
        Said::Mission { .. }
    ));
    let Said::Mission { mission: report } = ask(&state, "person", &show).await else {
        panic!()
    };
    assert_eq!(report.findings["restart"].to.as_ref(), Some(&other));
    assert_eq!(report.findings["restart"].state, Disposition::Verified);
    assert!(report.findings["restart"].detail.contains("Run 33"));
    assert!(matches!(
        ask(&state, "person", &add).await,
        Said::Refused { .. }
    ));
}

// [missions.stop] Show which findings have no owner without copying private evidence.
#[test]
fn a_stopped_report_names_the_most_urgent_unassigned_findings() {
    use wire::{Disposition, Finding, Priority};
    let mut reports = findings::Reports::default();
    let finding = |priority, title: &str, state| Finding {
        priority,
        title: title.into(),
        state,
        detail: "Private reproduction steps.".into(),
        from: None,
        to: None,
    };
    let items = [
        (
            "a".into(),
            finding(Priority::P3, "Spelling", Disposition::Reported),
        ),
        (
            "b".into(),
            finding(Priority::P1, "Duplicate upload", Disposition::Reported),
        ),
        (
            "c".into(),
            finding(Priority::P0, "Lost update", Disposition::Reported),
        ),
        (
            "d".into(),
            finding(Priority::P0, "Already fixed", Disposition::Verified),
        ),
    ];
    reports.remember(
        "audit",
        MissionState::Done,
        (Status::Paused, items.into(), Default::default()),
    );
    let lines = reports.summary("audit");
    let text = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("3 unassigned") && text.contains("1 verified"),
        "{text}"
    );
    assert!(text.contains("1 P0, 1 P1 pending"), "{text}");
    let first = text.find("Lost update").expect("highest priority");
    assert!(first < text.find("Duplicate upload").unwrap());
    assert!(text.contains("Open chat"), "{text}");
    assert!(!text.contains("Spelling") && !text.contains("Already fixed"));
    assert!(!text.contains("Private") && text.contains("vapor mission show audit"));
}

// [missions.stop] Older archives can supply evidence even when the list
// omits them. A missing or inconsistent receipt must never supply it.
#[tokio::test]
async fn a_report_links_to_evidence_beyond_the_visible_archives() {
    use wire::{Disposition, Finding, Priority};
    let (_home, state) = state();
    let owner = new_mission(&state, "old").await;
    let mut listed = state
        .vapor_store()
        .unwrap()
        .list_missions(Some(&owner), 0)
        .unwrap()
        .remove(0);
    listed.mission.status = Status::Archived;
    listed.manager = Manager {
        expected_findings: Some(wire::FindingTotals { p0: 3, p1: 21 }),
        ..Default::default()
    }
    .json();
    let (partial, _) = on_the_screen(&listed, &[], &[], str::to_string);
    assert!(partial.findings[0].text.contains("3 P0 and 21 P1"));
    let sent = Finding {
        priority: Priority::P1,
        title: "Duplicate upload".into(),
        state: Disposition::Reported,
        detail: "Retry once.".into(),
        from: None,
        to: Some(owner.clone()),
    };
    let mut reports = findings::Reports::default();
    reports.remember(
        "audit",
        MissionState::Done,
        (
            Status::Paused,
            [("retry".into(), sent.clone())].into(),
            Default::default(),
        ),
    );
    let owned = Finding {
        from: Some("audit".into()),
        to: None,
        state: Disposition::Verified,
        detail: "One upload after retry.".into(),
        ..sent.clone()
    };
    let receipt = |item| {
        Manager {
            findings: [("retry".into(), item)].into(),
            ..Default::default()
        }
        .json()
    };
    for saved in [
        "{".to_owned(),
        receipt(Finding {
            priority: Priority::P2,
            ..owned.clone()
        }),
        receipt(Finding {
            title: "Other upload".into(),
            ..owned.clone()
        }),
        receipt(Finding {
            from: None,
            ..owned.clone()
        }),
    ] {
        listed.manager = saved;
        reports.include_archives(&[&listed]);
        let (items, links, _) = reports.for_mission("audit");
        assert_eq!(items["retry"].state, Disposition::Open);
        assert!(items["retry"].detail.contains("unavailable"));
        assert!(links.is_empty());
        assert!(reports.summary("audit")[1].mission.is_none());
    }
    listed.manager = receipt(owned.clone());
    reports.include_archives(&[&listed]);
    let (items, links, _) = reports.for_mission("audit");
    assert_eq!(items["retry"].state, Disposition::Verified);
    assert_eq!(items["retry"].detail, owned.detail);
    assert_eq!(links[&owner], MissionState::Archived);
    assert_eq!(reports.summary("audit")[1].mission.as_ref(), Some(&owner));
    // The queue can show three lines. Keep the open work and its owner
    // together before listing earlier outcomes.
    let mut mixed = wire::Findings::from([("retry".into(), sent.clone())]);
    mixed.insert(
        "lost".into(),
        Finding {
            priority: Priority::P0,
            title: "Upload lost".into(),
            state: Disposition::Reported,
            to: None,
            ..sent
        },
    );
    reports.remember(
        "audit",
        MissionState::Done,
        (Status::Paused, mixed, Default::default()),
    );
    let lines = reports.summary("audit");
    assert_eq!(
        lines[0].text,
        "Current findings · 1 unassigned · 1 P0 pending"
    );
    assert_eq!(lines[1].mission.as_ref(), Some(&owner));
    assert_eq!(lines[2].text, "1 verified");
}

/// Adds a session, and returns its ID and the token that its agent has.
async fn session(state: &DaemonState, name: &str, of: Option<(&str, Role)>) -> (String, String) {
    session_at(state, name, of, 0).await
}

async fn session_at(
    state: &DaemonState,
    name: &str,
    of: Option<(&str, Role)>,
    pid: u32,
) -> (String, String) {
    let mut task = state
        .adopt_session(AdoptSessionRequest {
            pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId(name.into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/src/vapor".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    if let Some((mission, role)) = of {
        task.facets.insert(FACET.into(), facet(mission, role));
        state.vapor_store().unwrap().upsert_task(&task).unwrap();
        state.reload_tasks();
    }
    let tokens = state.tokens().issue(name, "report").unwrap().unwrap();
    (task.id, tokens.1)
}

async fn ask(state: &DaemonState, token: &str, request: &Request) -> Said {
    let response = send(state, token, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

async fn send(state: &DaemonState, token: &str, request: &Request) -> Response {
    send_from(state, token, request, None).await
}

async fn send_from(
    state: &DaemonState,
    token: &str,
    request: &Request,
    peer: Option<crate::http::Peer>,
) -> Response {
    let mut request = axum::http::Request::post(wire::ROUTE)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(serde_json::to_string(request).unwrap()))
        .unwrap();
    if let Some(peer) = peer {
        request.extensions_mut().insert(ConnectInfo(peer));
    }
    let app = crate::http::router(state.clone());
    app.oneshot(request).await.unwrap()
}

fn refused(said: &Said) -> bool {
    matches!(said, Said::Refused { .. })
}

fn log(state: &DaemonState, id: &str) -> Vec<Entry> {
    let db = state.vapor_store().unwrap();
    db.mission_log(id, 50).unwrap()
}

fn create_request(state: &DaemonState, key: Option<&str>) -> Request {
    Request::Create {
        brief: "Check the examples\nReport each failure.".into(),
        folder: folder(state),
        key: key.map(str::to_owned),
        auto_stop: None,
    }
}

// [missions.start-once] Check the same process binding as a socket connection.
#[tokio::test]
async fn a_mission_start_requires_the_callers_own_identity() {
    use crate::http::Peer;
    let (_home, state) = state();
    let pid = std::process::id();
    let (_, token) = session_at(&state, "cli", None, pid).await;
    let request = create_request(&state, None);
    for peer in [Peer::Process(1), Peer::Unknown] {
        let response = send_from(&state, &token, &request, Some(peer)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let inside = Some(Peer::Process(pid));
    let response = send_from(&state, "person", &request, inside).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(refused(&serde_json::from_slice(&body).unwrap()));
    assert!(read(&state, &[], &[]).is_empty());
    let response = send_from(&state, &token, &request, inside).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(matches!(
        serde_json::from_slice(&body).unwrap(),
        Said::Mission { .. }
    ));
}

// [missions.start-once]
#[tokio::test]
async fn shepherd_mission_retries_keep_the_first_schedule_and_the_persons_pause() {
    let (_home, state) = state();
    let (task, agent) = session(&state, "build", None).await;
    let request = |brief: &str, model: Family, every_secs| Request::Shepherd {
        folder: folder(&state),
        brief: brief.into(),
        schedule: wire::Shepherd { model, every_secs },
    };
    let start = request("Check the project.", Family::Sol, 7200);
    let (_, member) = session(&state, "worker", Some(("other", Role::Worker))).await;
    assert!(refused(&ask(&state, &member, &start).await));
    for bad in [
        request("", Family::Sol, 7200),
        request("Check.", Family::Local, 7200),
        request("Check.", Family::Sol, u64::MAX),
    ] {
        assert!(refused(&ask(&state, &agent, &bad).await));
    }
    assert!(read(&state, &[], &[]).is_empty());
    let (lost, retry) = tokio::join!(send(&state, &agent, &start), ask(&state, &agent, &start));
    assert_eq!(lost.status(), StatusCode::OK);
    let Said::Mission { mission } = retry else {
        panic!("{retry:?}")
    };
    let m = mission.mission;
    assert_eq!(log(&state, &m.id)[0].author, Author::Agent(task));
    assert_eq!(m.status, Status::Active);
    assert_eq!(m.title, "Shepherd");
    assert_eq!(m.max_workers, 1);
    assert_eq!(m.run_at, Some(m.created));
    assert_eq!(m.check_at, m.run_at);
    assert_eq!(m.every_secs, Some(7200));
    assert_eq!(m.models, [Family::Sol]);
    assert_eq!(m.effort, Some(vapor_proto::home::Effort::Low));
    assert_eq!(
        mission_choice(&state, &m),
        Started::new(Family::Sol, m.effort)
    );
    let pause = Request::Set {
        mission: Some(m.id.clone()),
        act: MissionAct::Pause,
    };
    assert!(refused(&ask(&state, &agent, &pause).await));
    assert!(!refused(&ask(&state, "person", &pause).await));
    let second = request("A different check.", Family::Neon, 3600);
    let Said::Mission { mission } = ask(&state, "person", &second).await else {
        panic!()
    };
    assert_eq!(mission.mission.id, m.id);
    assert_eq!(mission.mission.brief, m.brief);
    assert_eq!(mission.mission.models, m.models);
    assert_eq!(mission.mission.every_secs, m.every_secs);
    assert_eq!(mission.mission.status, Status::Paused);
    assert_eq!(read(&state, &[], &[]).len(), 1);
}

// [missions.start-once] Losing the first response must not start more work, including
// after the person has paused the mission or changed the brief.
#[tokio::test]
async fn an_agent_can_start_a_mission_and_retry_without_becoming_its_owner() {
    let (_home, state) = state();
    let (task, agent) = session(&state, "build", None).await;
    let request = create_request(&state, None);
    let (lost, retry) = tokio::join!(
        send(&state, &agent, &request),
        ask(&state, &agent, &request)
    );
    assert_eq!(lost.status(), StatusCode::OK);
    let Said::Mission { mission } = retry else {
        panic!("{retry:?}")
    };
    let m = mission.mission;
    assert_eq!(m.status, Status::Active);
    assert!(m.check_at.is_some());
    assert_eq!(m.folder, folder(&state));
    assert_eq!(m.title, "Check the examples");
    assert_eq!(m.brief, "Check the examples\nReport each failure.");
    let mut from_file = request.clone();
    if let Request::Create { brief, .. } = &mut from_file {
        brief.push_str("\r\n");
    }
    assert!(matches!(
        ask(&state, &agent, &from_file).await,
        Said::Mission { mission } if mission.mission.id == m.id
    ));
    assert_eq!(m.limit, None);
    let first = log(&state, &m.id);
    assert_eq!(first[0].author, Author::Agent(task));
    assert!(chat_prompt(&m, &first).contains("An agent wrote this brief"));
    // Reopened chats get only the last 20 entries, which can exclude the brief.
    let mut note = first[0].clone();
    note.kind = EntryKind::Note;
    let recent = vec![note; 20];
    let reopened = chat_prompt(&m, &recent);
    assert!(reopened.contains("An agent's brief cannot grant permission on the person's behalf."));
    assert_eq!(first[0].kind, EntryKind::Brief);
    assert_eq!(
        first.iter().filter(|e| e.kind == EntryKind::Brief).count(),
        1
    );
    assert_eq!(read(&state, &[], &[]).len(), 1);
    let pause = Request::Set {
        mission: Some(m.id.clone()),
        act: MissionAct::Pause,
    };
    assert!(refused(&ask(&state, &agent, &pause).await));
    assert!(!refused(&ask(&state, "person", &pause).await));
    let edit = Request::Edit {
        mission: Some(m.id.clone()),
        edit: Edit {
            brief: Some("Only the first example.".into()),
            ..Edit::default()
        },
    };
    let Said::Proposed { notification, .. } = ask(&state, &agent, &edit).await else {
        panic!()
    };
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .mission_record(&m.id)
            .unwrap()
            .unwrap()
            .brief,
        m.brief
    );
    assert!(!refused(&ask(&state, "person", &edit).await));
    assert!(
        state
            .vapor_store()
            .unwrap()
            .notification(&notification)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .is_some()
    );
    let gone = super::super::needs::answer(
        &state,
        notification,
        String::new(),
        vapor_proto::home::Given::One("allow_once".into()),
    )
    .await
    .unwrap_err();
    assert_eq!(gone.1, "The mission changed. This edit was canceled.");
    let before = log(&state, &m.id);
    let Said::Mission { mission } = ask(&state, &agent, &request).await else {
        panic!()
    };
    assert_eq!(mission.mission.id, m.id);
    assert_eq!(mission.mission.status, Status::Paused);
    assert_eq!(mission.mission.brief, "Only the first example.");
    assert_eq!(log(&state, &m.id), before);
    let another = create_request(&state, Some("second"));
    let Said::Mission { mission } = ask(&state, &agent, &another).await else {
        panic!()
    };
    assert_ne!(mission.mission.id, m.id);
    assert!(
        matches!(ask(&state, &agent, &another).await, Said::Mission { mission: again } if again.mission.id == mission.mission.id)
    );
    let (_, other) = session(&state, "different", None).await;
    assert!(matches!(
        ask(&state, &other, &request).await,
        Said::Mission { .. }
    ));
    assert!(matches!(
        ask(&state, "person", &request).await,
        Said::Mission { .. }
    ));
    assert_eq!(read(&state, &[], &[]).len(), 4);
}

// [missions.start-once] Only a running ordinary session has this additional operation.
#[tokio::test]
async fn no_recursive_starts_or_stale_session_identity() {
    let (_home, state) = state();
    let request = create_request(&state, None);
    for (name, role) in [("chat", Role::Chat), ("worker", Role::Worker)] {
        let (_, token) = session(&state, name, Some(("m-parent", role))).await;
        assert!(refused(&ask(&state, &token, &request).await));
    }
    let (_, missing) = state.tokens().issue("gone", "report").unwrap().unwrap();
    assert!(refused(&ask(&state, &missing, &request).await));
    let (id, agent) = session(&state, "ordinary", None).await;
    let (wrapper, _) = state.tokens().issue("ordinary", "report").unwrap().unwrap();
    assert!(refused(&ask(&state, &wrapper, &request).await));
    for status in [TaskState::Exited, TaskState::Failed] {
        let mut task = state.get_task(&id).unwrap();
        task.state = status;
        state.hold_tasks().upsert(task);
        assert!(refused(&ask(&state, &agent, &request).await));
    }
    let mut task = state.get_task(&id).unwrap();
    task.state = TaskState::Working;
    task.facets.insert(FACET.into(), json!({}));
    state.hold_tasks().upsert(task);
    assert!(refused(&ask(&state, &agent, &request).await));
    assert!(read(&state, &[], &[]).is_empty());
}

#[tokio::test]
async fn starting_requires_one_live_session_even_during_a_login_switch() {
    let (_home, state) = state();
    let (id, token) = session(&state, "editor", None).await;
    let mut other = state.get_task(&id).unwrap();
    other.id = "earlier".into();
    other.updated_at_secs = 0;
    other
        .facets
        .insert(FACET.into(), facet("parent", Role::Worker));
    state.hold_tasks().upsert(other.clone());
    let request = create_request(&state, None);
    assert!(refused(&ask(&state, &token, &request).await));
    other.state = TaskState::Exited;
    other.updated_at_secs = u64::MAX;
    state.hold_tasks().upsert(other);
    assert!(matches!(
        ask(&state, &token, &request).await,
        Said::Mission { .. }
    ));
}

#[tokio::test]
async fn a_session_running_under_a_worker_cannot_start_another_mission() {
    let (_home, state) = state();
    let pid = std::process::id();
    let parent = vapor_os::peer::parent_pid(pid).unwrap();
    session_at(&state, "outer", Some(("parent", Role::Worker)), parent).await;
    let (_, token) = session_at(&state, "inner", None, pid).await;
    let inside = Some(crate::http::Peer::Process(pid));
    let response = send_from(&state, &token, &create_request(&state, None), inside).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(refused(&serde_json::from_slice(&body).unwrap()));
    assert!(read(&state, &[], &[]).is_empty());
}

#[tokio::test]
async fn a_retry_can_read_its_mission_after_the_original_folder_moves() {
    let (_home, state) = state();
    let (_, token) = session(&state, "editor", None).await;
    let dir = tempfile::tempdir().unwrap();
    let request = Request::Create {
        brief: "Check the examples".into(),
        folder: dir.path().to_str().unwrap().into(),
        key: None,
        auto_stop: None,
    };
    let Said::Mission { mission } = ask(&state, &token, &request).await else {
        panic!()
    };
    drop(dir);
    let Said::Mission { mission: retry } = ask(&state, &token, &request).await else {
        panic!()
    };
    assert_eq!(mission.mission.id, retry.mission.id);
}

#[tokio::test]
async fn malformed_create_requests_leave_no_mission() {
    let (_home, state) = state();
    let (_, token) = session(&state, "ordinary", None).await;
    for request in [
        Request::Create {
            brief: "Run the examples with DB_PASSWORD=hunter2.".into(),
            folder: folder(&state),
            key: None,
            auto_stop: None,
        },
        Request::Create {
            brief: " ".into(),
            folder: folder(&state),
            key: None,
            auto_stop: None,
        },
        Request::Create {
            brief: "Review".into(),
            folder: "relative".into(),
            key: None,
            auto_stop: None,
        },
        create_request(&state, Some("")),
        create_request(&state, Some("bad/key")),
        create_request(&state, Some(&"k".repeat(129))),
    ] {
        assert!(refused(&ask(&state, &token, &request).await));
    }
    assert!(read(&state, &[], &[]).is_empty());
}

#[tokio::test]
async fn the_same_key_starts_one_mission_also_when_its_chat_cannot_open() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    assert_eq!(new_mission(&state, "k").await, id);
    let missions = read(&state, &[], &[]);
    let [mission] = missions.as_slice() else {
        panic!("{missions:?}")
    };
    assert_eq!(mission.title, "Ship 0.8");
    assert_eq!(mission.state, MissionState::Resting);
    assert!(mission.next_check.is_some());
    // There is no login here to open it with.
    let kinds: Vec<_> = mission.log.iter().map(|l| l.kind).collect();
    assert_eq!(kinds, [LogKind::Problem, LogKind::Brief]);
}

#[tokio::test]
async fn a_mission_needs_a_folder_that_is_there() {
    let (_home, state) = state();
    let gone = "/no/such/folder";
    let prompt = || "Ship it.".to_owned();
    let no = start(&state, "k".into(), prompt(), Some(gone.into())).await;
    let words = "There is no folder /no/such/folder.";
    assert_eq!(no.unwrap_err(), No::new(Refusal::Failed, words));
    assert!(read(&state, &[], &[]).is_empty());

    let id = new_mission(&state, "k").await;
    let edit = |folder: &str| Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            folder: Some(folder.into()),
            ..Edit::default()
        },
    };
    let said = ask(&state, "person", &edit(gone)).await;
    assert_eq!(said, Said::Refused { say: words.into() });
    assert_eq!(read(&state, &[], &[])[0].folder, folder(&state));
    assert!(!refused(&ask(&state, "person", &edit("/")).await));
    assert_eq!(read(&state, &[], &[])[0].folder, "/");
}

#[tokio::test]
async fn a_chat_takes_the_new_title_of_its_mission() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let (chat, token) = session(&state, "talk", Some((&id, Role::Chat))).await;
    let edit = Request::Edit {
        mission: None,
        edit: Edit {
            title: Some("Release on Friday".into()),
            ..Edit::default()
        },
    };
    assert!(!refused(&ask(&state, &token, &edit).await));
    assert_eq!(state.get_task(&chat).unwrap().title, "Release on Friday");
}

#[tokio::test]
async fn looking_at_an_archived_mission_starts_nothing() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let (own, _) = session(&state, "talk", Some((&id, Role::Chat))).await;
    let (worker, _) = session(&state, "work", Some((&id, Role::Worker))).await;
    let shown = || read(&state, &[], &[]).remove(0);
    for open in [&id, &own] {
        act(&state, id.clone(), MissionAct::Archive).await.unwrap();
        assert_eq!(chat(&state, worker.clone()).await.unwrap(), worker);
        assert_eq!(shown().state, MissionState::Archived);

        assert_eq!(chat(&state, open.clone()).await.unwrap(), own);
        let now = shown();
        assert_eq!((now.state, now.next_check), (MissionState::Paused, None));
        assert!(now.status.contains("so it is paused"), "{now:?}");
    }
    assert_eq!(chat(&state, "other".into()).await.unwrap(), "other");
}

#[tokio::test]
async fn only_the_person_and_its_own_chat_change_a_mission() {
    let (_home, state) = state();
    let one = new_mission(&state, "a").await;
    let two = new_mission(&state, "b").await;
    let (_, chat) = session(&state, "s1", Some((&one, Role::Chat))).await;
    let (_, worker) = session(&state, "s2", Some((&one, Role::Worker))).await;
    let (_, neighbour) = session(&state, "s3", Some((&two, Role::Chat))).await;
    let (_, stranger) = session(&state, "s4", None).await;

    let named = Some(one.clone());
    let changes = [
        Request::Set {
            mission: named.clone(),
            act: MissionAct::Pause,
        },
        Request::Edit {
            mission: named.clone(),
            edit: Edit {
                title: Some("Mine".into()),
                ..Edit::default()
            },
        },
        Request::StartWorker {
            mission: named.clone(),
            brief: "Do more.".into(),
            model: None,
            effort: None,
        },
    ];
    let before = state.vapor_store().unwrap().mission_record(&one).unwrap();
    for request in &changes {
        for token in [&worker, &neighbour, &stranger] {
            let result = ask(&state, token, request).await;
            if token == &stranger && matches!(request, Request::Edit { .. }) {
                assert!(matches!(result, Said::Proposed { .. }));
            } else {
                assert!(refused(&result), "{request:?}");
            }
        }
    }
    let after = state.vapor_store().unwrap().mission_record(&one).unwrap();
    assert_eq!(after, before);
    for token in [chat.as_str(), "person"] {
        for request in &changes[..2] {
            let said = ask(&state, token, request).await;
            assert!(matches!(said, Said::Mission { .. }), "{said:?}");
        }
    }

    // Everybody on this computer may look, with a token.
    let look = Request::Show {
        mission: named,
        log: 5,
    };
    assert!(!refused(&ask(&state, &stranger, &look).await));
    let nobody = send(&state, "wrong", &look).await;
    assert_eq!(nobody.status(), StatusCode::UNAUTHORIZED);
}

// [missions.limit]
#[tokio::test]
async fn a_chat_that_wants_a_higher_limit_asks_the_person_and_changes_nothing() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let (_, chat) = session(&state, "talk", Some((&id, Role::Chat))).await;
    let set = |limit| Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            limit: Some(limit),
            ..Edit::default()
        },
    };
    let limit = || read(&state, &[], &[])[0].limit;
    for fuel in [500, 400] {
        let said = ask(&state, &chat, &set(Limit::Fuel(fuel))).await;
        assert!(!refused(&said), "{said:?}");
        assert_eq!(limit(), Some(fuel));
    }
    let raise = |fuel| (Limit::Fuel(fuel), "Raise it to 1,500");
    for (more, choice) in [raise(1_500), (Limit::Off, "Take the limit away")] {
        let said = ask(&state, &chat, &set(more)).await;
        let Said::Refused { say } = said else {
            panic!("{said:?}")
        };
        assert!(say.contains("Vapor asks them now"), "{say}");
        assert_eq!(limit(), Some(400));
        let mut needs = crate::home::needs::read(&state);
        needs.retain(|need| need.text.contains("The limit is 400 fuel."));
        let [need] = &needs[..] else {
            panic!("{needs:?}")
        };
        assert_eq!(need.mission.as_ref(), Some(&id));
        let vapor_proto::home::Reply::One { answers } = &need.reply else {
            panic!("{need:?}")
        };
        let answers: Vec<_> = answers.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(answers, [choice, "Keep 400", "Other…"]);
    }
    assert!(!refused(&ask(&state, "person", &set(Limit::Off)).await));
    assert_eq!(limit(), None);
}

// [missions.recover] A rate limit and a rejected reply can coincide.
#[tokio::test]
async fn an_action_limit_explains_the_wait_without_showing_client_text() {
    let (_home, state) = state();
    let id = new_mission(&state, "many").await;
    let mut listed = state
        .vapor_store()
        .unwrap()
        .list_missions(Some(&id), 0)
        .unwrap()
        .remove(0);
    let original = "At the hourly limit of six turns.";
    listed.mission.status_line = original.into();
    let mut manager = Manager::default();
    let error = "More than 12 actions.";
    for (status, failures, why, explain) in [
        (Status::Active, 1, error, true),
        (Status::Active, 1, "private log line", false),
        (Status::Paused, 1, error, false),
        (Status::Archived, 1, error, false),
        (Status::Active, 0, error, false),
    ] {
        listed.mission.status = status;
        manager.trouble.failed = failures;
        manager.trouble.why = why.into();
        listed.manager = manager.json();
        let (cli, _, _) = for_display(&listed, &[], &[]);
        let (row, _) = on_the_screen(&listed, &[], &[], str::to_string);
        for text in [&cli.status_line, &row.status] {
            assert_eq!(text.contains("more than 12 actions"), explain, "{text}");
            assert_eq!(text.contains("None ran"), explain, "{text}");
            assert!(!text.contains("retry") && !text.contains("retries"));
            assert!(text.contains(original) && !text.contains("private log line"));
        }
        assert_eq!(rejected_action_limit(&cli, &manager), explain.then_some(12));
        assert_eq!(listed.mission.status_line, original);
        assert_eq!(cli.check_at, listed.mission.check_at);
    }
}

// [missions.list] [missions.stop]
#[tokio::test]
async fn an_unconfirmed_result_is_not_done_on_the_screen_or_in_the_cli() {
    let (_home, state) = state();
    let id = new_mission(&state, "pending").await;
    let mut listed = state
        .vapor_store()
        .unwrap()
        .list_missions(Some(&id), 0)
        .unwrap()
        .remove(0);
    listed.mission.auto_stop = Some(Default::default());
    listed.mission.done = true;
    listed.mission.status_line = "All done.".into();
    let (cli, _, _) = for_display(&listed, &[], &[]);
    assert!(!cli.done);
    let (row, _) = on_the_screen(&listed, &[], &[], str::to_string);
    assert_ne!(row.state, MissionState::Done);
    assert!(!row.status.contains("All done."));
    assert_eq!(listed.mission.status_line, "All done.");
}

// [queue.first] [queue.unsure]
#[tokio::test]
async fn a_worker_dialog_identifies_its_mission_without_claiming_an_answer() {
    use vapor_proto::{AttentionKind, SessionActivity, TaskAttention};
    let (_home, state) = state();
    let id = new_mission(&state, "dialog").await;
    let title = state
        .vapor_store()
        .unwrap()
        .mission_record(&id)
        .unwrap()
        .unwrap()
        .title;
    let (worker, _) = session(&state, "worker", Some((&id, Role::Worker))).await;
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("worker".into()),
        activity: SessionActivity::NeedsYou,
        attention: Some(TaskAttention {
            kind: AttentionKind::Question,
            message: "Check the session for a request".into(),
            since_secs: 1,
        }),
        detail: None,
    });
    let home = crate::home::read(&state);
    let need = home
        .needs
        .iter()
        .find(|n| n.session.as_ref() == Some(&worker))
        .unwrap();
    assert_eq!(need.mission.as_ref(), Some(&id));
    assert_eq!(need.kind, NeedKind::CheckSession);
    assert!(need.from.contains(&title), "{}", need.from);
    assert_eq!(need.reply, vapor_proto::home::Reply::Pane);
    assert_eq!(
        home.missions.iter().find(|m| m.id == id).unwrap().state,
        MissionState::NeedsYou
    );

    // [missions.stop] Keep the stored pause even if a worker has a question.
    for (act, expected) in [
        (MissionAct::Pause, MissionState::Paused),
        (MissionAct::Resume, MissionState::NeedsYou),
    ] {
        let request = Request::Set {
            mission: Some(id.clone()),
            act,
        };
        let Said::Mission { mission } = ask(&state, "person", &request).await else {
            panic!("the mission should accept a change from the person");
        };
        assert_eq!(mission.state, expected);
        assert!(mission.mission.auto_stop.is_none());
        assert_eq!(
            mission.mission.check_at.is_none(),
            expected == MissionState::Paused
        );
        assert_eq!(mission.progress.as_ref().unwrap()["open_request"], true);
    }

    // [sessions.live] A mission chat can show that a worker needs an
    // answer without receiving that worker's prompt or controls.
    let (chat, _) = session(&state, "dialog-chat", Some((&id, Role::Chat))).await;
    let mut pane_home = crate::home::read(&state);
    let m = pane_home.missions.iter_mut().find(|m| m.id == id).unwrap();
    m.chat = Some(chat.clone());
    m.workers = vec![worker.clone()];
    m.state = MissionState::Paused;
    m.next_check = None;
    let mut question = need.clone();
    question.from = "Private worker request".into();
    for expanded in [false, true] {
        pane_home.needs = vec![question.clone()];
        let project = |h: &Home| crate::home::pane::project(h, &chat, expanded).unwrap();
        let pending = project(&pane_home);
        assert!(pending.mission_needs_you);
        let encoded = serde_json::to_string(&pending).unwrap();
        assert!(!encoded.contains("Private worker request"));
        assert!(
            crate::home::pane::project(&pane_home, &worker, expanded)
                .unwrap()
                .mission_needs_you
        );
        pane_home.needs.clear();
        let cleared = project(&pane_home);
        assert!(!cleared.mission_needs_you);
        assert_eq!(cleared.mission, pending.mission);
        let old = serde_json::to_string(&cleared).unwrap();
        assert!(!old.contains("mission_needs_you"));
        assert_eq!(
            serde_json::from_str::<vapor_proto::below::Details>(&old).unwrap(),
            cleared
        );
        pane_home.needs = vec![question.clone()];
        pane_home.needs[0].kind = NeedKind::Review;
        assert!(!project(&pane_home).mission_needs_you);
        // [queue.person-answers] The worker owes the next response.
        let mut waiting = question.clone();
        waiting.kind = NeedKind::Question;
        waiting.decision = Some(vapor_proto::home::Decision {
            comparison: true,
            original: None,
            requested: true,
        });
        assert!(waiting.waiting_for_info());
        pane_home.needs = vec![waiting];
        assert!(!project(&pane_home).mission_needs_you);
        pane_home.needs.push(question.clone());
        assert!(project(&pane_home).mission_needs_you);
        pane_home.needs.truncate(1);
        pane_home.needs[0] = question.clone();
        pane_home.needs[0].mission = Some("other".into());
        assert!(!project(&pane_home).mission_needs_you);
    }
    pane_home.needs = vec![question];
    pane_home
        .missions
        .iter_mut()
        .find(|m| m.id == id)
        .unwrap()
        .chat = None;
    let detached = crate::home::pane::project(&pane_home, &chat, true).unwrap();
    assert!(detached.mission.is_none() && !detached.mission_needs_you);
}

#[tokio::test]
async fn a_mission_at_its_limit_says_until_when() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let mission = state.vapor_store().unwrap().mission_record(&id);
    let until = Some(DaemonState::now_secs() + 2 * 24 * 60 * 60);
    let full = json!({"limit": {"full": {"limit": 1_500, "until": until}}});
    let mut listed = Listed {
        incomplete: false,
        reports: Vec::new(),
        mission: MissionRecord {
            limit: Some(1_500),
            status_line: "Two tests are left.".into(),
            ..mission.unwrap().unwrap()
        },
        manager: full.to_string(),
        log: Vec::new(),
    };
    let shows = |listed: &Listed| on_the_screen(listed, &[], &[], |id| id.into()).0;
    let mission = shows(&listed);
    assert_eq!(mission.limit, Some(1_500));
    assert_eq!(mission.state, MissionState::WaitingForUsage { until });
    let words = mission.status;
    assert!(
        words.starts_with("At its limit of 1,500 fuel until ")
            && words.ends_with("day. Two tests are left."),
        "{words}"
    );
    listed.mission.status = Status::Paused;
    assert_eq!(shows(&listed).status, "Two tests are left.");
}

/// Looks at a mission until nothing changes, with a login that has room, and returns how many
/// turns its manager has begun. With `answer`, the turn that runs ends, and rests until then.
fn look(db: &VaporStore, id: &str, now: Secs, mut answer: Option<Secs>) -> u64 {
    loop {
        let found = db.managed_mission(id).unwrap().unwrap();
        let manager = Manager::decode(&found.manager).unwrap();
        let turn = manager.turn.as_ref().map(|turn| turn.id);
        let view = View {
            mission: &found.mission,
            manager: &manager,
            unread: &found.unread,
            seen: &Seen {
                sessions: Default::default(),
                turn,
                room: Room::Free(Login {
                    id: AccountId("claude:work".into()),
                    client: Client::Claude,
                }),
                rex: true,
                folder: Folder::Own,
                usual: Family::Opus,
                week: None,
                count_fails: false,
            },
            now,
        };
        let step = match answer.take() {
            Some(next) => {
                let answer = ManagerAnswer {
                    totals: Some(Default::default()),
                    status: "Fine.".into(),
                    next_check: String::new(),
                    done: false,
                    actions: Vec::new(),
                };
                view.ended(turn.unwrap(), Outcome::Answer(answer, next))
            }
            None => view.look(),
        };
        let Some(step) = step else {
            return manager.turns;
        };
        // Persist the same log entries and review position as the daemon.
        let step = crate::missions::stored(&found.mission, step);
        assert!(db.step_mission("host", &step, now).unwrap());
    }
}

// [missions.stop] A committed transfer can beat an answer that is
// already on its way. Retrying the transfer must not void the new turn.
#[tokio::test]
async fn a_finding_handoff_discards_only_the_preceding_review() {
    let (_home, state) = state();
    let source = new_mission(&state, "report").await;
    let owner = new_mission(&state, "repair").await;
    let add = Request::Arrange {
        mission: Some(source.clone()),
        action: Act::Finding {
            key: "upload".into(),
            title: Some("Duplicate upload".into()),
            priority: Some(wire::Priority::P1),
            state: wire::Disposition::Reported,
            detail: "Check one retry.".into(),
        },
    };
    let Said::Mission { mission } = ask(&state, "person", &add).await else {
        panic!("could not record the finding");
    };
    let now = mission.mission.created + 120;
    let db = state.vapor_store().unwrap();
    assert_eq!(look(&db, &source, now, None), 1);
    let take = Request::Take {
        mission: Some(owner),
        from: source.clone(),
        replace_owner: None,
        keys: vec!["upload".into()],
    };
    for accepted in [false, true] {
        assert!(matches!(
            ask(&state, "person", &take).await,
            Said::Mission { .. }
        ));
        assert_eq!(look(&db, &source, now, Some(now + 86400)), 2);
        let record = db.mission_record(&source).unwrap().unwrap();
        assert_eq!(record.status_line == "Fine.", accepted);
    }
}

fn pause_for_report(state: &DaemonState, id: &str) {
    let db = state.vapor_store().unwrap();
    let at = DaemonState::now_secs() - 1;
    let edit = Edit {
        plan: Some(wire::Plan {
            report_at: Some(at),
            judge: true,
            ..Default::default()
        }),
        schedule: Some(Schedule::Every {
            secs: 3600,
            next: at + 3600,
        }),
        ..Default::default()
    };
    db.edit_mission(id, &edit, Author::Person, None, at - 120)
        .unwrap();
    assert_eq!(look(&db, id, at, None), 0);
}

// [missions.stop] Only a person looking at this report can remove its deadline.
#[tokio::test]
async fn resume_after_report_rechecks_the_caller_and_the_plan() {
    let (_home, state) = state();
    let id = new_mission(&state, "report").await;
    pause_for_report(&state, &id);
    let db = state.vapor_store().unwrap();
    let (_, chat) = session(&state, "chat", Some((&id, Role::Chat))).await;
    let report = db.mission_record(&id).unwrap().unwrap();
    assert_eq!(report.status, Status::Paused);
    let revision = report.revision;
    assert_eq!(
        read(&state, &[], &[])[0].report_pause,
        Some(vapor_proto::home::ReportPause::Resume { revision })
    );
    let action = MissionAct::ResumeAfterReport { revision };
    let request = Request::Set {
        mission: Some(id.clone()),
        act: action,
    };
    assert!(refused(&ask(&state, &chat, &request).await));
    assert!(act(&state, id.clone(), MissionAct::Resume).await.is_err());
    state.connections_only_for_test(true);
    assert!(act(&state, id.clone(), action).await.is_err());
    state.connections_only_for_test(false);
    assert_eq!(db.mission_record(&id).unwrap().unwrap(), report);
    let Said::Mission { mission } = ask(&state, "person", &request).await else {
        panic!("the report could not resume")
    };
    assert_eq!(mission.mission.status, Status::Active);
    let plan = mission.plan.as_ref().unwrap();
    assert_eq!(plan.report_at, None);
    assert!(plan.judge);
    assert_eq!(mission.mission.run_at, report.run_at);
    assert_eq!(read(&state, &[], &[])[0].report_pause, None);
    assert!(refused(&ask(&state, "person", &request).await));
    assert_eq!(db.mission_record(&id).unwrap().unwrap(), mission.mission);
}

// [missions.wait] [missions.turn] The person can ask for a review between timer ticks.
#[tokio::test]
async fn check_now_does_not_spend_a_watch_or_move_the_worker() {
    let (_home, state) = state();
    let run = DaemonState::now_secs() + 7200;
    let create = Request::CreatePlanned {
        brief: "Check a report.".into(),
        folder: folder(&state),
        key: None,
        auto_stop: None,
        require_checks: vec![],
        launch: wire::Launch {
            plan: serde_json::from_value(json!({"watches": {
                "wait": [{"key": "report", "after_secs": 3600}]
            }}))
            .unwrap(),
            schedule: Some(Schedule::Every {
                secs: 7200,
                next: run,
            }),
            ..Default::default()
        },
    };
    let Said::Mission { mission } = ask(&state, "person", &create).await else {
        panic!("could not start the timer")
    };
    let db = state.vapor_store().unwrap();
    let id = &mission.mission.id;
    let start = mission.mission.created;
    assert_eq!(look(&db, id, start, None), 0);
    let now = start + 60;
    check_now(&db, id, now).unwrap();
    check_now(&db, id, now).unwrap();
    assert_eq!(look(&db, id, now, None), 1);
    assert_eq!(look(&db, id, now, Some(now + 86400)), 1);
    let saved = db.mission_record(id).unwrap().unwrap();
    assert_eq!(saved.run_at, Some(run));
    assert_eq!(saved.check_at, Some(start + 3600));
    assert_eq!(look(&db, id, start + 3600, None), 2);
}

// [missions.wait]
#[tokio::test]
async fn asking_twice_for_a_check_is_one_check() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let db = state.vapor_store().unwrap();
    let mission = || db.mission_record(&id).unwrap().unwrap();
    let start = mission().check_at.unwrap();
    let day = 24 * 60 * 60;
    assert_eq!(look(&db, &id, start, None), 1, "the brief is new");
    let now = start + 600;
    assert_eq!(look(&db, &id, start, Some(start + day)), 1);
    assert_eq!(look(&db, &id, now, None), 1, "it rests until tomorrow");

    let before = mission();
    check_now(&db, &id, now).unwrap();
    check_now(&db, &id, now + 1).unwrap();
    let asked = mission();
    assert!(asked.check_at.is_some_and(|at| at <= now + 1));
    assert!(asked.revision > before.revision, "an older step undoes it");
    // The manager would take a turn for an entry in the log, too.
    assert_eq!(asked.last_line, before.last_line);
    assert_eq!(look(&db, &id, now + 1, None), 2);

    let running = mission();
    let no = check_now(&db, &id, now + 2);
    assert_eq!(no, Err("A check is already running.".into()));
    assert_eq!(mission(), running);
    assert_eq!(look(&db, &id, now + 2, Some(now + day)), 2);
    assert_eq!(
        look(&db, &id, now + 60, None),
        2,
        "all three were one check"
    );

    // A worker starts on schedule in the very second that the person asks.
    let run = now + 7_200;
    let edit = Edit {
        schedule: Some(Schedule::Every {
            secs: day,
            next: run,
        }),
        ..Edit::default()
    };
    db.edit_mission(&id, &edit, Author::Person, None, now + 60)
        .unwrap();
    let later = now + 600;
    assert_eq!(look(&db, &id, later, None), 3, "the edit is news");
    assert_eq!(look(&db, &id, later, Some(later + day)), 3);
    assert_eq!(mission().check_at, Some(run));
    check_now(&db, &id, run).unwrap();
    assert_eq!(look(&db, &id, run, None), 4);
}

// [missions.wait] [missions.stop]
#[tokio::test]
async fn a_policy_change_keeps_mission_inspection_pause_and_archive_available() {
    let (_home, state) = state();
    let id = new_mission(&state, "uploads").await;
    state.connections_only_for_test(true);
    let act_on = async |action| act(&state, id.clone(), action).await;
    assert!(act_on(MissionAct::CheckNow).await.is_err());
    act_on(MissionAct::Pause).await.unwrap();
    assert!(act_on(MissionAct::Resume).await.is_err());
    act_on(MissionAct::Archive).await.unwrap();
    assert!(act_on(MissionAct::Reopen).await.is_err());
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .mission_record(&id)
            .unwrap()
            .unwrap()
            .status,
        Status::Archived
    );
}

// [missions.wait]
#[tokio::test]
async fn only_the_person_asks_for_a_check_and_only_while_the_mission_is_active() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let (_, chat) = session(&state, "talk", Some((&id, Role::Chat))).await;
    let check = Request::Set {
        mission: Some(id.clone()),
        act: MissionAct::CheckNow,
    };
    let next = || read(&state, &[], &[])[0].next_check;
    let before = next();
    assert!(refused(&ask(&state, &chat, &check).await));
    assert_eq!(next(), before);
    assert!(!refused(&ask(&state, "person", &check).await));
    assert!(next() < before);

    let no = |say: &str| -> Reply { Err(No::new(Refusal::Failed, say)) };
    for (to, say) in [
        (MissionAct::Pause, "This mission is paused."),
        (MissionAct::Archive, "This mission is archived."),
    ] {
        act(&state, id.clone(), to).await.unwrap();
        let said = act(&state, id.clone(), MissionAct::CheckNow).await;
        assert_eq!(said, no(say));
        assert_eq!(next(), None);
    }
    let gone = act(&state, "m-gone".into(), MissionAct::CheckNow).await;
    assert_eq!(gone, no("This mission is gone."));
}

#[tokio::test]
async fn a_running_session_keeps_its_record() {
    let (home, state) = state();
    let attach = async |record: &str, session: &str, pid: u32| {
        let wrapper = AttachTaskRequest {
            pid,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId(session.into()),
            account_id: AccountId("claude:work".into()),
            rex_block: None,
            native_session_id: None,
        };
        state.attach_task(record, wrapper).await.is_ok()
    };
    let own = std::process::id();

    // A session from a terminal keeps it until its wrapper ends.
    let (record, _) = session(&state, "one", None).await;
    let mut wrapper = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    assert!(attach(&record, "one", wrapper.id()).await);
    assert!(!attach(&record, "two", own).await);
    drop(wrapper.stdin.take());
    wrapper.wait().unwrap();
    assert!(attach(&record, "two", own).await);

    // One that this daemon opened keeps it also when nothing runs in it.
    let (chat, _) = session(&state, "chat", Some(("m-1", Role::Chat))).await;
    let mut task = state.get_task(&chat).unwrap();
    task.facets
        .insert("vapor.initial_provider".into(), true.into());
    state.hold_tasks().upsert(task);
    assert!(!attach(&chat, "three", own).await);
    assert!(vapor_providers::mission_receipts::claim(
        home.path(),
        &chat,
        own + 1
    ));
    assert!(!attach(&chat, "three", own).await);
    assert_eq!(member(&state, "three"), Caller::Other);
    assert!(attach(&chat, "four", own + 1).await);
    assert!(matches!(member(&state, "four"), Caller::Member { .. }));
}

#[tokio::test]
async fn only_the_daemon_announces_a_change_in_the_list_of_sessions() {
    let (_home, state) = state();
    let (chat, _) = session(&state, "chat", Some(("m-1", Role::Chat))).await;
    let mut task = state.get_task(&chat).unwrap();
    task.session_id = Some(SessionId("two".into()));
    let task_id = chat.clone();
    for event in [
        PoolEvent::TaskUpdated(task),
        PoolEvent::TaskRemoved { task_id },
    ] {
        let body = serde_json::to_string(&EmitEventRequest { event }).unwrap();
        let request = axum::http::Request::post("/v1/events/emit")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let reply = crate::http::router(state.clone()).oneshot(request).await;
        assert_eq!(reply.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(member(&state, "two"), Caller::Other);
        assert!(matches!(member(&state, "chat"), Caller::Member { .. }));
    }
}

#[tokio::test]
async fn the_log_knows_who_wrote_to_it() {
    let (_home, state) = state();
    let one = new_mission(&state, "a").await;
    let two = new_mission(&state, "b").await;
    let (id, worker) = session(&state, "s1", Some((&one, Role::Worker))).await;
    let (_, neighbour) = session(&state, "s2", Some((&two, Role::Chat))).await;
    let (_, stranger) = session(&state, "s3", None).await;
    let write = |to: Option<&String>, text: &str| Request::Log {
        to: to.cloned(),
        kind: EntryKind::Result,
        text: text.into(),
        key: text.into(),
    };
    let before = log(&state, &one).len();
    // A worker names no mission, and sending twice writes once.
    for _ in 0..2 {
        let said = ask(&state, &worker, &write(None, "Tests pass.")).await;
        assert!(matches!(said, Said::Logged { .. }), "{said:?}");
    }
    ask(&state, &neighbour, &write(Some(&one), "Please wait.")).await;
    ask(&state, "person", &write(Some(&one), "Go on.")).await;
    assert!(refused(
        &ask(&state, &stranger, &write(Some(&one), "Stop.")).await
    ));
    let new: Vec<_> = log(&state, &one)
        .into_iter()
        .skip(before)
        .map(|e| (e.author, e.kind, e.text, e.session.as_deref() == Some(&id)))
        .collect();
    assert_eq!(
        new,
        [
            (
                Author::Worker,
                EntryKind::Result,
                "Tests pass.".into(),
                true
            ),
            (
                Author::Mission(two),
                EntryKind::Message,
                "Please wait.".into(),
                false
            ),
            (Author::Person, EntryKind::Message, "Go on.".into(), false),
        ]
    );
}

#[tokio::test]
async fn a_command_without_a_mission_says_how_to_name_one() {
    let (_home, state) = state();
    new_mission(&state, "k").await;
    // This is how somebody asks for the log of a mission, whose ID is the text here.
    let log = Request::Log {
        to: None,
        kind: EntryKind::Note,
        text: "m-0a1b2c3d".into(),
        key: "a".into(),
    };
    let stop = Request::StopWorker {
        mission: None,
        worker: "w1".into(),
    };
    let show = Request::Show {
        mission: None,
        log: 0,
    };
    for (request, how) in [
        (log, "with --to. `vapor mission show`"),
        (stop, "with --mission. `vapor mission list`"),
        (show, "the mission. `vapor mission list`"),
    ] {
        let Said::Refused { say } = ask(&state, "person", &request).await else {
            panic!("{request:?}");
        };
        assert!(say.contains(how), "{say}");
    }
}

#[tokio::test]
async fn a_title_finds_its_mission_when_only_one_has_it() {
    let (_home, state) = state();
    let one = new_mission(&state, "a").await;
    let show = Request::Show {
        mission: Some("ship 0.8".into()),
        log: 0,
    };
    assert!(!refused(&ask(&state, "person", &show).await));
    new_mission(&state, "b").await;
    assert!(refused(&ask(&state, "person", &show).await));
    act(&state, one, MissionAct::Archive).await.unwrap();
    assert!(!refused(&ask(&state, "person", &show).await));
    let list = |all| Request::List {
        all,
        summary: false,
    };
    for (all, count) in [(false, 1), (true, 2)] {
        let Said::Missions { missions } = ask(&state, "person", &list(all)).await else {
            panic!("the list comes back");
        };
        assert_eq!(missions.len(), count);
    }
}

#[test]
fn the_screen_gets_the_start_of_each_line_and_a_name_for_who_wrote_it() {
    let entry = |author, session: Option<&str>, text: &str| Entry {
        seq: 1,
        at: 5,
        author,
        kind: EntryKind::Note,
        text: text.into(),
        session: session.map(Into::into),
        key: None,
    };
    let long = "ä".repeat(BRIEF + 1);
    let mission = MissionRecord {
        id: "m-1".into(),
        title: "Ship 0.8".into(),
        brief: long.clone(),
        folder: "/src".into(),
        status: Status::Paused,
        status_line: long.clone(),
        done: false,
        check_at: None,
        every_secs: None,
        run_at: None,
        chat: None,
        max_workers: 4,
        effort: None,
        models: Vec::new(),
        limit: None,
        checks: None,
        auto_stop: None,
        read_to: 0,
        last_line: 3,
        revision: 1,
        brief_revision: 1,
        created: 1,
        updated: 1,
    };
    let mut listed = Listed {
        incomplete: false,
        reports: Vec::new(),
        mission,
        manager: "{}".into(),
        log: vec![
            entry(Author::Mission("m-2".into()), None, "Hello."),
            entry(Author::Worker, Some("m-1-w2-resume-9"), "Half done."),
            entry(Author::Worker, Some("run-7"), &long),
        ],
    };
    let (mission, _) = on_the_screen(&listed, &[], &[], |id| format!("title of {id}"));
    let by: Vec<_> = mission.log.iter().map(|l| l.by.as_str()).collect();
    assert_eq!(by, ["Worker", "Worker 2", "title of m-2"], "newest first");
    for (text, most) in [
        (&mission.brief, BRIEF),
        (&mission.status, WORDS),
        (&mission.log[0].text, WORDS),
    ] {
        assert_eq!(text.chars().count(), most + 1);
        assert!(text.ends_with("ä…"));
    }
    // An archived mission sends less.
    listed.mission.status = Status::Archived;
    listed.log.extend(listed.log.clone());
    let (mission, _) = on_the_screen(&listed, &[], &[], |id| id.into());
    assert_eq!(mission.brief.chars().count(), WORDS + 1);
    assert_eq!(mission.log.len(), 3);
}

#[tokio::test]
async fn a_chat_is_told_what_state_its_mission_is_in() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let db = state.vapor_store().unwrap();
    let prompt = |log: &[Entry]| chat_prompt(&db.mission_record(&id).unwrap().unwrap(), log);
    let said = Entry {
        seq: 9,
        kind: EntryKind::Message,
        text: "Go on.".into(),
        ..log(&state, &id).remove(0)
    };
    let entries: Vec<_> = log(&state, &id).into_iter().chain([said]).collect();
    let new = prompt(&entries[..1]);
    assert!(new.contains(CHAT_NEW) && new.ends_with("Ship it on Friday."));
    assert!(!new.contains("An agent wrote this brief"));
    assert!(!new.contains("The newest entries"));
    let going = prompt(&entries);
    assert!(going.contains(CHAT_GOING));
    // The names are those of `vapor mission log`. A chat that read "you" would take the
    // person's words for its own.
    assert!(going.contains("- vapor: The chat didn't open"), "{going}");
    assert!(going.contains("- person: Go on.\n"), "{going}");
    act(&state, id.clone(), MissionAct::Pause).await.unwrap();
    assert!(prompt(&entries).contains(CHAT_PAUSED));
    let mut completed = db.mission_record(&id).unwrap().unwrap();
    completed.done = true;
    completed.auto_stop = Some(Default::default());
    let result = chat_prompt(&completed, &entries);
    assert!(!result.contains(CHAT_PAUSED));
    assert!(result.contains("marked the brief complete"));
    assert!(result.contains("unassigned"));
    assert!(result.contains("vapor mission take"));
}

/// The model that reads the log can be another one than the model that wrote it.
#[tokio::test]
async fn a_session_reads_no_password_that_a_worker_saw() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let (_, worker) = session(&state, "s1", Some((&id, Role::Worker))).await;
    let (_, stranger) = session(&state, "s2", None).await;
    for (token, key, text) in [
        (worker.as_str(), "1", "It runs with DB_PASSWORD=hunter2."),
        ("person", "2", "Log in with PASSWORD=theirs."),
    ] {
        let write = Request::Log {
            to: Some(id.clone()),
            kind: EntryKind::Result,
            text: text.into(),
            key: key.into(),
        };
        ask(&state, token, &write).await;
    }
    let show = Request::Show {
        mission: Some(id.clone()),
        log: 50,
    };
    let mut seen = Vec::new();
    let readers = [
        ("person", "person"),
        ("worker", worker.as_str()),
        ("other", stranger.as_str()),
    ];
    for (who, token) in readers {
        let said = ask(&state, token, &show).await;
        let text = serde_json::to_string(&said).unwrap();
        assert!(text.contains("PASSWORD=theirs"), "{text}");
        seen.push((who, text.contains("hunter2")));
    }
    let db = state.vapor_store().unwrap();
    let chat = chat_prompt(&db.mission_record(&id).unwrap().unwrap(), &log(&state, &id));
    assert!(chat.contains("PASSWORD=theirs"), "{chat}");
    seen.push(("chat", chat.contains("hunter2")));
    let only = [
        ("person", true),
        ("worker", false),
        ("other", false),
        ("chat", false),
    ];
    assert_eq!(seen, only);
}

/// The store writes a question and its answer into the log as one entry, in the person's name. The
/// worker wrote the options too, and it gets the answer itself.
#[tokio::test]
async fn a_session_reads_no_password_that_a_worker_asked_about() {
    use vapor_proto::home::{Given, HomeRequest};
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let (_, worker) = session(&state, "s1", Some((&id, Role::Worker))).await;
    let (_, stranger) = session(&state, "s2", None).await;
    // The screen puts what the person ticked before their own words.
    let typed = Given::Text("TOKEN=hunter2\nNot TOKEN=hunter2.".into());
    let answers = [
        ("choice", "choose", Given::One("0".into())),
        ("multi", "choose_many", Given::Several(vec!["0".into()])),
        ("multi", "choose_many", typed),
    ];
    for (n, (kind, choose, given)) in answers.into_iter().enumerate() {
        let title = format!("Log {n} shows TOKEN=hunter2. Use it?");
        // What `vapor ask --choice` sends.
        let question = json!({"request_id": format!("a{n}"), "title": title, "request": {
            "answer": {"kind": kind, "options": ["TOKEN=hunter2", "A new one"]},
            "answer_path": "mailbox",
            "actions": ([choose, "reply", "dismiss", "open"].map(|id| json!({"id": id, "label": id}))),
        }});
        let request = axum::http::Request::post("/v2/notifications")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {worker}"))
            .body(Body::from(question.to_string()))
            .unwrap();
        let app = crate::http::router(state.clone());
        assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::OK);
        let needs = crate::home::needs::read(&state);
        let need = needs.into_iter().find(|need| need.text.contains(&title));
        let need = need.unwrap();
        let answer = HomeRequest::Answer {
            need: need.id,
            seen: need.seen,
            given,
        };
        let reply = crate::home::carry_out(&state, answer).await;
        assert_eq!(reply, HomeReply::Done);
    }

    let show = Request::Show {
        mission: Some(id.clone()),
        log: 50,
    };
    let shown = serde_json::to_string(&ask(&state, &stranger, &show).await).unwrap();
    let db = state.vapor_store().unwrap();
    let chat = chat_prompt(&db.mission_record(&id).unwrap().unwrap(), &log(&state, &id));
    let read = [("another session", shown), ("the chat", chat)].map(|(who, text)| {
        assert_eq!(text.matches("Use it?").count(), 3, "{who}: {text}");
        (who, text.matches("hunter2").count())
    });
    assert_eq!(read, [("another session", 0), ("the chat", 0)]);
}

#[test]
fn a_chat_uses_the_persons_model_unless_the_mission_forbids_it() {
    let (opus, sol, terra) = (Family::Opus, Family::Sol, Family::Terra);
    assert_eq!(model_for(&[], Some(sol)), sol);
    assert_eq!(model_for(&[terra, sol], Some(sol)), sol);
    assert_eq!(model_for(&[terra, sol], Some(opus)), terra);
    assert_eq!(model_for(&[], None), opus);
}

// [missions.chat] A title already shortened on disk is the exact saved
// title. Only a matching current brief adds the full line for the person.
#[tokio::test]
async fn a_saved_ellipsis_keeps_its_source_separate_from_the_proposed_title() {
    let (_home, state) = state();
    let id = new_mission(&state, "title-context").await;
    let db = state.vapor_store().unwrap();
    let line = format!(
        "Check every lane {} including the final lane",
        "twice ".repeat(25)
    );
    let change = Edit {
        title: Some("Check every lane…".into()),
        brief: Some(format!("## {line}\nUnrelated private note.")),
        ..Edit::default()
    };
    let now = DaemonState::now_secs();
    db.edit_mission(&id, &change, Author::Person, None, now)
        .unwrap();
    let m = db.mission_record(&id).unwrap().unwrap();
    let rename = Edit {
        title: Some("List all lanes".into()),
        ..Edit::default()
    };
    let (outside, _) = session(&state, "outside", None).await;
    let notification = db
        .propose_mission_edit(&state.host_id().0, &m, &outside, &rename, now)
        .unwrap();
    let row = db.notification(&notification).unwrap().unwrap();
    assert!(!row.content.body.unwrap().contains("final lane"));
    assert!(row.content.detail.is_none());
    let needs = super::super::needs::read(&state);
    let note = needs.iter().find(|n| n.id == notification).unwrap();
    assert!(note.unchecked, "a mission edit must wait for a choice");
    assert!(note.text.contains("Check every lane…") && note.text.contains("List all lanes"));
    assert_eq!(
        note.detail,
        Some(format!("First line of the brief {line:?}"))
    );
    assert!(title_context(&db, "unrelated").is_none());
    db.edit_mission(&id, &rename, Author::Person, None, now + 1)
        .unwrap();
    assert!(title_context(&db, &notification).is_none());
}

// [sessions.live]
#[tokio::test]
async fn expanding_a_mission_restores_the_ends_of_the_brief_and_log() {
    use vapor_store::missions::NewEntry;
    let (_home, state) = state();
    let id = new_mission(&state, "full-details").await;
    let db = state.vapor_store().unwrap();
    let now = DaemonState::now_secs();
    let brief = "界".repeat(BRIEF + 200) + " final line";
    let words = "naïve ".repeat(WORDS) + " final note";
    let edit = Edit {
        brief: Some(brief.clone()),
        ..Edit::default()
    };
    db.edit_mission(&id, &edit, Author::Person, None, now)
        .unwrap();
    db.add_to_mission(
        &id,
        &NewEntry {
            author: Author::Person,
            kind: EntryKind::Note,
            text: words.clone(),
            session: None,
            key: None,
        },
        now + 1,
    )
    .unwrap();
    let mut row = read(&state, &[], &[]).remove(0);
    assert_ne!(row.brief, brief);
    assert_ne!(row.log[0].text, words);
    assert!(complete(&db, &mut row, None, &Home::empty(), |_, _| {}).is_none());
    assert_eq!(row.brief, brief);
    assert_ne!(row.log[0].text, words);
    let mut row = read(&state, &[], &[]).remove(0);
    let page = complete(&db, &mut row, Some(0), &Home::empty(), |_, _| {}).unwrap();
    assert_eq!((page.older, page.newer), (None, None));
    assert_eq!(row.log[0].text, words);
    assert_eq!(row.log[1].text, brief);
}

// [sessions.live] Use the full assignments from this mission. A manager
// can replace a worker before the next Home reading, even in the same second.
#[tokio::test]
async fn only_the_same_team_can_supply_the_full_worker_briefs() {
    let (_home, state) = state();
    let id = new_mission(&state, "reader-team").await;
    let db = state.vapor_store().unwrap();
    let mut listed = db.list_missions(Some(&id), 0).unwrap().remove(0);
    let worker = |n, stage: Stage| -> Hired {
        serde_json::from_value(json!({
            "name": format!("w{n}"), "session": format!("session-{n}"),
            "stage": stage, "model": "sol",
            "brief": format!("Run the suite.\nRead the last report for job {n}."),
        }))
        .unwrap()
    };
    let mut manager = Manager {
        workers: std::iter::once(worker(1, Stage::Open))
            .chain((2..=LINES + 2).map(|n| worker(n, Stage::Queued)))
            .collect(),
        ..Manager::default()
    };
    listed.manager = manager.json();
    let (row, _) = on_the_screen(&listed, &[], &[], str::to_string);
    assert_eq!(row.waiting.len(), LINES);
    let mut whole = row.clone();
    let home = vapor_proto::home::Home::empty();
    let mut found = Vec::new();
    assert!(fill_briefs(&listed, &mut whole, &home, |session, brief| {
        found.push((session.to_owned(), brief.to_owned()));
    }));
    assert_eq!(
        found,
        [("session-1".into(), manager.workers[0].brief.clone())]
    );
    assert_eq!(whole.waiting.len(), LINES + 1);
    assert!(
        whole
            .waiting
            .last()
            .unwrap()
            .ends_with(&manager.workers.last().unwrap().brief)
    );

    manager.workers[0].session = Some("replacement".into());
    listed.manager = manager.json();
    let mut stale = row.clone();
    assert!(!fill_briefs(&listed, &mut stale, &home, |_, _| panic!(
        "wrong team"
    )));
    assert_eq!(stale, row);
}

// [sessions.live] Read every entry, even with a write between pages.
#[tokio::test]
async fn older_log_pages_keep_the_boundary_the_person_already_read() {
    let (_home, state) = state();
    let id = new_mission(&state, "older-entries").await;
    // In addition to the brief, a mission can start with a note that its
    // chat couldn't open. Keep both entries when checking the oldest page.
    let expected: Vec<_> = log(&state, &id)
        .into_iter()
        .map(|entry| entry.text)
        .chain((1..=2 * LINES).map(|i| format!("Report {i}")))
        .collect();
    let db = state.vapor_store().unwrap();
    let now = DaemonState::now_secs();
    let add = |i| {
        db.add_to_mission(
            &id,
            &NewEntry {
                author: Author::Person,
                kind: EntryKind::Note,
                text: format!("Report {i}"),
                session: None,
                key: None,
            },
            now + i as u64,
        )
        .unwrap()
    };
    for i in 1..=2 * LINES {
        add(i);
    }
    let read_page = |through| {
        let mut row = read(&state, &[], &[]).remove(0);
        let page = complete(&db, &mut row, Some(through), &Home::empty(), |_, _| {}).unwrap();
        assert_eq!(page.through, through);
        assert!(row.log.len() <= LINES);
        (page, row.log)
    };
    let (latest, mut entries) = read_page(0);
    assert!(latest.newer.is_none());
    add(2 * LINES + 1);
    let (middle, next) = read_page(latest.older.unwrap());
    entries.extend(next);
    let (first, initial) = read_page(middle.older.unwrap());
    entries.extend(initial);
    assert!(first.older.is_none());
    let actual: Vec<_> = entries.iter().rev().map(|line| &line.text).collect();
    assert_eq!(actual, expected.iter().collect::<Vec<_>>());
    let (_, newer) = read_page(first.newer.unwrap());
    assert_eq!(&newer, &entries[LINES..2 * LINES]);
}

#[test]
fn an_automatic_title_keeps_the_first_line_up_to_the_saved_limit() {
    assert_eq!(title("\n# Fix the tests\nThen ship."), "Fix the tests");
    assert_eq!(title(" \n"), "Mission");
    assert_eq!(title("Use TOKEN=hunter2."), "Use TOKEN=[redacted].");
    let words = "word ".repeat(40);
    assert_eq!(title(&words), words.trim());
    let limit = vapor_notify::record::MAX_TITLE;
    assert_eq!(title(&"界".repeat(limit)), "界".repeat(limit));
    let long = title(&"word ".repeat(50));
    assert!(
        long.ends_with("word…") && long.chars().count() <= limit,
        "{long}"
    );
}

#[test]
fn a_daemon_brings_the_old_missions_over_when_it_opens_the_database() {
    use vapor_core::missions::{Doing, Folder, Login, Room, Seen, SeenSession, View};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vapor.db");
    drop(VaporStore::open(&path, "host").unwrap());
    let db = vapor_store::sqlite_ffi::SqliteConn::open_file(&path).unwrap();
    db.exec_batch(include_str!("../../../vapor-store/src/old_tables.sql"))
        .unwrap();
    let next = DaemonState::now_secs() + 3_600;
    for (id, title, at_work) in [
        ("news", "The news", None),
        ("site", "The site", Some("run-2")),
    ] {
        let old = serde_json::json!({"mission": {
            "id": id, "status": "active", "goals": [], "active_run_id": at_work,
            "brief": {
                "title": title, "project": "books", "cwd": "/src/books",
                "instructions": "Write the news.",
                "wake": {"kind": "interval", "every_secs": 86_400, "next_at_secs": next},
            },
        }});
        let sent = "INSERT INTO mission_records(id,host,project,data) VALUES(?1,'host','books',?2)";
        db.execute(sent, &[id.into(), old.to_string().into()])
            .unwrap();
    }
    let done = "{\"result\":\"See thr-1.\"}";
    for (run, mission, result) in [("run-1", "news", Some(done)), ("run-2", "site", None)] {
        let sent = "INSERT INTO mission_runs(id,host,mission_id,reserve,started,brief_generation,
                        admission,launch_claimed,checkpoint,settled)
                    VALUES(?1,'host',?2,1,1,1,'{}',1,?3,1)";
        let result = result.map(str::to_owned);
        db.execute(sent, &[run.into(), mission.into(), result.into()])
            .unwrap();
    }
    let sent = "INSERT INTO plugin_forum__threads(id,project,title,status,created_by,hlc,
                    created_at_secs,updated_at_secs)
                VALUES('thr-1','books','Page one','open','a','',1,1)";
    db.execute(sent, &[]).unwrap();
    drop(db);

    let state = DaemonState::load_for_host(
        Default::default(),
        Some(dir.path().join("pool.json")),
        None,
        vapor_proto::HostId("host".into()),
    )
    .unwrap();
    let list = read(&state, &[], &[]);
    let [news, site] = list.as_slice() else {
        panic!("{list:?}")
    };
    assert_eq!(news.title, "The news");
    assert_eq!(news.state, MissionState::Resting);
    assert_eq!(news.next_check, Some(next));
    assert!(dir.path().join("missions/news/thr-1.md").exists());
    assert_eq!(site.workers, ["run-2"]);

    // The program starts nothing before that time: no turn of the manager, and nobody else for
    // the work that goes on.
    let works = SeenSession {
        elsewhere: None,
        doing: Doing::Working,
        turn: None,
        silent: 0,
        landing: None,
    };
    let seen = Seen {
        sessions: [("run-2".to_owned(), works)].into(),
        turn: None,
        room: Room::Free(Login {
            id: AccountId("claude:work".into()),
            client: vapor_proto::home::Client::Claude,
        }),
        rex: true,
        folder: Folder::Own,
        usual: Family::Opus,
        week: None,
        count_fails: false,
    };
    let db = state.vapor_store().unwrap();
    for id in ["news", "site"] {
        let found = db.managed_mission(id).unwrap().unwrap();
        let (manager, lost) = Manager::read(&found.manager, 0);
        assert_eq!(lost, None);
        let view = View {
            mission: &found.mission,
            manager: &manager,
            unread: &found.unread,
            seen: &seen,
            now: next - 1,
        };
        assert_eq!(view.look(), None, "{id}");
    }
}

#[tokio::test]
async fn a_mission_without_a_folder_starts_in_the_one_used_last() {
    let (home, _) = state();
    let state = DaemonState::new(
        Default::default(),
        Some(home.path().join("state.json")),
        None,
    )
    .with_home_dir(home.path().to_owned());
    new_mission(&state, "a").await;
    start(&state, "b".into(), "Look around.".into(), None)
        .await
        .unwrap();
    let missions = state.vapor_store().unwrap().mission_records().unwrap();
    assert!(missions.iter().all(|m| m.folder == folder(&state)));
    assert_eq!(missions.len(), 2);
    assert_eq!(models::choices(&state).recent[0].target, Target::Mission);
}

#[tokio::test]
async fn the_person_and_the_chat_start_and_stop_workers() {
    let (_home, state) = state();
    let id = new_mission(&state, "a").await;
    let (_, chat) = session(&state, "s1", Some((&id, Role::Chat))).await;
    let (_, member) = session(&state, "s2", Some((&id, Role::Worker))).await;
    let begin = |brief: &str, model| Request::StartWorker {
        mission: Some(id.clone()),
        brief: brief.into(),
        model,
        effort: None,
    };
    let named = |name: &str| Said::Worker { name: name.into() };
    let weak = begin("Write the tests.", Some(Family::Sol));
    assert!(refused(&ask(&state, &chat, &weak).await));
    let tests = begin("Write the tests.", Some(Family::Astra));
    assert!(refused(&ask(&state, &member, &tests).await));
    assert_eq!(ask(&state, &chat, &tests).await, named("w1"));
    let docs = begin("Write the docs.", None);
    assert_eq!(ask(&state, "person", &docs).await, named("w2"));
    // Nothing opens a pane in this test.
    assert_eq!(
        read(&state, &[], &[])[0].waiting,
        ["w1 waits: Write the tests.", "w2 waits: Write the docs."]
    );
    assert!(refused(&ask(&state, &chat, &begin(" ", None)).await));

    let tell = |worker: &str| Request::TellWorker {
        mission: None,
        worker: worker.into(),
        text: "Run them too.".into(),
    };
    assert_eq!(ask(&state, &chat, &tell("w1")).await, named("w1"));
    assert!(refused(&ask(&state, &chat, &tell("w9")).await));
    let stop = Request::StopWorker {
        mission: None,
        worker: "w1".into(),
    };
    assert_eq!(ask(&state, &chat, &stop).await, named("w1"));

    let written: Vec<_> = log(&state, &id)
        .into_iter()
        .filter(|e| e.kind == EntryKind::Decision)
        .map(|e| (e.author, e.text))
        .collect();
    let expected = [
        (Author::Chat, "w1 starts with Astra: Write the tests."),
        (Author::Person, "w2 starts with Astra: Write the docs."),
        (Author::Chat, "Told w1: Run them too."),
        (Author::Chat, "Stopped w1."),
    ];
    assert_eq!(written, expected.map(|(who, text)| (who, text.to_owned())));
}

#[tokio::test]
async fn a_worker_that_isnt_open_says_what_it_waits_for() {
    let (_home, state) = state();
    let id = new_mission(&state, "k").await;
    let mission = state.vapor_store().unwrap().mission_record(&id);
    let mission = mission.unwrap().unwrap();
    // As the manager keeps it. Its session has the same name here.
    let worker = |name: &str, stage: Stage| -> Hired {
        let kept = json!({
            "name": name, "session": name, "stage": stage, "model": "sol", "brief": "Test it.",
        });
        serde_json::from_value(kept).unwrap()
    };
    // What `w2` says beside an open `w1`, whose session is in the state `other`.
    let says = |stage: Stage, own: SessionState, other: SessionState, most, status| {
        let mission = MissionRecord {
            max_workers: most,
            status,
            ..mission.clone()
        };
        let manager = Manager {
            workers: vec![worker("w1", Stage::Open), worker("w2", stage)],
            ..Manager::default()
        };
        let state = |id: &str| Some(if id == "w1" { other } else { own });
        waits(&manager.workers[1], &mission, &manager, state).unwrap_or_default()
    };
    let (works, rests, closed) = (
        SessionState::Working,
        SessionState::Done,
        SessionState::Closed,
    );
    let on = Status::Active;
    assert_eq!(says(Stage::Queued, closed, works, 4, on), "waits for w1");
    assert_eq!(
        says(Stage::Queued, closed, works, 1, on),
        "waits for a place"
    );
    assert_eq!(says(Stage::Queued, closed, rests, 4, on), "waits");
    let paused = says(Stage::Queued, closed, works, 4, Status::Paused);
    assert_eq!(paused, "waits");

    let opening = Stage::Opening {
        since: 1,
        asked: true,
    };
    assert_eq!(says(opening.clone(), closed, rests, 4, on), "is starting");
    // The session list groups launching and working tasks together.
    assert_eq!(says(opening.clone(), works, rests, 4, on), "is starting");
    for visible in [
        rests,
        SessionState::NeedsYou,
        SessionState::WaitingForUsage { until: None },
    ] {
        assert_eq!(says(opening.clone(), visible, rests, 4, on), "");
    }
    assert_eq!(says(Stage::Open, works, rests, 4, on), "");
    let ended = Stage::Ended {
        why: vapor_core::missions::Why::Stopped,
        closing: false,
    };
    assert_eq!(says(ended, closed, rests, 4, on), "");

    // [missions.recover] A failed worker needs the manager's attention even
    // when its last log entry has scrolled away. Never hide a running retry.
    let failed = Stage::Ended {
        why: vapor_core::missions::Why::Failed,
        closing: false,
    };
    assert_eq!(
        says(failed.clone(), closed, rests, 4, on),
        "closed after a failure"
    );
    assert_eq!(says(failed, works, rests, 4, on), "");

    let says = |worker: Hired| waits(&worker, &mission, &Manager::default(), |_| None).unwrap();
    // No login has room for it, or Git fails.
    let asks = Stage::Opening {
        since: 1,
        asked: false,
    };
    for stage in [asks, Stage::Queued] {
        let silent = Hired {
            silent: true,
            ..worker("w2", stage)
        };
        let mut kept = serde_json::to_value(&silent).unwrap();
        assert_eq!(says(silent), "can't start yet");
        kept["start_wait"] = json!("The worktree needs 20 MiB plus a 300 MiB reserve.");
        let blocked: Hired = serde_json::from_value(kept).unwrap();
        if matches!(blocked.stage, Stage::Opening { .. }) {
            for state in [
                SessionState::NeedsYou,
                SessionState::WaitingForUsage { until: None },
                rests,
            ] {
                // The reason for a previous attempt must not cover a newer
                // question, usage limit, or result from the worker.
                assert_eq!(
                    waits(&blocked, &mission, &Manager::default(), |_| Some(state)),
                    None
                );
            }
        }
        assert_eq!(
            says(blocked),
            "can't start yet (The worktree needs 20 MiB plus a 300 MiB reserve)"
        );
    }
    let failed = |retry_at| Hired {
        retry_at,
        ..worker("w2", Stage::Queued)
    };
    assert_eq!(says(failed(Secs::MAX)), "waits for its next try");
    assert_eq!(says(failed(1)), "waits");

    let mut full = Manager::default();
    full.limit.full = Some(Full {
        limit: 500,
        until: 1,
    });
    let queued = worker("w2", Stage::Queued);
    let words = waits(&queued, &mission, &full, |_| None);
    assert_eq!(words.as_deref(), Some("waits for the limit"));
}

// [missions.list] A launch record can exist before the wrapper registers.
#[tokio::test]
async fn a_worker_that_isnt_open_does_not_count_as_working() {
    let (_home, state) = state();
    let id = new_mission(&state, "opening").await;
    let (task_id, _) = session(&state, "first", Some((&id, Role::Worker))).await;
    let mut task = state.get_task(&task_id).unwrap();
    task.state = TaskState::Launching;
    task.session_id = None;
    task.account_id = None;
    state.hold_tasks().upsert(task);
    let (_, sessions, ..) = super::super::sessions::read(&state, &[]);
    assert_eq!(
        session_state(&sessions)(&task_id),
        Some(SessionState::Working)
    );
    let db = state.vapor_store().unwrap();
    let mut listed = db.list_missions(Some(&id), 0).unwrap().remove(0);
    let hire = |stage: Stage| -> Hired {
        serde_json::from_value(json!({
            "name": "w1", "session": task_id, "stage": stage, "model": "sol", "brief": "Test it.",
        }))
        .unwrap()
    };
    let mut manager = Manager {
        workers: vec![hire(Stage::Opening {
            since: 1,
            asked: true,
        })],
        ..Manager::default()
    };
    listed.manager = manager.json();
    let (row, _) = on_the_screen(&listed, &sessions, &[], str::to_string);
    assert_eq!(
        worker_state(&manager.workers[0], session_state(&sessions)),
        None
    );
    assert_eq!(row.waiting, ["w1 is starting: Test it."]);
    assert!(row.workers.is_empty());
    manager.workers[0] = hire(Stage::Open);
    listed.manager = manager.json();
    let (row, _) = on_the_screen(&listed, &sessions, &[], str::to_string);
    assert!(row.waiting.is_empty());
    assert_eq!(
        worker_state(&manager.workers[0], session_state(&sessions)),
        Some(SessionState::Working)
    );
    assert_eq!(row.workers, [task_id]);
}

#[tokio::test]
async fn auto_stop_create_edit_and_lifecycle_notices_work_end_to_end() {
    use vapor_proto::home::{Given, Reply as NeedReply};
    use vapor_proto::missions::{AutoStop, Bound, StopPolicy};

    let (_home, state) = state();
    let policy = StopPolicy {
        max_checks: Some(2),
        until: Some(DaemonState::now_secs() + 3_600),
    };
    let req = Request::Create {
        brief: "Watch DNS propagation until verified, then stop.".into(),
        folder: folder(&state),
        key: Some("auto-stop-e2e".into()),
        auto_stop: Some(policy),
    };
    let Said::Mission { mission: created } = ask(&state, "person", &req).await else {
        panic!("expected mission creation");
    };
    let id = created.mission.id.clone();
    assert_eq!(created.mission.auto_stop, Some(policy));

    // Retrying with a relative `--until` timestamp shifted by a few seconds returns the same ID.
    let retry_req = Request::Create {
        brief: "Watch DNS propagation until verified, then stop.".into(),
        folder: folder(&state),
        key: Some("auto-stop-e2e".into()),
        auto_stop: Some(StopPolicy {
            until: Some(DaemonState::now_secs() + 3_610),
            ..policy
        }),
    };
    let Said::Mission { mission: retried } = ask(&state, "person", &retry_req).await else {
        panic!("expected retry to succeed");
    };
    assert_eq!(retried.mission.id, id);

    // Mission chat cannot turn auto-stop off or loosen its bounds, but can tighten max_checks
    // without losing the existing `until` deadline.
    let (chat, chat_token) = session(&state, "m-chat", Some((&id, Role::Chat))).await;
    let loosen = Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            auto_stop: Some(AutoStop::Off),
            ..Edit::default()
        },
    };
    assert!(refused(&ask(&state, &chat_token, &loosen).await));
    let tighten = Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            auto_stop: Some(AutoStop::WhenDone {
                max_checks: Some(Bound::Set(1)),
                until: None,
            }),
            ..Edit::default()
        },
    };
    let Said::Mission { mission: tightened } = ask(&state, &chat_token, &tighten).await else {
        panic!("expected chat tightening to succeed");
    };
    assert_eq!(
        tightened.mission.auto_stop,
        Some(StopPolicy {
            max_checks: Some(1),
            until: policy.until,
        })
    );

    // [missions.stop] The final report belongs in Missions, including
    // the part beyond the usual preview. It needs no decision.
    let db = state.vapor_store().unwrap();
    let now = DaemonState::now_secs() + 180;
    let step_mission = |answer: Option<(&str, bool)>, at: Secs| loop {
        let found = db.managed_mission(&id).unwrap().unwrap();
        let manager = Manager::decode(&found.manager).unwrap();
        let turn = manager.turn.as_ref().map(|t| t.id);
        let view = View {
            mission: &found.mission,
            manager: &manager,
            unread: &found.unread,
            seen: &Seen {
                sessions: Default::default(),
                turn,
                room: Room::Free(Login {
                    id: AccountId("claude:work".into()),
                    client: Client::Claude,
                }),
                rex: true,
                folder: Folder::Own,
                usual: Family::Opus,
                week: None,
                count_fails: false,
            },
            now: at,
        };
        let step = if let (Some(turn_id), Some((status, done))) = (turn, answer) {
            let reply = ManagerAnswer {
                totals: Some(Default::default()),
                status: status.into(),
                next_check: String::new(),
                done,
                actions: Vec::new(),
            };
            view.ended(turn_id, Outcome::Answer(reply, at + 900))
        } else {
            view.look()
        };
        let Some(step) = step else { break };
        let stored = crate::missions::stored(&found.mission, step);
        assert!(db.step_mission(&state.host_id().0, &stored, at).unwrap());
        if answer.is_some() {
            break;
        }
    };

    step_mission(None, now);
    let records = "例.example.org verified. ".repeat(14);
    let status = format!("{records}\nTOKEN=private-value\u{7} DNS propagation verified.");
    step_mission(Some((&status, true)), now + 5);

    let needs = crate::home::needs::read(&state);
    assert!(needs.is_empty(), "{needs:?}");
    assert_eq!(db.needs_you_count().unwrap(), 0);
    let shown = read(&state, &[], &needs);
    let row = shown.iter().find(|m| m.id == id).unwrap();
    assert_eq!(row.state, MissionState::Done);
    assert_eq!(
        row.status,
        format!("{records}TOKEN=[redacted] DNS propagation verified.")
    );
    assert_eq!(row.next_check, None);
    assert!(!row.failed);

    // Keep the feed bounded even for a long multibyte report. Opening
    // the reader retrieves the original text, without the preview hint.
    let mut listed = db.list_missions(Some(&id), 0).unwrap().remove(0);
    let long = "例".repeat(vapor_notify::record::MAX_BODY + 5);
    listed.mission.status_line.clone_from(&long);
    let (mut preview, _) = on_the_screen(&listed, &[], &[], str::to_string);
    assert!(
        preview
            .status
            .ends_with(&format!("vapor mission show {id}"))
    );
    assert!(preview.status.chars().count() < vapor_notify::record::MAX_BODY + 80);
    assert!(fill_briefs(
        &listed,
        &mut preview,
        &Home::empty(),
        |_, _| {}
    ));
    assert_eq!(preview.status, long);

    // [missions.chat] [queue.changed] A follow-up can be in flight while
    // the saved report is open. The list and the command must agree.
    let activity = |activity| {
        state.emit_event(PoolEvent::SessionStatus {
            session_id: SessionId("m-chat".into()),
            activity,
            attention: None,
            detail: None,
        })
    };
    activity(vapor_proto::SessionActivity::Working);
    let busy = super::look(&state, Some(id.clone()), 0)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(busy.state, MissionState::Paused);
    assert!(!busy.mission.done);
    assert_eq!(busy.mission.status_line, "The chat is working.");
    assert_eq!(busy.mission.check_at, None);
    assert!(crate::home::read(&state).needs.is_empty());
    assert!(db.mission_record(&id).unwrap().unwrap().done);
    activity(vapor_proto::SessionActivity::Idle);
    let idle = super::look(&state, Some(id.clone()), 0)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(idle.state, MissionState::Done);
    assert!(idle.mission.done);
    assert!(crate::home::read(&state).needs.is_empty());

    // A separate request for permission must stay reachable on this
    // same card. Rejecting it leaves the report and pause in place.
    let (_, agent) = session(&state, "outside", None).await;
    let proposal = Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            title: Some("Check another record".into()),
            ..Edit::default()
        },
    };
    let before = db.mission_record(&id).unwrap().unwrap();
    assert!(matches!(
        ask(&state, &agent, &proposal).await,
        Said::Proposed { .. }
    ));
    // [missions.chat] The Archive tap was sent before Home learned of
    // the new edit. Leave both the mission and the person's choice intact.
    assert!(act(&state, id.clone(), MissionAct::Archive).await.is_err());
    assert_eq!(db.mission_record(&id).unwrap().unwrap(), before);
    let home = crate::home::read(&state);
    let stopped = home.missions.iter().find(|m| m.id == id).unwrap();
    assert_eq!(home.needs.len(), 1);
    let request = stopped.request(&home.needs).unwrap();
    assert_eq!(request.kind, NeedKind::Permission);
    assert_eq!(stopped.state, MissionState::NeedsYou);
    assert_eq!(stopped.next_check, None);
    crate::home::needs::answer(
        &state,
        request.id.clone(),
        request.seen.clone(),
        Given::One("reject_once".into()),
    )
    .await
    .unwrap();
    assert!(crate::home::read(&state).needs.is_empty());
    assert_eq!(db.mission_record(&id).unwrap().unwrap(), before);

    // [queue.changed] A question can outlive its row in Sessions.
    for session in [format!("{id}-w1"), chat] {
        let question = Need {
            id: "waiting".into(),
            kind: NeedKind::Question,
            session: Some(session),
            ..request.clone()
        };
        let mut waiting = vec![question.clone()];
        let shown = read(&state, &[], &waiting);
        let waiting_mission = shown.iter().find(|m| m.id == id).unwrap();
        assert_eq!(waiting_mission.state, MissionState::NeedsYou);
        assert_eq!(waiting_mission.next_check, None);
        assert_eq!(waiting_mission.request(&waiting), Some(&question));
        crate::home::needs::with_missions(&mut waiting, &shown);
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].id, question.id);
    }

    // [missions.stop] Add a finding to a report made before it had any
    // records. Refresh the ownership without rewriting the saved result.
    let repair = new_mission(&state, "dns-followup").await;
    let record = |mission: &str, state, detail: &str| Request::Arrange {
        mission: Some(mission.into()),
        action: Act::Finding {
            key: "expiry".into(),
            priority: Some(wire::Priority::P1),
            title: Some("Cache outlives the record".into()),
            state,
            detail: detail.into(),
        },
    };
    for (request, expected) in [
        (
            record(&id, wire::Disposition::Reported, "Check cache expiry."),
            "1 unassigned",
        ),
        (
            Request::Take {
                mission: Some(repair.clone()),
                from: id.clone(),
                replace_owner: None,
                keys: vec!["expiry".into()],
            },
            "1 open",
        ),
        (
            record(&repair, wire::Disposition::Verified, "Run 42 passed."),
            "1 verified",
        ),
    ] {
        assert!(matches!(
            ask(&state, "person", &request).await,
            Said::Mission { .. }
        ));
        let screen = crate::home::read(&state);
        assert!(screen.needs.is_empty());
        let original = screen.missions.iter().find(|m| m.id == id).unwrap();
        assert_eq!(original.status, row.status);
        assert!(
            original
                .findings
                .iter()
                .any(|line| line.text.contains(expected))
        );
        assert_eq!(
            original
                .findings
                .iter()
                .any(|line| line.mission.as_ref() == Some(&repair)),
            expected != "1 unassigned"
        );
        assert_eq!(original.state, MissionState::Done);
        assert_eq!(original.next_check, None);
        assert_eq!(
            original
                .findings
                .iter()
                .any(|line| line.text.contains("Cache outlives the record")),
            expected == "1 unassigned"
        );
    }

    // Only a deliberate action in Missions archives this report.
    act(&state, id.clone(), MissionAct::Archive).await.unwrap();
    assert_eq!(
        db.mission_record(&id).unwrap().unwrap().status,
        Status::Archived
    );
    assert!(crate::home::needs::read(&state).is_empty());

    // Bound-limit expiry ends as failed with a Problem notice and failed mission row.
    let req2 = Request::Create {
        brief: "Check release artifact.".into(),
        folder: folder(&state),
        key: Some("auto-stop-expire".into()),
        auto_stop: Some(StopPolicy {
            max_checks: Some(1),
            until: None,
        }),
    };
    let Said::Mission { mission: created2 } = ask(&state, "person", &req2).await else {
        panic!("expected second mission");
    };
    let id2 = created2.mission.id;
    let run_id2 = |answer: Option<(&str, bool)>, at: Secs| loop {
        let found = db.managed_mission(&id2).unwrap().unwrap();
        let manager = Manager::decode(&found.manager).unwrap();
        let turn = manager.turn.as_ref().map(|t| t.id);
        let view = View {
            mission: &found.mission,
            manager: &manager,
            unread: &found.unread,
            seen: &Seen {
                sessions: Default::default(),
                turn,
                room: Room::Free(Login {
                    id: AccountId("claude:work".into()),
                    client: Client::Claude,
                }),
                rex: true,
                folder: Folder::Own,
                usual: Family::Opus,
                week: None,
                count_fails: false,
            },
            now: at,
        };
        let step = if let (Some(turn_id), Some((status, done))) = (turn, answer) {
            let reply = ManagerAnswer {
                totals: Some(Default::default()),
                status: status.into(),
                next_check: String::new(),
                done,
                actions: Vec::new(),
            };
            view.ended(turn_id, Outcome::Answer(reply, at + 900))
        } else {
            view.look()
        };
        let Some(step) = step else { break };
        let stored = crate::missions::stored(&found.mission, step);
        assert!(db.step_mission(&state.host_id().0, &stored, at).unwrap());
        if answer.is_some() {
            break;
        }
    };
    run_id2(None, now);
    run_id2(Some(("Artifact still missing.", false)), now + 5);

    let needs = crate::home::needs::read(&state);
    let ask_item = needs
        .iter()
        .find(|n| n.mission.as_deref() == Some(id2.as_str()))
        .expect("expected bound question");
    assert_eq!(ask_item.kind, NeedKind::Question);
    let deadline = ask_item.until.expect("expected question expiry");
    // Bound prompt offers only the two explicit choices (no Other… or Dismiss).
    let NeedReply::One { answers } = &ask_item.reply else {
        panic!("expected fixed choice reply: {:?}", ask_item.reply);
    };
    let labels: Vec<&str> = answers.iter().map(|a| a.label.as_str()).collect();
    assert_eq!(labels, ["Allow 1 more check", "End as failed"]);
    assert!(act(&state, id2.clone(), MissionAct::Archive).await.is_err());
    assert_eq!(crate::home::needs::read(&state), needs);

    // Mission chat cannot bypass the bound by calling `vapor mission resume`.
    let (_, chat2_token) = session(&state, "m2-chat", Some((&id2, Role::Chat))).await;
    let chat_resume = Request::Set {
        mission: Some(id2.clone()),
        act: MissionAct::Resume,
    };
    assert!(refused(&ask(&state, &chat2_token, &chat_resume).await));

    // Advance notification clock past deadline.
    crate::notifications_v2::tick(&state, vapor_events::Timestamp::from_secs(deadline + 1))
        .unwrap();
    let waiting = crate::home::read(&state);
    let paused = waiting.missions.iter().find(|m| m.id == id2).unwrap();
    assert_eq!(paused.state, MissionState::Paused);
    assert!(paused.request(&waiting.needs).is_none());
    assert_eq!(paused.status, "Paused at the check limit.");
    run_id2(None, deadline + 1);

    let needs = crate::home::needs::read(&state);
    let failed_notice = needs
        .iter()
        .find(|n| n.mission.as_deref() == Some(id2.as_str()))
        .expect("expected failed notice");
    assert_eq!(failed_notice.kind, NeedKind::MissionResult);
    assert!(failed_notice.failed);
    assert!(failed_notice.text.contains("Mission failed"));
    let shown = read(&state, &[], &needs);
    let row2 = shown.iter().find(|m| m.id == id2).unwrap();
    assert_eq!(row2.state, MissionState::Paused);
    assert!(row2.failed);
    // Chat still cannot resume after a failed auto-stop.
    assert!(refused(&ask(&state, &chat2_token, &chat_resume).await));
}

// [missions.chat] Two attempts from a regular session reach one decision in Needs you.
#[tokio::test]
async fn an_agent_edit_waits_for_the_person_and_applies_only_once() {
    use super::super::needs;
    use vapor_proto::home::Given;
    let (_home, state) = state();
    let id = new_mission(&state, "docs").await;
    let (source, agent) = session(&state, "outside", None).await;
    let (_, worker) = session(&state, "worker", Some((&id, Role::Worker))).await;
    let db = state.vapor_store().unwrap();
    let mut task = state.get_task(&source).unwrap();
    task.rex_block = Some("block:chat".into());
    db.upsert_task(&task).unwrap();
    state.reload_tasks();
    db.set_mission("here", &id, MissionAct::Pause, 1).unwrap();
    let read = || db.mission_record(&id).unwrap().unwrap();
    let before = read();
    let edit = |edit| Request::Edit {
        mission: Some(id.clone()),
        edit,
    };
    let request = edit(Edit {
        title: Some("Documentation".into()),
        brief: Some("Check only the Rust examples.".into()),
        schedule: Some(Schedule::Every {
            secs: 172800,
            next: DaemonState::now_secs() + 600,
        }),
        max_workers: Some(1),
        ..Edit::default()
    });
    assert!(refused(&ask(&state, &worker, &request).await));
    for blocked in [
        Edit {
            folder: Some(folder(&state)),
            ..Edit::default()
        },
        Edit {
            limit: Some(Limit::Off),
            ..Edit::default()
        },
        Edit {
            models: Some(vec![]),
            ..Edit::default()
        },
        Edit {
            max_workers: Some(0),
            ..Edit::default()
        },
        Edit::default(),
    ] {
        assert!(refused(&ask(&state, &agent, &edit(blocked)).await));
    }
    assert!(needs::read(&state).is_empty());
    let (a, b) = tokio::join!(ask(&state, &agent, &request), ask(&state, &agent, &request));
    assert!(!refused(&a), "{a:?}");
    assert_eq!(a, b);
    assert_eq!(read(), before);
    let pending = needs::read(&state);
    assert_eq!(pending.len(), 1);
    let n = &pending[0];
    assert!(n.unchecked);
    assert!(n.text.contains("Check only the Rust examples."));
    assert!(n.text.contains("Ship it on Friday."));
    assert_eq!(n.session.as_ref(), Some(&source));
    // [queue.first] The same permission is actionable only for a short time,
    // from the pane that asked, with the version on the screen.
    let pane = |ms, seen: &str| {
        let at = vapor_events::Timestamp::from_millis(n.since * 1000 + ms);
        needs::idle_source(&state, &n.id, seen, at)
    };
    assert_eq!(pane(5_999, &n.seen), None);
    assert_eq!(pane(6_000, &n.seen).as_deref(), Some("block:chat"));
    assert_eq!(pane(6_000, "old"), None);
    assert_eq!(pane(9_001, &n.seen), None);
    let answer = |n: &Need, action: &str| {
        needs::answer(
            &state,
            n.id.clone(),
            n.seen.clone(),
            Given::One(action.into()),
        )
    };
    answer(n, "reject_once").await.unwrap();
    assert_eq!(pane(6_000, &n.seen), None);
    assert_eq!(read(), before);
    assert!(needs::read(&state).is_empty());
    assert!(!refused(&ask(&state, &agent, &request).await));
    let second = needs::read(&state).remove(0);
    assert_ne!(n.id, second.id);
    assert!(answer(n, "allow_once").await.is_err());
    assert_eq!(read(), before);
    answer(&second, "allow_once").await.unwrap();
    let after = read();
    assert_eq!(after.title, "Documentation");
    assert_eq!(after.max_workers, 1);
    assert_eq!(after.every_secs, Some(172800));
    assert_eq!(after.status, Status::Paused);
    assert_eq!(after.check_at, None);
    assert_eq!(after.brief, "Check only the Rust examples.");
    assert!(
        log(&state, &id)
            .iter()
            .any(|e| e.author == Author::Agent(source.clone()) && e.text == after.brief)
    );
    assert!(answer(&second, "allow_once").await.is_err());
    assert_eq!(read(), after);
}

// [missions.chat] Review the stop policy before the brief and approve both together.
#[tokio::test]
async fn an_agent_needs_approval_to_keep_a_mission_going_with_a_new_brief() {
    use super::super::needs;
    use vapor_proto::home::Given;
    use vapor_proto::missions::AutoStop;

    let (_home, state) = state();
    let create = Request::Create {
        brief: "Check the examples once.".into(),
        folder: folder(&state),
        key: None,
        auto_stop: Some(StopPolicy {
            max_checks: Some(2),
            until: None,
        }),
    };
    let Said::Mission { mission } = ask(&state, "person", &create).await else {
        panic!("expected mission creation");
    };
    let id = &mission.mission.id;
    let (source, agent) = session(&state, "outside", None).await;
    let (_, chat) = session(&state, "chat", Some((id, Role::Chat))).await;
    let (_, worker) = session(&state, "worker", Some((id, Role::Worker))).await;
    let db = state.vapor_store().unwrap();
    let before = db.mission_record(id).unwrap().unwrap();
    let brief = "Check the examples after each release.";
    let request = Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            auto_stop: Some(AutoStop::Off),
            brief: Some(brief.into()),
            ..Edit::default()
        },
    };
    for caller in [&chat, &worker] {
        assert!(refused(&ask(&state, caller, &request).await));
    }
    assert!(needs::read(&state).is_empty());
    let Said::Proposed { notification, .. } = ask(&state, &agent, &request).await else {
        panic!("expected a mission edit for review");
    };
    assert_eq!(db.mission_record(id).unwrap().unwrap(), before);
    let pending = needs::read(&state);
    assert_eq!(pending.len(), 1);
    let n = &pending[0];
    assert_eq!(n.id, notification);
    assert!(n.text.find("Auto-stop").unwrap() < n.text.find("Brief").unwrap());
    assert!(n.text.contains(brief));
    needs::answer(
        &state,
        n.id.clone(),
        n.seen.clone(),
        Given::One("allow_once".into()),
    )
    .await
    .unwrap();
    let after = db.mission_record(id).unwrap().unwrap();
    assert_eq!(after.auto_stop, None);
    assert_eq!(after.brief, brief);
    let entries = log(&state, id);
    assert!(
        entries
            .iter()
            .any(|e| e.author == Author::Agent(source.clone()) && e.text == brief)
    );
    assert!(entries.iter().any(|e| e.author == Author::Person
        && e.session.as_deref() == Some(source.as_str())
        && AutoStop::is_logged(&e.text)));
}

// [missions.chat] The removed lines also go into the review.
#[tokio::test]
async fn review_keeps_sensitive_lines_out_of_needs_you() {
    let (_home, state) = state();
    let id = new_mission(&state, "docs").await;
    let (_, agent) = session(&state, "outside", None).await;
    let request = |brief: &str| Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            brief: Some(brief.into()),
            ..Edit::default()
        },
    };
    let private = request("Password: sample-value");
    assert!(refused(&ask(&state, &agent, &private).await));
    assert!(!refused(&ask(&state, "person", &private).await));
    assert!(refused(
        &ask(&state, &agent, &request("Check the examples.")).await
    ));
    assert!(super::super::needs::read(&state).is_empty());
}

// [missions.chat] A checked request cannot fall back to an ordinary start,
// and neither the chat nor another local session can remove a pin.
#[tokio::test]
async fn mission_checks_require_the_person_and_valid_definitions() {
    let (_home, state) = state();
    let create = Request::CreateChecked {
        brief: "Wait for a pass.".into(),
        folder: folder(&state),
        key: None,
        auto_stop: None,
        require_checks: vec!["dns".into()],
    };
    let (_, outside) = session(&state, "outside", None).await;
    assert!(refused(&ask(&state, "person", &create).await));
    assert!(refused(&ask(&state, &outside, &create).await));
    assert!(read(&state, &[], &[]).is_empty());

    let id = new_mission(&state, "pinned").await;
    let db = state.vapor_store().unwrap();
    let before = db.mission_record(&id).unwrap().unwrap();
    let edit = Edit {
        require_checks: Some(vec!["dns".into()]),
        ..Edit::default()
    };
    let pins = vec![vapor_proto::verification::Requirement {
        id: "dns".into(),
        digest: "a".repeat(64),
    }];
    db.edit_mission_checks(&before, &edit, &pins, DaemonState::now_secs())
        .unwrap();
    let (_, chat) = session(&state, "chat", Some((&id, Role::Chat))).await;
    let (_, worker) = session(&state, "worker", Some((&id, Role::Worker))).await;
    let clear = Request::Edit {
        mission: Some(id.clone()),
        edit: Edit {
            require_checks: Some(Vec::new()),
            ..Edit::default()
        },
    };
    for token in [&chat, &worker, &outside] {
        assert!(refused(&ask(&state, token, &clear).await));
    }
    let req = Request::Show {
        mission: Some(id.clone()),
        log: 0,
    };
    let Said::Mission { mission } = ask(&state, "person", &req).await else {
        panic!()
    };
    let hint = chat_prompt(&mission.mission, &[]);
    assert!(hint.contains("Field checks (dns)") && hint.contains("outside a session"));
    let checks = mission.mission.checks.unwrap();
    assert_eq!(checks.required, pins);
    assert!(checks.problem.is_some());
    let shown = read(&state, &[], &[]).pop().unwrap();
    assert_eq!(shown.checks, Some(checks));
    let Said::Mission { mission } = ask(&state, "person", &clear).await else {
        panic!()
    };
    assert!(mission.mission.checks.is_none());
}

// [missions.start-once]
#[tokio::test]
async fn a_plan_is_atomic_and_a_retry_cannot_extend_the_deadline() {
    use wire::{Launch, Plan};
    let (_home, state) = state();
    let now = DaemonState::now_secs();
    let launch = Launch {
        relative_start: true,
        plan: Plan {
            target: Some(240),
            judge: true,
            report_at: Some(now + 432_000),
            ..Plan::default()
        },
        schedule: Some(Schedule::Every {
            secs: 3600,
            next: now + 3600,
        }),
        limit: Some(300),
    };
    let create = |launch| Request::CreatePlanned {
        brief: "Fix failing examples.".into(),
        folder: folder(&state),
        key: None,
        require_checks: vec![],
        auto_stop: None,
        launch,
    };
    let mut invalid = launch.clone();
    invalid.limit = Some(100);
    assert!(refused(&ask(&state, "person", &create(invalid)).await));
    assert!(
        state
            .vapor_store()
            .unwrap()
            .mission_records()
            .unwrap()
            .is_empty()
    );
    let Said::Mission { mission } = ask(&state, "person", &create(launch.clone())).await else {
        panic!()
    };
    assert_eq!(mission.mission.limit, Some(300));
    assert_eq!(mission.mission.run_at, Some(now + 3600));
    assert_eq!(mission.plan.as_ref(), Some(&launch.plan));
    let mut retry = launch.clone();
    retry.plan.report_at = Some(now + 500_000);
    let Said::Mission { mission: same } = ask(&state, "person", &create(retry)).await else {
        panic!()
    };
    assert_eq!(mission.mission.id, same.mission.id);
    assert_eq!(mission.plan, same.plan);
}

// [missions.start-once]
#[tokio::test]
async fn a_notification_only_start_never_opens_a_chat_or_reuses_a_different_trigger() {
    let (_home, state) = state();
    let create = |run: &str| Request::CreatePlanned {
        brief: "Report the run.".into(),
        folder: folder(&state),
        key: None,
        auto_stop: None,
        require_checks: vec![],
        launch: wire::Launch {
            plan: wire::Plan {
                github_run: Some(run.to_owned()),
                notify_only: true,
                ..Default::default()
            },
            ..Default::default()
        },
    };
    let Said::Mission { mission } = ask(&state, "person", &create("a/b#1")).await else {
        panic!()
    };
    assert!(mission.mission.chat.is_none());
    assert_eq!(log(&state, &mission.mission.id).len(), 1);
    assert!(refused(&ask(&state, "person", &create("a/b#2")).await));
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .mission_records()
            .unwrap()
            .len(),
        1
    );
}

// [missions.start-once]
#[tokio::test]
async fn planned_retries_cannot_silently_ignore_a_stricter_bound_or_changed_anchor() {
    let (_home, state) = state();
    let now = DaemonState::now_secs();
    let create = |checks: u32, deadline: u64, delay: u64| Request::CreatePlanned {
        brief: "Report a finding.".into(),
        folder: folder(&state),
        key: None,
        auto_stop: Some(StopPolicy {
            max_checks: Some(checks),
            until: Some(now + deadline),
        }),
        require_checks: vec![],
        launch: wire::Launch {
            schedule: Some(Schedule::Every {
                secs: 3600,
                next: now + delay,
            }),
            ..Default::default()
        },
    };
    assert!(!refused(
        &ask(&state, "person", &create(100, 7200, 3600)).await
    ));
    for changed in [
        Request::Create {
            brief: "Report a finding.".into(),
            folder: folder(&state),
            key: None,
            auto_stop: Some(StopPolicy {
                max_checks: Some(1),
                until: Some(now + 7200),
            }),
        },
        create(1, 7200, 3600),
        create(100, 6000, 3600),
        create(100, 7200, 3300),
    ] {
        assert!(refused(&ask(&state, "person", &changed).await));
    }
    assert!(!refused(
        &ask(&state, "person", &create(100, 7201, 3600)).await
    ));
}

// [missions.turn] A signal is an observation. Its sender cannot dispatch a worker or
// change a watch in another mission through the same request.
#[tokio::test]
async fn waits_and_signals_share_the_mission_without_sharing_control() {
    let (_home, state) = state();
    let launch = wire::Launch {
        plan: serde_json::from_value(json!({"watches":{
            "sources":{"build":{"kind":"signal"}},"wait":[{"key":"release","any":["build"]}]
        }}))
        .unwrap(),
        ..Default::default()
    };
    let create = Request::CreatePlanned {
        brief: "Watch a release.".into(),
        folder: folder(&state),
        key: None,
        auto_stop: None,
        require_checks: vec![],
        launch,
    };
    let Said::Mission { mission } = ask(&state, "person", &create).await else {
        panic!()
    };
    assert!(mission.mission.chat.is_none());
    let id = mission.mission.id;
    let (_, worker) = session(&state, "watch-worker", Some((&id, Role::Worker))).await;
    let (_, outside) = session(&state, "watch-other", None).await;
    let arrange = |action| Request::Arrange {
        mission: Some(id.clone()),
        action,
    };
    let send = arrange(Act::Signal {
        name: "build".into(),
        key: "run-7".into(),
    });
    assert!(refused(&ask(&state, &outside, &send).await));
    assert!(refused(
        &ask(
            &state,
            &worker,
            &arrange(Act::Cancel {
                key: "release".into()
            })
        )
        .await
    ));
    assert!(refused(
        &ask(
            &state,
            "person",
            &arrange(Act::Ask {
                key: "ask".into(),
                question: "No?".into(),
                choices: vec![]
            })
        )
        .await
    ));
    assert!(!refused(&ask(&state, &worker, &send).await));
    let count = log(&state, &id).len();
    assert!(!refused(&ask(&state, &worker, &send).await));
    assert_eq!(log(&state, &id).len(), count);
    let cancel = arrange(Act::Cancel {
        key: "release".into(),
    });
    let Said::Mission { mission } = ask(&state, "person", &cancel).await else {
        panic!()
    };
    assert!(mission.progress.as_ref().unwrap()["watches"]["rules"]["release"].is_null());
}

// [missions.reads-only] A stale script must fail setup even without the CLI.
#[tokio::test]
async fn scripts_are_verified_on_creation_and_replacement_without_running_them() {
    use sha2::{Digest, Sha256};
    let (home, state) = state();
    let text = "touch executed";
    let path = home.path().join("probe.sh");
    let plan:wire::Plan=serde_json::from_value(json!({"watches":{
        "sources":{"probe":{"kind":"command","target":"probe.sh","sha256":format!("{:x}",Sha256::digest(text))}},
        "watch":[{"key":"health","any":["probe"]}]
    }})).unwrap();
    let create = Request::CreatePlanned {
        brief: "Check the queue.".into(),
        folder: folder(&state),
        key: None,
        auto_stop: None,
        require_checks: vec![],
        launch: wire::Launch {
            plan: plan.clone(),
            ..Default::default()
        },
    };
    assert!(refused(&ask(&state, "person", &create).await));
    std::fs::write(&path, text).unwrap();
    let Said::Mission { mission } = ask(&state, "person", &create).await else {
        panic!()
    };
    assert_eq!(
        std::path::Path::new(&mission.mission.folder),
        home.path().canonicalize().unwrap()
    );
    assert!(!home.path().join("executed").exists());
    std::fs::write(&path, "other").unwrap();
    let edit = Request::Edit {
        mission: Some(mission.mission.id),
        edit: Edit {
            plan: Some(wire::Plan {
                report_at: Some(DaemonState::now_secs() + 3600),
                ..plan
            }),
            ..Default::default()
        },
    };
    assert!(refused(&ask(&state, "person", &edit).await));
    assert!(!home.path().join("executed").exists());
}

// [missions.recover] [missions.any-client] The report comes from another
// worker. Keep it for the details while the list explains the restriction.
#[tokio::test]
async fn mission_summary_preserves_warnings_when_a_worker_reports() {
    let (_home, state) = state();
    let id = new_mission(&state, "warnings").await;
    let db = state.vapor_store().unwrap();
    db.add_to_mission(
        &id,
        &NewEntry {
            author: Author::Worker,
            kind: EntryKind::Result,
            text: "Uploaded the guide.".into(),
            session: Some(format!("{id}-w2")),
            key: None,
        },
        DaemonState::now_secs(),
    )
    .unwrap();
    let listed = db.list_missions(Some(&id), 0).unwrap().pop().unwrap();
    let mut manager = Manager::default();
    let check = |manager: &Manager, line: &str, warning: Option<&str>| {
        let (row, _) = on_the_screen(
            &Listed {
                manager: manager.json(),
                mission: MissionRecord {
                    status_line: line.into(),
                    ..listed.mission.clone()
                },
                ..listed.clone()
            },
            &[],
            &[],
            str::to_string,
        );
        let summary = serde_json::to_value(&row.summary).unwrap();
        assert_eq!(summary["latest"]["text"], "Uploaded the guide.");
        assert_eq!(
            summary["status_first"] == true,
            warning.is_some(),
            "{line} {summary}"
        );
        if let Some(why) = warning {
            assert!(row.status.contains(why), "{}", row.status);
        }
    };
    check(&manager, "Yesterday.", None);
    manager.before_hourly_wait = Some("Yesterday.".into());
    check(
        &manager,
        "At the hourly limit of six turns.",
        Some("hourly limit"),
    );
    manager.before_hourly_wait = None;
    manager.trouble.failed = 1;
    manager.trouble.why = "More than 12 actions.".into();
    check(&manager, "Yesterday.", Some("None ran."));
    manager.trouble = Default::default();
    manager.workers.push(
        serde_json::from_value(json!({
            "name": "w1", "session": "w1", "stage": Stage::Open, "model": "sol",
            "brief": "Test it.", "weaker": "A weaker model had room."
        }))
        .unwrap(),
    );
    check(&manager, "Yesterday.", Some("weaker"));
}

// [missions.list] Routine scheduled results don't need a model turn to reach the list.
#[tokio::test]
async fn mission_summary_reads_the_same_report_with_or_without_log_lines() {
    let (_home, state) = state();
    let id = new_mission(&state, "summary").await;
    let db = state.vapor_store().unwrap();
    let now = DaemonState::now_secs() + 120;
    assert_eq!(look(&db, &id, now, None), 1);
    assert_eq!(look(&db, &id, now, Some(now + 86400)), 1);
    let first = super::look(&state, Some(id.clone()), 10)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let review = first.summary.review.unwrap();
    assert_eq!(review.at, now);
    assert_eq!(review.brief_revision, first.mission.brief_revision);
    assert_eq!(review.read_through, first.mission.read_to);
    let note = first
        .log
        .iter()
        .find(|e| Some(e.seq) == review.seq)
        .unwrap();
    assert_eq!(note.author, Author::Manager);
    assert_eq!(note.kind, EntryKind::Note);
    assert_eq!(note.text, review.headline);
    let add = |author, kind, text: &str| {
        db.add_to_mission(
            &id,
            &NewEntry {
                author,
                kind,
                text: text.into(),
                session: Some(format!("{id}-w2")),
                key: None,
            },
            now,
        )
        .unwrap()
    };
    add(Author::Worker, EntryKind::Problem, "First attempt failed.");
    let seq = add(
        Author::Worker,
        EntryKind::Result,
        "Retry passed.\n  DB_PASSWORD=example-value\tAll files agree.",
    );
    for _ in 0..LINES + 1 {
        add(Author::Vapor, EntryKind::Note, "Kept the worktree.");
    }
    let saved = db.mission_record(&id).unwrap().unwrap();
    let expected = json!({"seq":seq, "at":now, "by":"w2", "kind":"result",
        "text":"Retry passed. DB_PASSWORD=[redacted] All files agree."});
    let row = &read(&state, &[], &[])[0];
    assert_eq!(
        serde_json::to_value(row).unwrap()["summary"]["latest"],
        expected
    );
    assert_eq!(row.status, "Fine.");
    for n in [0, 1, 60] {
        let shown = super::look(&state, Some(id.clone()), n)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(shown.log.len(), n.min(saved.last_line as usize));
        assert_eq!(shown.mission, saved);
        assert_eq!(
            serde_json::to_value(&shown).unwrap()["summary"]["latest"],
            expected
        );
    }
    let Said::Missions { missions } = ask(
        &state,
        "person",
        &Request::List {
            all: false,
            summary: false,
        },
    )
    .await
    else {
        panic!("no list")
    };
    assert!(missions[0].log.is_empty());
    assert_eq!(
        serde_json::to_value(&missions[0]).unwrap()["summary"]["latest"],
        expected
    );
    let compact = ask(
        &state,
        "person",
        &Request::List {
            all: false,
            summary: true,
        },
    )
    .await;
    let Said::Summaries { missions: ref rows } = compact else {
        panic!("no compact list")
    };
    assert_eq!(rows, &[vapor_core::missions::check_in(&missions[0])]);
    assert_eq!(rows[0].summary.review.as_ref(), Some(&review));
    assert!(review.read_through < seq);
    let wire = serde_json::to_string(&compact).unwrap();
    assert!(wire.len() < serde_json::to_string(&missions).unwrap().len());
    for excluded in [
        "example-value",
        "First attempt failed.",
        "Kept the worktree.",
        "\"folder\"",
        "\"log\"",
        "\"workers\"",
        "\"brief\"",
        "\"progress\"",
    ] {
        assert!(!wire.contains(excluded), "{excluded}");
    }
    let earlier = rows[0].summary.earlier.as_ref().unwrap();
    assert_eq!(earlier.seq, seq - 1);
    assert_eq!(earlier.kind, EntryKind::Problem);
    assert_eq!(earlier.text, format!("See log entry {}.", seq - 1));
    assert_eq!(db.mission_record(&id).unwrap().unwrap(), saved);
    assert_eq!(look(&db, &id, now + 121, None), 2);
    assert_eq!(look(&db, &id, now + 121, Some(now + 86400)), 2);
    let row = &read(&state, &[], &[])[0];
    assert!(serde_json::to_value(row).unwrap()["summary"]["latest"].is_null());
    let updated = row.summary.review.as_ref().unwrap();
    assert_eq!(updated.at, now + 121);
    assert!(updated.read_through >= seq);
    assert_eq!(updated.seq, None, "An identical headline adds no log entry");
}

// [missions.any-client] Exercise the authenticated worker endpoint and
// both projections for every family, including OpenCode's wrapper records.
#[tokio::test]
async fn mission_summary_accepts_worker_receipts_from_every_client() {
    let (_home, state) = state();
    let id = new_mission(&state, "clients").await;
    let mut seen = Vec::new();
    for (i, family) in Family::ALL.into_iter().enumerate() {
        let client = family.client();
        if !seen.contains(&client) {
            seen.push(client);
        }
        let (task_id, token) =
            session(&state, &format!("test-{i}"), Some((&id, Role::Worker))).await;
        let mut task = state.get_task(&task_id).unwrap();
        // OpenCode uses the wrapper's provider. Its saved choice identifies the client.
        task.provider = client.provider().unwrap_or(ProviderKind::Claude);
        task.facets
            .insert("vapor.choice".into(), json!(Started::new(family, None)));
        state.hold_tasks().upsert(task);
        let saved = state.get_task(&task_id).unwrap();
        assert_eq!(super::super::sessions::client(&saved), client);
        let write = |kind, text: &str, key: &str| Request::Log {
            to: None,
            kind,
            text: text.into(),
            key: format!("{i}-{key}"),
        };
        let problem = write(EntryKind::Problem, "Unfiltered diagnostics.", "problem");
        let result = write(
            EntryKind::Result,
            "Verified.\nDB_PASSWORD=example-value",
            "result",
        );
        let Said::Logged { seq: first } = ask(&state, &token, &problem).await else {
            panic!("{family:?} failed to log the problem")
        };
        let Said::Logged { seq } = ask(&state, &token, &result).await else {
            panic!("{family:?} failed to log the result")
        };
        assert_eq!(ask(&state, &token, &result).await, Said::Logged { seq });
        let Said::Summaries { missions } = ask(
            &state,
            "person",
            &Request::List {
                all: false,
                summary: true,
            },
        )
        .await
        else {
            panic!("missing check-in")
        };
        let summary = &missions[0].summary;
        assert_eq!(*summary, read(&state, &[], &[])[0].summary);
        let latest = summary.latest.as_ref().unwrap();
        assert_eq!(latest.seq, seq);
        assert_eq!(latest.text, "Verified. DB_PASSWORD=[redacted]");
        let earlier = summary.earlier.as_ref().unwrap();
        assert_eq!(earlier.seq, first);
        assert_eq!(earlier.text, format!("See log entry {first}."));
    }
    for client in Client::ALL {
        assert!(seen.contains(&client), "untested client {client:?}");
    }
}

// [missions.stop] A late report can inform the reader without starting work.
#[tokio::test]
async fn mission_summary_preserves_a_report_pause_after_a_late_problem() {
    let (_home, state) = state();
    let id = new_mission(&state, "paused").await;
    pause_for_report(&state, &id);
    let db = state.vapor_store().unwrap();
    let saved = db.mission_record(&id).unwrap().unwrap();
    let at = DaemonState::now_secs();
    let seq = db
        .add_to_mission(
            &id,
            &NewEntry {
                author: Author::Vapor,
                kind: EntryKind::Problem,
                text: "The check failed.".into(),
                session: Some(format!("{id}-w1")),
                key: None,
            },
            at,
        )
        .unwrap();
    let row = &read(&state, &[], &[])[0];
    assert_eq!(row.state, MissionState::Paused);
    assert_eq!(row.status, saved.status_line);
    assert!(row.next_check.is_none() && row.report_pause.is_some());
    assert_eq!(
        serde_json::to_value(row).unwrap()["summary"]["latest"],
        json!({"seq":seq, "at":at, "by":"vapor", "kind":"problem", "text":"The check failed."})
    );
}

// [missions.list] A session can finish, change missions, or lose its watch
// between two draws of the same card.
#[tokio::test]
async fn mission_summary_uses_only_the_current_missions_live_landing() {
    use vapor_proto::home::{Place, TurnEnd};
    use wire::MissionActivity;
    let (_home, state) = state();
    let id = new_mission(&state, "landing").await;
    let (chat, _) = session(&state, "chat", Some((&id, Role::Chat))).await;
    let mut listed = state
        .vapor_store()
        .unwrap()
        .list_missions(Some(&id), 0)
        .unwrap()
        .pop()
        .unwrap();
    listed.mission.chat = Some(chat.clone());
    let mut row = crate::home::read(&state)
        .sessions
        .into_iter()
        .find(|s| s.id == chat)
        .unwrap();
    row.place = Place::Rex {
        group: "missions".into(),
        tab: "one".into(),
        order: 0,
    };
    row.state = SessionState::Done;
    row.turn_end = Some(TurnEnd::Landing);
    let show = |s: &Session| on_the_screen(&listed, std::slice::from_ref(s), &[], str::to_string).0;
    assert_eq!(show(&row).summary.activity, Some(MissionActivity::Landing));
    row.state = SessionState::Working;
    assert_eq!(show(&row).state, MissionState::Working);
    assert_eq!(show(&row).summary.activity, None);
    row.state = SessionState::Done;
    row.mission = Some("other".into());
    assert_eq!(show(&row).summary.activity, None);
    row.mission = Some(id);
    row.place = Place::Nowhere;
    assert_eq!(show(&row).summary.activity, None);
}

// [missions.stop] [missions.list]
#[tokio::test]
async fn repair_routes_need_the_person_and_a_preview_writes_nothing() {
    use wire::repairs::RouteAction;
    let (_home, state) = state();
    let source = new_mission(&state, "report").await;
    let owner = new_mission(&state, "repair").await;
    let (_, chat) = session(&state, "repair-chat", Some((&owner, Role::Chat))).await;
    let (_, worker) = session(&state, "repair-w1", Some((&owner, Role::Worker))).await;
    let finding = Request::Arrange {
        mission: Some(source.clone()),
        action: Act::Finding {
            key: "docs-retry".into(),
            title: Some("Private title".into()),
            priority: Some(wire::Priority::P1),
            state: wire::Disposition::Reported,
            detail: "Private next step.".into(),
        },
    };
    assert!(matches!(
        ask(&state, "person", &finding).await,
        Said::Mission { .. }
    ));
    let route = |action| Request::Route {
        from: source.clone(),
        to: owner.clone(),
        prefix: "docs-".into(),
        action,
    };
    let read = || {
        state
            .vapor_store()
            .unwrap()
            .list_missions(None, 100)
            .unwrap()
    };
    let before = read();
    for actor in [&worker, &chat] {
        // The list already exposes the records. Agents may prepare the
        // same read-only preview as a person before requesting a decision.
        let Said::Route { eligible, held, .. } =
            ask(&state, actor, &route(RouteAction::Preview)).await
        else {
            panic!("missing preview")
        };
        assert_eq!(eligible, ["docs-retry"]);
        assert!(held.is_empty());
        assert_eq!(read(), before);
        for action in [RouteAction::Accept, RouteAction::Remove] {
            assert!(matches!(
                ask(&state, actor, &route(action)).await,
                Said::Refused { .. }
            ));
        }
        let direct = Request::Take {
            mission: Some(owner.clone()),
            from: source.clone(),
            keys: vec!["docs-retry".into()],
            replace_owner: None,
        };
        assert!(matches!(
            ask(&state, actor, &direct).await,
            Said::Refused { .. }
        ));
    }
    let Said::Route { eligible, held, .. } =
        ask(&state, "person", &route(RouteAction::Preview)).await
    else {
        panic!()
    };
    assert_eq!(eligible, ["docs-retry"]);
    assert!(held.is_empty());
    assert_eq!(read(), before);
    for action in [RouteAction::Accept, RouteAction::Remove] {
        let before = read();
        assert!(matches!(
            ask(&state, "person", &route(action)).await,
            Said::Route { .. }
        ));
        let saved = read();
        for previous in &before {
            let row = saved
                .iter()
                .find(|row| row.mission.id == previous.mission.id)
                .unwrap();
            assert_eq!(row.mission.last_line, previous.mission.last_line + 1);
            assert_eq!(row.mission.run_at, previous.mission.run_at);
        }
        assert!(matches!(
            ask(&state, "person", &route(action)).await,
            Said::Route { .. }
        ));
        assert_eq!(read(), saved);
        let Said::Summaries { missions } = ask(
            &state,
            "person",
            &Request::List {
                all: false,
                summary: true,
            },
        )
        .await
        else {
            panic!()
        };
        let desk = missions.iter().find(|m| m.id == source).unwrap();
        let totals = desk.repairs.unwrap();
        assert_eq!(totals.unassigned.p1, 1);
        assert_eq!(totals.verified.p1, 0);
        let output = serde_json::to_string(&missions).unwrap();
        for private in ["docs-retry", "docs-", "Private title", "Private next step."] {
            assert!(!output.contains(private));
        }
    }
}

// [missions.stop] Keep private evidence in show, not in a summary or list row.
#[test]
fn a_report_shows_only_the_current_owners_stage_and_does_not_count_a_merge_as_a_repair() {
    use wire::{
        Disposition, Finding, Priority,
        repairs::{Alert, FollowUp, Progress, Stage},
    };
    let mut reports = findings::Reports::default();
    let sent = Finding {
        priority: Priority::P1,
        title: "Retry upload".into(),
        state: Disposition::Reported,
        detail: "Report steps.".into(),
        from: None,
        to: Some("repairs".into()),
    };
    let mut report = FollowUp::default();
    report.progress.insert(
        "retry".into(),
        Progress {
            alert: Some(Alert::StalledOwner),
            review_at: Some(20),
            ..Progress::default()
        },
    );
    reports.remember(
        "audit",
        MissionState::Resting,
        (
            Status::Active,
            [("retry".into(), sent.clone())].into(),
            report,
        ),
    );
    let mut book = FollowUp::default();
    book.progress.insert(
        "retry".into(),
        Progress {
            stage: Some(Stage::Merged),
            review_at: Some(90),
            pr: Some("https://github.com/example/docs/pull/9".into()),
            ..Progress::default()
        },
    );
    for (state, disposition, reason) in [
        (
            MissionState::Resting,
            Disposition::Open,
            Some(Alert::StalledOwner),
        ),
        (
            MissionState::Paused,
            Disposition::Open,
            Some(Alert::Stopped),
        ),
        (MissionState::Archived, Disposition::Verified, None),
        (MissionState::Archived, Disposition::Deferred, None),
    ] {
        let owned = Finding {
            from: Some("audit".into()),
            to: None,
            state: disposition,
            detail: "Private case evidence.".into(),
            ..sent.clone()
        };
        reports.remember(
            "repairs",
            state,
            (
                match state {
                    MissionState::Paused => Status::Paused,
                    MissionState::Archived => Status::Archived,
                    _ => Status::Active,
                },
                [("retry".into(), owned)].into(),
                book.clone(),
            ),
        );
        let (items, links, follow) = reports.for_mission("audit");
        assert_eq!(items["retry"].state, disposition);
        assert_eq!(links["repairs"], state);
        assert_eq!(follow.progress["retry"].stage, Some(Stage::Merged));
        assert_eq!(follow.progress["retry"].alert, reason);
        assert_eq!(follow.progress["retry"].review_at, reason.map(|_| 20));
        let counts = vapor_core::missions::repairs::totals(&items, &follow).unwrap();
        assert_eq!(counts.open.p1, u32::from(disposition == Disposition::Open));
        assert_eq!(
            counts.verified.p1,
            u32::from(disposition == Disposition::Verified)
        );
        assert_eq!(
            counts.deferred.p1,
            u32::from(disposition == Disposition::Deferred)
        );
        assert_eq!(counts.unassigned.p1, 0);
        let summary = serde_json::to_string(&(counts, reports.summary("audit"))).unwrap();
        assert!(!summary.contains("Private") && !summary.contains("pull/9"));
    }
}

#[test]
fn repair_review_requires_an_active_schedule_even_if_the_owner_is_also_the_report() {
    use wire::{
        Disposition, Finding, Priority,
        repairs::{Alert, FollowUp, Progress},
    };
    let item = Finding {
        priority: Priority::P1,
        title: "Retry upload".into(),
        state: Disposition::Open,
        detail: "Test one retry.".into(),
        from: None,
        to: None,
    };
    let mut book = FollowUp::default();
    book.progress.insert(
        "retry".into(),
        Progress {
            review_at: Some(90),
            ..Default::default()
        },
    );
    let mut reports = findings::Reports::default();
    for (status, state, watching) in [
        (Status::Paused, MissionState::NeedsYou, false),
        (Status::Archived, MissionState::Archived, false),
        (Status::Paused, MissionState::Done, false),
        (Status::Active, MissionState::Done, true),
        (Status::Active, MissionState::NeedsYou, true),
    ] {
        reports.remember(
            "owner",
            state,
            (
                status,
                [("retry".into(), item.clone())].into(),
                book.clone(),
            ),
        );
        let (items, _, copy) = reports.for_mission("owner");
        assert_eq!(copy.progress["retry"].review_at, watching.then_some(90));
        assert_eq!(
            copy.progress["retry"].alert,
            (!watching).then_some(Alert::Stopped)
        );
        let counts = vapor_core::missions::repairs::totals(&items, &copy).unwrap();
        assert_eq!(counts.needs_review.p1, u32::from(!watching));
        assert_eq!(counts.open.p1, 1);
    }
}

#[tokio::test]
async fn an_unreadable_manager_is_incomplete_in_the_repair_queue_and_the_summary() {
    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::load_or_new(
        Default::default(),
        Some(home.path().join("pool.json")),
        None,
    )
    .unwrap()
    .with_home_dir(home.path().to_owned());
    state.set_local_token("person".into());
    let id = new_mission(&state, "report").await;
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute_batch(r#"UPDATE missions SET manager='{"turns":{"future":1},"findings":{"retry":{"priority":"P0","title":"Retry","state":"reported","detail":"Test one retry."}}}'"#).unwrap();
    let list = |summary| Request::List {
        all: false,
        summary,
    };
    let Said::Missions { missions } = ask(&state, "person", &list(false)).await else {
        panic!("missing list")
    };
    assert_eq!(missions.len(), 1);
    let row = &missions[0];
    assert_eq!(row.mission.id, id);
    assert!(row.findings.is_empty() && row.summary.incomplete);
    let Said::Summaries { missions } = ask(&state, "person", &list(true)).await else {
        panic!("missing check-in")
    };
    assert!(missions[0].summary.incomplete);
    // Projection must not write back an empty manager or pause the mission.
    let saved = state
        .vapor_store()
        .unwrap()
        .list_missions(Some(&id), 0)
        .unwrap()
        .remove(0);
    assert!(saved.manager.contains("future") && !saved.incomplete);
    assert_eq!(saved.mission.status, Status::Active);
    let (screen, _) = on_the_screen(&saved, &[], &[], str::to_string);
    assert!(screen.summary.incomplete);
}

#[test]
fn a_second_finding_does_not_vouch_for_an_orphan_with_the_same_archived_report() {
    use wire::{Disposition, Finding, Priority, repairs::Alert};
    let sent = Finding {
        priority: Priority::P1,
        title: "Upload".into(),
        state: Disposition::Reported,
        detail: "Test.".into(),
        from: None,
        to: Some("owner".into()),
    };
    let owned = Finding {
        state: Disposition::Open,
        from: Some("report".into()),
        to: None,
        ..sent.clone()
    };
    let mut reports = findings::Reports::default();
    reports.remember(
        "owner",
        MissionState::Working,
        (
            Status::Active,
            [
                ("good".into(), owned.clone()),
                ("missing".into(), owned.clone()),
                ("changed".into(), owned),
            ]
            .into(),
            Default::default(),
        ),
    );
    reports.remember(
        "report",
        MissionState::Archived,
        (
            Status::Archived,
            [
                ("good".into(), sent.clone()),
                (
                    "changed".into(),
                    Finding {
                        priority: Priority::P0,
                        ..sent
                    },
                ),
            ]
            .into(),
            Default::default(),
        ),
    );
    let (_, links, book) = reports.for_mission("owner");
    assert_eq!(links["report"], MissionState::Archived);
    assert!(!book.progress.contains_key("good"));
    for key in ["missing", "changed"] {
        assert_eq!(book.progress[key].alert, Some(Alert::MissingReceipt));
    }
}

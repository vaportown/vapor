// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run host requests outside the terminal paint loop. One pending operation keeps
//! repeated keypresses from submitting overlapping commands for a stale revision.
use crate::{VaporClient, client::MissionFailure};
use serde_json::Value;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use tokio::runtime::Handle;
use vapor_proto::missions::{Mission, MissionCommand, MissionList};
use vapor_tui::{
    TuiAction, TuiState,
    app::passes::{Failure, Page, Request},
};

pub(crate) const ROWS: usize = 24;

pub(crate) fn can_create(client: &VaporClient, personal: bool) -> bool {
    personal && client.endpoint().is_some_and(|ep| ep.is_local())
}

enum Update {
    Projects(String, String, Vec<vapor_proto::ProjectInfo>),
    Created(Box<Mission>),
    ProjectChanged,
    Page {
        page: MissionList,
        cursors: Vec<String>,
        notice: Option<String>,
    },
    Interview(String),
}

fn project_directory(path: &str) -> Option<String> {
    std::fs::canonicalize(path)
        .ok()
        .filter(|path| path.is_dir())
        .and_then(|path| path.into_os_string().into_string().ok())
}

fn review_projects(
    owner: String,
    mut projects: Vec<vapor_proto::ProjectInfo>,
) -> Result<Update, String> {
    // The host saves a canonical directory. Freeze that path before review so a
    // moved link can't redirect a confirmation or change the bytes of a retry.
    for project in &mut projects {
        if project.host_id.as_ref().is_some_and(|id| id.0 == owner)
            && std::path::Path::new(&project.path).is_absolute()
        {
            project.path = project_directory(&project.path).unwrap_or_default();
        }
    }
    Ok(Update::Projects(
        crate::mission::request_id()?,
        owner,
        projects,
    ))
}

pub(crate) struct MissionPanel {
    pending: Option<Receiver<Result<Update, String>>>,
    history: Option<HistoryRead>,
}

// A pass read never blocks a Mission command. Closing its reader cancels
// only that GET, including when a new visit names the same Mission.
struct HistoryRead {
    request: Request,
    receiver: Receiver<Result<Page, Failure>>,
    task: tokio::task::AbortHandle,
}

impl Drop for HistoryRead {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn pass_page(data: &Value, after: Option<&str>) -> Option<Page> {
    let passes = data["passes"].as_array()?;
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    let mut last = None;
    for pass in passes {
        let id = pass["id"].as_str()?;
        if id.trim().is_empty()
            || id.len() > 256
            || id.chars().any(char::is_control)
            || Some(id) == after
            || !seen.insert(id)
        {
            return None;
        }
        last = Some(id);
        let status = pass["state"].as_str()?.replace('_', " ");
        let requested = match pass.get("fuel_stop_requested") {
            Some(Value::Bool(yes)) => *yes,
            None => false,
            _ => return None,
        };
        let charge = if let Some(actual) = pass["actual_microfuel"].as_u64() {
            format!("{:.2} used", actual as f64 / 1e6)
        } else {
            let reserved = pass["reserved_microfuel"].as_u64()? as f64 / 1e6;
            if requested && status == "estimated" {
                format!("{reserved:.2} reserved at launch")
            } else {
                format!("{reserved:.2} reserved")
            }
        };
        let stop = if requested {
            "Fuel stop requested · "
        } else {
            ""
        };
        rows.push(format!("{stop}{status} · {charge}"));
        // Older daemons omit route evidence. The host bounds each pass at
        // 128 segments, with no separate cursor for these nested rows.
        if let Some(routes) = pass.get("routes") {
            let routes = routes.as_array()?;
            if routes.len() > 128 {
                return None;
            }
            for route in routes {
                let requested = route["requested_model"].as_str()?;
                let observed = route["observed_model"].as_str().unwrap_or("unconfirmed");
                rows.push(format!("  Requested {requested} · observed {observed}"));
            }
        }
    }
    let next = match &data["next_cursor"] {
        Value::Null => None,
        Value::String(id) if Some(id.as_str()) == last => Some(id.clone()),
        _ => return None,
    };
    let latest_run_id = passes
        .first()
        .filter(|_| after.is_none())
        .and_then(|pass| pass["id"].as_str())
        .map(str::to_owned);
    Some(Page {
        rows,
        next,
        latest_run_id,
    })
}

impl MissionPanel {
    pub(crate) fn new() -> Self {
        Self {
            pending: None,
            history: None,
        }
    }

    pub(crate) fn start(
        &mut self,
        action: TuiAction,
        state: &mut TuiState,
        client: &VaporClient,
        runtime: &Handle,
    ) {
        if let TuiAction::MissionHistory { id, host } = &action {
            let Some(request) = state
                .pass_request()
                .filter(|r| &r.id == id && &r.host == host)
            else {
                return;
            };
            if self
                .history
                .as_ref()
                .is_some_and(|read| &read.request == request)
            {
                return;
            }
            let (sender, receiver) = channel();
            let query = request.clone();
            let client = client.clone();
            let task = crate::client::spawn_session_task(runtime, async move {
                let after = query.after.as_deref();
                let result = match client
                    .mission_pass_page(&query.host, &query.id, after)
                    .await
                {
                    Ok(data) => pass_page(&data, after).ok_or(Failure::Unavailable),
                    Err(MissionFailure::Interrupted(_)) => Err(Failure::Interrupted),
                    Err(_) => Err(Failure::Unavailable),
                };
                let _ = sender.send(result);
            });
            self.history = Some(HistoryRead {
                request: request.clone(),
                receiver,
                task: task.abort_handle(),
            });
            return;
        }
        if matches!(action, TuiAction::PrepareMission | TuiAction::CreateMission)
            && (self.pending.is_some()
                || !can_create(
                    client,
                    crate::client::require_person_context("Missions").is_ok(),
                )
                || std::env::var_os("VAPOR_HOST_ID").is_some()
                || std::env::var_os(crate::client::AUTH_TOKEN_ENV).is_some()
                || std::env::var_os(crate::client::CLOUD_TOKEN_ENV).is_some())
        {
            state.mission_request_failed();
            return;
        }
        if self.pending.is_some() {
            if !matches!(
                action,
                TuiAction::LoadMissions | TuiAction::NextMissions | TuiAction::PreviousMissions
            ) {
                state.status_message = Some("A Mission request is still in progress.".into());
            }
            return;
        }
        let mut cursors = state.mission_cursors.clone();
        match &action {
            TuiAction::NextMissions => {
                if let Some(last) = state.missions.last() {
                    cursors.push(last.id.clone());
                } else {
                    return;
                }
            }
            TuiAction::PreviousMissions => {
                cursors.pop();
            }
            _ => {}
        }
        let reviewed = state.reviewed_mission();
        let (tx, rx) = channel();
        let client = client.clone();
        let mut host = std::env::var("VAPOR_HOST_ID").ok();
        self.pending = Some(rx);
        crate::client::spawn_session_task(runtime, async move {
            let result = async {
                let mut notice = None;
                match action {
                    TuiAction::PrepareMission => {
                        let owner = client.mission_page(None, None, 1).await?.host;
                        let projects = client
                            .mission_request("GET", "/v1/projects", Some(&owner), None)
                            .await?;
                        return tokio::task::spawn_blocking(move || {
                            review_projects(owner, projects)
                        })
                        .await
                        .map_err(|e| e.to_string())?;
                    }
                    TuiAction::CreateMission => {
                        let command = reviewed.ok_or("Review this Mission before creating it.")?;
                        // Verify the host before disclosing the instructions. The daemon
                        // also checks command.host before applying or replaying a write.
                        client.mission_page(Some(&command.host), None, 1).await?;
                        // Older daemons ignore reviewed_cwd. Recheck locally too,
                        // before sending a prompt to a redirected directory.
                        let command = tokio::task::spawn_blocking(move || {
                            let vapor_proto::missions::MissionAction::Create { brief } =
                                &command.action
                            else {
                                return Err("Review this Mission before creating it.");
                            };
                            Ok((project_directory(&brief.cwd).as_ref() == Some(&brief.cwd))
                                .then_some(command))
                        })
                        .await
                        .map_err(|e| e.to_string())??;
                        let Some(command) = command else {
                            return Ok(Update::ProjectChanged);
                        };
                        return match client.reviewed_mission_command(&command).await {
                            Ok(saved) => Ok(Update::Created(Box::new(saved))),
                            Err(crate::client::MissionFailure::Project(_)) => {
                                Ok(Update::ProjectChanged)
                            }
                            Err(crate::client::MissionFailure::Other(message)) => Err(message),
                            Err(MissionFailure::Interrupted(message)) => Err(message),
                        };
                    }
                    TuiAction::SetupMission => {
                        return crate::mission::setup_session(&client, false)
                            .await
                            .map(Update::Interview);
                    }
                    TuiAction::MissionControl {
                        id,
                        host: owner,
                        revision,
                        action,
                    } => {
                        if host.as_ref().is_some_and(|h| h != &owner) {
                            return Err("The selected Mission is on a different host.".into());
                        }
                        let command = MissionCommand {
                            request_id: crate::mission::request_id()?,
                            mission_id: id,
                            host: owner.clone(),
                            expected_revision: revision,
                            action,
                        };
                        let changed = client.mission_command(&command).await?;
                        if changed.id != command.mission_id || changed.host != owner {
                            return Err("The host returned a different Mission.".into());
                        }
                        notice = Some(format!("Updated {}.", changed.brief.title));
                        host = Some(owner);
                    }
                    _ => {}
                }
                let page = client
                    .mission_page(
                        host.as_deref(),
                        cursors.last().map(String::as_str),
                        ROWS + 1,
                    )
                    .await?;
                Ok(Update::Page {
                    page,
                    cursors,
                    notice,
                })
            }
            .await;
            let _ = tx.send(result);
        });
    }

    pub(crate) fn collect(&mut self, state: &mut TuiState, client: &VaporClient, runtime: &Handle) {
        if let Some(read) = &self.history {
            if state.pass_request() != Some(&read.request) {
                state.cancel_passes(&read.request);
                self.history = None;
            } else if let Some(result) = match read.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err(Failure::Interrupted)),
                Err(TryRecvError::Empty) => None,
            } {
                state.receive_passes(&read.request, result);
                self.history = None;
            }
        }
        let Some(rx) = &self.pending else {
            return;
        };
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("The Mission request ended before the host replied.".into())
            }
            Ok(result) => result,
        };
        self.pending = None;
        match result {
            Ok(Update::Projects(id, host, projects)) => state.mission_projects(id, host, projects),
            Ok(Update::Created(saved)) => state.mission_created(&saved),
            Ok(Update::ProjectChanged) => {
                if let Some(action) = state.mission_project_changed() {
                    self.start(action, state, client, runtime);
                }
            }
            Ok(Update::Page {
                mut page,
                cursors,
                notice,
            }) => {
                let has_next = page.next_cursor.is_some() || page.missions.len() > ROWS;
                page.missions.truncate(ROWS);
                state.replace_mission_page(page.missions, cursors, has_next);
                state.status_message = notice;
                if let Some(action) = state.refresh_passes() {
                    self.start(action, state, client, runtime);
                }
            }
            Ok(Update::Interview(message)) => state.status_message = Some(message),
            Err(error) => {
                state.mission_request_failed();
                state.mission_notice = Some(error.clone());
                state.status_message = Some(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_tui::GraphicsMode;

    #[test]
    fn manual_missions_require_a_local_person_at_a_direct_endpoint() {
        for (address, personal, allowed) in [
            ("http://127.0.0.1:7845", true, true),
            ("http://127.0.0.1:7845", false, false),
            ("http://127.0.0.1:7845/api/relay", true, false),
            ("https://example.invalid/api/relay", true, false),
            ("https://example.invalid", true, false),
        ] {
            let client = VaporClient::new(address, None).unwrap();
            assert_eq!(can_create(&client, personal), allowed);
        }
    }

    #[test]
    fn a_review_freezes_the_project_directory_before_a_link_can_move() {
        let root = tempfile::tempdir().unwrap();
        let alias = root.path().join("alias");
        let original = root.path().join("original");
        std::fs::create_dir(&original).unwrap();
        std::os::unix::fs::symlink(&original, &alias).unwrap();
        let project = serde_json::from_value(serde_json::json!({
            "name":"alias","path":alias,"host_id":"local","active_rex_session":false
        }))
        .unwrap();
        let Update::Projects(_, _, projects) =
            review_projects("local".into(), vec![project]).unwrap()
        else {
            panic!()
        };
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(root.path(), &alias).unwrap();
        assert_eq!(
            projects[0].path,
            original.canonicalize().unwrap().to_str().unwrap()
        );
    }

    fn mission(host: &str, id: &str) -> Mission {
        serde_json::from_value(serde_json::json!({
            "id":id, "host":host, "revision":1, "status":"active",
            "brief":{"title":"Review", "instructions":"Check the results.", "project":"Work",
                "cwd":"/work", "work_class":"taste", "daily_microfuel":20000000,
                "capacity_microfuel":60000000, "estimate_microfuel":10000000, "wake":{"kind":"manual"}},
            "balance_microfuel":20000000, "goals":[], "pending_wake":false
        })).unwrap()
    }

    #[test]
    fn fuel_stop_history_keeps_price_and_does_not_guess_from_spend_or_older_hosts() {
        let mut data = serde_json::json!({"passes":[
            {"id":"a","state":"estimated","reserved_microfuel":40_000_000,"fuel_stop_requested":true},
            {"id":"b","state":"measured","actual_microfuel":60_000_000,"fuel_stop_requested":true},
            {"id":"c","state":"measured","actual_microfuel":90_000_000,"fuel_stop_requested":false},
            {"id":"d","state":"measured","actual_microfuel":99_000_000},
            {"id":"e","state":"running","reserved_microfuel":5_000_000,"fuel_stop_requested":true},
            {"id":"f","state":"estimated","reserved_microfuel":1_000_000,"fuel_stop_requested":false},
            {"id":"g","state":"estimated","reserved_microfuel":2_000_000}
        ]});
        let page = pass_page(&data, None).unwrap();
        assert_eq!(
            page.rows,
            [
                "Fuel stop requested · estimated · 40.00 reserved at launch",
                "Fuel stop requested · measured · 60.00 used",
                "measured · 90.00 used",
                "measured · 99.00 used",
                "Fuel stop requested · running · 5.00 reserved",
                "estimated · 1.00 reserved",
                "estimated · 2.00 reserved",
            ]
        );
        data["passes"][0]["fuel_stop_requested"] = Value::from("true");
        assert!(pass_page(&data, None).is_none());
    }

    // spec[verify mission.reference.host-qualified+2]
    #[test]
    fn pass_pages_include_every_route_and_reject_stalled_or_forged_boundaries() {
        let routes = (1..=128)
            .map(|n| {
                serde_json::json!({
                    "requested_model":format!("review-{n}"), "observed_model":null
                })
            })
            .collect::<Vec<_>>();
        let passes = (1..=32).map(|n| serde_json::json!({
            "id": format!("p{n}"), "mission_id":"report", "state":"awaiting_launch_confirmation",
            "reserved_microfuel":1000000, "started_at_secs":123
        })).collect::<Vec<_>>();
        let mut data = serde_json::json!({"passes":passes,"next_cursor":"p32"});
        data["passes"][31]["routes"] = Value::Array(routes);
        let page = pass_page(&data, None).unwrap();
        assert_eq!(page.latest_run_id.as_deref(), Some("p1"));
        assert!(
            pass_page(&data, Some("prior"))
                .unwrap()
                .latest_run_id
                .is_none()
        );
        assert!(
            pass_page(&serde_json::json!({"passes":[]}), None)
                .unwrap()
                .latest_run_id
                .is_none()
        );
        assert_eq!(page.next.as_deref(), Some("p32"));
        assert_eq!(page.rows.len(), 32 + 128);
        assert_eq!(
            page.rows[31],
            "awaiting launch confirmation · 1.00 reserved"
        );
        assert_eq!(
            page.rows.last().unwrap(),
            "  Requested review-128 · observed unconfirmed"
        );
        assert!(pass_page(&data, Some("p32")).is_none());
        data["next_cursor"] = Value::from("different");
        assert!(pass_page(&data, None).is_none());
        data["next_cursor"] = Value::Null;
        data["passes"][0]["id"] = Value::from("p2");
        assert!(pass_page(&data, None).is_none());
        data["passes"][0]["id"] = Value::from("p1");
        data["passes"][31]["routes"]
            .as_array_mut()
            .unwrap()
            .push(Value::Null);
        assert!(pass_page(&data, None).is_none());
    }

    // spec[verify mission.reference.host-qualified+2]
    #[tokio::test]
    async fn pass_continuations_stay_on_one_mission_and_retry_only_interruptions() {
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::time::timeout;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = VaporClient::new(&url, None).unwrap();
        for (code, host, id) in [
            (503, "studio", "report"),
            (200, "studio", "report"),
            (200, "other", "report"),
            (200, "studio", "other"),
            (403, "studio", "report"),
            (404, "studio", "report"),
        ] {
            let serve = async {
                let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    assert!(header.len() < 8192);
                    header.push(stream.read_u8().await.unwrap());
                }
                assert!(header.starts_with(b"GET /v1/missions/report/passes?limit=32&after=p%2B8&host_id=studio HTTP/1.1\r\n"));
                let body = serde_json::json!({"host":host,"passes":[{"id":"a","mission_id":id,
                    "state":"measured","actual_microfuel":250000,"started_at_secs":123}]})
                .to_string();
                let response = format!(
                    "HTTP/1.1 {code} Reply\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            };
            let ((), result) = timeout(Duration::from_secs(8), async {
                tokio::join!(
                    serve,
                    client.mission_pass_page("studio", "report", Some("p+8"))
                )
            })
            .await
            .unwrap();
            if code == 503 {
                assert!(matches!(result, Err(MissionFailure::Interrupted(_))));
            } else if (code, host, id) == (200, "studio", "report") {
                let page = pass_page(&result.unwrap(), Some("p+8")).unwrap();
                assert_eq!(page.rows, ["measured · 0.25 used"]);
                assert_eq!(page.next, None);
            } else {
                assert!(matches!(result, Err(MissionFailure::Other(_))));
            }
        }
    }

    // spec[verify mission.reference.host-qualified+2]
    #[tokio::test]
    async fn pass_history_belongs_to_one_mission_on_one_host() {
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        for (host, id, keep) in [
            ("one", "report", true),
            ("two", "report", false),
            ("one", "notes", false),
        ] {
            let mut state = TuiState::new(
                Default::default(),
                GraphicsMode::UnicodeTruecolor,
                "rex",
                "local",
            );
            state.missions = vec![mission("one", "report")];
            state.mission_detail = true;
            state.mission_history.push("Reserved".into());
            let mut panel = MissionPanel::new();
            let (tx, rx) = channel();
            panel.pending = Some(rx);
            tx.send(Ok(Update::Page {
                page: MissionList {
                    host: host.into(),
                    missions: vec![mission(host, "earlier"), mission(host, id)],
                    next_cursor: None,
                },
                cursors: Vec::new(),
                notice: None,
            }))
            .unwrap();
            panel.collect(&mut state, &client, &Handle::current());
            assert_eq!(state.mission_detail, keep, "{host} {id}");
            assert_eq!(state.mission_selection, usize::from(keep));
            assert_eq!(state.mission_history.len(), usize::from(keep));
        }
    }
}

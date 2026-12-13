// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run host requests outside the terminal paint loop. One pending operation keeps
//! repeated keypresses from submitting overlapping commands for a stale revision.
use crate::VaporClient;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use tokio::runtime::Handle;
use vapor_proto::missions::{MissionCommand, MissionList};
use vapor_tui::{TuiAction, TuiState};

const ROWS: usize = 24;

enum Update {
    Page {
        page: MissionList,
        cursors: Vec<String>,
        notice: Option<String>,
    },
    Interview(String),
    History {
        id: String,
        host: String,
        rows: Vec<String>,
    },
}

pub(crate) struct MissionPanel {
    pending: Option<Receiver<Result<Update, String>>>,
    queued_history: Option<TuiAction>,
}

impl MissionPanel {
    pub(crate) fn new() -> Self {
        Self {
            pending: None,
            queued_history: None,
        }
    }

    pub(crate) fn start(
        &mut self,
        action: TuiAction,
        state: &mut TuiState,
        client: &VaporClient,
        runtime: &Handle,
    ) {
        if self.pending.is_some() {
            if matches!(action, TuiAction::MissionHistory { .. }) {
                self.queued_history = Some(action);
                return;
            }
            if !matches!(action, TuiAction::LoadMissions) {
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
        let (tx, rx) = channel();
        let client = client.clone();
        let mut host = std::env::var("VAPOR_HOST_ID").ok();
        self.pending = Some(rx);
        runtime.spawn(async move {
            let result = async {
                let mut notice = None;
                match action {
                    TuiAction::MissionHistory { id, host } => {
                        let history = client.mission_passes(&host, &id, None).await?;
                        let mut rows = Vec::new();
                        for pass in history["passes"].as_array().into_iter().flatten().take(8) {
                            let status = pass["state"]
                                .as_str()
                                .unwrap_or("reserved")
                                .replace('_', " ");
                            let charge = if let Some(actual) = pass["actual_microfuel"].as_i64() {
                                format!("{:.2} used", actual as f64 / 1e6)
                            } else {
                                format!(
                                    "{:.2} reserved",
                                    pass["reserved_microfuel"].as_i64().unwrap_or(0) as f64 / 1e6
                                )
                            };
                            rows.push(format!("{status} · {charge}"));
                            for route in pass["routes"].as_array().into_iter().flatten().take(8) {
                                let requested =
                                    route["requested_model"].as_str().unwrap_or("unavailable");
                                let observed =
                                    route["observed_model"].as_str().unwrap_or("unconfirmed");
                                rows.push(format!("  Requested {requested} · observed {observed}"));
                            }
                        }
                        if rows.is_empty() {
                            rows.push("No passes yet.".into());
                        }
                        return Ok(Update::History { id, host, rows });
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
            Ok(Update::Page {
                mut page,
                cursors,
                notice,
            }) => {
                let same_page = cursors == state.mission_cursors;
                // A reconnect can return another host at the same page cursor.
                // spec[impl mission.reference.host-qualified+2]
                let selected = state.missions.get(state.mission_selection);
                state.mission_has_next = page.next_cursor.is_some() || page.missions.len() > ROWS;
                page.missions.truncate(ROWS);
                let position = selected.and_then(|old| {
                    page.missions
                        .iter()
                        .position(|m| m.host == old.host && m.id == old.id)
                });
                state.mission_selection = if same_page { position.unwrap_or(0) } else { 0 };
                state.mission_detail &= same_page && position.is_some();
                if !state.mission_detail {
                    state.mission_history.clear();
                }
                state.missions = page.missions;
                state.recheck_mission_workflows();
                state.mission_cursors = cursors;
                state.mission_notice = None;
                state.status_message = notice;
            }
            Ok(Update::History { id, host, rows }) => {
                if state.mission_detail
                    && state
                        .missions
                        .get(state.mission_selection)
                        .is_some_and(|m| m.id == id && m.host == host)
                {
                    state.mission_history = rows;
                }
            }
            Ok(Update::Interview(message)) => state.status_message = Some(message),
            Err(error) => {
                state.mission_notice = Some(error.clone());
                state.status_message = Some(error);
            }
        }
        if let Some(action) = self.queued_history.take()
            && state.mission_detail
            && let TuiAction::MissionHistory { id, host } = &action
            && state
                .missions
                .get(state.mission_selection)
                .is_some_and(|m| &m.id == id && &m.host == host)
        {
            self.start(action, state, client, runtime);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::missions::Mission;
    use vapor_tui::GraphicsMode;

    fn mission(host: &str, id: &str) -> Mission {
        serde_json::from_value(serde_json::json!({
            "id":id, "host":host, "revision":1, "status":"active",
            "brief":{"title":"Review", "instructions":"Check the results.", "project":"Work",
                "cwd":"/work", "work_class":"taste", "daily_microfuel":20000000,
                "capacity_microfuel":60000000, "estimate_microfuel":10000000, "wake":{"kind":"manual"}},
            "balance_microfuel":20000000, "goals":[], "pending_wake":false
        })).unwrap()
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

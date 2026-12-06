//! Run host requests outside the terminal paint loop. One pending operation keeps
//! repeated keypresses from submitting overlapping commands for a stale revision.
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use tokio::runtime::Handle;
use vapor::VaporClient;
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
}

pub(crate) struct MissionPanel {
    pending: Option<Receiver<Result<Update, String>>>,
}

impl MissionPanel {
    pub(crate) fn new() -> Self {
        Self { pending: None }
    }

    pub(crate) fn start(
        &mut self,
        action: TuiAction,
        state: &mut TuiState,
        client: &VaporClient,
        runtime: &Handle,
    ) {
        if self.pending.is_some() {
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
                    TuiAction::SetupMission => {
                        return vapor::mission::setup_session(&client, false)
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
                            request_id: vapor::mission::request_id()?,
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

    pub(crate) fn collect(&mut self, state: &mut TuiState) {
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
                let selected = state.missions.get(state.mission_selection).map(|m| &m.id);
                state.mission_has_next = page.missions.len() > ROWS;
                page.missions.truncate(ROWS);
                let position =
                    selected.and_then(|id| page.missions.iter().position(|m| m.id == *id));
                state.mission_selection = if same_page { position.unwrap_or(0) } else { 0 };
                state.mission_detail &= same_page && position.is_some();
                state.missions = page.missions;
                state.mission_cursors = cursors;
                state.mission_notice = None;
                state.status_message = notice;
            }
            Ok(Update::Interview(message)) => state.status_message = Some(message),
            Err(error) => {
                state.mission_notice = Some(error.clone());
                state.status_message = Some(error);
            }
        }
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Scheduled and kept Missions are separate read projections. Neither one
//! may delay session input or acquire the other one's write authority.
use super::{VaporClient, conversation};
use std::time::Duration;
use tokio::{runtime::Handle, sync::oneshot, time::timeout};
use vapor_proto::missions::{MissionList, local::KeptPage};
use vapor_tui::{TuiState, app::work_list::Read};

const WAIT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Page {
    scheduled: Option<MissionList>,
    kept: Option<KeptPage>,
}

async fn page(client: &VaporClient, query: &Read) -> Page {
    let (host, after) = query.scheduled();
    let (kept_host, kept_after) = query.kept();
    let (scheduled, kept) = tokio::join!(
        timeout(
            WAIT,
            client.mission_page(host, after, crate::mission_panel::ROWS)
        ),
        timeout(WAIT, conversation::kept::list_page(kept_host, kept_after))
    );
    Page {
        scheduled: scheduled.ok().and_then(Result::ok),
        kept: kept.ok().flatten(),
    }
}

#[derive(Default)]
pub(super) struct Reader {
    pending: Option<(Read, oneshot::Receiver<Page>)>,
}

impl Reader {
    pub(super) fn start(
        &mut self,
        state: &TuiState,
        client: &VaporClient,
        handle: &Handle,
        forward: Option<bool>,
    ) {
        if forward.is_none() && self.pending.is_some() {
            return;
        }
        let Some(query) = state.work_read(forward) else {
            return;
        };
        if self
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| pending == &query)
        {
            return;
        }
        let (mut tx, rx) = oneshot::channel();
        self.pending = Some((query.clone(), rx));
        let client = client.clone();
        crate::client::spawn_session_task(handle, async move {
            tokio::select! {
                biased;
                _ = tx.closed() => {}
                result = page(&client, &query) => { let _ = tx.send(result); }
            }
        });
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn collect(&mut self, state: &mut TuiState, denied: bool) {
        if denied {
            self.cancel();
            state.mission_detail = false;
            state.replace_mission_page(vec![], vec![], false);
            state.replace_kept_page(None);
            return;
        }
        let Some((query, rx)) = &mut self.pending else {
            return;
        };
        if !state.showing_sessions() {
            self.cancel();
            return;
        }
        let page = match rx.try_recv() {
            Ok(page) => page,
            Err(oneshot::error::TryRecvError::Empty) => return,
            Err(oneshot::error::TryRecvError::Closed) => Page::default(),
        };
        state.receive_work(query.clone(), page.scheduled, page.kept);
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::missions::local::KeptMission;
    use vapor_tui::GraphicsMode;

    fn page() -> Page {
        let row = serde_json::from_value(serde_json::json!({
            "id":"a","host":"studio","revision":1,"status":"paused",
            "brief":{"title":"Check installers","instructions":"PRIVATE","project":"Releases","cwd":"/private",
                "work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
                "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
            "balance_microfuel":20000000,"goals":[],"pending_wake":false
        })).unwrap();
        Page {
            scheduled: Some(MissionList {
                host: "studio".into(),
                missions: vec![row],
                next_cursor: Some("a".into()),
            }),
            kept: Some(KeptPage {
                host_id: "studio".into(),
                next: None,
                missions: vec![KeptMission {
                    id: "m_00000000000000000000000001".into(),
                    title: "Release\nnotes\u{1b}\u{202e}".into(),
                    project: Some("Guides".into()),
                    status: "active".into(),
                    revision: 1,
                    can_prompt: true,
                    subject: None,
                }],
            }),
        }
    }

    fn request() -> Reader {
        let (tx, rx) = oneshot::channel();
        assert!(tx.send(page()).is_ok());
        Reader {
            pending: Some((Read::default(), rx)),
        }
    }

    #[test]
    fn deny_or_change_of_page_cancels_background_missions_and_keeps_the_person_boundary() {
        let mut state = TuiState::new(
            Default::default(),
            GraphicsMode::UnicodeTruecolor,
            "Rex",
            "Local",
        );
        state.workspace = serde_json::from_value(serde_json::json!("sessions")).unwrap();
        request().collect(&mut state, false);
        assert_eq!(state.missions.len(), 1);
        request().collect(&mut state, true);
        assert!(state.missions.is_empty());
        state.mission_cursors.push("m".into());
        request().collect(&mut state, false);
        assert!(state.missions.is_empty());
        state.mission_cursors.clear();
        state.workspace = serde_json::from_value(serde_json::json!("missions")).unwrap();
        request().collect(&mut state, false);
        assert!(state.missions.is_empty());
    }
}

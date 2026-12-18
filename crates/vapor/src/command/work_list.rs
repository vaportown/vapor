// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Scheduled and kept Missions are separate read projections. Neither one
//! may delay session input or acquire the other one's write authority.
use super::{VaporClient, conversation, format_task_state, session_table_header};
use std::{fmt::Write, time::Duration};
use tokio::{runtime::Handle, sync::oneshot, time::timeout};
use vapor_proto::{
    TaskRecord,
    missions::{MissionList, local::KeptPage},
};
use vapor_tui::{
    TuiState,
    app::work_list::{Read, Row, label},
};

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

// spec[impl list.one]
fn table(tasks: &[TaskRecord], page: &Page) -> String {
    let missions = page
        .kept
        .iter()
        .flat_map(|p| p.missions.iter().map(|m| Row::Kept(&p.host_id, m)))
        .chain(
            page.scheduled
                .iter()
                .flat_map(|p| p.missions.iter().map(Row::Scheduled)),
        );
    let mut result = String::new();
    for row in missions {
        let id = format!(
            "{}/{}",
            if matches!(row, Row::Kept(..)) {
                "kept"
            } else {
                "mission"
            },
            label(row.id())
        );
        writeln!(
            result,
            "{:<20} {:<10} {:<14} {:<10} {:<24} Host {}",
            id,
            label(row.status()),
            label(row.project()),
            "-",
            label(row.title()),
            label(row.host())
        )
        .unwrap();
    }
    for t in tasks {
        writeln!(
            result,
            "{:<20} {:<10} {:<14} {:<10} {:<24} {}",
            label(&t.id),
            format_task_state(t.state),
            label(&t.project),
            t.provider.as_str(),
            label(&t.title),
            label(&t.headline)
        )
        .unwrap();
    }
    if result.is_empty() {
        return "No sessions yet. Run `vapor dispatch <prompt...>` to start one.\n".into();
    }
    if let Some(next) = page.scheduled.as_ref().and_then(|p| p.next_cursor.as_ref())
        && next.starts_with(|c: char| c.is_ascii_alphanumeric())
        && next
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        writeln!(
            result,
            "Run `vapor mission list --after {next}` for more Missions."
        )
        .unwrap();
    }
    if let Some(next) = page.kept.as_ref().and_then(|p| p.next.as_ref()) {
        writeln!(
            result,
            "Run `vapor mission kept --after {next}` for more kept Missions."
        )
        .unwrap();
    }
    format!("{}\n{result}", session_table_header())
}

pub(super) async fn print(client: &VaporClient) -> Result<i32, String> {
    let tasks = client.list_tasks().await?;
    let page = if crate::mission_panel::can_create(client, super::personal_workspace()) {
        page(client, &Read::default()).await
    } else {
        Page::default()
    };
    print!("{}", table(&tasks, &page));
    Ok(0)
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

    // spec[verify list.one]
    #[test]
    fn one_table_distinguishes_kept_scheduled_and_live_rows_and_scrubs_control_text() {
        let t: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"a","title":"Repair bot","state":"working","provider":"codex","project":"Terminal",
            "prompt":"PRIVATE","cwd":"/private","rex_session":"demo","headline":"Review","created_at_secs":12,"updated_at_secs":20
        })).unwrap();
        let table_text = table(std::slice::from_ref(&t), &page());
        let lines = table_text.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 5, "{table_text}");
        assert!(lines[1].starts_with("kept/m_") && lines[1].contains("Release notes"));
        assert!(
            lines[1..=2]
                .iter()
                .all(|line| line.ends_with("Host studio"))
        );
        assert!(
            lines[2].starts_with("mission/a ")
                && lines[2].contains("paused")
                && lines[2].contains("Check installers")
        );
        assert!(
            lines[3].starts_with("a ")
                && lines[3].contains("working")
                && lines[3].contains("Repair bot")
        );
        assert!(lines[4].contains("vapor mission list --after a"));
        assert!(
            !table_text.contains(['\u{1b}', '\u{202e}'])
                && !table_text.contains("PRIVATE")
                && !table_text.contains("/private")
        );
        let fallback = table(&[t], &Page::default());
        assert_eq!(fallback.lines().count(), 2);
        assert!(fallback.contains("Repair bot"));
        assert!(table(&[], &page()).contains("Check installers"));
    }

    fn request() -> Reader {
        let (tx, rx) = oneshot::channel();
        assert!(tx.send(page()).is_ok());
        Reader {
            pending: Some((Read::default(), rx)),
        }
    }

    // spec[verify list.one]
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

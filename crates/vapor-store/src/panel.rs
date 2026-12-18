// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-local compare-and-set for the ordered tab strip. The host owns
//! authorization. Selection, keyboard focus, height and drafts stay per viewer.
use super::{VaporStore, history::chapter_binding_from};
use vapor_proto::panel::{Kind, Panel, Subject};

#[derive(Debug, PartialEq, Eq)]
pub enum ResultPanel {
    Ready(Panel),
    Conflict,
    Denied,
}

// spec[impl field.agent.tabs+2]
impl VaporStore {
    pub fn conversation_panel(
        &self,
        subject: &Subject,
        session: Option<&str>,
        change: Option<Panel>,
    ) -> Result<ResultPanel, String> {
        if !subject.valid()
            || change
                .as_ref()
                .is_some_and(|p| !p.valid() || &p.subject != subject)
        {
            return Ok(ResultPanel::Denied);
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.conn.with_tx(|db| {
            let id = subject.id.as_str();
            let host = subject.host_id.as_str();
            let kind = match subject.kind {
                Kind::Session => {
                    let Some(binding) =
                        chapter_binding_from(db, inner.clock.device_hex16(), host, id)?
                    else {
                        return Ok(ResultPanel::Denied);
                    };
                    if session.is_some() && binding.wrapper.as_deref() != session {
                        return Ok(ResultPanel::Denied);
                    }
                    "session"
                }
                Kind::Mission => {
                    let allowed = db.query_cached(
                        "SELECT 1 FROM mission_records m WHERE m.host=?1 AND m.id=?2 AND
                        (?3='' OR (json_extract(m.data,'$.mission.status')='active' AND
                        json_extract(m.data,'$.mission.active_run_id')=?3 AND EXISTS(
                         SELECT 1 FROM mission_runs r WHERE r.host=m.host AND r.mission_id=m.id AND
                         r.id=?3 AND r.settled=0 AND r.launch_claimed=1 AND r.checkpoint IS NULL)))",
                        &[host.into(), id.into(), session.unwrap_or_default().into()],
                    )?;
                    if allowed.is_empty() || session == Some("") {
                        return Ok(ResultPanel::Denied);
                    }
                    "mission"
                }
            };
            db.exec_batch("CREATE TABLE IF NOT EXISTS conversation_panels(
                host TEXT NOT NULL,kind TEXT NOT NULL,id TEXT NOT NULL, data TEXT NOT NULL,PRIMARY KEY(host,kind,id))")?;
            let keys = [host.into(), kind.into(), id.into()];
            let rows = db.query_cached("SELECT data FROM conversation_panels WHERE host=?1 AND kind=?2 AND id=?3", &keys)?;
            let mut panel = match rows.first() {
                Some(row) => row.json::<Panel>(0).map_err(|_| "Invalid saved panel")?,
                None => Panel::initial(subject.clone()),
            };
            if !panel.valid() || panel.subject != *subject {
                return Err("Invalid saved panel".into());
            }
            if let Some(mut next) = change {
                if next.tabs == panel.tabs && next.focus == panel.focus {
                    return Ok(ResultPanel::Ready(panel));
                }
                if next.revision != panel.revision {
                    return Ok(ResultPanel::Conflict);
                }
                if !allows_app_edits(&panel, &next, session.is_some()) {
                    return Ok(ResultPanel::Denied);
                }
                next.revision += 1;
                let data = serde_json::to_string(&next).map_err(|_| "Could not save tabs")?;
                db.execute_cached("INSERT INTO conversation_panels(host,kind,id,data) VALUES(?1,?2,?3,?4)
                    ON CONFLICT(host,kind,id) DO UPDATE SET data=excluded.data", &[host.into(), kind.into(), id.into(), data.into()])?;
                panel = next;
            }
            Ok(ResultPanel::Ready(panel))
        })
    }
}

/// A wrapper may suggest a design in its own session or active Mission. IDs
/// originate in a person's library. Existing references can move or change
/// title without exposing the library to the wrapper.
fn allows_app_edits(old: &Panel, next: &Panel, enrolled: bool) -> bool {
    use vapor_proto::panel::{
        App,
        design::{Design, PREFIX, installation_id},
    };
    for tab in &next.tabs {
        if tab.app != App::Custom {
            continue;
        }
        let prior = old
            .tabs
            .iter()
            .find(|t| t.id == tab.id && t.app == App::Custom);
        let same = prior.is_some_and(|t| t.target == tab.target);
        let target = tab.target.as_deref().unwrap_or_default();
        if target.starts_with(PREFIX) {
            if (!same && !enrolled) || Design::parse(&tab.title, target).is_none() {
                return false;
            }
        } else if !same {
            if enrolled {
                return false;
            }
            if let Some(draft) = prior.and_then(|t| t.target.as_deref())
                && draft.starts_with(PREFIX)
            {
                if !installation_id(target) || tab.title != "Custom app" {
                    return false;
                }
                // A confirmed installation can replace only this proposal.
                let mut expected = old.clone();
                let Some(original) = expected.tabs.iter_mut().find(|t| t.id == tab.id) else {
                    return false;
                };
                if Design::parse(&original.title, draft).is_none() {
                    return false;
                }
                original.target.clone_from(&tab.target);
                original.title.clone_from(&tab.title);
                return expected == *next;
            }
        }
    }
    true
}

#[test]
fn only_a_reviewed_person_edit_can_replace_a_session_proposal() {
    use vapor_proto::panel::{App, Tab};
    let initial = Panel::initial(Subject {
        host_id: "host_a".into(),
        kind: Kind::Session,
        id: "task_a".into(),
    });
    let mut offered = initial.clone();
    let draft = "draft-v1.0123456789abcdef0123456789abcdef.cards.note-url";
    let installation = "f001456789abcdef0123456789abcdef";
    offered.tabs.push(Tab {
        id: "reading".into(),
        app: App::Custom,
        pinned: true,
        title: "Reading".into(),
        target: Some(draft.into()),
    });
    assert!(allows_app_edits(&initial, &offered, true));
    assert!(!allows_app_edits(&initial, &offered, false));
    let mut mission = offered.clone();
    mission.subject.kind = Kind::Mission;
    let empty = Panel::initial(mission.subject.clone());
    assert!(allows_app_edits(&empty, &mission, true));
    assert!(!allows_app_edits(&empty, &mission, false));
    for invalid in ["draft-v1.bad", "legacy-app", installation] {
        let mut forged = offered.clone();
        forged.tabs[1].target = Some(invalid.into());
        assert!(!allows_app_edits(&initial, &forged, true));
        assert!(!allows_app_edits(&offered, &forged, true));
    }
    let mut accepted = offered.clone();
    accepted.tabs[1].target = Some(installation.into());
    assert!(!allows_app_edits(&offered, &accepted, false));
    accepted.tabs[1].title = "Custom app".into();
    assert!(!allows_app_edits(&offered, &accepted, true));
    assert!(allows_app_edits(&offered, &accepted, false));
    let mut changed = accepted.clone();
    changed.focus = Some("reading".into());
    assert!(!allows_app_edits(&offered, &changed, false));
    changed.tabs[1].title = "Read later".into();
    changed.tabs[1].pinned = false;
    changed.tabs.reverse();
    assert!(allows_app_edits(&accepted, &changed, true));
    changed.tabs[0].id = "another".into();
    assert!(!allows_app_edits(&accepted, &changed, true));
    changed.tabs[0].id = "reading".into();
    changed.tabs[0].target = Some("0123456789abcdef0123456789abcdef".into());
    assert!(!allows_app_edits(&accepted, &changed, true));
}

#[test]
// spec[verify field.agent.tabs+2]
fn pins_survive_restart_and_reject_stale_edits_and_unrelated_sessions() {
    let fixture = crate::mission_shadow::tests::Fixture::new();
    let path = fixture.path();
    let open = || VaporStore::open(&path, "fixture").unwrap();
    let db = open();
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute_cached("INSERT INTO mission_records(host,id,project,data) VALUES('fixture','daily','sample','{}')", &[])
        .unwrap();
    let s = Subject {
        host_id: "fixture".into(),
        kind: Kind::Mission,
        id: "daily".into(),
    };
    let ResultPanel::Ready(mut p) = db.conversation_panel(&s, None, None).unwrap() else {
        panic!()
    };
    assert!(p.tabs.is_empty());
    let empty = p.clone();
    p.tabs = Panel::initial(Subject {
        kind: Kind::Session,
        ..s.clone()
    })
    .tabs;
    p.focus = Some("forum".into());
    assert_eq!(
        db.conversation_panel(&s, Some("other"), Some(p.clone()))
            .unwrap(),
        ResultPanel::Denied
    );
    let ResultPanel::Ready(written) = db.conversation_panel(&s, None, Some(p.clone())).unwrap()
    else {
        panic!()
    };
    assert_eq!(written.revision, 1);
    assert_eq!(
        db.conversation_panel(&s, None, Some(p)).unwrap(),
        ResultPanel::Ready(written.clone())
    );
    assert_eq!(
        db.conversation_panel(&s, None, Some(empty)).unwrap(),
        ResultPanel::Conflict
    );
    drop(db);
    assert_eq!(
        open().conversation_panel(&s, None, None).unwrap(),
        ResultPanel::Ready(written)
    );
}

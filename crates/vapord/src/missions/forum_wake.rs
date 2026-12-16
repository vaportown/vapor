// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The switch `forum.wake_by_event`: Forum answers wake Missions through the event log.
//!
//! Off by default. With `VAPOR_FORUM_WAKE_BY_EVENT=1` the store records
//! `forum.post.changed` with each question's answer, the supervisor's tick reads those
//! events by its own cursor before it admits due Missions, and each start first
//! records the event for any waiting Mission whose answer the log lacks. With the
//! switch off nothing here runs and the SQL triggers wake Missions alone.

use std::sync::atomic::Ordering;

use vapor_store::VaporStore;

use crate::DaemonState;

/// How many pages of events one tick reads at most; the next tick reads the rest.
const PAGES_PER_TICK: usize = 8;

/// `VAPOR_FORUM_WAKE_BY_EVENT`: only `1`, `true`, `on`, or `yes` turns it on.
pub(crate) fn enabled(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true" | "on" | "yes"))
}

impl DaemonState {
    pub(crate) fn forum_wake_by_event(&self) -> bool {
        self.forum_wake_flag().load(Ordering::Relaxed)
    }

    /// Whether this daemon records a registered type: the registry's mark, and
    /// `forum.post.changed` while the switch is on.
    pub(crate) fn records_event_type(&self, name: &str) -> bool {
        vapor_events::lookup(name).is_some_and(|(_, spec)| spec.emitted)
            || (name == "forum.post.changed" && self.forum_wake_by_event())
    }

    /// Turns the switch on or off in a test, as the variable does at start.
    #[cfg(test)]
    pub(crate) fn set_forum_wake_by_event(&self, on: bool) {
        self.forum_wake_flag().store(on, Ordering::Relaxed);
        let db = self.vapor_store().unwrap();
        let host = self.host_id().0.clone();
        db.record_forum_events(on.then_some(host.as_str()), Self::now_secs() * 1000)
            .unwrap();
    }

    /// Has a store the daemon opened record Forum events when the switch is on. When
    /// the store cannot, the switch turns off whole, so the supervisor never waits
    /// for events nothing records; the SQL triggers keep waking Missions.
    pub(crate) fn follow_forum_switch(&self, db: &VaporStore) {
        if !self.forum_wake_by_event() {
            return;
        }
        if let Err(err) = db.record_forum_events(Some(&self.host_id().0), Self::now_secs() * 1000) {
            self.forum_wake_flag().store(false, Ordering::Relaxed);
            eprintln!(
                "vapord: forum.wake_by_event is off: the store cannot record Forum events: {err}"
            );
        }
    }

    /// At start, with the switch on: records the event for each waiting Mission whose
    /// answer the log lacks.
    pub(crate) fn reconcile_forum_wakes(&self, now_ms: u64) -> Result<usize, String> {
        if !self.forum_wake_by_event() {
            return Ok(0);
        }
        let db = self.vapor_store().map_err(|e| e.to_string())?;
        db.mission_forum_reconcile(&self.host_id().0, now_ms)
    }

    /// The tick's first step, with the switch on: sets due the Missions that answers
    /// in the log are for. Returns how many Missions it set due.
    pub(crate) fn forum_wakes(&self, db: &VaporStore, now_ms: u64) -> Result<usize, String> {
        if !self.forum_wake_by_event() {
            return Ok(0);
        }
        let mut missions = 0;
        for _ in 0..PAGES_PER_TICK {
            let pass = db.mission_forum_wakes(now_ms)?;
            missions += pass.missions;
            if !pass.more {
                break;
            }
        }
        Ok(missions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    use vapor_proto::ForumQuestionAudience;
    use vapor_proto::missions::*;

    #[test]
    fn the_switch_is_off_unless_named_on() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("no"),
            Some("ON "),
        ] {
            assert!(!enabled(off), "{off:?}");
        }
        for on in ["1", "true", "on", "yes"] {
            assert!(enabled(Some(on)), "{on}");
        }
    }

    // A released client answering through /v1/forum wakes the waiting Mission with
    // the switch on: the answer records the event, and the tick's first step sets
    // the Mission due from it, once.
    #[tokio::test]
    async fn an_answer_through_the_released_route_wakes_the_mission_by_event() {
        let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
        state.set_forum_wake_by_event(true);
        let host = state.host_id().0.clone();
        let db = state.vapor_store().unwrap();
        let q = db
            .forum_ask_question("vapor", ForumQuestionAudience::Owner, "agent", "Ship?", 1)
            .unwrap();
        let brief = MissionBrief {
            title: "Release".into(),
            project: "vapor".into(),
            cwd: "/project".into(),
            instructions: "Prepare the release".into(),
            source_task_id: None,
            spare_capacity: None,
            work_class: WorkClass::Taste,
            daily_microfuel: 86400,
            capacity_microfuel: 30,
            estimate_microfuel: 20,
            wake: MissionWake::Question {
                question_id: q.id.clone(),
            },
        };
        let create = MissionCommand {
            request_id: "create".into(),
            mission_id: "m".into(),
            host: host.clone(),
            expected_revision: 0,
            action: MissionAction::Create { brief },
        };
        assert_eq!(state.mission_tick(100).await.unwrap(), 3600);
        db.mission_command(&host, &create, 100).unwrap();
        // A different process can resolve the wait without sending a notification.
        assert!(state.mission_tick(100).await.unwrap() <= 5);
        // The route's handler is the released one; the switch adds nothing to it.
        let app = crate::http::router_with_auth(state.clone(), Some("local-test".into()));
        let response = app
            .oneshot(
                Request::post(format!("/v1/forum/questions/{}/answer", q.id))
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer local-test")
                    .body(Body::from(r#"{"answer":"yes"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let page = db
            .events_after(
                &host,
                0,
                10,
                &vapor_store::EventFilter {
                    event_type: Some("forum.post.changed".into()),
                    subject: None,
                },
            )
            .unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].data["mission"], "m");
        assert_eq!(state.forum_wakes(&db, 2_000_000).unwrap(), 1);
        assert_eq!(state.forum_wakes(&db, 2_000_000).unwrap(), 0);
        assert!(db.mission_admit(&host, 500).unwrap().is_some());
        assert!(db.mission_admit(&host, 500).unwrap().is_none());
        assert_eq!(state.reconcile_forum_wakes(2_000_000).unwrap(), 0);
    }
}

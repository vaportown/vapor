// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A source grant does not grant new destinations. The stored order and
//! revision bind the worker, its one reservation and the publication check.
use super::{Choice, Policy, SqliteConn};
use vapor_proto::ProviderKind;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Fallback {
    Codex,
    Agy,
    Opencode,
    /// The settings screen names Antigravity. Keep the earlier agy grant on Hydrogen.
    Helium,
}

impl Fallback {
    pub const SUPPORTED: [Self; 3] = [Self::Codex, Self::Agy, Self::Opencode];
    pub const SESSION_WRITERS: [Self; 2] = [Self::Codex, Self::Helium];

    pub fn subscription(&self) -> bool {
        matches!(self, Self::Codex | Self::Agy | Self::Helium)
    }

    pub fn valid(destinations: &[Self], source: &str, choice: &Choice) -> bool {
        destinations.is_empty()
            || (source == "all"
                && choice == &Choice::default()
                && (destinations == Self::SESSION_WRITERS
                    || (!destinations.contains(&Self::Helium)
                        && destinations.windows(2).all(|pair| pair[0] < pair[1]))))
    }

    fn permits(self, model: &str) -> bool {
        if model.len() > 135 {
            return false;
        }
        let release = |prefix, suffix| {
            model
                .strip_prefix(prefix)
                .and_then(|id| id.strip_suffix(suffix))
                .is_some_and(|version| {
                    let mut parts = version.split('.');
                    parts.clone().count() <= 3
                        && parts.all(|p| {
                            (1..=7).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_digit())
                        })
                })
        };
        match self {
            Self::Codex => release("gpt-", "-terra"),
            Self::Agy => release("gemini-", "-hydrogen-low"),
            Self::Helium => model == "gemini-helium-low",
            Self::Opencode => model.strip_prefix("ollama:").is_some_and(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-/:".contains(&c))
            }),
        }
    }
}

impl Policy {
    /// Local inference has no vendor account. It requires the separate,
    /// explicit OpenCode permission even when all subscriptions are allowed.
    pub fn vendors(&self) -> Vec<ProviderKind> {
        std::iter::once(ProviderKind::Claude)
            .chain(self.fallbacks.iter().filter_map(|f| match f {
                Fallback::Codex => Some(ProviderKind::Codex),
                Fallback::Agy | Fallback::Helium => Some(ProviderKind::Antigravity),
                Fallback::Opencode => None,
            }))
            .collect()
    }

    pub(super) fn permits_model(&self, model: &str) -> bool {
        self.choice.accepts(model) || self.fallbacks.iter().any(|f| f.permits(model))
    }
}

pub(super) fn read(db: &SqliteConn, host: &str, epoch: u64) -> Result<Vec<Fallback>, String> {
    db.query_cached(
        "SELECT destinations FROM automatic_summary_fallbacks WHERE host=?1 AND epoch=?2",
        &[host.into(), epoch.into()],
    )?
    .first()
    .and_then(|row| serde_json::from_str::<Vec<Fallback>>(&row.get_string(0)).ok())
    .filter(|list| !list.is_empty())
    .ok_or_else(|| "Unreadable automatic summary destinations".into())
}

pub(super) fn write(db: &SqliteConn, host: &str, destinations: &[Fallback]) -> Result<(), String> {
    if destinations.is_empty() {
        db.execute_cached(
            "DELETE FROM automatic_summary_fallbacks WHERE host=?1",
            &[host.into()],
        )?;
    } else {
        let list = serde_json::to_string(destinations).map_err(|e| e.to_string())?;
        db.execute_cached(
            "INSERT OR REPLACE INTO automatic_summary_fallbacks(host,epoch,destinations)
             SELECT host,epoch,?2 FROM automatic_summaries WHERE host=?1",
            &[host.into(), list.into()],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Approval, Settings, SummaryResult, digest, session_event};
    use super::*;
    use crate::VaporStore;
    use serde_json::json;
    use vapor_proto::chapters::SummaryGate;

    fn settings(revision: u64) -> Settings<'static> {
        Settings {
            source: "all",
            daily: 20,
            turn: 2,
            choice: Choice::default(),
            expected_revision: Some(revision),
        }
    }

    #[test]
    fn helium_needs_its_own_grant_and_shares_the_summary_limits() {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        let save = |revision, destinations: &[Fallback]| {
            db.configure_summary_destinations("fixture", settings(revision), Some(destinations), 10)
        };
        let old = save(0, &[Fallback::Agy]).unwrap();
        assert!(!old.permits_model("gemini-helium-low"));
        assert!(save(1, &[Fallback::Agy, Fallback::Helium]).is_err());
        let granted = save(1, &[Fallback::Codex, Fallback::Helium]).unwrap();
        assert_eq!(granted.daily_microfuel, 20_000_000);
        assert_eq!(granted.per_turn_microfuel, 2_000_000);
        assert_eq!(
            granted.vendors(),
            [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity
            ]
        );
        assert!(granted.permits_model("gemini-helium-low"));
        assert!(granted.permits_model("gpt-6.1-terra"));
        assert!(!granted.permits_model("gemini-helium-high"));
        assert!(!granted.permits_model("gemini-4-hydrogen-low"));
    }

    #[test]
    fn adding_session_readers_keeps_the_queue_and_unread_events() {
        use super::super::Progress;
        let host = "fixture";
        let db = VaporStore::open_in_memory(host).unwrap();
        db.set_auto_summary(host, "all", 20, 2, 10).unwrap();
        session_event(&db, host, "session.updated", "working", 11);
        let old = db.next_summary(host, 11).unwrap().unwrap();
        let writers = Some(&Fallback::SESSION_WRITERS[..]);
        db.configure_summary_destinations(host, settings(1), writers, 12)
            .unwrap();
        // A withdrawn worker cannot drop a session the new readers still need.
        db.finish_summary(&old, Progress::Done, 13).unwrap();
        let retry = db.next_summary(host, 191).unwrap().unwrap();
        assert_eq!(retry.seq, old.seq);
        assert_eq!(retry.policy.revision(), 2);
        db.finish_summary(&retry, Progress::Done, 191).unwrap();

        db.set_auto_summary(host, "off", 0, 0, 192).unwrap();
        session_event(&db, host, "session.updated", "working", 193);
        db.set_auto_summary(host, "all", 20, 2, 194).unwrap();
        session_event(&db, host, "session.updated", "working", 195);
        db.configure_summary_destinations(host, settings(4), writers, 196)
            .unwrap();
        let pending = db.next_summary(host, 196).unwrap().unwrap();
        assert_eq!(pending.policy.since, 194);
        assert_eq!(pending.policy.revision(), 5);
    }

    #[test]
    fn destination_consent_requires_a_guard_and_survives_restart_without_backfill() {
        use Fallback::*;
        let dir = crate::TestDir::new("vapor-summary-fallbacks");
        let path = dir.join("vapor.db");
        let host = "fixture";
        let db = VaporStore::open(&path, host).unwrap();
        let original = db.set_auto_summary(host, "all", 20, 2, 5).unwrap();
        assert!(original.fallbacks.is_empty());
        assert_eq!(original.vendors(), [ProviderKind::Claude]);
        assert!(!original.permits_model("gpt-6.1-terra"));
        let list = [Codex, Agy, Opencode];
        let mut unguarded = settings(1);
        unguarded.expected_revision = None;
        let save = |s, ds: &[Fallback]| db.configure_summary_destinations(host, s, Some(ds), 10);
        assert!(save(unguarded, &list).is_err());
        assert!(save(settings(0), &list).is_err());
        assert!(save(settings(1), &[Agy, Codex]).is_err());
        assert!(save(settings(1), &[Codex, Codex]).is_err());
        assert!(
            save(
                Settings {
                    source: "claude",
                    ..settings(1)
                },
                &list
            )
            .is_err()
        );
        for (model, effort) in [("sonnet", "medium"), ("claude-sonnet-4-6", "low")] {
            let mut s = settings(1);
            s.choice = Choice {
                model: model.into(),
                effort: effort.into(),
            };
            assert!(save(s, &list).is_err());
        }
        let routed = save(settings(1), &list).unwrap();
        for policy in [&original, &routed] {
            for session in ["claude", "codex", "antigravity"] {
                assert_eq!(policy.gate(session), SummaryGate::Enabled);
            }
            for other in ["opencode", "openrouter", "agy", "unknown", ""] {
                assert_eq!(policy.gate(other), SummaryGate::OutsideScope);
            }
        }
        assert_eq!((routed.revision(), routed.since), (2, 10));
        assert_eq!(
            routed.vendors(),
            [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity
            ]
        );
        assert!(
            db.set_auto_summary(host, "all", 20, 2, 14).is_err(),
            "an old client must not lose the approved destinations"
        );
        assert_eq!(
            db.inner
                .lock()
                .unwrap()
                .conn
                .query_cached(
                    "SELECT source FROM automatic_summaries WHERE host='fixture'",
                    &[]
                )
                .unwrap()[0]
                .get_string(0),
            "routed"
        );
        drop(db);
        let db = VaporStore::open(&path, host).unwrap();
        let active = db.auto_summary_status(host, 16).unwrap();
        assert_eq!(active.fallbacks, list);
        assert_eq!(active.since, 10);
        for model in [
            "claude-sonnet-4-6",
            "gpt-6.1-terra",
            "gemini-4-hydrogen-low",
            "ollama:qwen3.5:0.8b",
        ] {
            assert!(active.permits_model(model), "{model}");
        }
        for model in [
            "gpt-6.3-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra-mini",
            "gpt--terra",
            "gemini-4-hydrogen-high",
            "ollama:",
            "ollama:https://a?b",
            "opencode:openrouter",
        ] {
            assert!(!active.permits_model(model), "{model}");
        }
        let retry = db
            .configure_summary_destinations(host, settings(2), Some(&list), 19)
            .unwrap();
        assert_eq!((retry.revision(), retry.since), (2, 10));
        let local = db
            .configure_summary_destinations(host, settings(2), Some(&[Opencode]), 19)
            .unwrap();
        assert_eq!(local.vendors(), [ProviderKind::Claude]);
        assert!(!local.permits_model("gpt-6.1-terra"));
        assert_eq!((local.revision(), local.since), (3, 19));
        let clear = db
            .configure_summary_destinations(host, settings(3), Some(&[]), 19)
            .unwrap();
        assert_eq!(clear.revision(), 4);
        assert!(clear.fallbacks.is_empty());
        assert!(!clear.permits_model("ollama:test"));
        db.configure_summary_destinations(host, settings(4), Some(&list), 20)
            .unwrap();
        assert!(!db.set_auto_summary(host, "off", 0, 0, 21).unwrap().enabled);
    }

    fn pending_turn(host: &str) -> (VaporStore, Approval, digest::Request) {
        let db = VaporStore::open_in_memory(host).unwrap();
        let mut task = crate::tests::sample_task("task", "review", 12);
        task.host_id = Some(vapor_proto::HostId(host.into()));
        task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
        db.upsert_task(&task).unwrap();
        let policy = db
            .configure_summary_destinations(host, settings(0), Some(&Fallback::SUPPORTED), 10)
            .unwrap();
        let grant = digest::request(&json!({
            "session_id":"claude:0123456789abcdef01234567", "exchange_id":"e_0123456789abcdef01234567",
            "source_revision":"a".repeat(64), "context":"session_chapter_summaries",
            "retain":"local_summaries", "vendors":policy.vendors(), "max_microfuel":2_000_000
        })).unwrap();
        session_event(&db, host, "session.updated", "working", 12);
        let approval = Approval {
            job: db.next_summary(host, 12).unwrap().unwrap(),
            binding: db.task_chapter_binding(host, &task.id).unwrap().unwrap(),
            session: grant.session_id.clone(),
        };
        (db, approval, grant)
    }

    #[test]
    fn a_helper_ready_at_expiry_cannot_reserve_fuel() {
        let host = "fixture";
        let (db, mut approval, grant) = pending_turn(host);
        session_event(&db, host, "session.ended", "", 100);
        approval.job = db.next_summary(host, 3_699).unwrap().unwrap();
        let result = db
            .reserve_summary(
                (&approval, &grant),
                (1, 0),
                ("claude-sonnet-4-6", "low"),
                db.summary_capacity(host, 3_699).unwrap(),
                3_700,
                |_, _| Ok(Some(())),
            )
            .unwrap();
        assert!(matches!(result, digest::Reserved::Refused("withdrawn")));
        assert!(!db.attempted_summary(host, &grant, 1, 0).unwrap());
    }

    // Removing the local model changes no subscription vendor. A copy
    // of the old grant must not buy one last read of the conversation.
    #[test]
    fn the_local_backup_requires_current_permission_and_consumes_the_same_turn() {
        use digest::Reserved;
        let host = "local-host";
        for revoke in [true, false] {
            let (db, approval, grant) = pending_turn(host);
            let quote = db.summary_capacity(host, 12).unwrap();
            if revoke {
                let remaining = db
                    .configure_summary_destinations(
                        host,
                        settings(1),
                        Some(&[Fallback::Codex, Fallback::Agy]),
                        13,
                    )
                    .unwrap();
                assert_eq!(remaining.vendors(), grant.vendors);
            }
            let outcome = db
                .reserve_summary(
                    (&approval, &grant),
                    (1, 0),
                    ("ollama:copper:small", "low"),
                    quote,
                    15,
                    |_, _| {
                        assert!(!revoke);
                        Ok(Some(()))
                    },
                )
                .unwrap();
            let reserved = db.auto_summary_status(host, 15).unwrap().reserved_microfuel;
            if revoke {
                assert!(matches!(outcome, Reserved::Refused("withdrawn")));
                assert_eq!(reserved, 0);
                continue;
            }
            assert!(matches!(outcome, Reserved::Granted));
            assert_eq!(reserved, grant.max_microfuel);
            let second = db
                .reserve_summary(
                    (&approval, &grant),
                    (1, 0),
                    ("claude-sonnet-4-6", "low"),
                    db.summary_capacity(host, 16).unwrap(),
                    16,
                    |_, _| -> Result<Option<()>, String> { panic!("turn already reserved") },
                )
                .unwrap();
            assert!(matches!(second, Reserved::Refused("duplicate")));
        }
    }

    #[test]
    fn a_reservation_stays_unique_across_providers_and_overage_pauses_the_utc_day() {
        use digest::{Measured, Reserved};
        let host = "local-host";
        let (db, approval, grant) = pending_turn(host);
        // A refused estimate replaces an earlier capacity notice without
        // spending fuel or consuming the one-call slot for this turn.
        db.note_summary(&approval.job, SummaryResult::Capacity, 12)
            .unwrap();
        db.note_summary(&approval.job, SummaryResult::Unavailable, 13)
            .unwrap();
        let status = db.auto_summary_status(host, 14).unwrap();
        assert_eq!(status.last_issue, "unavailable");
        assert_eq!((status.used_microfuel, status.reserved_microfuel), (0, 0));
        assert_eq!(status.daily_microfuel, 20_000_000);
        assert_eq!(status.last_generated_at_secs, 0);
        let reserve = |g: &digest::Request, model: &str| {
            db.reserve_summary(
                (&approval, g),
                (1, 0),
                (model, "low"),
                db.summary_capacity(host, 12).unwrap(),
                15,
                |_, _| Ok(Some(())),
            )
            .unwrap()
        };
        // A status-only advance takes the exact grant under the same
        // transaction. It never creates a call or consumes a reservation.
        let can_advance = |g: &digest::Request, at| {
            db.with_unreserved_summary(&approval, g, (1, 0), at, || true)
                .unwrap()
                .unwrap_or(false)
        };
        let mut changed = grant.clone();
        changed.vendors.pop();
        assert!(can_advance(&grant, 14));
        assert!(!can_advance(&changed, 14));
        assert!(!db.attempted_summary(host, &grant, 1, 0).unwrap());
        assert_eq!(
            db.auto_summary_status(host, 14).unwrap().reserved_microfuel,
            0
        );
        assert!(matches!(
            reserve(&changed, "gpt-6.1-terra"),
            Reserved::Refused("withdrawn")
        ));
        assert!(matches!(
            reserve(&grant, "gpt-6.3-astra"),
            Reserved::Refused("withdrawn")
        ));
        assert!(matches!(
            reserve(&grant, "gpt-6.1-terra"),
            Reserved::Granted
        ));
        assert!(!can_advance(&grant, 15));
        for model in ["claude-sonnet-4-6", "gemini-4-hydrogen-low", "ollama:other"] {
            assert!(matches!(
                reserve(&grant, model),
                Reserved::Refused("duplicate")
            ));
        }
        assert_eq!(
            db.auto_summary_status(host, 15).unwrap().reserved_microfuel,
            2_000_000
        );
        let settle = |n| {
            db.charge_summary(
                host,
                &grant,
                (1, 0),
                Measured {
                    microfuel: n,
                    basis: "test",
                },
                16,
            )
            .unwrap()
        };
        assert!(settle(2_000_001));
        assert!(settle(2_000_001));
        assert!(!settle(0));
        let over = db.auto_summary_status(host, 17).unwrap();
        assert_eq!(over.used_microfuel, 2_000_001);
        assert_eq!(over.reserved_microfuel, 0);
        assert!(over.over_turn_limit);
        assert_eq!(over.gate("claude"), SummaryGate::WaitingForFuel);
        assert_eq!(
            db.auto_summary_status(host, 86400).unwrap().gate("claude"),
            SummaryGate::Enabled
        );
        changed = grant.clone();
        changed.source_revision = "b".repeat(64);
        assert!(!can_advance(&changed, 17));
        assert!(can_advance(&changed, 86400));
        assert!(!can_advance(&grant, 86400));
        db.set_auto_summary(host, "off", 0, 0, 21).unwrap();
        assert!(!can_advance(&changed, 86400));
        assert!(
            db.with_summary_approval(&approval, 22, || ())
                .unwrap()
                .is_none()
        );
    }
}

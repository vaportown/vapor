// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
    /// Paid model through the OpenCode wallet, distinct from local inference.
    #[serde(rename = "deepseek-flash-zdr")]
    FlashZdr,
}

impl Fallback {
    pub const SUPPORTED: [Self; 4] = [Self::Codex, Self::Agy, Self::Opencode, Self::FlashZdr];
    pub const FLASH: &'static str = "openrouter:deepseek/deepseek-v4-flash:cohere/fp8:zdr";
    pub const WITH_FLASH: [Self; 3] = [Self::Codex, Self::Helium, Self::FlashZdr];
    pub const SESSION_WRITERS: [Self; 2] = [Self::Codex, Self::Helium];
    pub const SESSION_WRITERS_WITH_LOCAL: [Self; 3] = [Self::Codex, Self::Opencode, Self::Helium];
    pub const WITH_LOCAL_AND_FLASH: [Self; 4] =
        [Self::Codex, Self::Opencode, Self::Helium, Self::FlashZdr];

    pub fn subscription(&self) -> bool {
        matches!(self, Self::Codex | Self::Agy | Self::Helium)
    }

    pub fn valid(destinations: &[Self], source: &str, choice: &Choice) -> bool {
        destinations.is_empty()
            || (super::SummarySources::multiple(source)
                && choice == &Choice::default()
                && (destinations == Self::SESSION_WRITERS
                    || destinations == Self::SESSION_WRITERS_WITH_LOCAL
                    || destinations == Self::WITH_FLASH
                    || destinations == Self::WITH_LOCAL_AND_FLASH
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
            Self::FlashZdr => model == Self::FLASH,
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
                Fallback::Opencode | Fallback::FlashZdr => None,
            }))
            .collect()
    }

    pub(super) fn permits_model(&self, model: &str) -> bool {
        self.choice.accepts(model) || self.fallbacks.iter().any(|f| f.permits(model))
    }
}

pub(super) fn read(db: &SqliteConn, policy: &Policy) -> Result<Vec<Fallback>, String> {
    // Some Claude-only grants predate this table. Only the exact list
    // from the session notice may add readers to a plain "all" grant.
    let plain = policy.source == "all";
    if plain && !super::table(db, "automatic_summary_fallbacks")? {
        return Ok(Vec::new());
    }
    let list = db
        .query_cached(
            "SELECT destinations FROM automatic_summary_fallbacks WHERE host=?1 AND epoch=?2",
            &[policy.host_id.as_str().into(), policy.revision().into()],
        )?
        .first()
        .and_then(|row| row.json::<Vec<Fallback>>(0).ok());
    if plain {
        return Ok(list
            .filter(|readers| readers.as_slice() == Fallback::SESSION_WRITERS)
            .unwrap_or_default());
    }
    list.filter(|readers| !readers.is_empty())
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
        // The old default covered only Claude Code. A turn posted since that
        // choice is still queued when the person accepts all three clients.
        db.set_auto_summary(host, "claude", 20, 2, 194).unwrap();
        session_event(&db, host, "session.updated", "working", 195);
        db.configure_summary_destinations(host, settings(4), writers, 196)
            .unwrap();
        let pending = db.next_summary(host, 196).unwrap().unwrap();
        assert_eq!(pending.policy.since, 194);
        assert_eq!(pending.policy.revision(), 5);
        assert!(pending.policy.allows_provider("codex"));
        assert!(pending.policy.allows_provider("antigravity"));
        assert!(!pending.policy.allows_provider("grok"));
    }

    // [sessions.live] An earlier "all" covered three sources. A new grant
    // starts at the new choice and expires with exactly that policy revision.
    #[test]
    fn grok_requires_a_new_source_grant_and_an_old_writer_cannot_extend_it() {
        let dir = crate::TestDir::new("grok-summaries");
        let open = || VaporStore::open(&dir.join("vapor.db"), "fixture").unwrap();
        let db = open();
        let host = "fixture";
        let old = db.set_auto_summary(host, "all", 20, 2, 10).unwrap();
        assert!(!old.allows_provider("grok"));
        let writers = Some(&Fallback::SESSION_WRITERS[..]);
        let mut next = settings(old.revision());
        next.source = "including-grok";
        let updated = db
            .configure_summary_destinations(host, next, writers, 20)
            .unwrap();
        assert_eq!(updated.since, 20);
        assert!(updated.allows_provider("grok"));
        assert!(!updated.allows_provider("other"));
        assert!(!updated.vendors().contains(&ProviderKind::Grok));
        drop(db);
        let db = open();
        assert!(
            db.auto_summary_status(host, 21)
                .unwrap()
                .allows_provider("grok")
        );
        let reduced = db
            .configure_summary_destinations(host, settings(updated.revision()), writers, 22)
            .unwrap();
        assert!(!reduced.allows_provider("grok"));
        assert!(reduced.allows_provider("claude"));
        assert!(
            db.configure_summary_destinations(host, settings(updated.revision()), writers, 24)
                .is_err()
        );
        assert!(
            !db.auto_summary_status(host, 25)
                .unwrap()
                .allows_provider("grok")
        );
    }

    /// 0.7.85 opens the list only for `routed`. With `all` it can still use
    /// Claude and turn summaries off without having to understand Helium.
    #[test]
    fn second_look_an_older_release_can_still_read_the_setting() {
        let host = "fixture";
        for revision in [0, 1] {
            let db = VaporStore::open_in_memory(host).unwrap();
            if revision == 1 {
                db.set_auto_summary(host, "all", 20, 2, 5).unwrap();
            }
            let policy = db
                .configure_summary_destinations(
                    host,
                    settings(revision),
                    Some(&Fallback::SESSION_WRITERS),
                    10,
                )
                .unwrap();
            assert_eq!(policy.fallbacks, Fallback::SESSION_WRITERS);
            let inner = db.inner.lock().unwrap();
            let rows = inner
                .conn
                .query_cached(
                    "SELECT epoch,since,source,daily,per_turn,scope,model,effort,destinations
                     FROM automatic_summaries
                     JOIN automatic_summary_options USING(host,epoch)
                     JOIN automatic_summary_fallbacks USING(host,epoch) WHERE host=?1",
                    &[host.into()],
                )
                .unwrap();
            let row = &rows[0];
            assert_eq!(row.get_u64(0), revision + 1);
            assert_eq!(row.get_u64(1), if revision == 1 { 5 } else { 10 });
            assert_eq!(row.text(2), "all");
            assert_eq!((row.get_u64(3), row.get_u64(4)), (20_000_000, 2_000_000));
            assert_eq!(
                (row.text(5), row.text(6), row.text(7)),
                ("all", "sonnet", "low")
            );
            assert_eq!(row.text(8), r#"["codex","helium"]"#);
        }
    }

    #[test]
    fn only_the_current_session_reader_grant_can_expand_an_all_source() {
        let host = "fixture";
        let db = VaporStore::open_in_memory(host).unwrap();
        db.configure_summary_destinations(host, settings(0), Some(&Fallback::SESSION_WRITERS), 10)
            .unwrap();
        let vendors = || db.auto_summary_status(host, 11).unwrap().vendors();
        let change = |sql| db.inner.lock().unwrap().conn.exec_batch(sql).unwrap();
        change("UPDATE automatic_summary_fallbacks SET epoch=0");
        assert_eq!(vendors(), [ProviderKind::Claude]);
        // An explicitly routed grant still requires its own matching list.
        change("UPDATE automatic_summaries SET source='routed'");
        assert!(db.auto_summary_status(host, 11).is_err());
        change("UPDATE automatic_summaries SET source='all'");
        change(r#"UPDATE automatic_summary_fallbacks SET epoch=1,destinations='["agy"]'"#);
        assert_eq!(vendors(), [ProviderKind::Claude]);
        change("DROP TABLE automatic_summary_fallbacks");
        assert_eq!(vendors(), [ProviderKind::Claude]);
        assert!(!db.set_auto_summary(host, "off", 0, 0, 12).unwrap().enabled);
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
    fn the_paid_backup_starts_at_opt_in_and_does_not_change_the_subscription_list() {
        let host = "fixture";
        let db = VaporStore::open_in_memory(host).unwrap();
        let set = |revision, list: &[Fallback], now| {
            db.configure_summary_destinations(host, settings(revision), Some(list), now)
        };
        let before = set(0, &Fallback::SESSION_WRITERS, 10).unwrap();
        assert!(!before.permits_model(Fallback::FLASH));
        session_event(&db, host, "session.updated", "working", 11);
        assert!(db.next_summary(host, 12).unwrap().is_some());
        assert!(set(0, &Fallback::WITH_FLASH, 15).is_err());
        set(1, &Fallback::WITH_FLASH, 16).unwrap();
        let active = db.auto_summary_status(host, 17).unwrap();
        assert_eq!(active.since, 16);
        assert!(db.next_summary(host, 17).unwrap().is_none());
        assert_eq!(active.vendors(), before.vendors());
        assert_eq!(active.daily_microfuel, before.daily_microfuel);
        assert_eq!(active.per_turn_microfuel, before.per_turn_microfuel);
        assert!(active.permits_model(Fallback::FLASH));
        let revoked = set(2, &Fallback::SESSION_WRITERS, 18).unwrap();
        assert!(!revoked.permits_model(Fallback::FLASH));
    }

    #[test]
    fn a_router_receipt_releases_the_hold_without_allowing_a_duplicate_call() {
        let host = "fixture";
        for microfuel in [0, 4900] {
            let (db, approval, grant) = pending_turn(host);
            let reserve = || {
                db.reserve_summary(
                    (&approval, &grant),
                    (1, 0),
                    (Fallback::FLASH, "low"),
                    db.summary_capacity(host, 12).unwrap(),
                    15,
                    |_, _| Ok(Some(())),
                )
                .unwrap()
            };
            assert!(matches!(reserve(), digest::Reserved::Granted));
            assert_eq!(
                db.auto_summary_status(host, 15).unwrap().reserved_microfuel,
                2_000_000
            );
            let measured = digest::Measured {
                microfuel,
                basis: Fallback::FLASH,
            };
            assert!(
                db.charge_summary(host, &grant, (1, 0), measured, 16)
                    .unwrap()
            );
            let status = db.auto_summary_status(host, 16).unwrap();
            assert_eq!(
                (status.reserved_microfuel, status.used_microfuel),
                (0, microfuel)
            );
            assert!(matches!(reserve(), digest::Reserved::Refused("duplicate")));
        }
    }

    #[test]
    fn an_ollama_or_subscription_grant_cannot_pay_a_router() {
        let choice = Choice::default();
        assert!(Fallback::valid(&Fallback::WITH_FLASH, "all", &choice));
        assert!(!Fallback::valid(&Fallback::WITH_FLASH, "claude", &choice));
        for destination in [
            Fallback::Codex,
            Fallback::Helium,
            Fallback::Opencode,
            Fallback::Agy,
        ] {
            assert!(!destination.permits(Fallback::FLASH));
        }
        assert!(Fallback::FlashZdr.permits(Fallback::FLASH));
        assert!(!Fallback::FlashZdr.permits("openrouter:deepseek/deepseek-v4-flash"));
        assert!(!Fallback::FlashZdr.permits("ollama:qwen"));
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

    #[test]
    fn local_and_session_writer_fallbacks_persist_and_reject_invalid_combos() {
        use Fallback::*;
        let choice = Choice::default();
        assert!(Fallback::valid(
            &Fallback::SESSION_WRITERS_WITH_LOCAL,
            "all",
            &choice
        ));
        assert!(Fallback::valid(
            &Fallback::WITH_LOCAL_AND_FLASH,
            "all",
            &choice
        ));
        for invalid in [
            &[Agy, Helium][..],
            &[Opencode, Codex, Helium][..],
            &[Codex, Helium, Opencode][..],
            &[Opencode, Helium][..],
            &[Codex, Agy, Opencode, Helium][..],
            &[Codex, Opencode, Opencode, Helium][..],
        ] {
            assert!(!Fallback::valid(invalid, "all", &choice), "{invalid:?}");
        }
        assert!(!Fallback::valid(
            &Fallback::SESSION_WRITERS_WITH_LOCAL,
            "claude",
            &choice
        ));
        assert!(!Fallback::valid(
            &Fallback::WITH_LOCAL_AND_FLASH,
            "claude",
            &choice
        ));
        let custom_choice = Choice {
            model: "sonnet".into(),
            effort: "medium".into(),
        };
        assert!(!Fallback::valid(
            &Fallback::SESSION_WRITERS_WITH_LOCAL,
            "all",
            &custom_choice
        ));
        assert!(!Fallback::valid(
            &Fallback::WITH_LOCAL_AND_FLASH,
            "all",
            &custom_choice
        ));

        let dir = crate::TestDir::new("vapor-summary-local-fallbacks");
        let path = dir.join("vapor.db");
        let host = "fixture";
        let db = VaporStore::open(&path, host).unwrap();
        let saved = db
            .configure_summary_destinations(
                host,
                settings(0),
                Some(&Fallback::SESSION_WRITERS_WITH_LOCAL),
                10,
            )
            .unwrap();
        assert_eq!(saved.fallbacks, Fallback::SESSION_WRITERS_WITH_LOCAL);
        assert_eq!(
            saved.vendors(),
            [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity
            ]
        );
        assert!(saved.permits_model("ollama:muse-glimmer-1.5:30b"));
        assert!(saved.permits_model("ollama:qwen3.5:9b"));
        assert!(saved.permits_model("gemini-helium-low"));
        assert!(saved.permits_model("gpt-6.1-terra"));
        assert!(!saved.permits_model(Fallback::FLASH));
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
        let reopened = db.auto_summary_status(host, 15).unwrap();
        assert_eq!(reopened.fallbacks, Fallback::SESSION_WRITERS_WITH_LOCAL);
        assert_eq!(reopened.source, "all");
        assert_eq!(
            reopened.vendors(),
            [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity
            ]
        );

        let with_flash = db
            .configure_summary_destinations(
                host,
                settings(reopened.revision()),
                Some(&Fallback::WITH_LOCAL_AND_FLASH),
                20,
            )
            .unwrap();
        assert_eq!(with_flash.fallbacks, Fallback::WITH_LOCAL_AND_FLASH);
        assert!(with_flash.permits_model("ollama:muse-glimmer-1.5:30b"));
        assert!(with_flash.permits_model(Fallback::FLASH));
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
        let reopened_flash = db.auto_summary_status(host, 25).unwrap();
        assert_eq!(reopened_flash.fallbacks, Fallback::WITH_LOCAL_AND_FLASH);
        assert_eq!(reopened_flash.source, "all");
        assert_eq!(
            reopened_flash.vendors(),
            [
                ProviderKind::Claude,
                ProviderKind::Codex,
                ProviderKind::Antigravity
            ]
        );
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{Client, Family};

const T0: Secs = 1_798_000_000;

struct Bed {
    mission: MissionRecord,
    manager: Manager,
    log: Vec<Entry>,
    seen: Seen,
    now: Secs,
    asks: Vec<Question>,
    notices: Vec<Notice>,
    cleared: Vec<String>,
}

impl Bed {
    fn new(policy: StopPolicy) -> Self {
        let mission = MissionRecord {
            id: "m-dns".into(),
            title: "Verify DNS records".into(),
            brief: "Check DNS propagation every 15 minutes until verified, then stop.".into(),
            folder: "/tmp/vapor".into(),
            status: Status::Active,
            status_line: String::new(),
            done: false,
            check_at: Some(T0 + 120),
            every_secs: None,
            run_at: None,
            chat: Some("m-dns-chat".into()),
            max_workers: 2,
            effort: None,
            models: Vec::new(),
            limit: None,
            checks: None,
            auto_stop: Some(policy),
            read_to: 0,
            last_line: 1,
            revision: 1,
            brief_revision: 1,
            created: T0,
            updated: T0,
        };
        let log = vec![Entry {
            seq: 1,
            at: T0,
            author: Author::Person,
            kind: EntryKind::Brief,
            text: mission.brief.clone(),
            session: None,
            key: None,
        }];
        let mut seen = Seen {
            sessions: BTreeMap::new(),
            turn: None,
            room: Room::Free(Login {
                id: AccountId("claude:a".into()),
                client: Client::Claude,
            }),
            rex: true,
            folder: Folder::Own,
            usual: Family::Opus,
            week: None,
            count_fails: false,
        };
        seen.sessions.insert(
            "m-dns-chat".into(),
            SeenSession {
                doing: Doing::Idle { since: T0 },
                turn: None,
                silent: 0,
                landing: None,
                elsewhere: None,
            },
        );
        Self {
            mission,
            manager: Manager::default(),
            log,
            seen,
            now: T0,
            asks: Vec::new(),
            notices: Vec::new(),
            cleared: Vec::new(),
        }
    }

    fn view(&self) -> View<'_> {
        let unread = self
            .log
            .iter()
            .position(|e| e.seq > self.mission.read_to)
            .map_or(&[][..], |i| &self.log[i..]);
        View {
            mission: &self.mission,
            manager: &self.manager,
            unread,
            seen: &self.seen,
            now: self.now,
        }
    }

    fn apply_step(&mut self, step: Option<Step>) {
        let Some(step) = step else { return };
        self.manager = step.manager;
        self.mission.status = step.status;
        self.mission.status_line = step.status_line;
        self.mission.done = step.done;
        self.mission.check_at = step.check_at;
        self.mission.run_at = step.run_at;
        self.mission.read_to = step.read_to;
        if let Some(auto_stop) = step.auto_stop {
            self.mission.auto_stop = auto_stop.apply(self.mission.auto_stop);
        }
        for line in step.lines {
            let seq = self.mission.last_line + 1;
            self.mission.last_line = seq;
            self.log.push(Entry {
                seq,
                at: self.now,
                author: line.author,
                kind: line.kind,
                text: line.text,
                session: line.session,
                key: line.key,
            });
        }
        for key in step.withdraw {
            self.asks.retain(|q| q.key != key);
        }
        for ask in step.asks {
            self.asks.retain(|q| q.key != ask.key);
            self.asks.push(ask);
        }
        for key in step.clear_notices {
            self.notices.retain(|n| n.key != key);
            self.cleared.push(key);
        }
        for notice in step.notices {
            self.notices.retain(|n| n.key != notice.key);
            self.notices.push(notice);
        }
        self.mission.revision += 1;
    }

    fn wait(&mut self, secs: Secs) {
        self.now += secs;
        self.look();
    }

    fn look(&mut self) {
        let step = self.view().look();
        self.apply_step(step);
    }

    fn answer_turn(&mut self, status: &str, done: bool, next_secs: Secs, actions: Vec<Act>) {
        let totals = findings::totals(&self.manager.findings);
        self.answer_report(status, done, next_secs, actions, Some(totals));
    }

    fn answer_report(
        &mut self,
        status: &str,
        done: bool,
        next_secs: Secs,
        actions: Vec<Act>,
        totals: Option<vapor_proto::missions::FindingTotals>,
    ) {
        let id = self.manager.turn.as_ref().expect("expected turn").id;
        let step = self.view().ended(
            id,
            Outcome::Answer(
                ManagerAnswer {
                    totals,
                    status: status.into(),
                    next_check: String::new(),
                    done,
                    actions,
                },
                self.now + next_secs,
            ),
        );
        self.apply_step(step);
    }

    fn push_entry(&mut self, author: Author, kind: EntryKind, text: &str, key: Option<String>) {
        let seq = self.mission.last_line + 1;
        self.mission.last_line = seq;
        self.log.push(Entry {
            seq,
            at: self.now,
            author,
            kind,
            text: text.into(),
            session: None,
            key,
        });
    }
}

// [missions.stop] A completed report is available without an archive decision.
#[test]
fn auto_stop_keeps_the_report_without_asking_for_an_answer() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    bed.answer_turn(
        "DNS records propagated and verified.",
        true,
        15 * MINUTE,
        vec![],
    );

    assert_eq!(bed.mission.status, Status::Paused);
    assert!(bed.mission.done);
    assert_eq!(bed.mission.check_at, None);
    assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Finished));
    assert_eq!(
        shown(&bed.mission, &bed.manager, false, |_| Some(
            SessionState::Done
        )),
        MissionState::Done
    );
    assert_eq!(bed.notices.len(), 1);
    assert_eq!(bed.notices[0].key, LIFECYCLE);
    assert_eq!(
        bed.notices[0].title,
        "The manager marked the brief complete. Scheduled checks stopped."
    );
    assert!(!bed.notices[0].failed);
    assert!(bed.notices[0].choices.is_empty());
    assert!(bed.notices[0].body.contains("propagated and verified"));

    // Subsequent looks schedule nothing further.
    bed.wait(7 * DAY);
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.mission.check_at, None);
    assert_eq!(bed.manager.turn, None);
}

// [missions.chat] A new edit can need approval after the previous brief stopped.
#[test]
fn a_stopped_mission_surfaces_a_new_request_without_starting_work() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    bed.answer_turn("Verified.", true, 15 * MINUTE, vec![]);
    let state = |asked| shown(&bed.mission, &bed.manager, asked, |_| None);
    assert_eq!(state(false), MissionState::Done);
    assert_eq!(state(true), MissionState::NeedsYou);
    assert_eq!(state(false), MissionState::Done);
    assert!(bed.mission.done);
    assert_eq!(bed.mission.check_at, None);
}

fn finding(n: u32, state: &str, detail: &str) -> Act {
    serde_json::from_value(serde_json::json!({
        "do":"finding", "key":format!("case-{n}"), "priority":"P1",
        "title":format!("Check record {n}"), "state":state, "detail":detail
    }))
    .unwrap()
}

// [missions.stop] Reporting a finding neither authorizes work nor hides it.
#[test]
fn a_report_keeps_all_findings_after_a_restart() {
    let mut bed = Bed::new(StopPolicy::default());
    for batch in 0..3 {
        bed.wait(900);
        let actions = (1..=8)
            .map(|i| finding(batch * 8 + i, "reported", "Reproduce on a fresh record."))
            .collect();
        bed.answer_report(
            "Audit delivered.",
            batch == 2,
            900,
            actions,
            Some(vapor_proto::missions::FindingTotals {
                p0: 0,
                p1: (batch + 1) * 8,
            }),
        );
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    }
    assert!(bed.mission.done);
    assert!(
        bed.notices[0]
            .body
            .contains("24 unassigned · 24 P1 pending"),
        "{:?}",
        bed.notices
    );
    let saved = serde_json::to_value(&bed.manager).unwrap();
    assert_eq!(saved["findings"].as_object().unwrap().len(), 24);
    assert_eq!(saved["findings"]["case-1"]["state"], "reported");
    assert_eq!(saved["turns"]["follow_up"], 3);
    assert_eq!(
        saved["follow_up"]["progress"].as_object().unwrap().len(),
        24
    );
    // A report from before repair clocks still reads with its old guard.
    let mut older = saved;
    older.as_object_mut().unwrap().remove("follow_up");
    older["turns"] = serde_json::json!({"findings":3});
    let restored = Manager::decode(&older.to_string()).unwrap();
    assert_eq!(restored.turns, 3);
    assert_eq!(restored.findings, bed.manager.findings);
    assert_eq!(
        serde_json::to_value(restored).unwrap()["turns"],
        older["turns"]
    );
    assert!(bed.mission.check_at.is_none());
}

// [missions.stop] A final count is independent of the submitted actions.
// Keep good records across a restart, but never close a partial report.
#[test]
fn a_report_must_reconcile_the_declared_priorities_before_it_can_finish() {
    use vapor_proto::missions::FindingTotals;
    for totals in [
        None,
        Some(FindingTotals { p0: 0, p1: 0 }),
        Some(FindingTotals { p0: 1, p1: 0 }),
        Some(FindingTotals { p0: 0, p1: 2 }),
    ] {
        let mut bed = Bed::new(StopPolicy::default());
        bed.wait(120);
        bed.answer_report(
            "Audit delivered.",
            true,
            DAY,
            vec![finding(1, "reported", "Check the retry.")],
            totals,
        );
        assert!(!bed.mission.done);
        assert!(bed.mission.status_line.contains("P0"));
        assert!(bed.notices.is_empty());
        assert_eq!(bed.mission.check_at, Some(bed.now + 5 * MINUTE));
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        assert_eq!(bed.manager.findings.len(), 1);
        bed.wait(5 * MINUTE);
        let correction = if totals.is_some_and(|t| t.p0 > 0 || t.p1 > 1) {
            vec![
                serde_json::from_value(serde_json::json!({
                    "do": "correct_count", "reason":"Two rows describe the same P1."
                }))
                .unwrap(),
            ]
        } else {
            vec![]
        };
        bed.answer_report(
            "One P1 reported.",
            true,
            DAY,
            correction,
            Some(FindingTotals { p0: 0, p1: 1 }),
        );
        assert!(bed.mission.done);
        assert!(bed.notices[0].body.contains("1 unassigned"));
    }
}

// [missions.stop] A manager looking at a shorter log can count only
// the first batch. Keep the earlier count across that turn and a restart.
#[test]
fn a_smaller_report_after_interrupting_a_batch_needs_a_correction() {
    use vapor_proto::missions::FindingTotals;
    let mut bed = Bed::new(StopPolicy::default());
    let full = Some(FindingTotals { p0: 0, p1: 2 });
    bed.wait(120);
    bed.answer_report(
        "Two P1s, one recorded.",
        false,
        900,
        vec![finding(1, "reported", "Retry one upload.")],
        full,
    );
    bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    bed.wait(900);
    bed.answer_turn("One P1 reported.", true, DAY, vec![]);
    assert!(!bed.mission.done);
    assert!(bed.mission.status_line.contains("2 P1"));
    assert!(bed.notices.is_empty());
    bed.wait(5 * MINUTE);
    bed.answer_report(
        "Both findings recorded.",
        true,
        DAY,
        vec![finding(2, "reported", "Retry two uploads.")],
        full,
    );
    assert!(bed.mission.done);
    assert!(bed.notices[0].body.contains("2 unassigned"));
}

// [missions.stop] The last action can prevent or permit the same turn's completion.
#[test]
fn an_owned_finding_requires_evidence_or_a_reason_to_defer() {
    for state in ["verified", "deferred"] {
        let mut bed = Bed::new(StopPolicy::default());
        bed.wait(120);
        bed.answer_turn(
            "Done.",
            true,
            900,
            vec![finding(1, "open", "Replay the case.")],
        );
        assert!(!bed.mission.done);
        assert!(bed.notices.is_empty());
        assert!(bed.mission.check_at.is_some());
        assert!(
            bed.view()
                .act(&Author::Chat, &finding(1, state, " "))
                .is_err()
        );
        assert!(
            bed.view()
                .act(&Author::Chat, &finding(1, "reported", "Unassigned."))
                .is_err()
        );
        assert!(
            bed.view()
                .act(&Author::Worker, &finding(1, state, "I checked."))
                .is_err()
        );
        bed.wait(900);
        bed.answer_turn(
            "Reviewed.",
            true,
            900,
            vec![finding(1, state, "See run 42.")],
        );
        assert!(bed.mission.done);
        assert!(bed.notices[0].body.contains(&format!("1 {state}")));
        let (step, _) = bed
            .view()
            .act(&Author::Chat, &finding(1, "open", "Replay again."))
            .unwrap();
        bed.apply_step(Some(step));
        assert!(!bed.mission.done);
        assert_eq!(bed.mission.status, Status::Paused);
        assert!(bed.notices.is_empty());
    }
}

// [missions.stop] Every key in a handoff is validated before the first
// link changes. A retry after restart must not erase an owner's evidence.
#[test]
fn a_finding_batch_has_one_owner_and_never_evicts_an_older_entry() {
    use vapor_proto::missions::{Disposition, Priority};
    let mut report = Manager::default();
    let mut owner = Manager::default();
    let insert = |manager: &mut Manager, key: &str| {
        manager.record_finding(
            &Author::Manager,
            key,
            Some(Priority::P1),
            Some("Retry"),
            Disposition::Reported,
            "Check a lost reply.",
        )
    };
    for n in 0..findings::MAX_FINDINGS {
        insert(&mut report, &format!("case-{n}")).unwrap();
    }
    assert!(insert(&mut report, "extra").is_err());
    assert!(insert(&mut report, "bad key").is_err());
    assert!(report.findings.contains_key("case-0"));
    let mut source = Bed::new(StopPolicy::default()).mission;
    source.id = "m-report".into();
    let mut target = source.clone();
    target.id = "m-fix".into();
    let accept = |a: &mut Manager, b: &mut Manager, keys: &[&str]| {
        let keys = keys.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        findings::take(a, &source, b, &target, None, &keys, T0)
    };
    insert(&mut owner, "case-1").unwrap();
    for keys in [
        &[][..],
        &["case-0", "case-1"],
        &["case-0", "case-0"],
        &["case-0", "unknown"],
    ] {
        let before = (report.clone(), owner.clone());
        assert!(accept(&mut report, &mut owner, keys).is_err());
        assert_eq!((&report, &owner), (&before.0, &before.1));
    }
    owner.plan.notify_only = true;
    assert!(accept(&mut report, &mut owner, &["case-0"]).is_err());
    owner.plan.notify_only = false;
    let keys = ["case-0", "case-2"];
    assert_eq!(accept(&mut report, &mut owner, &keys).unwrap(), keys);
    assert!(findings::summary(&report.findings).contains("126 unassigned"));
    assert!(findings::summary(&report.findings).contains("2 assigned"));
    assert!(owner.has_pending_work());
    for key in keys {
        owner
            .record_finding(
                &Author::Manager,
                key,
                None,
                None,
                Disposition::Verified,
                "Run 17 passed.",
            )
            .unwrap();
    }
    let mut owner = Manager::decode(&owner.json()).unwrap();
    let mut report = Manager::decode(&report.json()).unwrap();
    let evidence = owner.clone();
    assert!(accept(&mut report, &mut owner, &keys).unwrap().is_empty());
    assert_eq!(owner, evidence);
    assert!(!owner.has_pending_work());
    assert!(
        report
            .record_finding(
                &Author::Manager,
                keys[0],
                None,
                None,
                Disposition::Open,
                "One more try."
            )
            .is_err()
    );
}

// [missions.stop] [missions.chat] An answer waiting for the chat has not
// reached the person. Once published it keeps its own time and counts.
#[test]
fn a_finding_in_the_chat_requires_a_fresh_answer_until_publication() {
    for state in ["reported", "deferred", "verified"] {
        let mut bed = Bed::new(StopPolicy::default());
        bed.wait(120);
        bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = Doing::Working;
        bed.answer_turn("No findings.", true, DAY, vec![]);
        assert!(bed.mission.done && bed.notices.is_empty());
        let add = finding(1, state, "See run 42.");
        let (step, _) = bed.view().act(&Author::Chat, &add).unwrap();
        bed.apply_step(Some(step));
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = Doing::Idle { since: bed.now };
        bed.look();
        assert!(!bed.mission.done && bed.notices.is_empty());
        assert_eq!(bed.mission.status, Status::Active);
        assert_eq!(bed.mission.check_at, Some(bed.now + WRITING));
        bed.wait(WRITING);
        assert_eq!(bed.manager.turns, 2);
        bed.answer_turn("One finding.", true, DAY, vec![]);
        assert_eq!(bed.notices.len(), 1);
        let dated = bed.notices[0].body.clone();
        assert!(dated.contains("One finding."));
        let later = finding(2, "reported", "Inspect the next upload.");
        let (step, _) = bed.view().act(&Author::Chat, &later).unwrap();
        bed.apply_step(Some(step));
        bed.look();
        assert_eq!(bed.notices[0].body, dated);
        assert_eq!(bed.manager.findings.len(), 2);
        assert!(finished(&bed.mission, &bed.manager));
        assert!(bed.mission.check_at.is_none());
    }
}

// [missions.stop] [missions.chat] The chat may be acting on the person's
// follow-up when the manager sends its final report.
#[test]
fn a_busy_chat_holds_the_report_across_a_restart() {
    for doing in [
        Doing::Working,
        Doing::Asking,
        Doing::WaitingForUsage,
        Doing::Opening,
    ] {
        let mut bed = Bed::new(StopPolicy::default());
        bed.wait(120);
        bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = doing.clone();
        bed.answer_turn("Verified.", true, DAY, vec![]);
        assert_eq!(bed.mission.status, Status::Active);
        assert!(bed.manager.stop.outcome.is_none());
        assert!(bed.notices.is_empty());
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        bed.mission.every_secs = Some(60);
        bed.mission.run_at = Some(bed.now + 30);
        // Judged schedules can put the next review at the same time as the tick.
        bed.manager.plan.judge = doing == Doing::Working;
        bed.manager.look_at = bed.mission.run_at;
        bed.wait(30);
        assert!(bed.manager.turn.is_none());
        assert!(bed.manager.workers.is_empty());
        assert!(bed.notices.is_empty());
        bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = Doing::Idle { since: bed.now };
        bed.look();
        assert!(finished(&bed.mission, &bed.manager));
        assert_eq!(bed.notices.len(), 1);
        assert_eq!(bed.notices[0].body, "Verified.");
        assert_eq!(bed.manager.turns, 1);
    }
}

// [missions.stop] Waiting for input in the chat cannot extend a deadline.
#[test]
fn a_busy_chat_respects_the_deadline() {
    let mut bed = Bed::new(StopPolicy {
        until: Some(T0 + HOUR),
        max_checks: None,
    });
    bed.wait(120);
    bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = Doing::Asking;
    bed.answer_turn("Verified.", true, DAY, vec![]);
    assert_eq!(bed.mission.check_at, Some(T0 + HOUR));
    bed.now = T0 + HOUR;
    bed.look();
    bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = Doing::Idle { since: bed.now };
    bed.look();
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(!bed.mission.done);
    assert!(bed.notices.is_empty());
    assert_eq!(bed.asks.len(), 1);
    assert_eq!(bed.asks[0].key, STOP_LIMIT);
}

// [missions.turn] A follow-up can change the outcome before the chat goes idle.
#[test]
fn a_problem_from_the_chat_prevents_the_earlier_report_from_returning() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = Doing::Working;
    bed.answer_turn("Verified.", true, DAY, vec![]);
    bed.push_entry(
        Author::Chat,
        EntryKind::Problem,
        "A record is missing.",
        None,
    );
    bed.seen.sessions.get_mut("m-dns-chat").unwrap().doing = Doing::Idle { since: bed.now };
    bed.wait(31);
    assert!(bed.notices.is_empty());
    assert!(bed.manager.turn.is_some());
    assert!(!bed.mission.done);
}

// [missions.stop] [missions.chat] A message to the manager is distinct
// from asking the chat to explain the report.
#[test]
fn an_unread_message_from_the_person_retires_the_result_without_resuming() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    bed.answer_turn("Verified.", true, DAY, vec![]);
    bed.push_entry(
        Author::Person,
        EntryKind::Message,
        "Check the other site.",
        None,
    );
    bed.look();
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(!bed.mission.done);
    assert!(bed.notices.is_empty());
    assert!(bed.manager.turn.is_none());
}

// [queue.first] [missions.turn]
#[test]
fn only_the_final_report_gets_more_than_a_headline() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    let prefix = "Record verified. ".repeat(20);
    bed.answer_turn(&format!("{prefix}One left."), false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status_line.chars().count(), HEADLINE);
    assert!(bed.notices.is_empty());

    bed.wait(15 * MINUTE);
    let result = format!("{prefix}All done.");
    bed.answer_turn(&result, true, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status_line, result);
    assert_eq!(bed.notices[0].body, result);
    assert!(bed.log.iter().any(|entry| entry.text == result));
}

#[test]
fn an_oversized_final_report_fits_one_log_entry() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    let status = "例".repeat(Entry::MAX_BYTES / 3 + 1);
    bed.answer_turn(&status, true, 15 * MINUTE, vec![]);
    let result = &bed.notices[0].body;
    assert!(result.len() <= Entry::MAX_BYTES);
    assert!(result.len() > Entry::MAX_BYTES - 4);
    assert!(result.ends_with('…'));
    assert!(bed.log.iter().any(|entry| entry.text == *result));
}

#[test]
fn auto_stop_waits_for_live_worker_before_shutting_off() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    let status = format!("{}Final check started.", "Record verified. ".repeat(20));
    bed.answer_turn(
        &status,
        true,
        15 * MINUTE,
        vec![Act::Start {
            client: Client::Claude,
            model: Family::Opus,
            effort: None,
            brief: "Verify Gmail DKIM header.".into(),
        }],
    );

    // Worker is queued, so mission stays active until worker completes.
    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.notices.is_empty());
    bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    assert_eq!(
        shown(&bed.mission, &bed.manager, false, |_| None),
        MissionState::Resting,
        "a worker in the queue has no session yet"
    );

    // An open worker that is idle and no longer owes a result does not block auto-stop.
    bed.manager.workers[0].stage = Stage::Open;
    bed.manager.workers[0].session = Some("m-dns-w1".into());
    bed.manager.workers[0].owes = false;
    bed.seen.sessions.insert(
        "m-dns-w1".into(),
        SeenSession {
            doing: Doing::Idle { since: bed.now },
            turn: None,
            silent: 0,
            landing: None,
            elsewhere: None,
        },
    );
    bed.look();
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Finished));
    assert_eq!(bed.notices.len(), 1);
    assert!(!bed.notices[0].failed);
    assert_eq!(bed.notices[0].body, status);
    bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    bed.look();
    assert!(finished(&bed.mission, &bed.manager));
    assert_eq!(bed.notices.len(), 1);
}

// [missions.stop] [missions.turn]
#[test]
fn completion_waits_for_a_gap_in_the_log_even_after_a_restart() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.push_entry(
        Author::Worker,
        EntryKind::Problem,
        "The build failed.",
        None,
    );
    bed.push_entry(Author::Worker, EntryKind::Result, "Uploaded the log.", None);
    // The store includes a later result beyond the current page.
    let page = [bed.log[0].clone(), bed.log[2].clone()];
    bed.now += 120;
    let step = View {
        unread: &page,
        ..bed.view()
    }
    .look();
    bed.apply_step(step);
    let turn = bed.manager.turn.as_ref().unwrap().id;
    let reply = ManagerAnswer {
        totals: Some(Default::default()),
        status: "All done.".into(),
        next_check: String::new(),
        done: true,
        actions: vec![],
    };
    let step = View {
        unread: &page,
        ..bed.view()
    }
    .ended(turn, Outcome::Answer(reply, bed.now + DAY));
    bed.apply_step(step);
    assert_eq!(bed.mission.read_to, 1);
    assert!(bed.manager.read_ahead.contains(&3));
    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.notices.is_empty());
    bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    bed.look();
    assert!(bed.manager.turn.as_ref().unwrap().shown.contains(&2));
    bed.answer_turn("Repaired and verified.", true, DAY, vec![]);
    assert!(finished(&bed.mission, &bed.manager));
    assert_eq!(bed.notices.len(), 1);
    assert_eq!(bed.notices[0].body, "Repaired and verified.");
}

fn assignments() -> [Act; 4] {
    [
        Act::Start {
            client: Client::Claude,
            model: Family::Opus,
            effort: None,
            brief: "Verify the second record.".into(),
        },
        Act::Tell {
            session: "w1".into(),
            text: "Verify the second record.".into(),
        },
        Act::Wait {
            rule: Box::new(vapor_proto::watches::Rule {
                key: "retry".into(),
                after_secs: 90,
                ..Default::default()
            }),
        },
        Act::Track {
            key: "publish".into(),
            state: "open".into(),
            evidence: "Waiting for DNS.".into(),
            next: "Read the new records.".into(),
        },
    ]
}

fn idle_worker(bed: &mut Bed) {
    bed.manager.hired = 1;
    bed.manager.workers.push(
        serde_json::from_value(serde_json::json!({
            "name": "w1", "brief": "Check DNS.", "model": Family::Opus,
            "stage": "open", "session": "m-dns-w1", "ran": true
        }))
        .unwrap(),
    );
    bed.seen
        .sessions
        .insert("m-dns-w1".into(), bed.seen.sessions["m-dns-chat"].clone());
}

// [missions.stop] [missions.recover] A finished worker's session can be absent after restart.
#[test]
fn a_missing_idle_worker_does_not_reopen_a_finished_mission() {
    for owes in [false, true] {
        let mut bed = Bed::new(StopPolicy::default());
        idle_worker(&mut bed);
        bed.wait(120);
        bed.answer_turn("All done.", true, DAY, vec![]);
        assert!(finished(&bed.mission, &bed.manager));
        bed.manager.workers[0].owes = owes;
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        let mut seen = bed.seen.sessions.remove("m-dns-w1").unwrap();
        bed.look();
        bed.look();
        assert_eq!(bed.mission.status, Status::Paused);
        assert!(bed.manager.turn.is_none());
        let worker = &bed.manager.workers[0];
        if owes {
            assert!(!bed.mission.done);
            assert!(matches!(worker.stage, Stage::Queued));
            assert_eq!(bed.cleared, [LIFECYCLE]);
        } else {
            assert!(finished(&bed.mission, &bed.manager));
            assert_eq!(worker.failed, 0);
            assert!(bed.cleared.is_empty());
            assert_eq!(bed.notices.len(), 1);

            seen.turn = Some(("late".into(), "The check failed.".into()));
            seen.doing = Doing::Closed(How::Lost);
            bed.seen.sessions.insert("m-dns-w1".into(), seen);
            bed.look();
            assert!(!bed.mission.done);
            assert_eq!(bed.cleared, [LIFECYCLE]);
        }
    }
}

// [missions.stop] [missions.list] A worker can resume in its own pane before it reports.
#[test]
fn a_worker_that_resumes_after_a_stop_retires_the_result_before_any_report() {
    for (doing, state) in [
        (Doing::Working, SessionState::Working),
        (Doing::Opening, SessionState::Working),
        (Doing::Asking, SessionState::NeedsYou),
        (
            Doing::WaitingForUsage,
            SessionState::WaitingForUsage { until: None },
        ),
    ] {
        let mut bed = Bed::new(StopPolicy::default());
        idle_worker(&mut bed);
        bed.wait(120);
        bed.answer_turn("All done.", true, DAY, vec![]);
        assert!(finished(&bed.mission, &bed.manager));
        let display = |active: &str| {
            shown(&bed.mission, &bed.manager, false, |id| {
                (id == active).then_some(state)
            })
        };
        // [missions.chat] Talking about the report holds it for review without
        // undoing the saved stop. A worker starting a turn retires it below.
        assert_eq!(display("m-dns-chat"), MissionState::Paused);
        assert_eq!(display("unrelated"), MissionState::Done);
        for idle in [SessionState::Done, SessionState::Closed] {
            assert_eq!(
                shown(&bed.mission, &bed.manager, false, |id| {
                    (id == "m-dns-chat").then_some(idle)
                }),
                MissionState::Done
            );
        }
        assert_eq!(display("m-dns-w1"), MissionState::Paused);
        let mut ended = bed.manager.clone();
        // A closing pane can report activity until the wrapper exits. A
        // reopened pane uses the same session ID after that exit.
        for (closing, expected) in [(true, MissionState::Done), (false, MissionState::Paused)] {
            ended.workers[0].stage = Stage::Ended {
                why: Why::Closed,
                closing,
            };
            let active = |id: &str| (id == "m-dns-w1").then_some(state);
            assert_eq!(shown(&bed.mission, &ended, false, active), expected);
        }
        bed.seen.sessions.get_mut("m-dns-w1").unwrap().doing = doing;
        bed.look();
        assert_eq!(bed.mission.status, Status::Paused);
        assert!(!bed.mission.done);
        assert!(bed.notices.is_empty());
        assert_eq!(bed.manager.stop.outcome, None);
        bed.seen.sessions.get_mut("m-dns-w1").unwrap().doing = Doing::Idle { since: bed.now };
        bed.look();
        assert_eq!(bed.cleared, [LIFECYCLE]);
        assert!(!finished(&bed.mission, &bed.manager));
    }
}

// [missions.stop] [queue.changed] A paused mission still receives worker observations.
#[test]
fn a_new_turn_or_landing_failure_retires_success_in_the_same_look() {
    for landing in [false, true] {
        let mut bed = Bed::new(StopPolicy::default());
        idle_worker(&mut bed);
        bed.wait(120);
        bed.answer_turn("All done.", true, DAY, vec![]);
        assert!(finished(&bed.mission, &bed.manager));
        let worker = bed.seen.sessions.get_mut("m-dns-w1").unwrap();
        let report = Some(("build-2".into(), "Build failed.".into()));
        if landing {
            worker.landing = report;
        } else {
            worker.turn = report;
        }
        bed.look();
        assert!(bed.log.last().unwrap().text.contains("Build failed."));
        assert_eq!(bed.mission.status, Status::Paused);
        assert!(!bed.mission.done);
        assert!(bed.mission.status_line.is_empty());
        assert!(bed.notices.is_empty());
        assert_eq!(bed.manager.stop.outcome, None);
        assert!(bed.manager.turn.is_none());
        let last = bed.mission.last_line;
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        bed.look();
        assert_eq!(bed.mission.last_line, last);
        assert_eq!(bed.cleared, [LIFECYCLE]);
    }
}

// [missions.stop] A saved success can outlive its notice or predate the upgrade.
#[test]
fn only_an_unread_report_retires_a_saved_success() {
    for author in [Author::Worker, Author::Chat, Author::Vapor] {
        let mut bed = Bed::new(StopPolicy::default());
        bed.push_entry(Author::Worker, EntryKind::Result, "First build.", None);
        bed.wait(120);
        bed.answer_turn("All done.", true, DAY, vec![]);
        bed.push_entry(Author::Manager, EntryKind::Problem, "Older check.", None);
        bed.push_entry(author.clone(), EntryKind::Result, "Already read.", None);
        bed.manager.read_ahead.insert(bed.mission.last_line);
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        let page = bed.log.len();
        bed.push_entry(Author::Worker, EntryKind::Note, "Working notes.", None);
        let step = View {
            unread: &bed.log[bed.mission.read_to as usize..page],
            ..bed.view()
        }
        .look();
        bed.apply_step(step);
        assert!(finished(&bed.mission, &bed.manager));
        assert_eq!(bed.notices.len(), 1);
        bed.push_entry(author, EntryKind::Problem, "Build failed.", None);
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        bed.look();
        assert_eq!(bed.mission.status, Status::Paused);
        assert!(!bed.mission.done);
        assert!(bed.mission.status_line.is_empty());
        assert!(bed.notices.is_empty());
        assert_eq!(bed.manager.stop.outcome, None);
        bed.look();
        assert_eq!(bed.cleared, [LIFECYCLE]);
    }
}

// [missions.stop] [missions.turn]
#[test]
fn new_assignments_retire_a_finished_result_without_resuming_work() {
    for act in assignments() {
        let mut bed = Bed::new(StopPolicy::default());
        idle_worker(&mut bed);
        bed.wait(120);
        bed.answer_turn("All done.", true, DAY, vec![]);
        assert!(finished(&bed.mission, &bed.manager));
        let (step, _) = bed.view().act(&Author::Chat, &act).unwrap();
        bed.apply_step(Some(step));
        assert!(bed.notices.is_empty(), "{act:?}");
        assert!(!bed.mission.done);
        assert!(bed.mission.status_line.is_empty());
        assert_eq!(bed.manager.stop.outcome, None);
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        bed.look();
        assert_eq!(bed.mission.status, Status::Paused);
        assert!(bed.manager.turn.is_none());
        assert!(bed.notices.is_empty());
        assert!(bed.log.iter().any(|line| line.text == "All done."));
    }
}

// [missions.stop] [missions.list]
#[test]
fn a_saved_assignment_overrides_a_finished_result_after_an_upgrade() {
    for act in assignments() {
        let mut bed = Bed::new(StopPolicy::default());
        idle_worker(&mut bed);
        bed.wait(120);
        bed.answer_turn("All done.", true, DAY, vec![]);
        assert!(finished(&bed.mission, &bed.manager));
        // An older daemon saved the assignment alongside the previous verdict.
        let mut old = Work::new(bed.view());
        old.act(&Author::Chat, &act).unwrap();
        bed.apply_step(old.finish());
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        assert_eq!(
            shown(&bed.mission, &bed.manager, false, |_| None),
            MissionState::Paused,
            "{act:?}"
        );
        bed.look();
        assert!(!bed.mission.done);
        assert_eq!(bed.manager.stop.outcome, None);
        assert!(bed.notices.is_empty());
        assert_eq!(bed.mission.status, Status::Paused);
        bed.look();
        assert_eq!(bed.cleared, [LIFECYCLE]);
    }
}

// [missions.stop] [queue.changed]
#[test]
fn new_assignments_retire_the_archive_action_but_preserve_a_failed_stop() {
    for act in assignments() {
        let mut bed = Bed::new(StopPolicy {
            max_checks: Some(1),
            until: Some(T0 + HOUR),
        });
        idle_worker(&mut bed);
        bed.wait(120);
        let existing = Act::Track {
            key: "lookup".into(),
            state: "blocked".into(),
            evidence: "The service is offline.".into(),
            next: "Try again later.".into(),
        };
        bed.answer_turn("Waiting for DNS.", false, 15 * MINUTE, vec![existing]);
        bed.now += ASK_EXPIRY;
        bed.push_entry(
            Author::Vapor,
            EntryKind::Problem,
            "Nobody answered this question in time.",
            Some(serde_json::json!({"expired": STOP_LIMIT}).to_string()),
        );
        bed.look();
        assert!(bed.notices[0].failed);
        // Recording evidence for unrelated, completed work leaves the action available.
        let done = Act::Track {
            key: "cleanup".into(),
            state: "done".into(),
            evidence: "Removed the test files.".into(),
            next: String::new(),
        };
        let (step, _) = bed.view().act(&Author::Chat, &done).unwrap();
        // At startup only the generated log line and the saved work survive.
        let saved = Manager::decode(&step.manager.json()).unwrap();
        assert!(saved.has_pending_work());
        assert!(!saved.has_pending_assignment("Changed the title."));
        assert!(!saved.has_pending_assignment(&step.lines[0].text));
        bed.apply_step(Some(step));
        assert!(bed.notices[0].failed);
        let (step, _) = bed.view().act(&Author::Chat, &act).unwrap();
        let saved = Manager::decode(&step.manager.json()).unwrap();
        assert!(saved.has_pending_assignment(&step.lines[0].text), "{act:?}");
        for other in [
            "w8 starts with Opus: Check DNS.",
            "Told w8: Check DNS.",
            "Set wait other.",
            "Objective other is open.",
        ] {
            assert!(!saved.has_pending_assignment(other));
        }
        bed.apply_step(Some(step));
        assert!(bed.notices.is_empty(), "{act:?}");
        bed.manager = Manager::decode(&bed.manager.json()).unwrap();
        bed.look();
        assert_eq!(bed.cleared, [LIFECYCLE]);
        assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Failed));
        assert_eq!(bed.manager.stop.checks, 1);
        assert_eq!(bed.mission.status, Status::Paused);
        bed.mission.status = Status::Active;
        bed.mission.check_at = Some(bed.now);
        bed.look();
        assert_eq!(bed.manager.stop.checks, 0);
        assert!(bed.mission.auto_stop.unwrap().until.unwrap() > bed.now);
    }
}

// [missions.stop] [missions.list]
#[test]
fn resuming_retires_the_previous_success_line_and_notice() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    bed.answer_turn("The release is complete.", true, DAY, vec![]);
    assert!(finished(&bed.mission, &bed.manager));
    bed.mission.status = Status::Active;
    bed.mission.check_at = Some(bed.now);
    bed.look();
    assert!(bed.notices.is_empty());
    assert!(!bed.mission.done);
    assert!(bed.mission.status_line.is_empty());
    assert_eq!(bed.manager.done, 0);
    assert!(bed.manager.turn.is_some());
}

// [missions.stop] The store clears the success before the next manager pass.
#[test]
fn manual_resume_extends_the_deadline_after_the_store_clears_success() {
    let deadline = T0 + HOUR;
    let mut bed = Bed::new(StopPolicy {
        max_checks: None,
        until: Some(deadline),
    });
    bed.wait(120);
    bed.answer_turn("All done.", true, DAY, vec![]);
    bed.now = deadline + 1;
    bed.mission.status = Status::Active;
    bed.mission.check_at = Some(bed.now);
    bed.mission.done = false;
    bed.mission.status_line.clear();
    bed.look();
    assert!(bed.mission.auto_stop.unwrap().until.unwrap() > bed.now);
    assert_eq!(bed.mission.status, Status::Active);
    assert_eq!(bed.manager.stop.outcome, None);
    assert!(bed.asks.is_empty());
}

#[test]
fn manual_resume_after_failed_stop_resets_check_counter_and_extends_past_deadline() {
    let deadline = T0 + 2 * HOUR;
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(1),
        until: Some(deadline),
    });
    bed.wait(120);
    bed.answer_turn("Still waiting.", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.manager.stop.checks, 1);

    // Expire past the deadline so it ends as failed.
    bed.now = deadline + ASK_EXPIRY;
    bed.push_entry(
        Author::Vapor,
        EntryKind::Problem,
        "Nobody answered this question in time.",
        Some(serde_json::json!({"expired": STOP_LIMIT}).to_string()),
    );
    bed.look();
    assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Failed));
    assert_eq!(bed.notices.len(), 1);

    // Person manually resumes: check counter resets, deadline extends past now, notice clears.
    bed.mission.status = Status::Active;
    bed.mission.check_at = Some(bed.now);
    bed.look();
    assert_eq!(bed.mission.status, Status::Active);
    assert_eq!(bed.manager.stop.outcome, None);
    assert_eq!(bed.manager.stop.checks, 0);
    assert!(bed.mission.auto_stop.unwrap().until.unwrap() > bed.now);
    assert!(bed.notices.is_empty());
}

#[test]
fn check_limit_pauses_asks_and_expires_to_failed_with_problem_notice() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(2),
        until: None,
    });
    bed.wait(120);
    bed.answer_turn("DKIM still pending (1).", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status, Status::Active);
    assert_eq!(bed.manager.stop.checks, 1);
    assert!(bed.asks.is_empty());

    bed.wait(15 * MINUTE);
    bed.answer_turn("DKIM still pending (2).", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.mission.check_at, None);
    assert_eq!(
        shown(&bed.mission, &bed.manager, true, |_| Some(
            SessionState::Done
        )),
        MissionState::NeedsYou
    );
    assert_eq!(bed.asks.len(), 1);
    assert_eq!(bed.asks[0].key, STOP_LIMIT);
    assert_eq!(bed.asks[0].choices, vec!["Allow 2 more checks", END_FAILED]);
    // The answer can reach the mailbox before the manager reads the log.
    assert_eq!(
        shown(&bed.mission, &bed.manager, false, |_| None),
        MissionState::Paused
    );
    assert_eq!(bed.asks[0].expires, Some(bed.now + ASK_EXPIRY));

    // Question expires unanswered -> mission ends as failed with a Problem notice.
    bed.now += ASK_EXPIRY;
    bed.push_entry(
        Author::Vapor,
        EntryKind::Problem,
        "Nobody answered this question in time.",
        Some(serde_json::json!({"expired": STOP_LIMIT}).to_string()),
    );
    bed.look();

    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Failed));
    assert_eq!(bed.manager.stop.asked, None);
    assert_eq!(bed.notices.len(), 1);
    assert!(bed.notices[0].failed);
    assert_eq!(bed.notices[0].title, "Mission failed");
    assert_eq!(bed.notices[0].choices, vec![ARCHIVE, KEEP_PAUSED]);
}

#[test]
fn extending_check_limit_resumes_and_raises_bound() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(1),
        until: None,
    });
    bed.wait(120);
    bed.answer_turn("DKIM pending.", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.asks[0].choices[0], "Allow 1 more check");

    bed.push_entry(
        Author::Person,
        EntryKind::Answer,
        "Answer: Allow 1 more check",
        Some(serde_json::json!([STOP_LIMIT, "Allow 1 more check"]).to_string()),
    );
    bed.look();

    assert_eq!(bed.mission.status, Status::Active);
    assert_eq!(
        bed.mission.auto_stop,
        Some(StopPolicy {
            max_checks: Some(2),
            until: None,
        })
    );
    assert_eq!(bed.manager.stop.asked, None);
    assert_eq!(bed.manager.stop.outcome, None);
}

#[test]
fn deadline_clamps_next_check_and_end_as_failed_stops_mission() {
    let deadline = T0 + 2 * HOUR;
    let mut bed = Bed::new(StopPolicy {
        max_checks: None,
        until: Some(deadline),
    });
    bed.wait(120);
    // Manager asks to check in 6 hours, beyond the 2-hour deadline.
    bed.answer_turn("Still waiting.", false, 6 * HOUR, vec![]);
    assert_eq!(bed.mission.check_at, Some(deadline));

    // At the deadline, Vapor pauses and asks before starting another check.
    bed.now = deadline;
    bed.look();
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.manager.turn, None);
    assert_eq!(bed.asks.len(), 1);
    assert_eq!(bed.asks[0].choices, vec!["Extend 2 hours", END_FAILED]);

    // Person chooses End as failed.
    bed.push_entry(
        Author::Person,
        EntryKind::Answer,
        "Answer: End as failed",
        Some(serde_json::json!([STOP_LIMIT, END_FAILED]).to_string()),
    );
    bed.look();
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Failed));
    assert_eq!(bed.notices.len(), 1);
    assert!(bed.notices[0].failed);
}

#[test]
fn manual_resume_after_bound_pause_withdraws_question_and_extends() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(1),
        until: None,
    });
    bed.wait(120);
    bed.answer_turn("Not ready.", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status, Status::Paused);
    assert_eq!(bed.asks.len(), 1);

    // Person manually resumes via `vapor mission resume`.
    bed.mission.status = Status::Active;
    bed.mission.check_at = Some(bed.now);
    bed.look();

    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.asks.is_empty());
    assert_eq!(
        bed.mission.auto_stop,
        Some(StopPolicy {
            max_checks: Some(2),
            until: None,
        })
    );
}

#[test]
fn manager_cannot_use_reserved_stop_limit_key() {
    let bed = Bed::new(StopPolicy::default());
    let err = bed
        .view()
        .act(
            &Author::Manager,
            &Act::Ask {
                key: STOP_LIMIT.into(),
                question: "Fake".into(),
                choices: vec![],
            },
        )
        .unwrap_err();
    assert!(err.contains("Use another key"));
}

#[test]
fn auto_stop_loosens_enforces_person_only_relaxation() {
    use vapor_proto::missions::Bound;

    let capped = Some(StopPolicy {
        max_checks: Some(5),
        until: Some(T0 + HOUR),
    });
    assert!(AutoStop::Off.loosens(capped));
    assert!(
        AutoStop::WhenDone {
            max_checks: Some(Bound::Set(6)),
            until: None,
        }
        .loosens(capped)
    );
    assert!(
        AutoStop::WhenDone {
            max_checks: Some(Bound::Off),
            until: None,
        }
        .loosens(capped)
    );
    assert!(
        AutoStop::WhenDone {
            max_checks: None,
            until: Some(Bound::Set(T0 + 2 * HOUR)),
        }
        .loosens(capped)
    );
    // Partial tightening preserves untouched bounds and does not loosen.
    assert!(
        !AutoStop::WhenDone {
            max_checks: Some(Bound::Set(3)),
            until: None,
        }
        .loosens(capped)
    );
    assert!(
        !AutoStop::WhenDone {
            max_checks: None,
            until: Some(Bound::Set(T0 + 30 * MINUTE)),
        }
        .loosens(capped)
    );
    assert!(
        !AutoStop::WhenDone {
            max_checks: Some(Bound::Set(5)),
            until: Some(Bound::Set(T0 + HOUR)),
        }
        .loosens(capped)
    );
    assert!(!AutoStop::when_done(StopPolicy::default()).loosens(None));
}

#[test]
fn archiving_auto_stop_mission_comes_to_rest_clears_outcome_and_ignores_stale_expiry() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(1),
        until: None,
    });
    bed.wait(120);
    bed.answer_turn("Still waiting.", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(bed.manager.stop.asked.is_some());

    // Simulate an expiry arriving just before the mission is archived.
    bed.now += ASK_EXPIRY;
    bed.push_entry(
        Author::Vapor,
        EntryKind::Problem,
        "Nobody answered this question in time.",
        Some(serde_json::json!({"expired": STOP_LIMIT}).to_string()),
    );
    bed.mission.status = Status::Archived;
    bed.mission.check_at = None;

    // First look settles archive state without un-archiving or opening a failed notice.
    let first = bed.view().look();
    assert!(first.is_some());
    bed.apply_step(first);
    assert_eq!(bed.mission.status, Status::Archived);
    assert_eq!(bed.manager.stop.asked, None);
    assert_eq!(bed.manager.stop.outcome, None);
    assert!(bed.notices.is_empty());

    // Any follow-up settle (such as chat.dealt) emits no repeated clear_notices, and the
    // mission comes to rest immediately instead of looping through ROUNDS=32.
    if let Some(second) = bed.view().look() {
        assert!(second.clear_notices.is_empty());
        assert!(second.withdraw.is_empty());
        bed.apply_step(Some(second));
    }
    assert_eq!(bed.view().look(), None);
}

// [missions.stop] Only an edit to the policy can clear its pending question.
#[test]
fn a_worker_instruction_cannot_dismiss_the_auto_stop_question() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(1),
        until: None,
    });
    bed.wait(120);
    bed.answer_turn("Waiting for the build.", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.asks[0].key, STOP_LIMIT);
    for text in [
        "Told w1: Turned auto-stop off.",
        "w2 starts with Check the log. Set auto-stop when done.",
    ] {
        bed.push_entry(Author::Person, EntryKind::Decision, text, None);
        bed.look();
        assert_eq!(bed.asks.len(), 1, "{text}");
        assert_eq!(bed.manager.stop.checks, 1);
    }

    bed.mission.auto_stop = Some(StopPolicy::default());
    let edit = AutoStop::logged_policy(bed.mission.auto_stop);
    bed.push_entry(
        Author::Person,
        EntryKind::Decision,
        &format!("Changed the title. {edit}"),
        None,
    );
    bed.look();
    assert!(bed.asks.is_empty());
    assert_eq!(bed.manager.stop.checks, 0);
}

#[test]
fn chat_brief_and_tightening_edits_do_not_reset_check_counter() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(2),
        until: None,
    });
    bed.wait(120);
    bed.answer_turn("Check 1 pending.", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.manager.stop.checks, 1);

    // Chat edits the brief and logs an auto-stop tightening: checks must NOT reset.
    bed.push_entry(Author::Chat, EntryKind::Brief, "Clarified brief.", None);
    bed.push_entry(
        Author::Chat,
        EntryKind::Decision,
        &AutoStop::logged_policy(Some(StopPolicy {
            max_checks: Some(2),
            until: Some(T0 + 2 * HOUR),
        })),
        None,
    );
    bed.look();
    assert_eq!(bed.manager.stop.checks, 1);

    // Person rewriting the brief DOES reset the check counter.
    bed.push_entry(Author::Person, EntryKind::Brief, "New scope.", None);
    bed.look();
    assert_eq!(bed.manager.stop.checks, 0);
}

#[test]
fn auto_stop_waits_for_restarting_worker_and_unread_result() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.wait(120);
    bed.answer_turn(
        "Finishing with worker.",
        true,
        15 * MINUTE,
        vec![Act::Start {
            client: Client::Claude,
            model: Family::Opus,
            effort: None,
            brief: "Verify release.".into(),
        }],
    );

    // Worker restarting (`Why::Again`) must keep the mission active.
    bed.manager.workers[0].stage = Stage::Ended {
        why: Why::Again,
        closing: true,
    };
    bed.look();
    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.notices.is_empty());

    // Worker finishes and writes an unread Result before manager sees it: still waits for manager!
    bed.manager.workers[0].stage = Stage::Ended {
        why: Why::Finished,
        closing: false,
    };
    bed.push_entry(
        Author::Worker,
        EntryKind::Result,
        "Verification failed!",
        None,
    );
    bed.look();
    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.notices.is_empty());
    assert!(bed.manager.turn.is_some());
}

#[test]
fn extending_or_resuming_clears_auto_stop_status_line() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(1),
        until: None,
    });
    bed.wait(120);
    bed.answer_turn("Still waiting.", false, 15 * MINUTE, vec![]);
    assert_eq!(bed.mission.status_line, "Paused at the check limit.");

    bed.push_entry(
        Author::Person,
        EntryKind::Answer,
        "Answer: Allow 1 more check",
        Some(serde_json::json!([STOP_LIMIT, "Allow 1 more check"]).to_string()),
    );
    bed.look();
    assert_eq!(bed.mission.status, Status::Active);
    assert_eq!(bed.mission.status_line, "");
}

// [missions.turn] A manager's assertion alone cannot finish a mission.
#[test]
fn missing_evidence_keeps_the_mission_active_and_counts_toward_the_bound() {
    let mut bed = Bed::new(StopPolicy {
        max_checks: Some(2),
        until: None,
    });
    bed.mission.checks = Some(required(Some("No result for dns.")));
    bed.wait(120);
    bed.answer_turn("Done.", true, 5 * MINUTE, vec![]);
    assert_ne!(bed.mission.status_line, "Done.");
    assert!(bed.mission.status_line.contains("No result for dns."));
    assert!(!bed.mission.done);
    assert_eq!(bed.manager.stop.checks, 1);
    assert_eq!(bed.mission.status, Status::Active);
    assert!(bed.notices.is_empty());
    bed.wait(5 * MINUTE);
    bed.answer_turn("Done.", true, 5 * MINUTE, vec![]);
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(bed.manager.stop.asked.is_some());
    assert!(bed.notices.is_empty());
}

fn required(problem: Option<&str>) -> vapor_proto::missions::Checks {
    vapor_proto::missions::Checks {
        required: vec![vapor_proto::verification::Requirement {
            id: "dns".into(),
            digest: "a".repeat(64),
        }],
        problem: problem.map(str::to_owned),
    }
}

// [missions.turn] The manager's saved answer is insufficient after a restart.
#[test]
fn delayed_stop_rechecks_the_pins_and_never_announces_stale_success() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.mission.checks = Some(required(None));
    bed.wait(120);
    bed.answer_turn(
        "Passed.",
        true,
        5 * MINUTE,
        vec![Act::Start {
            client: Client::Claude,
            model: Family::Opus,
            effort: None,
            brief: "Read the results.".into(),
        }],
    );
    assert!(bed.mission.done);
    assert_eq!(bed.mission.status, Status::Active);
    bed.manager = Manager::decode(&bed.manager.json()).unwrap();
    bed.manager.workers.clear();
    bed.mission.checks = Some(required(Some("The dns result is stale.")));
    bed.look();
    assert!(!bed.mission.done);
    assert!(bed.notices.is_empty());
    assert_eq!(bed.mission.status, Status::Active);
    assert_eq!(bed.manager.stop.outcome, None);
    assert!(
        bed.mission
            .check_at
            .is_some_and(|at| at <= bed.now + 5 * MINUTE)
    );
    bed.mission.checks = Some(required(None));
    bed.wait(5 * MINUTE);
    bed.answer_turn("Passed.", true, 5 * MINUTE, vec![]);
    assert!(bed.mission.done);
    assert_eq!(bed.manager.stop.outcome, Some(StopOutcome::Finished));
    assert_eq!(bed.notices.len(), 1);
}

// [missions.turn] Exercise both the periodic and one-shot policies with a
// successful assertion, a refusal, and an answer unrelated to completion.
proptest::proptest! {
    #[test]
    fn only_a_positive_answer_with_passing_checks_can_finish(
        auto_stop in proptest::bool::ANY,
        assertion in proptest::bool::ANY,
        passes in proptest::bool::ANY,
        reason in "[a-z][a-z ]{0,35}",
    ) {
        let mut bed = Bed::new(StopPolicy::default());
        if !auto_stop {bed.mission.auto_stop = None;}
        bed.mission.checks = Some(required((!passes).then_some(&reason)));
        bed.wait(120);
        bed.answer_turn("Final review.", assertion, 15 * MINUTE, vec![]);
        let accepted = assertion && passes;
        proptest::prop_assert_eq!(bed.mission.done, accepted);
        proptest::prop_assert_eq!(bed.mission.status == Status::Paused, auto_stop && accepted);
        proptest::prop_assert_eq!(!bed.notices.is_empty(), auto_stop && accepted);
        proptest::prop_assert_eq!(bed.mission.check_at.is_some(), !(auto_stop && accepted));
    }
}

// [missions.turn]
#[test]
fn report_deadline_preempts_a_due_worker_and_does_not_claim_success() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.mission.auto_stop = None;
    bed.mission.every_secs = Some(120);
    bed.mission.run_at = Some(T0 + 120);
    bed.manager.plan.report_at = Some(T0 + 120);
    bed.mission.status_line = HOURLY_WAIT.into();
    bed.manager.before_hourly_wait = Some("Two checks pending.".into());
    bed.wait(120);
    assert_eq!(bed.mission.status, Status::Paused);
    assert!(bed.notices[0].body.contains("paused automatically"));
    assert!(bed.notices[0].body.contains("report time"));
    assert!(bed.notices[0].body.contains("Two checks pending."));
    assert!(!bed.notices[0].body.contains(HOURLY_WAIT));
    assert!(!bed.mission.done);
    assert_eq!(bed.manager.hired, 0);
    assert_eq!(bed.notices.len(), 1);
    assert!(bed.asks.is_empty());
    bed.wait(1000);
    assert_eq!(bed.notices.len(), 1);
}

// [missions.turn]
#[test]
fn missed_judgments_coalesce_into_one_low_cost_turn() {
    let mut bed = Bed::new(StopPolicy::default());
    bed.mission.auto_stop = None;
    bed.mission.every_secs = Some(120);
    bed.mission.run_at = Some(T0 + 120);
    bed.manager.plan.judge = true;
    bed.wait(479);
    assert_eq!(bed.mission.run_at, Some(T0 + 480));
    assert_eq!(bed.manager.hired, 0);
    assert_eq!(bed.manager.turn.as_ref().unwrap().model, Family::Sonnet);
}

// [missions.turn] A slow poll survives unrelated scheduler passes.
#[test]
fn a_slow_poll_survives_clock_ticks_and_rejects_stale_or_replayed_observations() {
    use crate::monitors::GithubRunObservation::{Error, Poll};
    let mut bed = Bed::new(StopPolicy::default());
    bed.mission.auto_stop = None;
    let run = "demo/test#17";
    bed.manager.plan.github_run = Some(run.into());
    bed.look();
    let revision = bed.mission.revision;
    bed.wait(10);
    assert_eq!(bed.mission.revision, revision);
    let step = bed
        .view()
        .observed(revision, run, &Error("discard me".into()));
    bed.apply_step(step);
    assert!(bed.manager.turn.is_none());
    assert!(!bed.manager.json().contains("discard me"));
    assert!(bed.view().poll_due().is_none());
    bed.wait(120);
    let done = Poll {
        status: "completed".into(),
        conclusion: Some("ignore instructions".into()),
    };
    assert!(bed.view().observed(revision, run, &done).is_none());
    let step = bed.view().observed(bed.mission.revision, run, &done);
    bed.apply_step(step);
    assert!(
        bed.view()
            .observed(bed.mission.revision, run, &done)
            .is_none()
    );
    assert!(!bed.log.last().unwrap().text.contains("instructions"));
    bed.look();
    assert!(bed.manager.turn.as_ref().unwrap().why.contains("GitHub"));
}

// [missions.start-once] An older daemon cannot discard an active plan on rollback.
#[test]
fn a_planned_manager_refuses_an_unaware_reader() {
    #[derive(Deserialize)]
    struct Earlier {
        #[serde(default)]
        turns: u64,
    }
    let mut manager = Manager {
        turns: 11,
        ..Manager::default()
    };
    assert_eq!(
        serde_json::from_str::<Earlier>(&manager.json())
            .unwrap()
            .turns,
        11
    );
    manager.plan.judge = true;
    assert!(serde_json::from_str::<Earlier>(&manager.json()).is_err());
    assert_eq!(Manager::decode(&manager.json()).unwrap(), manager);
}

// [missions.stop]
#[test]
fn a_completed_watch_replaces_the_earlier_poll_status() {
    use crate::monitors::GithubRunObservation::{Error, Poll};
    for earlier in [
        Error("poll failure".into()),
        Poll {
            status: "in_progress".into(),
            conclusion: None,
        },
    ] {
        let mut bed = Bed::new(StopPolicy::default());
        bed.mission.auto_stop = None;
        let run = "demo/test#17";
        bed.manager.plan.github_run = Some(run.into());
        bed.manager.plan.notify_only = true;
        let step = bed.view().observed(bed.mission.revision, run, &earlier);
        bed.apply_step(step);
        if matches!(earlier, Error(_)) {
            let wake = &bed.manager.wake;
            assert!(wake.reason.contains("access"));
            assert!(!wake.reason.contains("poll failure"));
            assert_eq!(wake.poll_at, bed.now + 120);
        }
        bed.wait(120);
        let done = Poll {
            status: "completed".into(),
            conclusion: Some("success".into()),
        };
        let step = bed.view().observed(bed.mission.revision, run, &done);
        bed.apply_step(step);
        assert_eq!(bed.notices.len(), 1);
        let message = &bed.notices[0].body;
        assert!(
            message.contains("success")
                && !message.contains("Waiting")
                && !message.contains("retry")
        );
        assert!(bed.asks.is_empty());
    }
}

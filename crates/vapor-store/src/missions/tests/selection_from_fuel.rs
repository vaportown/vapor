// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::selection_effects::{Refusal, SelectionOutput};
use vapor_proto::selection_effects::*;

// spec[verify fuel.coverage.marked]
#[test]
fn a_reviewed_mark_requires_separate_model_consent_and_current_price_at_handoff() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let task = pass(&db, 100, None);
    let grant = sessions(&db);
    let row = reviewed(&db, &grant, &task);
    let check = |_: &str| Ok(true);
    let preview = db
        .prepare_fuel_window(
            &ReviewFuelWindow {
                host_id: HOST.into(),
                sessions_grant_id: grant.grant_id.clone(),
                rows: vec![row],
                window: FuelWindow {
                    start_secs: 100,
                    bucket_secs: 100,
                    buckets: 1,
                },
            },
            &check,
        )
        .unwrap()
        .unwrap();
    let mark = preview.series.marks[0].clone();
    let source = SelectionSource::ReviewedFuelMark {
        grant_id: preview.grant_id.clone(),
        mark_id: mark.id.clone(),
        revision: mark.revision.clone(),
    };

    let mut recipient = crate::tests::sample_task("other-session", "private recipient", 2);
    recipient.host_id = Some(vapor_proto::HostId(HOST.into()));
    recipient.state = vapor_proto::TaskState::Launching;
    recipient.provider = vapor_proto::ProviderKind::Codex;
    db.create_local_session_task(HOST, &recipient).unwrap();
    recipient.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    recipient.pid = Some(123);
    recipient.account_id = Some(vapor_proto::AccountId("codex:example".into()));
    recipient.state = vapor_proto::TaskState::Idle;
    recipient.updated_at_secs = 3;
    db.upsert_task(&recipient).unwrap();
    let presence = SelectionPresence {
        session_id: recipient.id.clone(),
        binding: SelectionBinding {
            pid: 123,
            child_pid: 456,
            provider: recipient.provider,
            payer: "codex:example".into(),
        },
    };
    let enrolled =
        |wrapper: &str| (wrapper == "wrapper").then(|| ("generation".into(), presence.clone()));
    let request = PrepareSelection {
        host_id: HOST.into(),
        project: recipient.project,
        request_id: "a".repeat(32),
        source,
        recipient: SelectionRecipient {
            task_id: recipient.id,
        },
    };
    let confirm = |r: &PrepareSelection, p: &SelectionPreview| ConfirmSelection {
        host_id: HOST.into(),
        request_id: r.request_id.clone(),
        receipt: p.receipt.clone(),
        operation: SelectionOperation::DiscloseToExistingModel,
    };
    assert_eq!(
        db.prepare_selection(&request, 4, &check, &enrolled).err(),
        Some(Refusal::Unavailable)
    );
    let profile = db
        .admit_fuel_window(
            &AdmitFuelWindow {
                host_id: HOST.into(),
                sessions_grant_id: grant.grant_id.clone(),
                grant_id: preview.grant_id,
                receipt: preview.receipt,
            },
            &check,
        )
        .unwrap()
        .unwrap();
    let expected = "UTC [100,200) 0 microfuel (0 priced, 1 unpriced)";
    let p = db
        .prepare_selection(&request, 4, &check, &enrolled)
        .unwrap();
    assert_eq!(p.line, format!("Vapor: {expected}"));
    assert!(
        db.selection_output_current(
            HOST,
            SelectionOutput::Preview(&request, &p),
            4,
            &check,
            &enrolled
        )
        .unwrap()
    );
    assert!(
        db.receive_selection(HOST, "wrapper", &presence, 4, &check, &enrolled)
            .unwrap()
            .is_none()
    );
    db.confirm_selection(&confirm(&request, &p), 5, &check, &enrolled)
        .unwrap();
    let receipt = db
        .receive_selection(HOST, "wrapper", &presence, 5, &check, &enrolled)
        .unwrap()
        .unwrap();
    assert_eq!(receipt.passage, expected);
    // Interpose policy and price changes between the durable claim and actual output.
    // The daemon passes this same issued object to its final response check.
    let publish = |policy: &crate::forum_quotes::TextCheck<'_>| {
        db.selection_output_current(
            HOST,
            SelectionOutput::Claim("wrapper", &presence, &receipt),
            7,
            policy,
            &enrolled,
        )
        .unwrap()
    };
    assert!(publish(&check));
    assert!(!publish(&|s| Ok(!s.starts_with("Vapor: UTC"))));
    assert!(
        db.receive_selection(HOST, "wrapper", &presence, 5, &check, &enrolled)
            .unwrap()
            .is_none()
    );

    let second = PrepareSelection {
        request_id: "b".repeat(32),
        ..request.clone()
    };
    let refused = db.prepare_selection(
        &second,
        6,
        &|text| Ok(!text.contains("microfuel")),
        &enrolled,
    );
    assert_eq!(refused.err(), Some(Refusal::Unavailable));
    let other_project = PrepareSelection {
        project: "other-project".into(),
        ..second.clone()
    };
    assert_eq!(
        db.prepare_selection(&other_project, 6, &check, &enrolled)
            .err(),
        Some(Refusal::Unavailable)
    );
    let p = db.prepare_selection(&second, 6, &check, &enrolled).unwrap();
    db.confirm_selection(&confirm(&second, &p), 6, &check, &enrolled)
        .unwrap();
    db.mission_settle(HOST, &task.id, Some(9007199254740993), 7)
        .unwrap();
    assert!(
        db.receive_selection(HOST, "wrapper", &presence, 7, &check, &enrolled)
            .unwrap()
            .is_none()
    );
    assert!(!publish(&check));
    assert_eq!(
        db.selection_status(
            &SelectionKey {
                host_id: HOST.into(),
                request_id: request.request_id.clone()
            },
            7,
            false,
            &check,
            &enrolled
        )
        .unwrap()
        .phase,
        SelectionPhase::OutcomeUnknown
    );
    let key = SelectionKey {
        host_id: HOST.into(),
        request_id: second.request_id.clone(),
    };
    assert_eq!(
        db.selection_status(&key, 7, false, &check, &enrolled)
            .unwrap()
            .phase,
        SelectionPhase::Refused
    );
    let read = ReadFuelWindow {
        host_id: HOST.into(),
        grant_id: profile.grant_id.clone(),
        query: FuelQuery::Window,
    };
    let priced = db
        .read_fuel_window(&read, &profile.credential, &check)
        .unwrap()
        .unwrap();
    let repriced = PrepareSelection {
        request_id: "d".repeat(32),
        source: SelectionSource::ReviewedFuelMark {
            grant_id: profile.grant_id.clone(),
            mark_id: priced.marks[0].id.clone(),
            revision: priced.marks[0].revision.clone(),
        },
        ..second
    };
    let p = db
        .prepare_selection(&repriced, 8, &check, &enrolled)
        .unwrap();
    assert!(p.line.contains("9007199254740993 microfuel"));
    assert!(
        db.selection_output_current(
            HOST,
            SelectionOutput::Preview(&repriced, &p),
            8,
            &check,
            &enrolled
        )
        .unwrap()
    );
    db.revoke_fuel_window(&RevokeFuelWindow {
        host_id: HOST.into(),
        grant_id: profile.grant_id,
    })
    .unwrap();
    assert!(
        !db.selection_output_current(
            HOST,
            SelectionOutput::Preview(&repriced, &p),
            9,
            &check,
            &enrolled
        )
        .unwrap()
    );
    assert_eq!(
        db.confirm_selection(&confirm(&repriced, &p), 9, &check, &enrolled)
            .unwrap()
            .phase,
        SelectionPhase::Refused
    );
}

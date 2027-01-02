// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use tower::ServiceExt;
use vapor_proto::home::{HomeReply, Reply};

fn decision(request: &str) -> Value {
    json!({
        "request_id":request, "key":"layout", "title":"Which layout?", "session":"s1",
        "decision":{"choices":["List","Grid"],"recommend":"Grid","consequence":"Fits eight results."}
    })
}

async fn post(state: &DaemonState, path: &str, body: Value) -> (StatusCode, Value) {
    let request = axum::http::Request::post(path)
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let reply = ask_routes(state).oneshot(request).await.unwrap();
    let status = reply.status();
    let bytes = axum::body::to_bytes(reply.into_body(), 65536)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

const OPEN: &str = "/notifications/decision";

async fn submit(state: &DaemonState, body: Value) -> NotificationRow {
    let (status, result) = post(state, OPEN, body).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let id = result["notification"]["id"].as_str().unwrap();
    state
        .vapor_store()
        .unwrap()
        .notification(id)
        .unwrap()
        .unwrap()
}

// [queue.person-answers]
#[tokio::test]
async fn requesting_evidence_is_durable_and_supersedes_only_the_exact_decision() {
    let (state, session) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let row = submit(&state, decision("first")).await;
    let seen = row.life.updated.millis().to_string();
    let read = || {
        crate::home::read(&state)
            .needs
            .into_iter()
            .find(|n| n.id == row.id)
            .unwrap()
    };
    let needs_person = || {
        crate::home::read(&state)
            .sessions
            .iter()
            .any(|s| s.id == session && s.state == vapor_proto::home::SessionState::NeedsYou)
    };
    let need = read();
    assert!(needs_person());
    assert!(!need.decision.unwrap().requested);
    assert!(
        need.text.contains("Grid")
            && need.text.contains("Fits eight results.")
            && need.text.contains("Revision")
    );
    assert!(matches!(need.reply, Reply::One { .. }));
    assert!(
        needs::compare(&state, row.id.clone(), seen.clone())
            .await
            .is_err()
    );
    let question = "Show the narrow layout.";
    let request = |version: &str, text: &str| {
        needs::request_info(&state, row.id.clone(), version.into(), text.into())
    };
    for bad in ["  ", "\u{1b}a", &"a".repeat(4001)] {
        assert!(request(&seen, bad).await.is_err());
    }
    assert!(request("0", question).await.is_err());
    let answer = |seen: Option<Timestamp>| Step::Answer {
        seen,
        given: Given {
            action: "choose".into(),
            value: Some(json!("Grid")),
            text: None,
        },
    };
    assert!(
        person_step(&state, &db, &row, &answer(None))
            .unwrap()
            .is_err()
    );
    assert!(matches!(
        request(&seen, question).await,
        Ok(HomeReply::Done)
    ));
    let head = db.event_head().unwrap();
    // Lose both the person's response and the asking command, then retry each.
    assert!(matches!(
        request(&seen, question).await,
        Ok(HomeReply::Done)
    ));
    assert!(request(&seen, "something else").await.is_err());
    let same = submit(&state, decision("retry")).await;
    assert_eq!(same.id, row.id);
    assert_eq!(head, db.event_head().unwrap());
    let waiting = read();
    assert!(waiting.decision.unwrap().requested);
    assert!(!needs_person());
    assert_eq!(waiting.reply, Reply::Pane);
    assert!(waiting.text.contains("List") && waiting.text.contains("Grid"));
    assert_ne!(seen, waiting.seen);
    assert!(
        person_step(&state, &db, &row, &answer(Some(row.life.updated)))
            .unwrap()
            .is_err()
    );
    assert!(
        person_step(&state, &db, &same, &answer(Some(same.life.updated)))
            .unwrap()
            .is_err()
    );
    let polled = read_ask(&state, format!("/notifications/{}/answer?wait=0", row.id)).await;
    assert_eq!(polled["info_requested"], true);
    assert_eq!(polled["text"], question);
    assert_eq!(polled["requested_from"], json!(row.life.updated));
    assert!(polled["resolution"].is_null());
    assert!(db.pending_ask_answers(later().millis()).unwrap().is_empty());
    assert!(db.inbox(&session).unwrap().is_empty());

    let mut revised = decision("next");
    revised["body"] = json!("At 60 columns, the grid has two columns.");
    let next = submit(&state, revised.clone()).await;
    assert!(needs_person());
    assert_ne!(row.id, next.id);
    assert_eq!(
        db.notification(&row.id)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .unwrap()
            .reason,
        Reason::Superseded
    );
    assert!(request(&seen, question).await.is_err());
    assert!(
        person_step(&state, &db, &row, &answer(Some(row.life.updated)))
            .unwrap()
            .is_err()
    );
    assert!(!needs::read(&state).iter().any(|n| n.id == row.id));
    assert!(
        person_step(&state, &db, &next, &answer(Some(next.life.updated)))
            .unwrap()
            .unwrap()
            .is_some()
    );
    revised["request_id"] = json!("replay");
    assert_eq!(submit(&state, revised).await.id, next.id);
    assert!(db.unresolved_notification(&next.key).unwrap().is_none());
}

async fn evidence(state: &DaemonState, row: &NotificationRow) {
    needs::request_info(
        state,
        row.id.clone(),
        row.life.updated.millis().to_string(),
        "Private follow-up question".into(),
    )
    .await
    .unwrap();
}

async fn choose_grid(state: &DaemonState, row: &NotificationRow) {
    needs::answer(
        state,
        row.id.clone(),
        row.life.updated.millis().to_string(),
        vapor_proto::home::Given::One("1".into()),
    )
    .await
    .unwrap();
}

// [queue.person-answers] The mission can receive an answer after exit.
// Only the worker that opened the decision can provide more evidence.
#[tokio::test]
async fn an_exited_worker_cannot_take_an_evidence_request_away_from_the_person() {
    let (state, session, mission) = mission_worker().await;
    let db = state.vapor_store().unwrap();
    let row = submit(&state, decision("first")).await;
    end_session(&state, "s1");
    let no = needs::request_info(
        &state,
        row.id.clone(),
        row.life.updated.millis().to_string(),
        "Show the narrow layout.".into(),
    )
    .await
    .unwrap_err();
    assert!(no.1.contains("session") && no.1.contains("reply"));
    assert_eq!(db.notification(&row.id).unwrap().unwrap(), row);
    assert!(db.pending_decision_requests(u64::MAX).unwrap().is_empty());
    assert!(db.session_needs_you(&session).unwrap());
    choose_grid(&state, &row).await;
    let unread = db.managed_mission(&mission).unwrap().unwrap().unread;
    assert!(unread.iter().any(|e| e.text.contains("Grid")));
    assert!(!db.session_needs_you(&session).unwrap());
}

// [queue.answer-once] [missions.turn] A worker's answer must identify the
// decision without becoming a structured answer to a manager's question.
#[tokio::test]
async fn the_manager_can_tell_an_exited_workers_decisions_apart() {
    use vapor_proto::missions::{ANSWER, EntryKind};

    let (state, session, mission) = mission_worker().await;
    let db = state.vapor_store().unwrap();
    let mut rows = Vec::new();
    for (key, title, color) in [
        ("layout-a", "Which layout for search?", 11),
        ("layout-b", "Which layout for history?", 12),
    ] {
        let mut body = decision(key);
        body["key"] = json!(key);
        body["title"] = json!(title);
        body["body"] = json!("I will wait.");
        body["decision"]["comparison"] = json!({
            "before": picture(10, "before"), "after": picture(color, "after")
        });
        rows.push((key, submit(&state, body).await));
    }
    end_session(&state, "s1");
    for (index, (_, row)) in rows.iter().enumerate() {
        needs::answer(
            &state,
            row.id.clone(),
            row.life.updated.millis().to_string(),
            vapor_proto::home::Given::One(index.to_string()),
        )
        .await
        .unwrap();
    }
    let mut unread = db.managed_mission(&mission).unwrap().unwrap().unread;
    unread.retain(|e| e.kind == EntryKind::Answer);
    assert_eq!(unread.len(), 2);
    for ((key, row), (entry, choice)) in rows.into_iter().zip(unread.iter().zip(["List", "Grid"])) {
        assert_eq!(entry.session.as_deref(), Some(session.as_str()));
        assert!(entry.key.is_none());
        let text = vapor_core::missions::for_a_model(entry);
        let revision = row
            .content
            .detail
            .as_deref()
            .unwrap()
            .lines()
            .next_back()
            .unwrap();
        assert!(
            text.contains(key) && text.contains(&row.id) && text.contains(revision),
            "{text}"
        );
        assert!(text.contains(&row.content.title) && text.contains("I will wait."));
        assert!(text.contains("no permission") && text.ends_with(&format!("{ANSWER}{choice}")));
    }
}

// [missions.turn] Earlier entries in the manager's log get 1,200 bytes each.
#[tokio::test]
async fn a_long_decision_body_cannot_hide_the_workers_choice_from_the_manager() {
    let (state, _, mission) = mission_worker().await;
    let mut body = decision("long");
    body["body"] = json!("界".repeat(vapor_notify::record::MAX_BODY));
    let row = submit(&state, body).await;
    end_session(&state, "s1");
    choose_grid(&state, &row).await;
    let db = state.vapor_store().unwrap();
    let unread = db.managed_mission(&mission).unwrap().unwrap().unread;
    let entry = unread
        .iter()
        .find(|e| e.kind == vapor_proto::missions::EntryKind::Answer)
        .unwrap();
    let text = vapor_core::missions::for_a_model(entry);
    assert!(text.len() <= 1_200 && text.contains("界…"));
    assert!(text.contains(&row.id) && text.contains("layout") && text.contains("Revision"));
    assert!(text.contains("Which layout?") && text.contains("no permission"));
    assert!(text.ends_with("Answer: Grid"));
    assert_eq!(
        db.notification(&row.id).unwrap().unwrap().content.body,
        row.content.body
    );
}

// [queue.person-answers] The exit report and startup recovery must both
// retire an unanswerable decision, even if its reminder has left the clock.
#[tokio::test]
async fn a_worker_exit_withdraws_a_decision_waiting_for_evidence_without_an_answer() {
    for restart in [false, true] {
        let (state, session, mission) = mission_worker().await;
        let db = state.vapor_store().unwrap();
        let row = submit(&state, decision("first")).await;
        evidence(&state, &row).await;
        if restart {
            tick(&state, later()).unwrap();
            assert_eq!(db.inbox(&session).unwrap().len(), 1);
            let mut worker = state.get_task(&session).unwrap();
            worker.state = TaskState::Failed;
            state.hold_tasks().upsert(worker);
            reconcile_at_start(&state).unwrap();
        } else {
            end_session(&state, "s1");
        }
        let saved = db.notification(&row.id).unwrap().unwrap();
        let end = saved
            .life
            .resolution
            .expect("withdraw the orphaned request");
        assert_eq!(end.reason, Reason::Withdrawn);
        assert!(end.action.is_none() && end.value.is_none() && end.text.is_none());
        assert!(db.decision_request(&row.id).unwrap().is_none());
        assert!(db.pending_decision_requests(u64::MAX).unwrap().is_empty());
        assert!(db.inbox(&session).unwrap().is_empty());
        assert!(!db.session_needs_you(&session).unwrap());
        let unread = db.managed_mission(&mission).unwrap().unwrap().unread;
        assert!(
            unread
                .iter()
                .all(|e| e.kind != vapor_proto::missions::EntryKind::Answer)
        );
    }
}

// [queue.answer-once] Identical words can describe different pictures.
// A timeout leaves a reminder, and a completed wait consumes it.
#[tokio::test(start_paused = true)]
async fn delayed_decision_answers_name_the_exact_comparison_once() {
    let (state, session) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let mut rows = Vec::new();
    for (id, color) in [("first", 11), ("second", 12), ("live", 13)] {
        let mut body = decision(id);
        body["decision"]["comparison"] = json!({
            "before": picture(10, "before"), "after": picture(color, "after")
        });
        let row = submit(&state, body).await;
        let path = format!("/notifications/{}/answer?wait=1", row.id);
        if id != "live" {
            let timed_out = read_ask(&state, path.clone()).await;
            assert_eq!(timed_out["state"], "open");
            assert!(timed_out["resolution"].is_null());
        }
        choose_grid(&state, &row).await;
        if id == "live" {
            let answer = read_ask(&state, path).await;
            assert_eq!(answer["resolution"]["value"], "Grid");
            while state.notifications().ask_readers().contains(&row.id) {
                tokio::task::yield_now().await;
            }
        } else {
            rows.push(row);
        }
    }
    assert_ne!(rows[0].content.detail, rows[1].content.detail);
    tick(&state, later()).unwrap();
    tick(&state, later()).unwrap();
    let lines = db.inbox(&session).unwrap();
    assert_eq!(lines.len(), 2);
    for row in rows {
        let key = format!("ask/{}", row.id);
        let line = &lines.iter().find(|l| l.id == key).unwrap().text;
        assert!(
            line.contains(&format!("vapor notification show {}", row.id)),
            "{line}"
        );
        assert!(line.contains("no permission") && !line.contains("Grid"));
        let shown = read_ask(&state, format!("/notifications/{}", row.id)).await;
        assert_eq!(shown["detail"], json!(row.content.detail));
        assert_eq!(shown["resolution"]["value"], "Grid");
        while state.notifications().ask_readers().contains(&row.id) {
            tokio::task::yield_now().await;
        }
    }
    tick(&state, later()).unwrap();
    assert!(db.inbox(&session).unwrap().is_empty());
}

// [queue.answer-once] [queue.person-answers] The command timed out before
// the person requested evidence. A probe is not delivery to the asker.
#[tokio::test]
async fn an_unattended_decision_reminds_only_the_asking_session_once() {
    let (state, session) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let row = submit(&state, decision("first")).await;
    evidence(&state, &row).await;
    let probe = read_ask(&state, format!("/notifications/{}/answer?wait=0", row.id)).await;
    assert_eq!(probe["info_requested"], true);
    assert!(probe["resolution"].is_null());
    tick(&state, later()).unwrap();
    evidence(&state, &row).await;
    assert_eq!(submit(&state, decision("retry")).await.id, row.id);
    tick(&state, later()).unwrap();
    assert!(db.pending_ask_answers(later().millis()).unwrap().is_empty());
    let lines = db.inbox(&session).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].wrapper_session, "s1");
    let text = &lines[0].text;
    assert!(text.contains(&format!("vapor notification show {}", row.id)));
    assert!(!text.contains("Private follow-up") && !text.contains("layout"));
    assert!(!text.contains("answered"));
    assert!(
        db.notification(&row.id)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .is_none()
    );
    let mut next = decision("next");
    next["body"] = json!("Narrow layout.");
    let revised = submit(&state, next).await;
    assert_ne!(revised.id, row.id);
    tick(&state, later()).unwrap();
    assert!(db.inbox(&session).unwrap().is_empty());
}

// [queue.answer-once] The same receipt rule covers a live poll, a retry,
// and a direct read after the reminder was queued.
#[tokio::test]
async fn a_lost_evidence_response_leaves_the_reminder_for_its_session() {
    let (state, session) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let row = submit(&state, decision("first")).await;
    evidence(&state, &row).await;
    let request = axum::http::Request::get(format!("/notifications/{}/answer?wait=10", row.id))
        .body(axum::body::Body::empty())
        .unwrap();
    let reply = ask_routes(&state).oneshot(request).await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(
        reply.headers()[axum::http::header::CACHE_CONTROL],
        "no-store"
    );
    tick(&state, later()).unwrap();
    assert!(db.inbox(&session).unwrap().is_empty());
    drop(reply);
    tick(&state, later()).unwrap();
    assert_eq!(db.inbox(&session).unwrap().len(), 1);
    let shown = read_ask(&state, format!("/notifications/{}", row.id)).await;
    assert_eq!(shown["text"], "Private follow-up question");
    assert!(shown["resolution"].is_null());
    while state.notifications().ask_readers().contains(&row.id) {
        tokio::task::yield_now().await;
    }
    evidence(&state, &row).await;
    tick(&state, later()).unwrap();
    assert!(db.inbox(&session).unwrap().is_empty());
}

// [queue.answer-once] No reminder follows a successful wait, even after
// the person repeats the submission or the command retries the same ask.
#[tokio::test]
async fn a_waiting_decision_receives_the_question_instead_of_another_turn() {
    let (state, session) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let row = submit(&state, decision("first")).await;
    let waiting = read_ask(&state, format!("/notifications/{}/answer?wait=60", row.id));
    tokio::pin!(waiting);
    while !state.notifications().ask_readers().contains(&row.id) {
        tokio::select! {
            _ = &mut waiting => panic!("waiting for the person"),
            () = tokio::task::yield_now() => {}
        }
    }
    evidence(&state, &row).await;
    let reply = waiting.await;
    assert_eq!(reply["text"], "Private follow-up question");
    assert_eq!(reply["info_requested"], true);
    while state.notifications().ask_readers().contains(&row.id) {
        tokio::task::yield_now().await;
    }
    evidence(&state, &row).await;
    assert_eq!(submit(&state, decision("retry")).await.id, row.id);
    tick(&state, later()).unwrap();
    assert!(db.inbox(&session).unwrap().is_empty());
}

// [queue.person-answers]
#[tokio::test]
async fn no_decision_can_take_over_an_ordinary_prompt_or_permission() {
    let (state, _) = adopted("s1").await;
    let body = json!({"request_id":"a", "session":"s1", "key":"layout", "title":"Which layout?", "need":"permission"});
    let row = post_ask(&state, body).await;
    assert!(!post(&state, OPEN, decision("b")).await.0.is_success());
    assert!(
        needs::request_info(
            &state,
            row.id.clone(),
            row.life.updated.millis().to_string(),
            "Explain.".into()
        )
        .await
        .is_err()
    );
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .notification(&row.id)
            .unwrap()
            .unwrap(),
        row
    );
}

// [queue.person-answers]
#[tokio::test]
async fn a_decision_requires_a_key_and_known_choice_and_rejects_authority_and_paths() {
    let (state, _) = adopted("s1").await;
    assert!(
        !post(&state, "/notifications", decision("a"))
            .await
            .0
            .is_success()
    );
    for (field, value) in [
        ("need", json!("permission")),
        ("key", Value::Null),
        ("urgency", json!("time_sensitive")),
        ("request", json!({"answer_path":"none","actions":[]})),
    ] {
        let mut body = decision("b");
        body[field] = value;
        assert!(!post(&state, OPEN, body).await.0.is_success(), "{field}");
    }
    for (field, value) in [
        ("recommend", json!("Other")),
        ("choices", json!(["List", "List"])),
        ("consequence", json!(" ")),
        ("before", json!("file.png")),
        (
            "comparison",
            json!({"before":"https://example.com", "after":"file.png"}),
        ),
        ("comparison", json!({"before":"x"})),
    ] {
        let mut body = decision("c");
        body["decision"][field] = value;
        assert!(!post(&state, OPEN, body).await.0.is_success(), "{field}");
    }
    assert_eq!(state.vapor_store().unwrap().needs_you_count().unwrap(), 0);
}

fn picture(color: u8, note: &str) -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut encoded = Vec::new();
    let mut image = png::Encoder::new(&mut encoded, 1, 1);
    image.set_color(png::ColorType::Rgb);
    image.add_text_chunk("comment".into(), note.into()).unwrap();
    let mut writer = image.write_header().unwrap();
    writer.write_image_data(&[color, 4, 8]).unwrap();
    writer.finish().unwrap();
    STANDARD.encode(encoded)
}

// [queue.show-all]
#[tokio::test]
async fn compare_is_private_and_bound_to_the_displayed_pixels_and_exact_version() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let (state, _) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let mut request = decision("pic");
    let before = picture(60, "private source");
    let after = picture(80, &"m".repeat(52 * 1024));
    request["decision"]["comparison"] = json!({"before":before,"after":after});
    // The larger limit applies only to a decision.
    assert_eq!(
        post(&state, "/notifications", request.clone()).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let row = submit(&state, request.clone()).await;
    let need = || {
        needs::read(&state)
            .into_iter()
            .find(|n| n.id == row.id)
            .unwrap()
    };
    let first = need();
    assert!(first.decision.as_ref().unwrap().comparison);
    for view in [
        serde_json::to_value(&first).unwrap(),
        row.to_json(),
        read_ask(&state, format!("/notifications/{}", row.id)).await,
    ] {
        let wire = view.to_string();
        assert!(!wire.contains("iVBOR") && !wire.contains("private source"));
    }
    let compare = |seen: &str| needs::compare(&state, row.id.clone(), seen.into());
    let HomeReply::Comparison { images } = compare(&first.seen).await.unwrap() else {
        panic!("missing comparison");
    };
    for (raw, color) in [(images.before.as_str(), 60), (images.after.as_str(), 80)] {
        let data = STANDARD.decode(raw).unwrap();
        assert!(data.len() < 1024);
        let mut decoder = png::Decoder::new(&data[..]).read_info().unwrap();
        let mut rgba = [0; 4];
        let frame = decoder.next_frame(&mut rgba).unwrap();
        decoder.finish().unwrap();
        assert_eq!(frame.color_type, png::ColorType::Rgba);
        assert_eq!(rgba, [color, 4, 8, 255]);
        assert!(decoder.info().uncompressed_latin1_text.is_empty());
    }
    needs::request_info(
        &state,
        row.id.clone(),
        first.seen.clone(),
        "Which width?".into(),
    )
    .await
    .unwrap();
    assert!(compare(&first.seen).await.is_err());
    let waiting = need();
    assert!(compare(&waiting.seen).await.is_ok());

    // Re-exporting a picture with different file metadata does not
    // answer the person's question or give them a new decision.
    request["decision"]["comparison"]["before"] = json!(picture(60, "other source"));
    request["request_id"] = json!("new-export");
    let identical = submit(&state, request.clone()).await;
    assert_eq!(identical.id, row.id);
    assert!(identical.decision().unwrap().requested);
    assert_eq!(identical.life.updated.millis().to_string(), waiting.seen);
    assert!(compare(&waiting.seen).await.is_ok());
    // A change to even one color channel is new evidence. It needs a fresh ID.
    request["decision"]["comparison"]["before"] = json!(picture(61, "other source"));
    assert_eq!(
        post(&state, OPEN, request.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        db.unresolved_notification(&row.key).unwrap().unwrap().id,
        row.id
    );
    request["request_id"] = json!("another");
    let next = submit(&state, request).await;
    assert_ne!(row.id, next.id);
    assert_ne!(row.content.detail, next.content.detail);
    assert!(compare(&waiting.seen).await.is_err());
    assert!(db.decision_request(&row.id).unwrap().is_none());
    assert!(
        db.decision_images(&row.id, row.life.updated)
            .unwrap()
            .is_none()
    );
    reply_to(&state, &next, Some("Keep the list."));
    assert!(
        needs::compare(
            &state,
            next.id.clone(),
            next.life.updated.millis().to_string()
        )
        .await
        .is_err()
    );
}

// [queue.show-all]
#[tokio::test]
async fn malformed_animated_and_oversize_pictures_leave_the_previous_decision_intact() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let (state, _) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let row = submit(&state, decision("a")).await;
    let mut animated = Vec::new();
    let mut encoder = png::Encoder::new(&mut animated, 1, 1);
    encoder.set_animated(1, 0).unwrap();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[10]).unwrap();
    writer.finish().unwrap();
    let mut wide = Vec::new();
    let mut writer = png::Encoder::new(&mut wide, 4097, 1)
        .write_header()
        .unwrap();
    writer.write_image_data(&[0; 4097]).unwrap();
    writer.finish().unwrap();
    let good = picture(255, "comment");
    let mut truncated = STANDARD.decode(&good).unwrap();
    truncated.truncate(truncated.len() - 4);
    let appended = STANDARD.decode(&good).unwrap().repeat(2);
    for bad in [
        animated,
        wide,
        truncated,
        appended,
        b"not a picture".to_vec(),
    ] {
        let mut body = decision("b");
        body["decision"]["comparison"] = json!({"before":good, "after":STANDARD.encode(bad)});
        assert_eq!(post(&state, OPEN, body).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(db.unresolved_notification(&row.key).unwrap().unwrap(), row);
}

// [queue.person-answers]
#[tokio::test]
async fn a_retry_keeps_later_and_a_changed_recommendation_has_its_own_confirmation() {
    let (state, _) = adopted("s1").await;
    let db = state.vapor_store().unwrap();
    let first = submit(&state, decision("first")).await;
    needs::later(&state, first.id.clone()).await.unwrap();
    let later = db.notification(&first.id).unwrap().unwrap();
    assert!(later.life.snoozed_until.is_some());
    let head = db.event_head().unwrap();
    assert_eq!(submit(&state, decision("first")).await, later);
    assert_eq!(submit(&state, decision("retry")).await, later);
    assert_eq!(head, db.event_head().unwrap());
    let unrelated =
        json!({"request_id":"ordinary","session":"s1","title":"Say yes?", "key":"layout"});
    assert_eq!(
        post(&state, "/notifications", unrelated).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut revision = decision("next");
    revision["decision"]["recommend"] = json!("List");
    let next = submit(&state, revision).await;
    assert_ne!(first.id, next.id);
    assert!(next.life.snoozed_until.is_none());
    let stale = needs::answer(
        &state,
        first.id.clone(),
        first.life.updated.millis().to_string(),
        vapor_proto::home::Given::One("1".into()),
    )
    .await;
    assert!(stale.is_err());
    let path = format!("/notifications/{}/answer", next.id);
    let mut choice = json!({"request_id":"choose","action":"choose","value":"List"});
    assert_eq!(
        post(&state, &path, choice.clone()).await.0,
        StatusCode::CONFLICT
    );
    choice["seen_updated"] = json!(next.life.updated);
    assert_eq!(post(&state, &path, choice.clone()).await.0, StatusCode::OK);
    let settled = db.event_head().unwrap();
    assert_eq!(post(&state, &path, choice).await.0, StatusCode::OK);
    assert_eq!(settled, db.event_head().unwrap());
    assert_eq!(db.pending_ask_answers(u64::MAX).unwrap().len(), 1);
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::SpaceRequest;
use Key::Down;
use serde_json::{Value, json};
use std::sync::Mutex;

const SPACE: &str = "00000000-0000-4000-8000-000000000001";
const MEMBER: &str = "00000000-0000-4000-8000-000000000002";
const POST: &str = "00000000-0000-4000-8000-000000000003";
const CODE: &str = "vps_0123456789abcdef0123456789abcdef";

fn fixture(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
    let reply = match request {
        SpaceRequest::Index => {
            json!({"code":CODE,"spaces":[{"id":SPACE,"name":"Reading group","role":"owner","archived":false}],"invites":[{"id":POST,"spaceId":MEMBER,"name":"Drawing group"}]})
        }
        SpaceRequest::Detail { space, reader } => {
            assert_eq!(reader, CODE);
            if space != SPACE {
                return Ok((404, vec![]));
            }
            json!({
                "id":SPACE,"name":"Reading group","role":"owner","archived":false,"me":MEMBER,"generation":POST,"audience":5,"nowMs":100,
                "members":[{"id":MEMBER,"label":"Rowan","role":"owner"},{"id":POST,"label":"Lee","role":"member"}],
                "invites":[],"items":[{"id":POST,"author":MEMBER,"authorLabel":"Rowan","revision":3,"title":"Island","note":"Part one\nPart two","url":"","date":"","tag":"Book"}],"offers":[]
            })
        }
        SpaceRequest::Post(_) => panic!("unexpected write"),
    };
    Ok((200, serde_json::to_vec(&reply).unwrap()))
}

fn terminal(folder: &Path, transport: crate::SpaceTransport) -> TuiState {
    let mut state = state().with_local_apps(folder.join("apps"));
    state.apps_worker.transport = Some(transport);
    keys(&mut state, &[Char('6')]);
    state
}

#[test]
fn viewport_scrolls_the_spaces_list_without_activating_a_row() {
    let dir = folder();
    let mut t = terminal(dir.path(), fixture);
    keys(&mut t, &[Char('s')]);
    let initial = frame(&t, 120, 7);
    assert!(
        initial.contains("Reading group") && initial.contains("Join Drawing group"),
        "{initial}"
    );
    wheel(&mut t, MouseEventKind::ScrollDown);
    let next = frame(&t, 120, 7);
    assert!(
        !next.contains("Reading group") && next.contains("Join Drawing group"),
        "{next}"
    );
    wheel(&mut t, MouseEventKind::ScrollUp);
    assert_eq!(frame(&t, 120, 7), initial);
    keys(&mut t, &[Key::PageDown]);
    let bottom = frame(&t, 120, 7);
    assert!(
        !bottom.contains("Reading group") && bottom.contains("Open post address"),
        "{bottom}"
    );
}

// spec[verify shared-space.reader]
// spec[verify shared-space.post.address]
#[test]
fn reading_a_post_without_an_app_checks_the_address_and_grants_nothing() {
    let dir = folder();
    let mut t = terminal(dir.path(), fixture);
    keys(&mut t, &[Char('s'), Enter, Down, Down, Down, Enter]);
    let screen = frame(&t, 100, 28);
    assert!(
        screen.contains("Island") && screen.contains("Part two"),
        "{screen}"
    );
    assert!(screen.contains(&format!("vapor://spaces/{SPACE}/items/{POST}")));
    assert!(t.apps.as_ref().unwrap().library.is_empty());
    keys(&mut t, &[Char('f'), Char('r')]);
    assert!(frame(&t, 100, 28).contains("Unfavorite"));
    for (w, h) in [(1, 1), (24, 8), (32, 12), (100, 14)] {
        let _ = frame(&t, w, h);
        keys(&mut t, &[Key::PageDown]);
        let _ = frame(&t, w, h);
    }
    keys(&mut t, &[Esc, Esc, Down, Down, Down, Down, Enter]);
    enter(&mut t, &format!("vapor://spaces/{SPACE}/items/{POST}"));
    assert!(frame(&t, 100, 28).contains("Part two"));
    keys(&mut t, &[Esc, Esc, Down, Down, Down, Down, Enter]);
    enter(&mut t, &format!("vapor://spaces/{MEMBER}/items/{POST}"));
    let denied = frame(&t, 80, 24);
    assert!(
        denied.contains("unavailable") && !denied.contains("Island"),
        "{denied}"
    );
}

// spec[verify shared-space.membership]
#[test]
fn joining_and_owner_actions_each_need_a_distinct_confirmation() {
    let dir = folder();
    let mut t = terminal(dir.path(), fixture);
    keys(&mut t, &[Char('s'), Down, Enter]);
    enter(&mut t, "Robin");
    let join = frame(&t, 80, 24);
    assert!(
        join.contains("Drawing group") && join.contains("Robin") && join.contains("y Confirm"),
        "{join}"
    );
    keys(
        &mut t,
        &[Enter, Esc, Esc, Key::Up, Enter, Down, Enter, Enter],
    );
    enter(&mut t, "vps_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    let invitation = frame(&t, 80, 24);
    assert!(
        invitation.contains("Invite to space") && invitation.contains("earlier posts"),
        "{invitation}"
    );
    keys(&mut t, &[Esc, Esc, Down, Enter]);
    assert!(frame(&t, 80, 24).contains("Remove member"));
    keys(&mut t, &[Esc, Down, Enter]);
    assert!(frame(&t, 80, 24).contains("Offer ownership"));
    keys(&mut t, &[Esc, Down, Enter]);
    assert!(frame(&t, 80, 24).contains("Archive space"));
}

// spec[verify shared-space.post.preview]
// spec[verify shared-space.private.choices]
#[test]
fn only_the_reviewed_copy_leaves_and_a_lost_reply_reuses_its_bytes() {
    static FIRST: Mutex<Option<Vec<u8>>> = Mutex::new(None);
    fn lost(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
        let SpaceRequest::Post(bytes) = request else {
            return fixture(request);
        };
        let mut first = FIRST.lock().unwrap();
        if let Some(previous) = first.take() {
            assert_eq!(previous, bytes);
            return Ok((
                200,
                json!({"ok":true,"spaceId":SPACE,"replay":true})
                    .to_string()
                    .into_bytes(),
            ));
        }
        let mut body: Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(
            body.as_object_mut()
                .unwrap()
                .remove("requestId")
                .unwrap()
                .as_str()
                .unwrap()
                .len(),
            36
        );
        assert_eq!(
            body,
            json!({"code":CODE,"spaceId":SPACE,"generation":POST,"audience":5,"reviewedAtMs":100,"action":"add",
            "fields":{"title":"Public copy","note":"","url":"","date":"","tag":""}})
        );
        *first = Some(bytes.to_vec());
        Err("connection dropped".into())
    }
    let dir = folder();
    let mut t = terminal(dir.path(), lost);
    keys(&mut t, &[Char('n')]);
    enter(&mut t, "Private shelves");
    keys(&mut t, &[Char('n')]);
    enter(&mut t, "Private title");
    keys(
        &mut t,
        &[
            Char('f'),
            Esc,
            Char('s'),
            Enter,
            Down,
            Down,
            Down,
            Enter,
            Enter,
            Enter,
        ],
    );
    assert!(frame(&t, 80, 24).contains("Private title"));
    t.apps
        .as_mut()
        .unwrap()
        .key(Char('u'), Mods::CONTROL, &mut Worker::default());
    enter(&mut t, "Public copy");
    let preview = frame(&t, 80, 24);
    for text in [
        "Reading group",
        "Rowan",
        "Lee",
        "future members",
        "Public copy",
        "y Confirm",
    ] {
        assert!(preview.contains(text), "{preview}");
    }
    assert!(FIRST.lock().unwrap().is_none());
    keys(&mut t, &[Char('y')]);
    assert!(frame(&t, 80, 24).contains("y Retry"));
    keys(&mut t, &[Char('y')]);
    assert!(frame(&t, 80, 24).contains("Change saved"));
    assert!(FIRST.lock().unwrap().is_none());
    assert!(app(&t).items[0].favorite);
    assert_eq!(app(&t).items[0].values.title, "Private title");
}

// spec[verify shared-space.access]
#[test]
fn stale_membership_discards_details_and_old_confirmation() {
    fn stale(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
        static CHANGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let SpaceRequest::Post(bytes) = request else {
            if CHANGED.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok((404, vec![]));
            }
            return fixture(request);
        };
        CHANGED.store(true, std::sync::atomic::Ordering::Relaxed);
        let body: Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(body["action"], "edit");
        assert_eq!(body["revision"], 3);
        assert_eq!(body["itemId"], POST);
        assert_eq!(body["fields"]["note"], "Part one\nPart two");
        Ok((409, vec![]))
    }
    let dir = folder();
    let mut t = terminal(dir.path(), stale);
    keys(
        &mut t,
        &[
            Char('s'),
            Enter,
            Down,
            Down,
            Down,
            Enter,
            Enter,
            Enter,
            Char('y'),
        ],
    );
    let screen = frame(&t, 80, 24);
    assert!(
        screen.contains("changed") && !screen.contains("Island") && !screen.contains("y Confirm"),
        "{screen}"
    );
}

// spec[verify shared-space.post.preview]
#[test]
fn the_same_membership_can_recover_a_draft_but_must_review_the_new_audience() {
    fn changed(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
        static NEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if matches!(request, SpaceRequest::Post(_)) {
            assert!(!NEW.swap(true, std::sync::atomic::Ordering::Relaxed));
            return Ok((409, vec![]));
        }
        let (status, data) = fixture(request)?;
        if NEW.load(std::sync::atomic::Ordering::Relaxed) {
            let mut detail: Value = serde_json::from_slice(&data).unwrap();
            detail["audience"] = json!(6);
            detail["members"][1]["label"] = json!("River");
            return Ok((status, detail.to_string().into_bytes()));
        }
        Ok((status, data))
    }
    let dir = folder();
    let mut t = terminal(dir.path(), changed);
    keys(&mut t, &[Char('s'), Enter, Enter]);
    enter(&mut t, "Unsaved draft");
    keys(&mut t, &[Char('y')]);
    assert!(t.apps.as_ref().unwrap().editing());
    keys(&mut t, &[Enter]);
    let review = frame(&t, 96, 30);
    assert!(
        review.contains("River")
            && review.contains("Unsaved draft")
            && review.contains("y Confirm"),
        "{review}"
    );
}

// spec[verify app.share.definition]
#[test]
fn offer_requires_review_and_signs_the_design_without_its_items() {
    fn offer(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
        let SpaceRequest::Post(bytes) = request else {
            return fixture(request);
        };
        let body: Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(body["action"], "offer");
        let file = body["package"].as_str().unwrap();
        assert!(!file.contains("Unpublished"));
        let release: vapor_proto::portable_app::AppRelease = serde_json::from_str(file).unwrap();
        assert_eq!(release.definition.name, "Shelves");
        assert!(release.reusable && !release.signature.is_empty());
        Ok((
            200,
            json!({"ok":true,"spaceId":SPACE}).to_string().into_bytes(),
        ))
    }
    let dir = folder();
    let mut t = terminal(dir.path(), offer);
    keys(&mut t, &[Char('n')]);
    enter(&mut t, "Shelves");
    keys(&mut t, &[Char('n')]);
    enter(&mut t, "Unpublished");
    keys(
        &mut t,
        &[
            Esc,
            Char('s'),
            Enter,
            Down,
            Down,
            Enter,
            Down,
            Down,
            Enter,
            Enter,
        ],
    );
    let preview = frame(&t, 102, 45);
    assert!(
        preview.contains("Publisher")
            && preview.contains("Shelves")
            && !preview.contains("Unpublished"),
        "{preview}"
    );
    keys(&mut t, &[Char('y')]);
    assert!(frame(&t, 80, 24).contains("Change saved"));
}

// spec[verify shared-space.copy.empty]
#[test]
fn an_empty_copy_carries_only_the_name_and_the_new_owners_label() {
    fn create(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
        let SpaceRequest::Post(bytes) = request else {
            return fixture(request);
        };
        let mut body: Value = serde_json::from_slice(bytes).unwrap();
        assert!(body.as_object_mut().unwrap().remove("requestId").is_some());
        assert_eq!(
            body,
            json!({"action":"create","code":CODE,"name":"Reading group","label":"Charlie"})
        );
        Ok((
            200,
            json!({"ok":true,"spaceId":SPACE}).to_string().into_bytes(),
        ))
    }
    let dir = folder();
    let mut t = terminal(dir.path(), create);
    keys(
        &mut t,
        &[Char('s'), Enter, Down, Down, Enter, Down, Enter, Tab],
    );
    enter(&mut t, "Charlie");
    let review = frame(&t, 80, 24);
    assert!(
        review.contains("Charlie") && !review.contains("Rowan") && !review.contains("Island"),
        "{review}"
    );
    keys(&mut t, &[Char('y')]);
    assert!(frame(&t, 80, 24).contains("Change saved"));
}

// spec[verify shared-space.membership]
#[test]
fn final_departure_warns_before_deleting_an_archived_space() {
    fn archived(request: SpaceRequest<'_>) -> Result<(u16, Vec<u8>), String> {
        let (status, data) = fixture(request)?;
        if matches!(request, SpaceRequest::Detail { .. }) {
            let mut d: Value = serde_json::from_slice(&data).unwrap();
            d["archived"] = json!(true);
            d["members"].as_array_mut().unwrap().truncate(1);
            return Ok((status, d.to_string().into_bytes()));
        }
        Ok((status, data))
    }
    let dir = folder();
    let mut t = terminal(dir.path(), archived);
    keys(&mut t, &[Char('s'), Enter, Enter, Enter]);
    let review = frame(&t, 94, 24);
    assert!(
        review.contains("Leave and delete space")
            && review.contains("last member")
            && review.contains("posts")
            && review.contains("designs"),
        "{review}"
    );
    keys(&mut t, &[Esc]);
    assert!(!frame(&t, 94, 24).contains("y Confirm"));
}

proptest! {
    #[test]
    fn only_two_canonical_ids_are_a_post_address(value in ".{0,150}") {
        let input=format!("vapor://spaces/{SPACE}/items/{POST}{value}");
        prop_assert_eq!(super::super::spaces::actions::address(&input).is_some(),value.is_empty());
    }
}

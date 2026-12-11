// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

const DAY: i64 = 86_400;

fn database() -> Connection {
    let db = vapor_store::sqlite_ffi::open_raw_for_tests(":memory:").unwrap();
    initialize(&db).unwrap();
    db
}

fn import(db: &mut Connection, n: u64, bytes: u64, holder: Option<&str>) -> FileMeta {
    import_as(db, n, bytes, holder, "person", "host-one", 1).unwrap()
}

fn import_as(
    db: &mut Connection,
    n: u64,
    bytes: u64,
    holder: Option<&str>,
    actor: &str,
    host: &str,
    at: i64,
) -> io::Result<FileMeta> {
    let mut digest = [0; 32];
    digest[..8].copy_from_slice(&n.to_be_bytes());
    let id = FileId::from_digest(&[7; 32], &digest);
    let blocks = vec![
        "b_00000000000000000000000000000000".to_owned();
        bytes.div_ceil(BLOCK_SIZE).max(1) as usize
    ];
    let sha = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    insert(
        db,
        NewFile {
            id: &id,
            kind: FileKind::Pdf,
            way: Way::Imported,
            placement: Placement::OnOpen,
            mime: "application/pdf",
            bytes,
            sha256: &sha,
            blocks: &blocks,
            name: "example.pdf",
            made_by: actor,
            origin: host,
            made_at: at,
            holder,
        },
    )
}

fn person() -> TrashBy<'static> {
    TrashBy::Person {
        actor: "person",
        host: "host-one",
    }
}

fn durable_notice(db: &mut Connection, id: &FileId, updated_ms: i64) -> i64 {
    let row = get(db, id).unwrap().unwrap();
    let cycle = row.trash.as_ref().unwrap().cycle;
    let notice = PurgeNotice::for_file(&row).unwrap();
    // The same columns used by the local notification store. Its timestamps are milliseconds.
    db.execute_batch("CREATE TABLE IF NOT EXISTS notifications (id TEXT PRIMARY KEY,key TEXT,kind TEXT,title TEXT,body TEXT,updated INTEGER,origin TEXT,signal TEXT,session TEXT,mission TEXT)").unwrap();
    let event = format!("report-{cycle}");
    assert!(!record_notice(db, id, cycle, &event).unwrap());
    db.execute(
        "INSERT INTO notifications VALUES(?1,?2,'report',?3,?4,?5,'declared','agent',NULL,NULL)",
        params![event, notice.key, notice.title, notice.body, updated_ms],
    )
    .unwrap();
    assert!(!record_notice(db, id, cycle, &event).unwrap());
    db.execute(
        "UPDATE notifications SET origin='detected', signal='files.purge.notice' WHERE id=?1",
        [&event],
    )
    .unwrap();
    assert!(record_notice(db, id, cycle, &event).unwrap());
    cycle
}

// spec[verify files.delete.person-or-rule] spec[verify files.reference.revives]
#[test]
fn independent_field_versions_and_device_pins_protect_the_bytes() {
    let mut db = database();
    let file = import(&mut db, 1, 3, Some("writing/a#body@1"));
    let id = &file.id;
    set_holder(&mut db, id, "post/b#body@2", true).unwrap();
    set_pin(&mut db, id, "host-two", true).unwrap();
    assert!(trash(&mut db, id, person(), 10).is_err());
    trash_holder(&mut db, id, "writing/a#body@1", person(), 10).unwrap();
    assert!(get(&db, id).unwrap().unwrap().trash.is_none());
    trash_holder(&mut db, id, "post/b#body@2", person(), 10).unwrap();
    assert!(trash(&mut db, id, person(), 10).is_err());
    assert_eq!(get(&db, id).unwrap().unwrap().pins, ["host-two"]);
    set_pin(&mut db, id, "host-two", false).unwrap();
    let first = trash(&mut db, id, person(), 10).unwrap().cycle;
    assert_eq!(trash(&mut db, id, person(), 11).unwrap().cycle, first);
    restore_holder(&mut db, id, "post/b#body@2").unwrap();
    let active = get(&db, id).unwrap().unwrap();
    assert_eq!(active.held, ["post/b#body@2"]);
    assert!(active.trash.is_none());
    set_holder(&mut db, id, "post/b#body@2", false).unwrap();
    assert!(trash(&mut db, id, person(), 10).unwrap().cycle > first);
    set_pin(&mut db, id, "host-two", true).unwrap();
    assert!(get(&db, id).unwrap().unwrap().trash.is_none());
}

// spec[verify files.delete.through-trash]
#[test]
fn only_a_durably_shown_current_cycle_ages_into_a_local_tombstone() {
    let mut db = database();
    let file = import(&mut db, 2, 0, None);
    let id = &file.id;
    let first = trash(&mut db, id, person(), 5).unwrap().cycle;
    assert!(!purge_due(&mut db, id, first, 100 * DAY).unwrap());
    assert_eq!(durable_notice(&mut db, id, 5_000), first);
    assert!(!purge_due(&mut db, id, first, 30 * DAY + 4).unwrap());
    restore(&mut db, id).unwrap();
    let second = trash(&mut db, id, person(), 5).unwrap().cycle;
    assert!(second > first);
    assert!(!record_notice(&mut db, id, second, &format!("report-{first}")).unwrap());
    assert!(!purge_due(&mut db, id, first, 100 * DAY).unwrap());
    assert!(!purge_due(&mut db, id, second, 100 * DAY).unwrap());
    let last_notice_ms = (40 * DAY) * 1000 + 1;
    durable_notice(&mut db, id, last_notice_ms);
    assert!(!purge_due(&mut db, id, second, 47 * DAY).unwrap());
    assert!(purge_due(&mut db, id, second, 47 * DAY + 1).unwrap());
    assert!(!purge_due(&mut db, id, second, 48 * DAY).unwrap());
    assert!(get(&db, id).unwrap().is_none());
    assert_eq!(
        known_object(&db, &file.sha256).unwrap().as_deref(),
        Some("application/pdf")
    );
    assert!(restore(&mut db, id).is_err());
    assert!(set_holder(&mut db, id, "writing/c#body@1", true).is_err());
    assert!(
        import(&mut db, 2, 0, Some("writing/c#body@1"))
            .trash
            .is_none()
    );
}

// spec[verify files.delete.mass-pause]
#[test]
fn the_pause_captures_a_burst_and_an_old_confirmation_cannot_authorize_the_next_file() {
    let mut db = database();
    let first = import(&mut db, 0, 1, None).id;
    trash(&mut db, &first, person(), 1).unwrap();
    let other = || TrashBy::Person {
        actor: "second-actor",
        host: "host-two",
    };
    for n in 1..199 {
        let file = import(&mut db, n, 1, None);
        let by = if n % 2 == 0 { person() } else { other() };
        trash(&mut db, &file.id, by, 1).unwrap();
    }
    // A second actor trashing the same restored file does not add another file.
    restore(&mut db, &first).unwrap();
    trash(&mut db, &first, other(), 1).unwrap();
    let cycle = durable_notice(&mut db, &first, 1_000);
    assert!(status(&db).unwrap().purge_pause.is_none());
    let next = import(&mut db, 199, 1, None).id;
    trash(&mut db, &next, person(), 1).unwrap();
    let pause = status(&db).unwrap().purge_pause.unwrap();
    assert_eq!((pause.files, pause.bytes), (200, 200));
    assert!(!purge_due(&mut db, &first, cycle, 200 * DAY).unwrap());
    let extra = import(&mut db, 200, 1, None).id;
    trash(&mut db, &extra, person(), 2).unwrap();
    assert!(!confirm_pause(&mut db, pause.through_cycle).unwrap());
    restore(&mut db, &extra).unwrap();
    let current = status(&db).unwrap().purge_pause.unwrap();
    assert!(confirm_pause(&mut db, current.through_cycle).unwrap());
    assert!(purge_due(&mut db, &first, cycle, 200 * DAY).unwrap());
}

#[test]
fn a_later_day_cannot_hide_an_earlier_batch_from_the_confirmation() {
    let mut db = database();
    let first = import(&mut db, 1, (1 << 30) - 1, None).id;
    let second = import(&mut db, 2, 1, None).id;
    let later = import(&mut db, 3, 2, None).id;
    let other = || TrashBy::Person {
        actor: "second-actor",
        host: "host-two",
    };
    trash(&mut db, &first, person(), 1).unwrap();
    assert!(status(&db).unwrap().purge_pause.is_none());
    trash(&mut db, &second, other(), 2).unwrap();
    let old = status(&db).unwrap().purge_pause.unwrap();
    assert_eq!((old.files, old.bytes), (2, 1 << 30));
    let cycle = durable_notice(&mut db, &first, 2_000);

    trash(&mut db, &later, other(), 2 * DAY).unwrap();
    let current = status(&db).unwrap().purge_pause.unwrap();
    assert_eq!((current.files, current.bytes), (3, (1 << 30) + 2));
    assert!(!confirm_pause(&mut db, old.through_cycle).unwrap());
    restore(&mut db, &later).unwrap();
    let remaining = status(&db).unwrap().purge_pause.unwrap();
    assert_eq!((remaining.files, remaining.bytes), (2, 1 << 30));
    assert!(!purge_due(&mut db, &first, cycle, 60 * DAY).unwrap());
    assert!(confirm_pause(&mut db, remaining.through_cycle).unwrap());
    assert!(purge_due(&mut db, &first, cycle, 60 * DAY).unwrap());
}

#[test]
fn byte_burst_restore_visible_rule_and_keyset_listing_are_independent() {
    let mut db = database();
    let a = import(&mut db, 10, 1 << 30, None).id;
    let b = import(&mut db, 11, 1, None).id;
    let rule = || TrashBy::Rule {
        name: "shown-retention",
        actor: "retention",
        host: "host-one",
    };
    assert!(trash(&mut db, &a, rule(), 3).is_err());
    register_rule(
        &db,
        "shown-retention",
        "files.keep",
        "Keep original files",
        false,
    )
    .unwrap();
    assert!(trash(&mut db, &a, rule(), 3).is_err());
    set_rule_enabled(&db, "shown-retention", true).unwrap();
    trash(&mut db, &a, rule(), 3).unwrap();
    let exact = status(&db).unwrap().purge_pause.unwrap();
    assert_eq!((exact.files, exact.bytes), (1, 1 << 30));
    trash(&mut db, &b, person(), 3).unwrap();
    assert_eq!(status(&db).unwrap().purge_pause.unwrap().files, 2);
    restore(&mut db, &a).unwrap();
    assert!(status(&db).unwrap().purge_pause.is_some());
    restore(&mut db, &b).unwrap();
    assert!(status(&db).unwrap().purge_pause.is_none());
    for id in [&a, &b] {
        set_holder(&mut db, id, "library/item", true).unwrap();
    }
    let q = ListQuery {
        kind: Some(FileKind::Pdf),
        held_by: Some("library/item"),
        limit: 1,
        ..Default::default()
    };
    let rows = list(&db, &q).unwrap();
    let rest = list(
        &db,
        &ListQuery {
            after: Some(rows[0].id.as_str()),
            ..q
        },
    )
    .unwrap();
    assert_eq!(rest.len(), 1);
    assert_ne!(rest[0].id, rows[0].id);
    let status = status(&db).unwrap();
    assert_eq!(
        (status.files, status.bytes_local, status.trashed),
        (2, (1 << 30) + 1, 0)
    );
}

#[test]
fn a_conflicting_reingest_rolls_back_and_immutable_metadata_keeps_its_first_name() {
    let mut db = database();
    let file = import(&mut db, 7, 1, None);
    let first = trash(&mut db, &file.id, person(), 10).unwrap().cycle;
    let mut bad = NewFile {
        id: &file.id,
        kind: FileKind::Markdown,
        way: Way::Made,
        placement: Placement::OriginOnly,
        mime: "text/markdown",
        bytes: 2,
        sha256: &file.sha256,
        blocks: &file.blocks,
        name: "another.md",
        made_by: "other",
        origin: "host-two",
        made_at: 2,
        holder: Some("recording/r"),
    };
    assert!(insert(&mut db, NewFile { ..bad }).is_err());
    assert_eq!(
        get(&db, &file.id).unwrap().unwrap().trash.unwrap().cycle,
        first
    );
    bad.bytes = 1;
    let again = insert(&mut db, bad).unwrap();
    assert_eq!(again.name, "example.pdf");
    assert_eq!(again.kind, FileKind::Pdf);
    assert_eq!(again.placement, Placement::OriginOnly);
    assert_eq!(again.held, ["recording/r"]);
    assert!(again.trash.is_none());
    assert_eq!(import(&mut db, 7, 1, None).placement, Placement::OriginOnly);
}

#[test]
fn object_scan_uses_indexed_digest_and_first_mime_even_across_name_keys() {
    let mut db = database();
    let first = import(&mut db, 4, 3, None);
    let id = FileId::from_digest(&[8; 32], &[4; 32]);
    let alias = insert(
        &mut db,
        NewFile {
            id: &id,
            kind: FileKind::Other,
            way: Way::Imported,
            placement: Placement::OriginOnly,
            mime: "application/octet-stream",
            bytes: first.bytes,
            sha256: &first.sha256,
            blocks: &first.blocks,
            name: "copy",
            made_by: "person",
            origin: "host-one",
            made_at: 1,
            holder: None,
        },
    )
    .unwrap();
    assert_eq!(alias.mime, first.mime);
    assert_eq!(
        get(&db, &first.id).unwrap().unwrap().placement,
        Placement::OriginOnly
    );
    assert_eq!(import(&mut db, 4, 3, None).placement, Placement::OriginOnly);
    let plan: String = db.query_row("EXPLAIN QUERY PLAN SELECT json_extract(metadata,'$.mime') FROM file_manifest WHERE json_extract(metadata,'$.sha256')=?1 LIMIT 1",[&first.sha256], |r|r.get(3)).unwrap();
    assert!(plan.contains("file_manifest_digest"), "{plan}");
    assert!(known_object(&db, &"f".repeat(64)).unwrap().is_none());
    assert_eq!(status(&db).unwrap().bytes_local, 3);
    for id in [&first.id, &alias.id] {
        trash(&mut db, id, person(), 1).unwrap();
        let cycle = durable_notice(&mut db, id, 1000);
        assert!(purge_due(&mut db, id, cycle, 32 * DAY).unwrap());
    }
    let retained = status(&db).unwrap();
    assert_eq!(retained.files, 0);
    assert_eq!(retained.bytes_local, 3);
}

#[test]
fn a_purge_on_a_second_connection_cannot_overtake_a_live_reference_commit() {
    let uri = format!(
        "file:vapor-manifest-race-{}?mode=memory&cache=shared",
        std::process::id()
    );
    let mut first = vapor_store::sqlite_ffi::open_raw_for_tests(&uri).unwrap();
    let mut second = vapor_store::sqlite_ffi::open_raw_for_tests(&uri).unwrap();
    second.busy_timeout(std::time::Duration::ZERO).unwrap();
    initialize(&first).unwrap();
    let f = import(&mut first, 8, 2, None);
    trash(&mut first, &f.id, person(), 1).unwrap();
    let cycle = durable_notice(&mut first, &f.id, 1_000);

    // Pause a holder transaction before commit. The competing conditional purge must
    // wait or refuse; after retry it sees the committed holder and the revived row.
    let tx = first
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    attach_holder(&tx, f.id.as_str(), "writing/r#body@1").unwrap();
    retention::restore_cycle(&tx, &f.id).unwrap();
    assert_eq!(
        purge_due(&mut second, &f.id, cycle, 50 * DAY)
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    tx.commit().unwrap();
    assert!(!purge_due(&mut second, &f.id, cycle, 50 * DAY).unwrap());
    let live = get(&second, &f.id).unwrap().unwrap();
    assert!(live.trash.is_none());
    assert_eq!(live.held, ["writing/r#body@1"]);
}

#[test]
fn admission_is_idempotent_and_enforces_device_and_actor_limits_in_the_final_write() {
    let mut db = database();
    let actor = "session/one";
    let host = "device";
    let mut digest = [0; 32];
    digest[..8].copy_from_slice(&2u64.to_be_bytes());
    let id = FileId::from_digest(&[7; 32], &digest);
    // This read-only preflight succeeded before another ingest consumed the capacity.
    check_admission(&db, &id, 1, actor, host, 0).unwrap();
    let file = import_as(&mut db, 1, 500 << 20, None, actor, host, 0).unwrap();
    let repeat = import_as(&mut db, 1, 500 << 20, Some("writing/retry"), actor, host, 1).unwrap();
    assert_eq!(repeat.id, file.id);
    let refused = import_as(&mut db, 2, 1, None, actor, host, 1).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(
        refused.get_ref().unwrap().downcast_ref::<AdmissionLimit>(),
        Some(&AdmissionLimit::Actor)
    );
    assert_eq!(status(&db).unwrap().files, 1);
    // Another host shares this actor's limit. Another actor gets its own.
    assert!(check_admission(&db, &id, 1, actor, "other-host", 1).is_err());
    import_as(&mut db, 1, 500 << 20, None, "agent/two", host, 1).unwrap();
    import_as(
        &mut db,
        3,
        (2 << 30) - (1000 << 20),
        None,
        "person",
        host,
        1,
    )
    .unwrap();
    let refused = import_as(&mut db, 4, 1, None, "person", host, 1).unwrap_err();
    assert_eq!(
        refused.get_ref().unwrap().downcast_ref::<AdmissionLimit>(),
        Some(&AdmissionLimit::Device)
    );
    assert_eq!(
        import_as(&mut db, 1, 500 << 20, None, actor, host, 2)
            .unwrap()
            .id,
        file.id
    );
    assert!(import_as(&mut db, 4, 1, None, "person", "other-host", 1).is_ok());
    assert!(import_as(&mut db, 2, 1, None, actor, host, DAY).is_ok());
    let receipts: i64 = db
        .query_row("SELECT COUNT(*) FROM file_admission", [], |r| r.get(0))
        .unwrap();
    assert_eq!(receipts, 5);
}

#[test]
fn every_revival_path_releases_its_captured_mass_pause_member() {
    let mut db = database();
    let by_pin = import(&mut db, 11, 1 << 30, None);
    let by_holder = import(&mut db, 12, 1, None);
    let by_ingest = import(&mut db, 13, 1, None);
    for file in [&by_pin, &by_holder, &by_ingest] {
        trash(&mut db, &file.id, person(), 2).unwrap();
    }
    let capture = status(&db).unwrap().purge_pause.unwrap();
    assert_eq!(capture.files, 3);
    set_pin(&mut db, &by_pin.id, "host-one", true).unwrap();
    set_holder(&mut db, &by_holder.id, "writing/example", true).unwrap();
    assert!(status(&db).unwrap().purge_pause.is_some());
    import(&mut db, 13, 1, None);
    let now = status(&db).unwrap();
    assert_eq!(now.trashed, 0);
    assert!(now.purge_pause.is_none());
    assert!(!confirm_pause(&mut db, capture.through_cycle).unwrap());
}

#[test]
fn failed_admission_intent_rolls_back_file_quota_and_durable_registration_together() {
    let mut db = database();
    db.execute_batch("CREATE TABLE file_intents (file_id TEXT PRIMARY KEY)")
        .unwrap();
    let id = FileId::from_digest(&[7; 32], &[1; 32]);
    let blocks = ["b_00000000000000000000000000000000".to_owned()];
    let sha = "1".repeat(64);
    let file = || NewFile {
        id: &id,
        bytes: 1,
        blocks: &blocks,
        sha256: &sha,
        name: "one",
        mime: "text/plain",
        kind: FileKind::Other,
        way: Way::Made,
        placement: Placement::OnOpen,
        origin: "test-host",
        made_by: "session/producer",
        made_at: 1,
        holder: Some("unit"),
    };
    let result = insert_with(&mut db, file(), |db, row, change| {
        assert_eq!(change, AdmissionChange::Added);
        db.execute("INSERT INTO file_intents VALUES(?1)", [row.id.as_str()])
            .map_err(sql)?;
        Err(io::Error::other("producer failed"))
    });
    assert!(result.is_err());
    assert!(get(&db, &id).unwrap().is_none());
    for query in [
        "SELECT COUNT(*) FROM file_intents",
        "SELECT COUNT(*) FROM file_admission",
        "SELECT COUNT(*) FROM file_holder",
    ] {
        assert_eq!(db.query_row(query, [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
    for expected in [
        AdmissionChange::Added,
        AdmissionChange::Existing,
        AdmissionChange::Restored,
    ] {
        if expected == AdmissionChange::Restored {
            trash_holder(&mut db, &id, "unit", person(), 3).unwrap();
        }
        insert_with(&mut db, file(), |_, _, change| {
            assert_eq!(change, expected);
            Ok(())
        })
        .unwrap();
    }
}

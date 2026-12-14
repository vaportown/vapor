// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{SCHEMA_SQL, SqliteConn, migrate_forum_clocks};

#[test]
fn immutable_forum_rows_keep_the_v2_wire_shape_without_copying_the_body() {
    let conn = SqliteConn::open_in_memory().unwrap();
    conn.exec_batch(SCHEMA_SQL).unwrap();
    conn.exec_batch(
        "INSERT INTO _vapor_meta(key,value) VALUES('forum_clock_json_v2','1');
         CREATE TRIGGER trg_forum_change_clocks AFTER INSERT ON _vapor_outbox
         BEGIN SELECT 1; END;",
    )
    .unwrap();
    conn.with_tx(migrate_forum_clocks).unwrap();
    conn.exec_batch(
        "INSERT INTO _vapor_forum_fields VALUES('posts','old','body','null','unchanged');
         INSERT INTO _vapor_outbox(namespace, table_name, pk, op, hlc, envelope_json)
         SELECT 'plugin:forum', name, 'new', 'upsert', 'stamp',
                '{\"z\":true,\"id\":\"new\",\"_local\":0,\"a\":null,\"body\":\"🌊\",\"link\":[1]}'
         FROM (SELECT 'threads' name UNION ALL SELECT 'posts' UNION ALL SELECT 'answer_revisions');",
    )
    .unwrap();
    let wire = || {
        conn.query(
            "SELECT changed_cols_json,envelope_json FROM _vapor_outbox ORDER BY local_seq",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|row| (row.get_string(0), row.get_string(1)))
        .collect::<Vec<_>>()
    };
    let before = wire();
    assert_eq!(before.len(), 3);
    assert_eq!(before[0].0, r#"["a","body","id","link","z"]"#);
    assert_eq!(before[0], before[1]);
    assert_eq!(before[0], before[2]);
    assert!(before[0].1.contains(r#""_col_hlcs":{"a":"stamp""#));
    conn.with_tx(migrate_forum_clocks).unwrap();
    assert_eq!(wire(), before);
    let fields = conn.query("SELECT pk,stamp FROM _vapor_forum_fields WHERE table_name IN ('posts','answer_revisions')", &[]).unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].get_string(0), "old");
    assert_eq!(fields[0].get_string(1), "unchanged");
}

#[test]
fn fresh_immutable_post_stores_no_extra_field_values() {
    let db = super::VaporStore::open_in_memory("immutable-post").unwrap();
    db.forum_post("project", None, "Thread", "author", "post", 1)
        .unwrap();
    let guard = db.inner.lock().unwrap();
    for (table, present) in [("posts", false), ("threads", true)] {
        let rows = guard
            .conn
            .query(
                "SELECT 1 FROM _vapor_forum_fields WHERE table_name=?1",
                &[super::SqlVal::from(table)],
            )
            .unwrap();
        assert_eq!(!rows.is_empty(), present);
    }
}

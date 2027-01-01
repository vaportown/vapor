// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Keep current pages independent of old work. History and
//! free-text questions can use an explicit cutoff and a different ordering.

use super::{Kind, PAGE, Query, SELECT, SqlRow, SqlVal, SqliteConn};

pub(super) fn rows(
    conn: &SqliteConn,
    project: &str,
    q: &Query,
    at: u64,
) -> Result<Vec<SqlRow>, String> {
    if !q.history
        && q.until.is_none()
        && q.words.is_ascii()
        && q.source.is_none()
        && q.session.is_none()
    {
        return current(conn, project, q, at);
    }
    // An ordered index can look cheaper to SQLite than finding a single
    // file and sorting its matches, especially on a fresh database without
    // statistics. Keep exact lookups proportional to their own records.
    let index = if q.topic.is_some() {
        " INDEXED BY field_topic"
    } else if q.file.is_some() {
        " INDEXED BY field_file"
    } else if q.source.is_some() {
        " INDEXED BY field_source"
    } else {
        ""
    };
    let mut sql = format!("{SELECT}{index} WHERE project=?1 AND at>=?2 AND at<=?3");
    let mut args = vec![project.into(), q.since.into(), at.into()];
    if !q.history {
        sql.push_str(" AND (ended IS NULL OR ended>?3) AND (expires IS NULL OR expires>?3)");
    }
    if let Some(kind) = q.kind {
        // Supply both parts of the ordering key, even when the requested
        // kind is absent and the answer can be empty.
        sql.push_str(" AND (kind='work')=? AND kind=?");
        args.push((kind == Kind::Work).into());
        args.push(kind.name().into());
    }
    for (column, value) in [
        ("file", q.file.as_deref()),
        ("topic", q.topic.as_deref()),
        ("session", q.session.as_deref()),
        ("source", q.source.as_deref()),
    ] {
        if let Some(value) = value {
            sql.push_str(&format!(" AND {column}=?"));
            args.push(value.into());
        }
    }
    if !q.words.is_ascii() {
        return unicode(conn, sql, args, q);
    }
    if !q.words.is_empty() {
        sql.push_str(" AND instr(lower(topic||char(10)||body||char(10)||coalesce(file,'')||char(10)||coalesce(source,'')),lower(?))>0");
        args.push(q.words.as_str().into());
    }
    if !q.history && q.words.is_empty() && q.kind.is_none() {
        sql.push_str(" ORDER BY (kind='work') DESC,kind,id DESC");
    } else {
        sql.push_str(" ORDER BY id DESC");
    }
    sql.push_str(" LIMIT ? OFFSET ?");
    args.push((PAGE as u64 + 1).into());
    args.push((u64::from(q.page) * PAGE as u64).into());

    conn.query(&sql, &args)
}

// Fill a page in the same priority order as a historical board. Seek past
// expired work before sorting, and stop at the page boundary in a busy topic.
// On later pages an empty group needs a count to carry its unused offset.
fn current(conn: &SqliteConn, project: &str, q: &Query, at: u64) -> Result<Vec<SqlRow>, String> {
    let mut offset = u64::from(q.page) * PAGE as u64;
    let mut result = Vec::new();
    let mut args = vec![project.into(), q.since.into(), at.into()];
    let mut filter = String::from("project=?1 AND at>=?2 AND at<=?3");
    for (column, value) in [("file", &q.file), ("topic", &q.topic)] {
        if let Some(value) = value {
            args.push(value.as_str().into());
            filter.push_str(&format!(" AND {column}=?{}", args.len()));
        }
    }
    let file = q.file.is_some();
    let topic = q.topic.is_some();
    // Match within each field. Valid input cannot cross a line break.
    // Keep the term in one parameter across all arms of the merge.
    let mut searches = Vec::new();
    if !q.words.is_empty() {
        args.push(q.words.to_ascii_lowercase().into());
        let n = args.len();
        filter.push_str(&format!(
            " AND (instr(lower(body),?{n}) OR instr(topic,?{n})
             OR instr(lower(file),?{n}) OR instr(lower(source),?{n}))"
        ));
    }
    for kind in [Kind::Work, Kind::Decision, Kind::Note] {
        if q.kind.is_some_and(|k| k != kind) {
            continue;
        }
        let (index, extra) = match kind {
            Kind::Work => (
                if file {
                    "field_available_conflict"
                } else {
                    "field_active"
                },
                "kind='work' AND ended IS NULL AND expires>?3",
            ),
            Kind::Decision if topic => ("field_decision", "kind='decision' AND ended IS NULL"),
            Kind::Decision if file => ("field_current_file", "kind='decision' AND ended IS NULL"),
            Kind::Decision => (
                "field_board_order",
                "(kind='work')=0 AND kind='decision' AND ended IS NULL",
            ),
            Kind::Note if file => ("field_notes_file", "kind='note'"),
            Kind::Note if topic => ("field_topic", "kind='note'"),
            Kind::Note => ("field_board_order", "(kind='work')=0 AND kind='note'"),
        };
        let clause = format!("INDEXED BY {index} WHERE {filter} AND {extra}");
        if !q.words.is_empty() {
            searches.push(format!("{SELECT} {clause}"));
            continue;
        }
        args.push(((PAGE + 1 - result.len()) as u64).into());
        args.push(offset.into());
        let rows = conn.query_cached(
            &format!("{SELECT} {clause} ORDER BY id DESC LIMIT ? OFFSET ?"),
            &args,
        )?;
        args.truncate(args.len() - 2);
        if rows.is_empty() && offset > 0 && q.kind.is_none() && kind != Kind::Note {
            let count = conn.query_cached(
                &format!("SELECT count(*) FROM field_entries {clause}"),
                &args,
            )?;
            offset = offset.saturating_sub(count[0].get_u64(0));
        } else {
            offset = 0;
        }
        result.extend(rows);
        if result.len() > PAGE {
            break;
        }
    }
    if searches.is_empty() {
        Ok(result)
    } else {
        // Each index supplies a sorted stream. Keep newest-first ordering
        // across kinds for literal matches, including across page boundaries.
        let sql = searches.join(" UNION ALL ") + " ORDER BY id DESC LIMIT ? OFFSET ?";
        args.push(((PAGE + 1) as u64).into());
        args.push(offset.into());
        conn.query_cached(&sql, &args)
    }
}

// SQLite lower() folds only ASCII. For a non-ASCII literal, compare in Rust
// in bounded chunks on the same snapshot. Never load the whole history.
fn unicode(
    conn: &SqliteConn,
    mut sql: String,
    mut args: Vec<SqlVal>,
    q: &Query,
) -> Result<Vec<SqlRow>, String> {
    const CHUNK: usize = 128;
    sql.push_str(" AND id<=? ORDER BY id DESC LIMIT 128");
    let literal = q.words.to_lowercase();
    let mut offset = u64::from(q.page) * PAGE as u64;
    let mut last = i64::MAX as u64;
    let mut result = Vec::new();
    loop {
        args.push(last.into());
        let rows = conn.query_cached(&sql, &args)?;
        args.pop();
        let done = rows.len() < CHUNK;
        for row in rows {
            last = row.get_u64(0).saturating_sub(1);
            if [4, 5, 6, 7]
                .iter()
                .any(|&i| row.text(i).to_lowercase().contains(&literal))
            {
                if offset > 0 {
                    offset -= 1;
                } else {
                    result.push(row);
                    if result.len() > PAGE {
                        return Ok(result);
                    }
                }
            }
        }
        if done || last == 0 {
            return Ok(result);
        }
    }
}

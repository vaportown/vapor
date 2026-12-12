// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read active Forum context independently of the display snapshot's recent history.
use crate::{ForumPrimeContext, SqlVal, SqliteConn, forum_claims::ACTIVE_AT};
use std::fmt::Write;

pub(super) fn build(
    conn: &SqliteConn,
    project: &str,
    max_tokens: usize,
    now: u64,
) -> Result<ForumPrimeContext, String> {
    let _snapshot = conn.read_snapshot()?;
    let budget = max_tokens.clamp(32, 8192);
    let bytes = budget * 4;
    let all = project.trim().is_empty() || project == "*";
    let scope = if all { "" } else { " AND project=?" };
    let values = [SqlVal::from(now), SqlVal::from(project)];
    let params = |table: &str| match (table, all) {
        ("_vapor_forum_tasks", false) => &values[..],
        ("_vapor_forum_tasks", true) => &values[..1],
        (_, false) => &values[1..],
        (_, true) => &[],
    };
    let mut brief = format!("# Vapor Forum Prime — `{project}`");
    let count = |table: &str, condition: &str| -> Result<usize, String> {
        Ok(conn.query(
            &format!("SELECT COUNT(*) FROM {table} WHERE {condition}{scope}"),
            params(table),
        )?[0]
            .get_u64(0) as usize)
    };
    let kept = count("plugin_forum__decisions", "status='kept'")?;
    let open = count(
        "plugin_forum__questions",
        "answer IS NULL AND audience='owner'",
    )?;
    let active = count("_vapor_forum_tasks", ACTIVE_AT)?;
    let sections = [
        (
            "Kept Decisions",
            "plugin_forum__decisions",
            "status='kept'",
            "substr(title,1,1024) || ': ' || substr(summary,1,8192)",
            100,
        ),
        (
            "Open Questions",
            "plugin_forum__questions",
            "answer IS NULL",
            "'[' || audience || '] (' || substr(author,1,256) || ') ' || substr(question,1,8192)",
            100,
        ),
        (
            "Active Fenced Claims",
            "_vapor_forum_tasks",
            ACTIVE_AT,
            "id || ' (' || coalesce(assignee,'unassigned') || ', fence=' || fence ||
               coalesce(', due=' || strftime('%Y-%m-%d %H:%M:%S UTC',json_extract(envelope_json,'$.expires_at_secs'),'unixepoch'),'') ||
               '): ' || substr(title,1,1024) || ' paths=' || substr(advisory_paths_json,1,2048)",
            100,
        ),
        (
            "Recent Answers",
            "plugin_forum__questions",
            "answer IS NOT NULL",
            "substr(question,1,1024) || ': ' || substr(answer,1,8192)",
            5,
        ),
        (
            "Recent Threads",
            "plugin_forum__threads",
            "1",
            "id || ' [' || status || '] ' || substr(title,1,1024)",
            5,
        ),
    ];
    for (label, table, condition, line, limit) in sections {
        if brief.len() >= bytes {
            break;
        }
        let sql = format!(
            "SELECT {line} FROM {table} WHERE {condition}{scope}
            ORDER BY updated_at_secs DESC,id LIMIT {limit}"
        );
        let rows = conn.query(&sql, params(table))?;
        if !rows.is_empty() {
            write!(brief, "\n\n## {label}").unwrap();
        }
        for row in rows {
            writeln!(brief, "\n- {}", row.get_string(0)).unwrap();
            if brief.len() >= bytes {
                break;
            }
        }
    }
    if brief.len() > bytes {
        let mut end = bytes - 4;
        while !brief.is_char_boundary(end) {
            end -= 1
        }
        brief.truncate(end);
        brief.push_str("...\n");
    }
    Ok(ForumPrimeContext {
        project: project.into(),
        max_tokens: budget,
        estimated_tokens: brief.len().div_ceil(4),
        markdown: brief,
        kept_decisions: kept,
        open_owner_questions: open,
        active_tasks: active,
    })
}

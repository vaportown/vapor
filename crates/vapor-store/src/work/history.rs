// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local history. The caller checks who can select each owner and project.

use super::{Record, Subject, VaporStore, record};
use vapor_proto::work::Flow;

impl VaporStore {
    /// Exact matches only. An assignment to review a single head must never
    /// let a reviewer search the other owner's private keys or dependencies.
    pub fn work_find(
        &self,
        project: &str,
        owner: Option<&Subject>,
        key: &str,
        before: Option<u64>,
        reviewer: Option<&str>,
    ) -> Result<Vec<Record>, String> {
        self.lock()
            .conn
            .query_cached(
                "SELECT state FROM work_records w WHERE json_extract(state,'$.project')=?1
             AND (?2 IS NULL OR owner=?2) AND id<?3
             AND (?5 IS NULL OR json_extract(state,'$.target.reviewer') IS NOT ?5)
             AND (start_key=?4 OR json_extract(state,'$.target.url')=?4
                 OR json_extract(state,'$.target.head')=?4 OR json_extract(state,'$.merge_commit')=?4
                 OR EXISTS (SELECT 1 FROM json_each(w.state,'$.dependencies') d
                 WHERE json_extract(d.value,'$.topic')=?4)
             OR EXISTS (SELECT 1 FROM json_each(w.state,'$.checks') c
                 WHERE json_extract(c.value,'$.id')=?4))
             ORDER BY id DESC LIMIT 32",
                &[
                    project.into(),
                    owner.map(Subject::key).into(),
                    before.unwrap_or(i64::MAX as u64).into(),
                    key.into(),
                    reviewer.map(str::to_owned).into(),
                ],
            )?
            .iter()
            .map(record)
            .collect()
    }

    /// Open work has no age cutoff. Count completed requests by their terminal
    /// edit, including rework in elapsed time. No inference about acceptance.
    pub fn work_flow(
        &self,
        project: &str,
        owner: Option<&Subject>,
        now: u64,
        days: u16,
    ) -> Result<Flow, String> {
        if !(1..=365).contains(&days) {
            return Err("Choose between 1 and 365 days.".into());
        }
        let start = now.saturating_sub(u64::from(days) * 86400);
        let rows=self.lock().conn.query_cached(
          "WITH scoped AS (
           SELECT id,open,json_extract(state,'$.created') AS started,json_extract(state,'$.updated') AS ended,
             json_extract(state,'$.cancelled') AS cancelled,
             json_extract(state,'$.target') IS NOT NULL AND json_extract(state,'$.target.review') IS NULL AS waiting,
             json_extract(state,'$.pending') IS NOT NULL AS pending
             FROM work_records WHERE json_extract(state,'$.project')=?1 AND (?2 IS NULL OR owner=?2)
          )
          SELECT count(*) FILTER(WHERE open),
             coalesce(max(max(?4-started,0)) FILTER(WHERE open),0),
             count(*) FILTER(WHERE open AND waiting), count(*) FILTER(WHERE open AND pending),
             count(*) FILTER(WHERE NOT open AND NOT cancelled AND ended BETWEEN ?3 AND ?4),
             count(*) FILTER(WHERE cancelled AND ended BETWEEN ?3 AND ?4),
             coalesce(cast(avg(max(ended-started,0)) FILTER(WHERE NOT open AND NOT cancelled AND ended BETWEEN ?3 AND ?4) AS INTEGER),0),
             (SELECT count(*) FROM work_events e JOIN scoped s ON e.work=s.id
              WHERE e.at BETWEEN ?3 AND ?4 AND json_extract(e.edit,'$.review.pass')=0)
          FROM scoped",
          &[project.into(),owner.map(Subject::key).into(),start.into(),now.into()])?;
        let r = rows.first().ok_or("Vapor could not count requests.")?;
        let finished = r.get_u64(4);
        Ok(Flow {
            days,
            open: r.get_u64(0),
            oldest_seconds: r.get_u64(1),
            waiting_review: r.get_u64(2),
            pending: r.get_u64(3),
            finished,
            cancelled: r.get_u64(5),
            mean_finish_seconds: (finished > 0).then(|| r.get_u64(6)),
            changes_requested: r.get_u64(7),
        })
    }
}

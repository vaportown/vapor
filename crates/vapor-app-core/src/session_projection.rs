// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Compact session lists for clients that retain their own wire records.
//! The ordered identities are authoritative, including removals and evictions.
//! A missing payload reuses one exact identity at one specific revision.

use crate::{AppCoreStore, CoreInner, SessionBucket};
use std::collections::HashMap;
use vapor_proto::{TaskRecord, ViewportClass};

#[cfg(test)]
mod tests;

// Match the bounded live list. Larger historical lists use the full presenter.
const MAX_ROWS: usize = 100;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_QUERY: usize = 4096;

#[derive(Clone, Debug, Eq, Hash, PartialEq, uniffi::Record)]
pub struct SurfaceSessionKey {
    pub host_id: Option<String>,
    pub id: String,
}

impl From<&TaskRecord> for SurfaceSessionKey {
    fn from(task: &TaskRecord) -> Self {
        Self {
            host_id: task.host_id.as_ref().map(|host| host.0.clone()),
            id: task.id.clone(),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct SurfaceSessionInput {
    pub key: SurfaceSessionKey,
    pub record_json: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, uniffi::Record)]
pub struct SurfaceSessionPlacement {
    pub key: SurfaceSessionKey,
    pub bucket: SessionBucket,
    pub project_label: String,
    /// Zero-based position in the previous visible list, across all buckets.
    pub previous_position: Option<u32>,
    /// A new row, a replaced record, or a change in its bucket or label.
    pub changed: bool,
}

#[derive(Debug, uniffi::Record)]
pub struct SurfaceSessionList {
    pub revision: u64,
    pub rows: Vec<SurfaceSessionPlacement>,
    /// Zero-based positions in the previous list that left the visible results.
    /// A filtered-out session can return on the next query.
    pub removed_positions: Vec<u32>,
}

struct Source {
    index: usize,
    bytes: usize,
    visible: Option<usize>,
}

#[derive(Default)]
struct Cache {
    sources: HashMap<SurfaceSessionKey, Source>,
    visible: Vec<SurfaceSessionPlacement>,
}

#[derive(Default)]
pub(crate) struct Projection {
    revision: u64,
    cache: Option<Cache>,
}

impl Projection {
    pub(crate) fn invalidate(&mut self) {
        self.cache = None;
    }
}

impl Cache {
    // Validate the entire request before moving a retained row or publishing
    // any changes. A rejected update leaves the old revision usable.
    fn replace(
        &mut self,
        live: &mut Option<Vec<TaskRecord>>,
        rows: Vec<SurfaceSessionInput>,
    ) -> Result<Vec<bool>, String> {
        let mut sources = HashMap::with_capacity(rows.len());
        let mut records = Vec::with_capacity(rows.len());
        let mut replaced = Vec::with_capacity(rows.len());
        let mut remaining = MAX_BYTES;
        let current = live.as_deref().unwrap_or_default();
        for (index, row) in rows.into_iter().enumerate() {
            let old = self.sources.get(&row.key);
            let bytes = match &row.record_json {
                Some(json) => json.len(),
                None => old.ok_or("unknown retained session")?.bytes,
            };
            remaining = remaining
                .checked_sub(bytes)
                .ok_or("live session list is too large")?;
            let task = if let Some(json) = row.record_json {
                let task: TaskRecord =
                    serde_json::from_str(&json).map_err(|_| "invalid session record")?;
                if SurfaceSessionKey::from(&task) != row.key {
                    return Err("session record has a different identity".into());
                }
                if old.is_some_and(|source| {
                    current[source.index].updated_at_secs > task.updated_at_secs
                }) {
                    return Err("session record predates the current revision".into());
                }
                Some(task)
            } else {
                None
            };
            let source = Source {
                index,
                bytes,
                visible: old.and_then(|s| s.visible),
            };
            if sources.insert(row.key, source).is_some() {
                return Err("repeated session identity".into());
            }
            replaced.push(task.is_some());
            records.push(task);
        }

        if records.iter().any(Option::is_none) {
            let mut old: Vec<_> = live
                .take()
                .unwrap_or_default()
                .into_iter()
                .map(Some)
                .collect();
            for (key, source) in &sources {
                if !replaced[source.index] {
                    records[source.index] = old[self.sources[key].index].take();
                }
            }
        }
        *live = Some(
            records
                .into_iter()
                .map(|record| record.expect("unique validated source"))
                .collect(),
        );
        self.sources = sources;
        Ok(replaced)
    }

    fn present(
        &mut self,
        revision: u64,
        plan: crate::presenter::SessionArrangement<'_>,
        replaced: Option<&[bool]>,
    ) -> SurfaceSessionList {
        let mut hidden = vec![true; self.visible.len()];
        let mut visible = Vec::with_capacity(self.sources.len());
        for (bucket, members) in plan.sections {
            for task in members {
                let key = SurfaceSessionKey::from(task);
                let source = self.sources.get_mut(&key).expect("validated source");
                let position = source.visible.replace(visible.len());
                let project_label = plan.labels[task.project.as_str()].clone();
                if let Some(pos) = position {
                    hidden[pos] = false;
                }
                let changed = replaced.is_some_and(|edits| edits[source.index])
                    || position.is_none_or(|pos| {
                        let before = &self.visible[pos];
                        before.bucket != bucket || before.project_label != project_label
                    });
                visible.push(SurfaceSessionPlacement {
                    key,
                    bucket,
                    project_label,
                    previous_position: position.map(|pos| pos as u32),
                    changed,
                });
            }
        }
        let mut removed_positions = Vec::new();
        for (index, (old, hidden)) in self.visible.drain(..).zip(hidden).enumerate() {
            if hidden {
                if let Some(source) = self.sources.get_mut(&old.key) {
                    source.visible = None;
                }
                removed_positions.push(index as u32);
            }
        }
        self.visible = visible;
        SurfaceSessionList {
            revision,
            rows: self.visible.clone(),
            removed_positions,
        }
    }
}

impl AppCoreStore {
    // spec[impl ui.app.shared-contracts]
    pub(crate) fn project_sessions(
        &self,
        base: Option<u64>,
        rows: Option<Vec<SurfaceSessionInput>>,
        query: String,
        width: f32,
    ) -> Result<SurfaceSessionList, String> {
        if rows.as_ref().is_some_and(|list| list.len() > MAX_ROWS)
            || query.len() > MAX_QUERY
            || !width.is_finite()
            || width <= 0.0
        {
            return Err("invalid live session list size, search, or width".into());
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let CoreInner {
            projection,
            live_tasks,
            browser,
            ..
        } = &mut *guard;
        let revision = projection
            .revision
            .checked_add(1)
            .ok_or("session list revision exhausted")?;
        let mut snapshot = Cache::default();
        let cache = match base {
            None if rows.is_some() => &mut snapshot,
            Some(id) if id == projection.revision => projection
                .cache
                .as_mut()
                .ok_or("session list needs a snapshot")?,
            _ => return Err("session list revision changed".into()),
        };
        let replaced = rows
            .map(|rows| cache.replace(live_tasks, rows))
            .transpose()?;
        browser.set_query(query);
        let tasks = live_tasks
            .as_deref()
            .expect("snapshot established a live list");
        let plan = browser.arrange(tasks, ViewportClass::from_width_pt(width), |_| None);
        let result = cache.present(revision, plan, replaced.as_deref());
        if base.is_none() {
            projection.cache = Some(snapshot);
        }
        projection.revision = revision;
        Ok(result)
    }
}

// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.list] Use the same list snapshot as the regular client. Keep
//! the original report and the current acceptance together. The compact
//! output includes no titles, briefs, URLs, worker instructions, or evidence.
use super::*;
use serde::Serialize;
use vapor_proto::home::MissionState;
use vapor_proto::missions::{
    Disposition, Priority,
    repairs::{Alert, Stage},
};

#[derive(Serialize)]
struct Pending<'a> {
    priority: Priority,
    key: &'a str,
    report: &'a str,
    owner: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unconfirmed_owner: Option<&'a str>,
    state: Option<MissionState>,
    route: Option<&'a str>,
    stage: Option<Stage>,
    since: Option<Secs>,
    stage_at: Option<Secs>,
    review_at: Option<Secs>,
    alert: Option<Alert>,
    stalled: bool,
}

#[derive(Default, Serialize)]
struct Count {
    pending: usize,
    unassigned: usize,
    owned: usize,
    unconfirmed: usize,
    needs_review: usize,
}

#[derive(Default, Serialize)]
struct Counts {
    p0: Count,
    p1: Count,
}

impl Counts {
    fn of(items: &[Pending<'_>]) -> Self {
        let mut counts = Self::default();
        for item in items {
            let row = match item.priority {
                Priority::P0 => &mut counts.p0,
                Priority::P1 => &mut counts.p1,
                _ => continue,
            };
            row.pending += 1;
            if item.unconfirmed_owner.is_some() {
                row.unconfirmed += 1;
            } else if item.owner.is_some() {
                row.owned += 1;
            } else {
                row.unassigned += 1;
            }
            row.needs_review += usize::from(item.stalled || item.alert.is_some());
        }
        counts
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for (name, c) in [("P0", &self.p0), ("P1", &self.p1)] {
            if c.pending == 0 {
                continue;
            }
            let mut line = format!(
                "{name} · {} pending · {} unassigned · {} owned",
                c.pending, c.unassigned, c.owned
            );
            if c.unconfirmed > 0 {
                line.push_str(&format!(" · {} unconfirmed", c.unconfirmed));
            }
            if c.needs_review > 0 {
                let verb = if c.needs_review == 1 { "needs" } else { "need" };
                line.push_str(&format!(" · {} {verb} review", c.needs_review));
            }
            lines.push(line);
        }
        lines
    }
}

#[derive(Serialize)]
struct Queue<'a> {
    counts: Counts,
    pending: Vec<Pending<'a>>,
    incomplete: Vec<&'a str>,
}

fn queue(missions: &[Shown]) -> Queue<'_> {
    let mut pending = Vec::new();
    let mut incomplete = Vec::new();
    let visible: BTreeMap<_, _> = missions
        .iter()
        .map(|m| (m.mission.id.as_str(), m))
        .collect();
    for m in missions {
        let id = m.mission.id.as_str();
        if m.expected_findings.is_some()
            || m.summary.incomplete
            || m.follow_up
                .progress
                .values()
                .any(|p| p.alert == Some(Alert::MissingReceipt))
        {
            incomplete.push(id);
        }
        for (key, item) in &m.findings {
            if item.priority > Priority::P1
                || !matches!(item.state, Disposition::Reported | Disposition::Open)
            {
                continue;
            }
            let report = item.from.as_deref().unwrap_or(id);
            let original = item.from.as_deref().and_then(|from| visible.get(from));
            // A report already shows the current owner's disposition.
            // Never deduplicate on just the spelling of a key.
            if original.is_some_and(|r| {
                r.findings.get(key).is_some_and(|f| {
                    f.to.as_deref() == Some(id)
                        && f.priority == item.priority
                        && f.title == item.title
                        && f.state == Disposition::Open
                        && r.links.contains_key(id)
                })
            }) {
                continue;
            }
            let owner = item
                .to
                .as_deref()
                .or_else(|| (item.state == Disposition::Open).then_some(id));
            let state = match item.to.as_deref() {
                Some(to) => m.links.get(to).copied(),
                None => Some(m.state),
            };
            let progress = m.follow_up.progress.get(key);
            let route = if owner.is_none() {
                vapor_core::missions::repairs::route_for(&m.follow_up, key)
                    .map(|rule| rule.to.as_str())
            } else {
                None
            };
            let alert = if original.is_some()
                || (item.to.is_some() && state.is_none())
                || (item.from.is_some() && !m.links.contains_key(report))
            {
                Some(Alert::MissingReceipt)
            } else {
                progress.and_then(|p| p.alert)
            };
            let (owner, unconfirmed_owner) = if alert == Some(Alert::MissingReceipt) {
                if incomplete.last().copied() != Some(id) {
                    incomplete.push(id);
                }
                (None, owner)
            } else {
                (owner, None)
            };
            pending.push(Pending {
                priority: item.priority,
                key,
                report,
                owner,
                unconfirmed_owner,
                state,
                route,
                stage: progress.and_then(|p| p.stage),
                since: progress.and_then(|p| p.since),
                stage_at: progress.and_then(|p| p.stage_at),
                review_at: progress.and_then(|p| p.review_at),
                alert,
                stalled: progress.is_some_and(|p| p.stalled),
            });
        }
    }
    pending.sort_by_key(|r| {
        (
            r.priority,
            r.owner.is_some(),
            r.alert.is_none() && !r.stalled,
            r.review_at.unwrap_or(Secs::MAX),
            r.report,
            r.key,
            r.owner,
        )
    });
    incomplete.sort_unstable();
    Queue {
        counts: Counts::of(&pending),
        pending,
        incomplete,
    }
}

fn render(
    missions: &[Shown],
    json: bool,
    summary: bool,
    now: Secs,
    offset: i32,
) -> Result<String, String> {
    let rows = queue(missions);
    if json {
        if summary {
            return serde_json::to_string_pretty(&serde_json::json!({
                "counts":rows.counts, "incomplete":rows.incomplete,
            }))
            .map_err(|e| e.to_string());
        }
        return serde_json::to_string_pretty(&rows).map_err(|e| e.to_string());
    }
    let mut lines = rows.counts.lines();
    for id in rows.incomplete {
        lines.push(format!(
            "Check incomplete records · vapor mission show {id}"
        ));
    }
    if !summary {
        for r in rows.pending {
            let mut parts = vec![format!("{:?} {} · report {}", r.priority, r.key, r.report)];
            parts.push(match (r.owner, r.unconfirmed_owner) {
                (_, Some(owner)) => format!("Check link to {owner}"),
                (Some(owner), _) => format!("Owner {owner}"),
                (None, _) => "Unassigned".into(),
            });
            if let Some(to) = r.route {
                parts.push(format!("Route to {to}"));
            }
            if let Some(state) = r.state {
                parts.push(findings::link_state(Some(&state)).to_owned());
            }
            if let Some(stage) = r.stage {
                parts.push(stage.name().to_owned());
            }
            if let Some(alert) = r.alert {
                parts.push(alert.reason().into());
            } else if r.stalled {
                parts.push("Check progress".into());
            }
            if let Some(at) = r.review_at {
                parts.push(format!("review {}", when(at, now, offset)));
            }
            lines.push(parts.join(" · "));
        }
    }
    if lines.is_empty() {
        return Ok("No open or unassigned P0 or P1 findings.".into());
    }
    Ok(lines.join("\n"))
}

pub(super) async fn show(all: bool, json: bool, summary: bool) -> Result<i32, String> {
    let Reply::Missions { missions } = send(
        &Request::List {
            all,
            summary: false,
        },
        false,
    )
    .await?
    else {
        return Err("Vapor did not return the mission records. Check vapor mission list.".into());
    };
    let now = now();
    let offset = vapor_os::terminal::utc_offset(now).unwrap_or(0);
    let text = render(&missions, json, summary, now, offset)?;
    println!("{}", crate::shared::terminal_safe(&text));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shown(id: &str) -> Shown {
        serde_json::from_value(json!({
            "id":id,"title":"private title","brief":"private work","folder":"/private/work",
            "status":"active","state":"resting","check_at":40,"created":1,"updated":2,"max_workers":1,
            "revision":2,"brief_revision":1,"workers":[],
            "findings":{"retry":{"priority":"P1","title":"private title","state":"open","detail":"private steps"}},
            "follow_up":{"progress":{"retry":{"stage":"review","pr":"https://example.org/project/docs/pull/9","review_at":45}}}
        })).unwrap()
    }

    #[test]
    fn count_each_receipt_once_even_when_the_owner_precedes_the_report() {
        let mut source = shown("m-a");
        let mut owner = shown("m-b");
        let other = shown("m-c");
        source.findings.get_mut("retry").unwrap().to = Some("m-b".into());
        source.links.insert("m-b".into(), MissionState::Resting);
        owner.findings.get_mut("retry").unwrap().from = Some("m-a".into());
        owner.links.insert("m-a".into(), MissionState::Resting);
        let mut urgent = shown("m-d");
        let item = urgent.findings.get_mut("retry").unwrap();
        item.priority = Priority::P0;
        item.state = Disposition::Reported;
        urgent.follow_up.progress.clear();
        let rows = [owner, source, other, urgent];
        let q = queue(&rows);
        assert_eq!(q.pending.len(), 3);
        assert_eq!(q.pending[0].report, "m-d");
        assert_eq!(q.pending[0].owner, None);
        assert_eq!(q.pending[1].owner, Some("m-b"));
        assert_eq!(q.pending[1].stage, Some(Stage::Review));
        assert_eq!(q.pending[2].owner, Some("m-c"));
        let only_owner = queue(&rows[..1]);
        assert_eq!(only_owner.pending.len(), 1);
        assert_eq!(only_owner.pending[0].report, "m-a");
        assert_eq!(only_owner.pending[0].alert, None);
        let summary = render(&rows, false, true, 10, 0).unwrap();
        assert_eq!(
            summary,
            "P0 · 1 pending · 1 unassigned · 0 owned\nP1 · 2 pending · 0 unassigned · 2 owned"
        );
        let compact = render(&rows, true, true, 10, 0).unwrap();
        let counts: serde_json::Value = serde_json::from_str(&compact).unwrap();
        assert!(counts.get("pending").is_none());
        assert_eq!(counts["counts"]["p0"]["unassigned"], 1);
        assert_eq!(counts["counts"]["p1"]["owned"], 2);
        assert!(!compact.contains("m-a") && !compact.contains("retry"));
        let text = render(&rows, false, false, 10, 0).unwrap();
        assert!(text.contains("Unassigned") && text.contains("Owner m-b"));
        let data = render(&rows, true, false, 10, 0).unwrap();
        for private in ["private", "example.org", "detail"] {
            assert!(!text.contains(private) && !data.contains(private));
        }
    }

    #[test]
    fn incomplete_records_and_unconfirmed_receipts_cannot_read_as_resolved() {
        let mut report = shown("m-a");
        report.findings.get_mut("retry").unwrap().to = Some("m-missing".into());
        report.summary.incomplete = true;
        let pending = render(std::slice::from_ref(&report), false, false, 20, 0).unwrap();
        assert!(pending.contains("Check link") && pending.contains("incomplete"));
        let unresolved = queue(std::slice::from_ref(&report));
        assert_eq!(unresolved.pending[0].owner, None);
        assert_eq!(unresolved.pending[0].unconfirmed_owner, Some("m-missing"));
        // A second, intact receipt from the same mission supplies a
        // mission-wide link. It cannot vouch for this particular key.
        report
            .links
            .insert("m-missing".into(), MissionState::Working);
        report.follow_up.progress.get_mut("retry").unwrap().alert = Some(Alert::MissingReceipt);
        report.summary.incomplete = false;
        let partial = queue(std::slice::from_ref(&report));
        assert_eq!(partial.pending[0].owner, None);
        assert_eq!(partial.incomplete, ["m-a"]);
        assert_eq!(partial.counts.p1.unconfirmed, 1);
        assert_eq!(partial.counts.p1.owned + partial.counts.p1.unassigned, 0);
        assert_eq!(partial.counts.p1.needs_review, 1);
        report.findings.get_mut("retry").unwrap().state = Disposition::Verified;
        let closed = render(std::slice::from_ref(&report), false, false, 20, 0).unwrap();
        assert!(closed.contains("incomplete") && !closed.contains("No open"));
        report.follow_up.progress.clear();
        assert!(
            render(&[report], false, false, 20, 0)
                .unwrap()
                .contains("No open")
        );
    }
}

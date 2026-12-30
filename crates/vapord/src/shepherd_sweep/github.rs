// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Read-only GitHub inventory for the health check. Never register a watch.

use std::collections::BTreeSet;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use vapor_core::forge::valid_forge_repo;
use vapor_core::landing::{HOLD_LABEL, valid_sha};
use vapor_core::shepherd_sweep::AuthoredPr;
use vapor_os::command_output::capture;
use vapor_os::time::parse_rfc3339_to_unix_secs;
use vapor_proto::ForgeKind;

use crate::forge_client::find_cli;

// The viewer connection avoids search's result limit. Request neither
// review text nor branch names. Keep the query fixed across cursor pages.
const QUERY: &str = "query=query($after:String) {
  viewer { id pullRequests(first:100,after:$after,states:[OPEN],
    orderBy:{field:CREATED_AT,direction:ASC}) {
    totalCount pageInfo { hasNextPage endCursor }
    nodes { state number headRefOid isDraft updatedAt autoMergeRequest { enabledAt }
      repository { nameWithOwner isArchived }
      labels(first:100) { totalCount nodes { name } pageInfo { hasNextPage } }
    }
  }}
}";
const MAX_PAGES: usize = 20;

pub(super) fn read() -> Option<Vec<AuthoredPr>> {
    let gh = find_cli("gh")?;
    let deadline = Instant::now() + Duration::from_secs(25);
    inventory(|after| {
        let mut cmd = Command::new(&gh);
        cmd.args(["api", "graphql", "--hostname", "github.com", "-f", QUERY])
            .env("GH_HOST", "github.com")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GH_REPO");
        if let Some(cursor) = after {
            cmd.arg("-f").arg(format!("after={cursor}"));
        }
        let output = capture(&mut cmd, 2 * 1024 * 1024, || Instant::now() >= deadline).ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice(&output.stdout).ok()
    })
}

// A changed account, duplicate PR, or interrupted page invalidates the
// whole reading. An empty first page with totalCount 0 is meaningful.
fn inventory(mut page: impl FnMut(Option<&str>) -> Option<Value>) -> Option<Vec<AuthoredPr>> {
    let mut account = None;
    let mut after = None;
    let mut cursors = BTreeSet::new();
    let mut keys = BTreeSet::new();
    let mut rows = Vec::new();
    for _ in 0..MAX_PAGES {
        let reply = page(after.as_deref())?;
        if let Some(errors) = reply.get("errors")
            && !errors.as_array()?.is_empty()
        {
            return None;
        }
        let viewer = &reply["data"]["viewer"];
        let prs = &viewer["pullRequests"];
        let id = viewer["id"].as_str()?;
        let total = prs["totalCount"].as_u64()?;
        let identity = (id.to_owned(), total);
        if id.is_empty()
            || total > (MAX_PAGES * 100) as u64
            || account
                .as_ref()
                .is_some_and(|previous| *previous != identity)
        {
            return None;
        }
        account = Some(identity);
        let nodes = prs["nodes"].as_array()?;
        if nodes.len() > 100 {
            return None;
        }
        for node in nodes {
            let item = parse(node)?;
            if !keys.insert((item.repo.clone(), item.pr)) {
                return None;
            }
            rows.push(item);
        }
        let info = &prs["pageInfo"];
        if !info["hasNextPage"].as_bool()? {
            return (rows.len() as u64 == total).then_some(rows);
        }
        let cursor = info["endCursor"].as_str()?;
        if nodes.is_empty()
            || rows.len() as u64 >= total
            || cursor.is_empty()
            || cursor.len() > 1024
            || cursor.chars().any(char::is_control)
            || !cursors.insert(cursor.to_owned())
        {
            return None;
        }
        after = Some(cursor.to_owned());
    }
    None
}

fn parse(node: &Value) -> Option<AuthoredPr> {
    let repo = node["repository"]["nameWithOwner"].as_str()?;
    let pr = node["number"].as_u64()?;
    let sha = node["headRefOid"].as_str()?;
    let updated = node["updatedAt"].as_str()?;
    let labels = &node["labels"];
    let names = labels["nodes"].as_array()?;
    if node["state"] != "OPEN"
        || pr == 0
        || repo.trim() != repo
        || !valid_forge_repo(ForgeKind::GitHub, repo)
        || !valid_sha(sha)
        || !updated.ends_with('Z')
        || labels["pageInfo"]["hasNextPage"].as_bool()?
        || labels["totalCount"].as_u64()? != names.len() as u64
    {
        return None;
    }
    let mut held = false;
    for label in names {
        held |= label["name"].as_str()?.eq_ignore_ascii_case(HOLD_LABEL);
    }
    let auto_merge = match node.get("autoMergeRequest")? {
        Value::Null => false,
        request => {
            parse_rfc3339_to_unix_secs(request["enabledAt"].as_str()?)?;
            true
        }
    };
    Some(AuthoredPr {
        repo: repo.to_ascii_lowercase(),
        pr,
        head_sha: sha.to_owned(),
        draft: node["isDraft"].as_bool()?,
        auto_merge,
        held,
        archived: node["repository"]["isArchived"].as_bool()?,
        updated_at_secs: parse_rfc3339_to_unix_secs(updated)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn page(pr: u64, has_next: bool) -> Value {
        json!({"data":{"viewer":{"id":"viewer","pullRequests":{
            "totalCount":2,
            "pageInfo":{"hasNextPage":has_next,"endCursor":format!("cursor-{pr}")},
            "nodes":[{
                "state":"OPEN","number":pr,"isDraft":true,"headRefOid":"b".repeat(40),
                "updatedAt":"2026-10-01T20:39:00Z",
                "autoMergeRequest":null,
                "repository":{"nameWithOwner":"Example/Project","isArchived":false},
                "labels":{"totalCount":1,"pageInfo":{"hasNextPage":false},"nodes":[{"name":"HoLd"}]}
            }]
        }}}})
    }

    // [shepherd.disk]
    #[test]
    fn authored_pr_page_interruption_never_becomes_a_partial_or_empty_answer() {
        let read = |second: Option<Value>| {
            inventory(|after| match after {
                None => Some(page(1, true)),
                Some("cursor-1") => second.clone(),
                _ => panic!("unexpected page"),
            })
        };
        let mut valid = page(2, false);
        valid["data"]["viewer"]["pullRequests"]["nodes"][0]["autoMergeRequest"] =
            json!({"enabledAt":"2026-10-01T20:39:00Z"});
        let rows = read(Some(valid.clone())).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].repo, "example/project");
        assert!(rows[1].held && rows[1].draft);
        assert!(rows[1].auto_merge && !rows[0].auto_merge);
        assert!(read(None).is_none());
        assert!(read(Some(page(1, false))).is_none());
        for (path, replacement) in [
            ("/data/viewer/id", json!("another")),
            ("/data/viewer/pullRequests/totalCount", json!(1)),
            (
                "/data/viewer/pullRequests/nodes/0/labels/pageInfo/hasNextPage",
                json!(true),
            ),
            ("/data/viewer/pullRequests/nodes/0/labels/nodes", json!([])),
            ("/data/viewer/pullRequests/nodes/0/repository", Value::Null),
            (
                "/data/viewer/pullRequests/nodes/0/repository/nameWithOwner",
                json!("invalid/name\n"),
            ),
            ("/data/viewer/pullRequests/nodes/0/headRefOid", json!("bad")),
            (
                "/data/viewer/pullRequests/nodes/0/updatedAt",
                json!("never"),
            ),
            (
                "/data/viewer/pullRequests/nodes/0/updatedAt",
                json!("2026-02-31T20:39:00Z"),
            ),
            ("/data/viewer/pullRequests/nodes/0/state", json!("CLOSED")),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(path).unwrap() = replacement;
            assert!(read(Some(invalid)).is_none(), "{path}");
        }
        let mut partial = valid;
        partial["errors"] = json!([{"message":"private details"}]);
        assert!(read(Some(partial)).is_none());
    }

    #[test]
    fn authored_pr_refuses_a_cursor_loop_and_accepts_a_verified_zero() {
        let mut p = page(1, true);
        let data = &mut p["data"]["viewer"]["pullRequests"];
        data["totalCount"] = json!(3);
        let mut count = 0;
        assert!(
            inventory(|_| {
                count += 1;
                p["data"]["viewer"]["pullRequests"]["nodes"][0]["number"] = json!(count);
                Some(p.clone())
            })
            .is_none()
        );
        assert_eq!(count, 2);
        let data = &mut p["data"]["viewer"]["pullRequests"];
        data["totalCount"] = json!(0);
        data["nodes"] = json!([]);
        data["pageInfo"] = json!({"hasNextPage":false,"endCursor":null});
        assert_eq!(inventory(|_| Some(p.clone())), Some(vec![]));
    }

    proptest! {
        #[test]
        fn authored_pr_rejects_invalid_heads_and_repository_names(
            raw in ".{0,64}", field in 0..3u32
        ) {
            let mut p = page(1, false);
            let data = &mut p["data"]["viewer"]["pullRequests"];
            data["totalCount"] = json!(1);
            let node = &mut data["nodes"][0];
            match field {
                0 => node["headRefOid"] = json!(raw),
                1 => node["repository"]["nameWithOwner"] = json!(raw),
                _ => node["updatedAt"] = json!(raw),
            }
            if let Some(rows) = inventory(|_| Some(p.clone())) {
                prop_assert_eq!(rows.len(), 1);
                prop_assert!(valid_forge_repo(ForgeKind::GitHub, &rows[0].repo));
                prop_assert!(valid_sha(&rows[0].head_sha));
                prop_assert!(!rows[0].repo.chars().any(char::is_control));
            }
        }
    }
}

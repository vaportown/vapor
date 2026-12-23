// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Where a conversation goes on after Claude Code made another one from it.
//!
//! Claude Code opens the conversation of another login only as a copy with an ID of its own,
//! and every message goes into the copy from then on. `/branch` and `--fork-session` do the
//! same. So a conversation can go on through several IDs, and the first ones stop growing.

use super::{
    FoundConversation, find_conversation_anywhere, last_in_transcript, open_profile_transcript,
};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use vapor_proto::is_conversation_id;

/// Where a conversation goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoesOn {
    /// The conversation that was asked about, then the copy that was made of it, and so on.
    pub ids: Vec<String>,
    /// The newest file of the last one.
    pub found: FoundConversation,
}

impl GoesOn {
    pub fn id(&self) -> &str {
        self.ids.last().map_or("", String::as_str)
    }
}

/// What a conversation says about itself before its first message.
#[derive(Debug, Default)]
struct Origin {
    /// The conversation that it was made from.
    from: Option<String>,
    /// The account that it belongs to.
    owner: Option<String>,
}

impl Origin {
    fn read(profile: &Path, path: &Path) -> Option<Self> {
        /// The first message can be a long one.
        const MOST: u64 = 4 * 1024 * 1024;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Row {
            uuid: Option<String>,
            account_uuid: Option<String>,
            forked_from: Option<Original>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Original {
            session_id: String,
        }
        let file = open_profile_transcript(profile, path).ok()?;
        let mut origin = Self::default();
        for line in BufReader::new(file.take(MOST)).split(b'\n') {
            let Ok(row) = serde_json::from_slice::<Row>(&line.ok()?) else {
                continue;
            };
            origin.owner = origin.owner.or(row.account_uuid);
            origin.from = row.forked_from.map(|from| from.session_id);
            // A copy begins with copied messages, and each of them names the original.
            if origin.from.is_some() || row.uuid.is_some() {
                break;
            }
        }
        Some(origin)
    }
}

/// When somebody last said something in the conversation at `path`.
fn last_message(found: &FoundConversation) -> Option<String> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "type")]
        kind: String,
        timestamp: Option<String>,
    }
    let file = open_profile_transcript(&found.profile, &found.path).ok()?;
    let last = last_in_transcript(file, |line| {
        let row = serde_json::from_slice::<Row>(line).ok()?;
        let said = matches!(row.kind.as_str(), "user" | "assistant");
        row.timestamp.filter(|_| said)
    });
    last.ok()?
}

/// Follows conversation `id` through the copies in `profiles` to the one with the newest
/// message, which is itself when nobody went on in a copy. `follow` gets the ID of a copy and
/// whether it was made for another account, and says whether it counts.
pub fn goes_on(
    profiles: &[PathBuf],
    id: &str,
    follow: impl Fn(&str, bool) -> bool,
) -> Option<GoesOn> {
    let mut origins = BTreeMap::new();
    for profile in profiles {
        let folders = std::fs::read_dir(profile.join("projects"));
        let files = folders.into_iter().flatten().flatten();
        let files = files.filter_map(|folder| std::fs::read_dir(folder.path()).ok());
        for file in files.flatten().flatten() {
            let name = file.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".jsonl")) else {
                continue;
            };
            if is_conversation_id(id)
                && !origins.contains_key(id)
                && let Some(origin) = Origin::read(profile, &file.path())
            {
                origins.insert(id.to_owned(), origin);
            }
        }
    }
    let owner = |id: &str| origins.get(id).and_then(|origin| origin.owner.as_deref());
    // Each one with the place of the one that it was made from. None comes twice, so a circle ends.
    let mut chain: Vec<(&str, usize)> = vec![(id, 0)];
    let mut at = 0;
    while let Some(&(from, _)) = chain.get(at) {
        for (copy, origin) in &origins {
            // Claude Code asks for a copy only when the original names another account.
            let owners = owner(from).zip(origin.owner.as_deref());
            if origin.from.as_deref() == Some(from)
                && chain.iter().all(|(known, _)| known != copy)
                && follow(copy, owners.is_some_and(|(from, copy)| from != copy))
            {
                chain.push((copy, at));
            }
        }
        at += 1;
    }
    // A copy in which nobody said anything yet has the last message of its original.
    let newest = chain.iter().enumerate().filter_map(|(at, (id, _))| {
        let found = find_conversation_anywhere(profiles, id)?;
        Some((last_message(&found), at, found))
    });
    let (_, mut at, found) = newest.max_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)))?;
    let mut ids = vec![chain[at].0.to_owned()];
    while at > 0 {
        at = chain[at].1;
        ids.push(chain[at].0.to_owned());
    }
    ids.reverse();
    Some(GoesOn { ids, found })
}

#[cfg(test)]
mod tests {
    use super::super::conversation_path;
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn id(n: u8) -> String {
        format!("0f8e6c1a-000{n}-4222-8333-444455556666")
    }

    /// Writes conversation `n` of `account` the way Claude Code 2.1.357 does. A copy begins with
    /// its own owner, then come the copied messages, and each of them names the original.
    fn write(profile: &Path, n: u8, account: &str, from: Option<u8>, said: &[&str]) -> PathBuf {
        let own = json!({"type": "session-owner", "accountUuid": account, "sessionId": id(n)});
        let row = |at: &str, from: Value| {
            json!({"type": "user", "uuid": at, "timestamp": at, "forkedFrom": from}).to_string()
        };
        let mut rows = vec![own.to_string(), "not json".into()];
        if let Some(from) = from {
            let from = json!({"sessionId": id(from), "messageUuid": "m"});
            rows.push(row("2026-12-23T08:00:00.000Z", from));
        }
        rows.extend(said.iter().map(|at| row(at, Value::Null)));
        rows.push(json!({"type": "mode", "sessionId": id(n)}).to_string());
        let path = conversation_path(profile, "/work", &id(n));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, rows.join("\n")).unwrap();
        path
    }

    #[test]
    fn a_conversation_goes_on_in_the_copy_with_the_newest_message() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        let old = write(&a, 1, "a", None, &["2026-12-23T08:00:00.000Z"]);
        write(&b, 2, "b", Some(1), &["2026-12-23T14:07:00.000Z"]);
        // Nobody said anything in this one, so it is no better than its original.
        write(&a, 3, "a", Some(1), &[]);
        write(&a, 4, "a", Some(2), &["2026-12-23T18:22:00.000Z"]);
        write(&b, 5, "b", None, &["2026-12-23T19:00:00.000Z"]);
        // Somebody opened the original again, and that touched its file.
        let later = SystemTime::now() + Duration::from_secs(60);
        let file = fs::File::options().write(true).open(old).unwrap();
        file.set_modified(later).unwrap();

        let profiles = [a.clone(), b.clone()];
        let ids = |n: u8| {
            let live = goes_on(&profiles, &id(n), |_, _| true)?;
            assert!(live.found.path.ends_with(format!("{}.jsonl", live.id())));
            Some(live.ids)
        };
        assert_eq!(ids(1), Some(vec![id(1), id(2), id(4)]));
        assert_eq!(ids(2), Some(vec![id(2), id(4)]));
        assert_eq!(ids(5), Some(vec![id(5)]), "not a copy");
        assert_eq!(ids(9), None);

        // The person went on in the first one after the copies.
        write(&a, 1, "a", None, &["2026-12-23T20:00:00.000Z"]);
        assert_eq!(ids(1), Some(vec![id(1)]));
        // A circle ends.
        write(&a, 6, "a", Some(7), &["2026-12-23T09:00:00.000Z"]);
        write(&a, 7, "a", Some(6), &["2026-12-23T10:00:00.000Z"]);
        assert_eq!(ids(6), Some(vec![id(6), id(7)]));
    }

    #[test]
    fn a_copy_that_does_not_count_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        write(&a, 1, "a", None, &["2026-12-23T08:00:00.000Z"]);
        write(&a, 2, "a", Some(1), &["2026-12-23T09:00:00.000Z"]);
        write(&a, 3, "b", Some(1), &["2026-12-23T08:30:00.000Z"]);
        let live = |follow: fn(&str, bool) -> bool| {
            let live = goes_on(std::slice::from_ref(&a), &id(1), follow);
            live.unwrap().id().to_owned()
        };
        assert_eq!(live(|_, _| true), id(2));
        assert_eq!(live(|_, other_login| other_login), id(3));
        assert_eq!(live(|_, _| false), id(1));
    }
}

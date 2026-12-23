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

/// The last message of the conversation in `file` below `profile`: when it was said, and its ID.
pub(super) fn last_message(profile: &Path, file: &Path) -> Option<(String, String)> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "type")]
        kind: String,
        timestamp: String,
        uuid: String,
    }
    let file = open_profile_transcript(profile, file).ok()?;
    let last = last_in_transcript(file, |line| {
        let row = serde_json::from_slice::<Row>(line).ok()?;
        let said = matches!(row.kind.as_str(), "user" | "assistant");
        said.then_some((row.timestamp, row.uuid))
    });
    last.ok()?
}

/// Whether the copy at `found` was made with message `uuid` of its original in it. A copy has
/// only what came after the last compaction, but always the last message at that time.
fn holds(found: &FoundConversation, uuid: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        uuid: Option<String>,
        forked_from: Option<Original>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Original {
        message_uuid: String,
    }
    let Ok(file) = open_profile_transcript(&found.profile, &found.path) else {
        return false;
    };
    for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
        let Ok(row) = serde_json::from_slice::<Row>(&line) else {
            continue;
        };
        match row.forked_from {
            Some(from) if from.message_uuid == uuid => return true,
            // The copied messages come first.
            None if row.uuid.is_some() => return false,
            _ => {}
        }
    }
    false
}

/// Each conversation in `profiles`, with what it says about itself.
fn origins(profiles: &[PathBuf]) -> BTreeMap<String, Origin> {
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
    origins
}

/// Follows conversation `id` through the copies in `profiles` to the one with the newest
/// message, which is itself when nobody went on in a copy. When somebody went on in the
/// original after a copy was made, the copy is another conversation.
pub fn goes_on(profiles: &[PathBuf], id: &str) -> Option<GoesOn> {
    let origins = origins(profiles);
    // Each one with the place of the one that it was made from. None comes twice, so a circle ends.
    let mut chain: Vec<(&str, usize)> = vec![(id, 0)];
    let mut at = 0;
    while let Some(&(from, _)) = chain.get(at) {
        let last = find_conversation_anywhere(profiles, from);
        let last = last.and_then(|found| last_message(&found.profile, &found.path));
        for (copy, origin) in &origins {
            let goes_on = || {
                let found = find_conversation_anywhere(profiles, copy);
                let last = last.as_ref().map(|(_, uuid)| uuid);
                found.is_some_and(|found| last.is_none_or(|uuid| holds(&found, uuid)))
            };
            if origin.from.as_deref() == Some(from)
                && chain.iter().all(|(known, _)| known != copy)
                && goes_on()
            {
                chain.push((copy, at));
            }
        }
        at += 1;
    }
    // A copy in which nobody said anything yet has the last message of its original.
    let newest = chain.iter().enumerate().filter_map(|(at, (id, _))| {
        let found = find_conversation_anywhere(profiles, id)?;
        Some((last_message(&found.profile, &found.path), at, found))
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

/// The account that the client signed `profile` in to.
fn account(profile: &Path) -> Option<String> {
    let settings = std::fs::read(crate::claude_auth::settings_file(profile)).ok()?;
    let settings: serde_json::Value = serde_json::from_slice(&settings).ok()?;
    Some(settings["oauthAccount"]["accountUuid"].as_str()?.into())
}

/// What a session went on in, when its record names conversation `id` and the login of
/// `profile`. Vapor 0.7.85 kept the ID from before Claude Code copied the conversation for that
/// login. The newest comes first. There is none when the conversation belongs to the login
/// itself, because then the session can have it open, or when nobody knows whose it is.
pub fn copied_for_login(profile: &Path, id: &str) -> Vec<String> {
    let profiles = [profile.to_owned()];
    let origins = origins(&profiles);
    let owner = origins.get(id).and_then(|origin| origin.owner.as_ref());
    let account = account(profile);
    if owner.is_none() || account.is_none() || owner == account.as_ref() {
        return Vec::new();
    }
    let copies = origins
        .iter()
        .filter(|(_, origin)| origin.from.as_deref() == Some(id) && origin.owner == account);
    let mut copies: Vec<_> = copies
        .filter_map(|(copy, _)| {
            let found = find_conversation_anywhere(&profiles, copy)?;
            Some((last_message(&found.profile, &found.path), copy.clone()))
        })
        .collect();
    copies.sort_by(|a, b| b.cmp(a));
    copies.into_iter().map(|(_, copy)| copy).collect()
}

#[cfg(test)]
mod tests {
    use super::super::conversation_path;
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn id(n: u8) -> String {
        format!("0f8e6c1a-000{n}-4222-8333-444455556666")
    }

    /// Writes conversation `n` of `account` the way Claude Code 2.1.357 does. A copy begins with
    /// its own owner, then come the copied messages, and each of them names the original.
    fn write(
        profile: &Path,
        (n, account): (u8, &str),
        from: Option<u8>,
        copied: &[&str],
        said: &[&str],
    ) -> PathBuf {
        let mut rows = vec![
            json!({"type": "session-owner", "accountUuid": account, "sessionId": id(n)}),
            json!("a row of another kind"),
        ];
        for (n, at) in copied.iter().chain(said).enumerate() {
            let from = from.filter(|_| n < copied.len()).map(id);
            let from = from.map(|id| json!({"sessionId": id, "messageUuid": at}));
            rows.push(json!({"type": "user", "uuid": at, "timestamp": at, "forkedFrom": from}));
        }
        rows.push(json!({"type": "mode", "sessionId": id(n)}));
        let path = conversation_path(profile, "/work", &id(n));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rows: Vec<_> = rows.iter().map(|row| row.to_string()).collect();
        fs::write(&path, rows.join("\n")).unwrap();
        path
    }

    const EIGHT: &str = "2026-12-23T08:00:00.000Z";
    const NOON: &str = "2026-12-23T12:00:00.000Z";
    const FOUR: &str = "2026-12-23T16:00:00.000Z";
    const SIX: &str = "2026-12-23T18:00:00.000Z";

    #[test]
    fn a_conversation_goes_on_in_the_copy_with_the_newest_message() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        let old = write(&a, (1, "a"), None, &[], &[EIGHT]);
        write(&b, (2, "b"), Some(1), &[EIGHT], &[NOON]);
        // Nobody said anything in this one, so it is no better than its original.
        write(&a, (3, "a"), Some(1), &[EIGHT], &[]);
        write(&a, (4, "a"), Some(2), &[EIGHT, NOON], &[SIX]);
        write(&b, (5, "b"), None, &[], &[SIX]);
        // Somebody opened the original again, and that touched its file.
        let later = SystemTime::now() + Duration::from_secs(60);
        let file = fs::File::options().write(true).open(old).unwrap();
        file.set_modified(later).unwrap();

        let profiles = [a.clone(), b.clone()];
        let ids = |n: u8| {
            let live = goes_on(&profiles, &id(n))?;
            assert!(live.found.path.ends_with(format!("{}.jsonl", live.id())));
            Some(live.ids)
        };
        assert_eq!(ids(1), Some(vec![id(1), id(2), id(4)]));
        assert_eq!(ids(2), Some(vec![id(2), id(4)]));
        assert_eq!(ids(5), Some(vec![id(5)]), "not a copy");
        assert_eq!(ids(9), None);

        // Somebody went on in the first one after the copies were made, so they are others.
        write(&a, (1, "a"), None, &[], &[EIGHT, FOUR]);
        assert_eq!(ids(1), Some(vec![id(1)]));
        // A circle ends.
        write(&a, (6, "a"), Some(7), &[NOON], &[FOUR]);
        write(&a, (7, "a"), Some(6), &[NOON, FOUR], &[SIX]);
        assert_eq!(ids(6), Some(vec![id(6), id(7)]));
    }

    /// Vapor 0.7.85 kept the ID from before the copy, together with the login that made it.
    #[test]
    fn a_login_goes_on_in_the_copies_that_it_made() {
        let root = tempfile::tempdir().unwrap();
        let b = root.path().join("b");
        write(&b, (1, "a"), None, &[], &[EIGHT]);
        write(&b, (2, "b"), Some(1), &[EIGHT], &[NOON]);
        // A session that came here from a third login brought that login's copy along.
        write(&b, (3, "c"), Some(1), &[EIGHT], &[SIX]);
        // The person made this branch.
        write(&b, (4, "b"), Some(2), &[EIGHT, NOON], &[SIX]);
        let copies = |n: u8| copied_for_login(&b, &id(n));
        assert!(copies(1).is_empty(), "nobody knows whose profile it is");
        let settings = r#"{"oauthAccount":{"accountUuid":"b"}}"#;
        fs::write(b.join(".claude.json"), settings).unwrap();
        assert_eq!(copies(1), [id(2)]);
        assert!(copies(2).is_empty(), "it is the login's own");
        assert!(copies(9).is_empty());
        // Two sessions began here from the same conversation.
        write(&b, (5, "b"), Some(1), &[EIGHT], &[FOUR]);
        assert_eq!(copies(1), [id(5), id(2)]);
    }
}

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
use crate::antigravity::parse_rfc3339_to_unix_secs;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use vapor_proto::is_conversation_id;

/// A place where a conversation goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The conversation that was asked about, then the copy that was made of it, and so on.
    pub ids: Vec<String>,
    /// Its last message: when it was said, and its ID.
    last: Option<(String, String)>,
}

impl Place {
    pub fn id(&self) -> &str {
        self.ids.last().map_or("", String::as_str)
    }
}

/// Asks which of `places` the person wants. `command` opens the one whose ID follows it.
pub fn which_one(places: &[Place], command: &str, now_secs: u64) -> String {
    let mut say = "This conversation went on in more than one place. Open the one you want. The \
                   time is that of its last message."
        .to_owned();
    for place in places {
        let at = place.last.as_ref();
        let at = at.and_then(|(at, _)| parse_rfc3339_to_unix_secs(at));
        let ago = now_secs.saturating_sub(at.unwrap_or(0));
        let ago = match ago {
            0..3_600 => format!("{}m ago", ago / 60),
            3_600..86_400 => format!("{}h ago", ago / 3_600),
            _ => format!("{}d ago", ago / 86_400),
        };
        say += &format!("\n  {ago:<8}  {command} {}", place.id());
    }
    say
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
/// A refusal at a limit is none.
pub(super) fn last_message(profile: &Path, file: &Path) -> Option<(String, String)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[serde(rename = "type")]
        kind: String,
        timestamp: String,
        uuid: String,
        #[serde(default)]
        is_api_error_message: bool,
    }
    let file = open_profile_transcript(profile, file).ok()?;
    let last = last_in_transcript(file, |line| {
        let row = serde_json::from_slice::<Row>(line).ok()?;
        let said = matches!(row.kind.as_str(), "user" | "assistant") && !row.is_api_error_message;
        said.then_some((row.timestamp, row.uuid))
    });
    last.ok()?
}

/// The IDs of the last answer in the original at `found` and of all that came after it.
fn since_the_last_answer(found: &FoundConversation) -> Vec<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[serde(rename = "type")]
        kind: String,
        uuid: String,
        #[serde(default)]
        is_api_error_message: bool,
    }
    let ids = RefCell::new(Vec::new());
    if let Ok(file) = open_profile_transcript(&found.profile, &found.path) {
        let _ = last_in_transcript(file, |line| {
            let row = serde_json::from_slice::<Row>(line).ok()?;
            ids.borrow_mut().push(row.uuid);
            (row.kind == "assistant" && !row.is_api_error_message).then_some(())
        });
    }
    ids.into_inner()
}

/// Whether the copy at `found` was made with one of the messages `ids` of its original in it. A
/// copy has only what came after the last compaction, but always the last message at that time.
fn holds(found: &FoundConversation, ids: &[String]) -> bool {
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
            Some(from) if ids.contains(&from.message_uuid) => return true,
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

/// Whether the agent answered in this copy after it was made. A login at its limit only
/// refuses, and then the session goes on in another copy.
fn answered(found: &FoundConversation) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[serde(rename = "type")]
        kind: String,
        forked_from: Option<IgnoredAny>,
        #[serde(default)]
        is_api_error_message: bool,
    }
    let Ok(file) = open_profile_transcript(&found.profile, &found.path) else {
        return false;
    };
    let own = last_in_transcript(file, |line| {
        let row = serde_json::from_slice::<Row>(line).ok()?;
        let answer = row.kind == "assistant" && !row.is_api_error_message;
        answer.then_some(row.forked_from.is_none())
    });
    matches!(own, Ok(Some(true)))
}

/// Follows conversation `id` through the copies in `profiles` to where it goes on. That is one
/// place, unless the agent worked in several copies. The one with the newest message comes
/// first. When the agent answered in the original after a copy was made, the copy is another
/// conversation. A request without an answer doesn't count: at a limit, the client can write it
/// and its refusal into the original when the copy is made already. With `moved`, only the
/// copies count that were made for another account, and not the branches that a person made.
pub fn goes_on(profiles: &[PathBuf], id: &str, moved: bool) -> Vec<Place> {
    let origins = origins(profiles);
    let file = |id: &str| find_conversation_anywhere(profiles, id);
    let owner = |id: &str| origins.get(id).and_then(|origin| origin.owner.as_ref());
    // Each one with the place of the one that it was made from. None comes twice, so a circle ends.
    let mut chain: Vec<(&str, usize)> = vec![(id, 0)];
    let mut last = Vec::new();
    while let Some(&(from, _)) = chain.get(last.len()) {
        let found = file(from);
        let latest = found
            .as_ref()
            .map(since_the_last_answer)
            .unwrap_or_default();
        for (copy, origin) in &origins {
            let holds_all =
                || latest.is_empty() || file(copy).is_some_and(|found| holds(&found, &latest));
            let other = || {
                owner(from).is_some_and(|had| origin.owner.as_ref().is_some_and(|has| has != had))
            };
            if origin.from.as_deref() == Some(from)
                && chain.iter().all(|(known, _)| known != copy)
                && (!moved || other())
                && holds_all()
            {
                chain.push((copy, last.len()));
            }
        }
        last.push(found.and_then(|found| last_message(&found.profile, &found.path)));
    }
    if chain.len() == 1 && file(id).is_none() {
        return Vec::new();
    }
    let worked = |at: usize| at > 0 && file(chain[at].0).is_some_and(|found| answered(&found));
    let worked: Vec<_> = (0..chain.len()).map(worked).collect();
    let mut left = vec![false; chain.len()];
    for at in (1..chain.len()).rev() {
        left[chain[at].1] |= worked[at] || left[at];
    }
    // A copy without an answer counts for the place that it was made from. Its last message can
    // be a request of the person.
    let mut counts = vec![None; chain.len()];
    let mut newest = BTreeMap::new();
    for at in (0..chain.len()).filter(|at| !left[*at]) {
        let own = at == 0 || worked[at];
        counts[at] = if own { Some(at) } else { counts[chain[at].1] };
        if let Some(place) = counts[at] {
            let had = newest.entry(place).or_insert(at);
            if last[at] >= last[*had] {
                *had = at;
            }
        }
    }
    let place = |mut at: usize| {
        let last = last[at].clone();
        let mut ids = vec![chain[at].0.to_owned()];
        while at > 0 {
            at = chain[at].1;
            ids.push(chain[at].0.to_owned());
        }
        ids.reverse();
        Place { ids, last }
    };
    let mut places: Vec<_> = newest.into_values().map(place).collect();
    places.sort_by(|a, b| b.last.cmp(&a.last));
    places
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
            let own = n >= copied.len();
            let from = from.filter(|_| !own).map(id);
            let from = from.map(|id| json!({"sessionId": id, "messageUuid": at}));
            let kind = if own { "assistant" } else { "user" };
            rows.push(json!({"type": kind, "uuid": at, "timestamp": at, "forkedFrom": from}));
        }
        rows.push(json!({"type": "mode", "sessionId": id(n)}));
        let path = conversation_path(profile, "/work", &id(n));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rows: Vec<_> = rows.iter().map(|row| row.to_string()).collect();
        fs::write(&path, rows.join("\n")).unwrap();
        path
    }

    /// Adds what the client writes when it sends `asks` and the login is at its limit: that
    /// request, unless the limit comes in the middle of a turn, and the refusal.
    fn refuse(path: &Path, asks: Option<&str>, at: &str) {
        let mut rows = fs::read_to_string(path).unwrap();
        for (kind, uuid) in [("user", asks), ("assistant", Some("a refusal"))] {
            let refusal = kind == "assistant";
            let row =
                json!({"type": kind, "uuid": uuid, "timestamp": at, "isApiErrorMessage": refusal});
            rows += &uuid.map_or_else(String::new, |_| format!("\n{row}"));
        }
        fs::write(path, rows).unwrap();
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
            let places = goes_on(&profiles, &id(n), false);
            assert!(places.len() < 2, "{places:?}");
            places.into_iter().next().map(|place| place.ids)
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

    /// Claude Code can show a refusal before it is in the file. Then the original gets it after
    /// Vapor made the copy, and also the request, when that was refused at once.
    #[test]
    fn what_a_login_refused_in_the_original_does_not_end_the_way_to_the_copy() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        write(&b, (2, "b"), Some(1), &[EIGHT], &[FOUR]);
        let ids = || {
            let places = goes_on(&[a.clone(), b.clone()], &id(1), true).into_iter();
            places.map(|place| place.ids).collect::<Vec<_>>()
        };
        for asks in [None, Some("the next request")] {
            let old = write(&a, (1, "a"), None, &[], &[EIGHT]);
            refuse(&old, asks, NOON);
            assert_eq!(ids(), [vec![id(1), id(2)]], "{asks:?}");
        }
        // After an answer in the original, the copy is another conversation.
        let old = write(&a, (1, "a"), None, &[], &[EIGHT, NOON]);
        refuse(&old, Some("the next request"), SIX);
        assert_eq!(ids(), [vec![id(1)]]);
        // Nobody said anything in the copy yet, so it has all that its original has.
        let old = write(&a, (1, "a"), None, &[], &[EIGHT]);
        refuse(&old, None, NOON);
        write(&b, (2, "b"), Some(1), &[EIGHT], &[]);
        assert_eq!(ids(), [vec![id(1), id(2)]]);
        // Nobody answered in either one, and the newest request stands in the original.
        let old = write(&a, (1, "a"), None, &[], &[EIGHT]);
        refuse(&old, Some("the next request"), SIX);
        let copy = write(&b, (2, "b"), Some(1), &[EIGHT], &[]);
        assert_eq!(ids(), [vec![id(1)]]);
        refuse(&copy, Some("the last request"), "2026-12-23T19:00:00.000Z");
        assert_eq!(ids(), [vec![id(1), id(2)]]);
    }

    /// Vapor 0.7.85 opened the same conversation again after a move, so it went on twice.
    #[test]
    fn a_person_chooses_between_the_copies_in_which_the_agent_worked() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        write(&a, (1, "a"), None, &[], &[EIGHT]);
        write(&b, (2, "b"), Some(1), &[EIGHT], &[NOON]);
        let places = |n: u8, moved: bool| {
            let places = goes_on(&[a.clone(), b.clone()], &id(n), moved);
            places
                .into_iter()
                .map(|place| place.ids)
                .collect::<Vec<_>>()
        };
        // A login at its limit refused to go on in its copies.
        for (n, from, copied) in [(3, 1, &[EIGHT][..]), (4, 2, &[EIGHT, NOON])] {
            let copy = write(&a, (n, "c"), Some(from), copied, &[]);
            refuse(&copy, Some("go on"), SIX);
        }
        assert_eq!(places(1, false), [vec![id(1), id(2), id(4)]]);

        write(&a, (5, "c"), Some(1), &[EIGHT], &[FOUR]);
        let both = [vec![id(1), id(2), id(4)], vec![id(1), id(5)]];
        assert_eq!(places(1, false), both);
        assert_eq!(places(1, true), both);
        assert_eq!(places(2, false), [vec![id(2), id(4)]]);
        assert_eq!(places(5, false), [vec![id(5)]]);
        let six = parse_rfc3339_to_unix_secs(SIX).unwrap();
        let say = which_one(
            &goes_on(&[a.clone(), b.clone()], &id(1), true),
            "open",
            six + 65,
        );
        let list = format!("\n  1m ago    open {}\n  2h ago    open {}", id(4), id(5));
        assert!(say.ends_with(&list), "{say}");

        // One was made for another account. The person made the other, and can go back.
        write(&a, (6, "a"), Some(5), &[EIGHT, FOUR], &[SIX]);
        write(&a, (7, "c"), Some(5), &[EIGHT, FOUR], &[SIX]);
        assert_eq!(places(5, false), [vec![id(5), id(6)], vec![id(5), id(7)]]);
        assert_eq!(places(5, true), [vec![id(5), id(6)]]);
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

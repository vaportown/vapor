// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] A Codex rewind starts a file of its own. Use the
//! resume reader's ordering, even when a copy of the old file is newer.

use crate::claude_usage::civil_from_days;
use crate::codex::{conversation_of, newest_rollout};
use serde_json::Value;
use std::collections::{HashMap, hash_map::Entry};
use std::path::{Path, PathBuf};
use vapor_os::private_file::entries_below;
use vapor_proto::is_conversation_id;

struct Budget {
    folders: usize,
    entries: usize,
}

/// Scope the directory cache and its budget to one page or open request.
pub struct Reader {
    folders: HashMap<PathBuf, Vec<String>>,
    left: Budget,
}

pub fn reader() -> Reader {
    Reader {
        folders: HashMap::new(),
        left: Budget {
            folders: 128,
            entries: 16_384,
        },
    }
}

impl Reader {
    fn names(&mut self, root: &Path, path: &Path, scan: &mut Budget) -> Option<&[String]> {
        scan.folders = scan.folders.checked_sub(1)?;
        let names = match self.folders.entry(path.to_owned()) {
            Entry::Occupied(had) => had.into_mut(),
            Entry::Vacant(slot) => {
                self.left.folders = self.left.folders.checked_sub(1)?;
                let limit = self.left.entries.min(scan.entries);
                let names = match entries_below(root, path.strip_prefix(root).ok()?, limit) {
                    Ok(names) => names,
                    // A missing folder cost one lookup and no directory entries.
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
                    Err(_) => {
                        // An overflow might have examined every name up to the limit.
                        self.left.entries -= limit;
                        return None;
                    }
                };
                self.left.entries -= names.len();
                let names = names
                    .into_iter()
                    .map(String::from_utf8)
                    .collect::<Result<_, _>>()
                    .ok()?;
                slot.insert(names)
            }
        };
        // Charge even cache hits to this source. A page and a later
        // single-source read must agree on how far back they can look.
        scan.entries = scan.entries.checked_sub(names.len())?;
        Some(names)
    }

    pub(super) fn selected(&mut self, root: &Path, id: &str) -> Option<(PathBuf, bool)> {
        if !is_conversation_id(id) {
            return None;
        }
        // The first file uses the day in the ID, in the local time zone.
        // A rewind can be on a later day. Resume also sees imported
        // folders. Apply the date floor only to a year/month/day path.
        let began = i64::from_str_radix(&id.replace('-', "")[..12], 16).ok()? / 86_400_000;
        let (year, month, day) = civil_from_days(began - 1);
        let mut floor = root.join("sessions");
        let mut folders = vec![(floor.clone(), true)];
        let mut candidates = Vec::new();
        let mut scan = Budget {
            folders: 40,
            entries: 4096,
        };
        for component in [
            format!("{year:04}"),
            format!("{month:02}"),
            format!("{day:02}"),
        ] {
            floor.push(&component);
            let mut next = Vec::new();
            for (parent, dated) in folders {
                let names = self.names(root, &parent, &mut scan)?;
                for name in names {
                    let path = parent.join(name);
                    let date = dated
                        && name.len() == component.len()
                        && name.bytes().all(|b| b.is_ascii_digit());
                    if date && path < floor {
                        continue;
                    }
                    if path.symlink_metadata().ok()?.is_dir() {
                        next.push((path, date));
                    } else if conversation_of(Path::new(name)) == Some(id) {
                        candidates.push(path);
                    }
                }
            }
            next.sort_unstable_by(|a, b| b.cmp(a));
            folders = next;
        }
        for (day, _) in folders {
            let names = self.names(root, &day, &mut scan)?;
            candidates.extend(
                names
                    .iter()
                    .filter(|name| conversation_of(Path::new(name)) == Some(id))
                    .map(|name| day.join(name)),
            );
        }
        let (path, own) = newest_rollout(&candidates)?;
        let branch = own != id;
        (branch || candidates.len() == 1).then(|| (path.to_owned(), branch))
    }
}

/// Never read through a history base. It can belong to a different
/// conversation, or include answers past the retained byte offset.
/// Legacy standalone rollouts can begin directly with a message.
pub(super) fn inherited(row: &Value, id: &str, branch: bool) -> Option<bool> {
    if row["type"] != "session_meta" {
        return (!branch).then_some(false);
    }
    let meta = &row["payload"];
    if meta["id"] != id {
        return None;
    }
    let base = &meta["history_base"];
    if base.is_null() {
        return (!branch).then_some(false);
    }
    base["end_byte_offset"].as_u64()?;
    is_conversation_id(base["thread_id"].as_str()?).then_some(true)
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! After a restart, Rex puts a shell in each pane. Vapor takes the place of one in a pane that
//! it opened itself, unless somebody used that shell.

use super::{JUMP, Miss, No, layout, missing, silent};
use crate::state::DaemonState;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// Vapor looks at a shell twice before it takes its place, so that nobody is typing there.
const BETWEEN_LOOKS: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(500)
};
/// A shell may take this many looks to show its prompt.
const LOOKS: u8 = 20;

/// A shell that shows its first prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shell {
    pub(super) pid: u64,
    /// It has to show the same when Vapor takes its place.
    pub(super) text: String,
}

/// What is in a pane.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Inside {
    Vapor,
    /// Nobody has used it.
    Unused(Shell),
    /// Its program has ended, or the person uses it.
    Other,
    Gone,
}

/// The shell that Rex put in this pane, if nobody has used it. Vapor opened the pane in `folder`.
pub(crate) async fn unused(state: &DaemonState, block: &str, folder: &str) -> Option<Shell> {
    let group = layout(state)?.pane(block)?.group.clone();
    match look(state, &group, block, Path::new(folder)).await {
        Ok(Inside::Unused(shell)) => Some(shell),
        _ => None,
    }
}

/// Finds out what is in a pane that Vapor opened in `folder`.
pub(super) async fn look(
    state: &DaemonState,
    group: &str,
    block: &str,
    folder: &Path,
) -> Result<Inside, No> {
    let folder = folder.to_owned();
    // Rex says where the shell is without links.
    let real = move || folder.canonicalize().unwrap_or(folder);
    let folder = crate::blocking::run(real).await.map_err(|_| silent())?;
    let (mut last, mut same) = (Value::Null, 0);
    for _ in 0..LOOKS {
        let ask = json!({"group": group, "block": block});
        let seen = match state.rex_link().ask(JUMP, "look", ask).await {
            Ok(seen) => seen,
            Err(Miss::No(why)) if missing(&why) => return Ok(Inside::Gone),
            Err(_) => return Err(silent()),
        };
        if seen["vapor"] == true {
            return Ok(Inside::Vapor);
        }
        if seen["ended"] == true {
            return Ok(Inside::Other);
        }
        same = if seen == last { same + 1 } else { 0 };
        let shell = seen["shell"].as_u64().zip(seen["text"].as_str());
        if let Some((pid, text)) = shell.filter(|_| same > 0)
            && untouched(text)
            && began_here(&seen, pid, &folder)
        {
            let text = text.to_owned();
            return Ok(Inside::Unused(Shell { pid, text }));
        }
        // It waits at its prompt after something else, or a program stays in front of it.
        if (same > 0 && seen["ready"] == true) || (same > 2 && !seen["program"].is_null()) {
            break;
        }
        last = seen;
        tokio::time::sleep(BETWEEN_LOOKS).await;
    }
    Ok(Inside::Other)
}

/// Whether a shell shows one prompt and nothing after it. A prompt ends with a space, and what
/// somebody types rarely does.
fn untouched(text: &str) -> bool {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let Some(prompt) = lines.next_back().filter(|line| line.ends_with(' ')) else {
        return false;
    };
    !lines.any(|line| line.starts_with(prompt.trim_end()))
}

/// Whether a shell is still in the folder of its pane, and none of its programs runs. Somebody
/// who used a shell and cleared the screen often left one of these.
fn began_here(seen: &Value, shell: u64, folder: &Path) -> bool {
    let there = seen["folder"].as_str().map(Path::new);
    let started = u32::try_from(shell).is_ok_and(vapor_os::process::has_children);
    there.is_none_or(|there| there == folder) && !started
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rex_link::tests::{FakeRex, groups, list, until, willing};
    use vapor_proto::home::Rex;

    #[tokio::test]
    async fn only_a_shell_that_nobody_used_makes_room() {
        const PROMPT: &str = "Last login: today\nme@mac ~ % ";
        let at = |pid: u32, folder: &str, ready: bool, text: &str| json!({"shell": pid, "folder": folder, "ready": ready, "text": text});
        let new = |text: &str| at(u32::MAX, "/", true, text);
        let first = |text: &str| {
            let (pid, text) = (u32::MAX.into(), text.to_owned());
            Inside::Unused(Shell { pid, text })
        };
        let typed = new("me@mac ~ % git commit");
        // The program that runs the tests has a child.
        let busy = std::os::unix::process::parent_id();
        for (seen, looks, inside) in [
            (vec![json!({"vapor": true})], 1, Inside::Vapor),
            (vec![json!({"ended": true})], 1, Inside::Other),
            (vec![new(PROMPT)], 2, first(PROMPT)),
            // It starts slowly, and not every shell has an editor for its line.
            (
                vec![
                    at(u32::MAX, "/", false, ""),
                    json!({"program": 5}),
                    json!({"program": 6}),
                    at(u32::MAX, "/", false, "$ "),
                ],
                5,
                first("$ "),
            ),
            (vec![at(u32::MAX, "/", false, "")], LOOKS, Inside::Other),
            // Somebody types, or did something before.
            (vec![new(PROMPT), typed], 3, Inside::Other),
            (vec![new("$ ls\nsrc\n$ ")], 2, Inside::Other),
            (vec![at(u32::MAX, "/tmp", true, "$ ")], 2, Inside::Other),
            (vec![at(busy, "/", true, "$ ")], 2, Inside::Other),
            (vec![json!({"program": 5})], 4, Inside::Other),
        ] {
            let fake = FakeRex::new();
            let state = fake.daemon();
            let (told, mut next) = (seen.clone(), 0);
            let rex = fake.serve(groups(), move |ask| {
                if ask["run"] != "look" {
                    return willing(ask);
                }
                // The last one stays.
                let now = &told[next.min(told.len() - 1)];
                next += 1;
                Some(json!({ "done": now }))
            });
            until(&state, Rex::Connected).await;
            let found = look(&state, "s-1", "b-2", Path::new("/")).await;
            assert_eq!(found, Ok(inside), "{seen:?}");
            assert_eq!(list(&rex).len(), usize::from(looks), "{seen:?}");
        }
    }

    #[test]
    fn a_shell_is_untouched_while_it_shows_one_prompt() {
        for text in [
            "Last login: Tue Dec 22 23:22:28 on ttys029\nme@mac tmp % ",
            "$ ",
            "\n~/src on main\n> \n\n",
        ] {
            assert!(untouched(text), "{text:?}");
        }
        for text in [
            "",
            "Last login: Tue Dec 22 23:22:28 on ttys029",
            "me@mac tmp % git commit",
            // Typed before the prompt was there.
            "git commit%      \nme@mac tmp % git commit",
            "me@mac tmp % \nme@mac tmp % ",
            "$ cd src\n$ ",
        ] {
            assert!(!untouched(text), "{text:?}");
        }
    }
}

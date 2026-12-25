// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! After a restart, Rex puts a shell in each pane. In a pane that Vapor opened itself, it asks
//! a shell that nobody used to end, and takes its place.

use super::{JUMP, Miss, No, layout, missing, silent};
use crate::state::DaemonState;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// Vapor looks at a shell twice before it takes its place, so that nobody is typing there.
const BETWEEN_LOOKS: Duration = wait(500);
/// A shell may take this many looks to show its prompt.
const LOOKS: u8 = 20;
/// A shell that was asked to end may take this many steps.
const ENDS: u8 = 40;
const STEP: Duration = wait(50);

/// Tests don't wait.
const fn wait(millis: u64) -> Duration {
    Duration::from_millis(if cfg!(test) { 0 } else { millis })
}

/// What is in a pane.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Inside {
    Vapor,
    /// Nothing. A shell that nobody used has ended.
    Room,
    /// Its program has ended, or the person uses it.
    Other,
    Gone,
}

/// Ends the shell that Rex put in this pane, if nobody has used it. Vapor opened the pane in
/// `folder`.
pub(crate) async fn clear(state: &DaemonState, block: &str, folder: &str) {
    let layout = layout(state).unwrap_or_default();
    if let Some(pane) = layout.pane(block) {
        let _ = look(state, &pane.group, block, Path::new(folder)).await;
    }
}

/// Whether the Vapor that Rex started in a pane still runs there.
pub(super) async fn runs_vapor(state: &DaemonState, block: &str) -> Result<bool, No> {
    let layout = layout(state).unwrap_or_default();
    let Some(pane) = layout.pane(block) else {
        return Ok(false);
    };
    let seen = see(state, &pane.group, block).await?;
    Ok(seen.is_some_and(|seen| seen["vapor"] == true))
}

/// Finds out what is in a pane that Vapor opened in `folder`, and ends a shell there that nobody
/// has used.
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
        let Some(seen) = see(state, group, block).await? else {
            return Ok(Inside::Gone);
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
            return leaves(state, group, block, pid, text).await;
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

/// What Rex says about a pane, or nothing when it is gone.
async fn see(state: &DaemonState, group: &str, block: &str) -> Result<Option<Value>, No> {
    let ask = json!({"group": group, "block": block});
    match state.rex_link().ask(JUMP, "look", ask).await {
        Ok(seen) => Ok(Some(seen)),
        Err(Miss::No(why)) if missing(&why) => Ok(None),
        Err(_) => Err(silent()),
    }
}

/// Asks a shell to end, as Control+D does. What it shows can't tell a typed space from the
/// prompt's own, but the shell knows: it stays when anything stands at its prompt.
async fn leaves(
    state: &DaemonState,
    group: &str,
    block: &str,
    shell: u64,
    text: &str,
) -> Result<Inside, No> {
    let ask = json!({"group": group, "block": block, "shell": shell, "text": text});
    let asked = state.rex_link().ask(JUMP, "leave", ask).await;
    asked.map_err(|_| silent())?;
    for _ in 0..ENDS {
        tokio::time::sleep(STEP).await;
        // Vapor's own pane closes with its program.
        let seen = see(state, group, block).await?;
        if seen.is_none_or(|seen| seen["ended"] == true) {
            return Ok(Inside::Room);
        }
    }
    Ok(Inside::Other)
}

/// Whether a shell seems to show its first prompt. A prompt ends with a space, and what somebody
/// types rarely does.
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
        let typed = new("me@mac ~ % git commit");
        // Nobody can see that a space follows it.
        let stays = "me@mac ~ % git commit ";
        // The program that runs the tests has a child.
        let busy = std::os::unix::process::parent_id();
        for (seen, looks, inside) in [
            (vec![json!({"vapor": true})], 1, Inside::Vapor),
            (vec![json!({"ended": true})], 1, Inside::Other),
            // Vapor asks the shell to end, and looks again until it has.
            (vec![new(PROMPT)], 2 + 2, Inside::Room),
            (vec![new(stays)], 2 + 1 + ENDS, Inside::Other),
            // It starts slowly, and not every shell has an editor for its line.
            (
                vec![
                    at(u32::MAX, "/", false, ""),
                    json!({"program": 5}),
                    json!({"program": 6}),
                    at(u32::MAX, "/", false, "$ "),
                ],
                5 + 2,
                Inside::Room,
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
            let (mut told, mut next) = (seen.clone(), 0);
            let rex = fake.serve(groups(), move |ask| {
                if ask["run"] == "leave" {
                    let now = told.last().unwrap();
                    assert_eq!([&ask["shell"], &ask["text"]], [&now["shell"], &now["text"]]);
                    if now["text"] != stays {
                        told = vec![json!({"ended": true})];
                    }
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

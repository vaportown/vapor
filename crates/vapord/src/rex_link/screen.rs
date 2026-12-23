// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor's own screen has a Rex group to itself: one tab, one pane, and `vapor --here` in it.
//! There is one per Rex, and it closes when the person quits the screen.

use super::{
    Asked, JUMP, Layout, Made, Marks, Miss, NewPane, No, Opened, OurGroup, appears, bring, layout,
    marks_file, missing, open_over, random, ready, silent,
};
use crate::home::Reply;
use crate::state::DaemonState;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;
use vapor_proto::home::{HomeReply, Refusal};

/// Vapor looks at a shell twice before it takes its place, so that nobody is typing there.
const BETWEEN_LOOKS: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(500)
};
/// A shell may take this many looks to show its prompt.
const LOOKS: u8 = 20;

/// Makes sure that the screen is open. The app that shows the block `from` goes there. Without
/// a block, no app moves.
pub(crate) async fn show(state: &DaemonState, from: Option<String>) -> Reply {
    ready(state).await?;
    let known = |block: &String| layout(state).is_some_and(|now| now.pane(block).is_some());
    if !from.as_ref().is_none_or(known) {
        let say = "This pane isn't in the Rex that Vapor is connected to.";
        return Err(No::new(Refusal::Gone, say));
    }
    let block = {
        let _turn = state.rex_link().screen_turn.lock().await;
        match find(state).await? {
            Some(block) => block,
            None => open(state, None).await?,
        }
    };
    let elsewhere = bring(state, &block, from.as_deref(), from.is_some(), "Vapor").await?;
    let now = layout(state).unwrap_or_default();
    let pane = now.pane(&block).ok_or_else(silent)?;
    Ok(HomeReply::Shown {
        group: pane.group.clone(),
        say: elsewhere.map(|no| no.1),
    })
}

/// Rex reported its layout, for the first time on a `new` connection.
pub(super) fn reported(state: &DaemonState, new: bool) {
    let link = state.rex_link();
    let look = {
        let mut now = link.now();
        if new {
            // A Rex that restarted has a shell in the pane.
            now.screen = None;
        }
        let now = &*now;
        let layout = now.layout.as_deref();
        new && layout.is_some_and(|layout| marked(&now.marks, layout).is_some())
    };
    note(state);
    if look {
        let state = state.clone();
        crate::spawn_background(async move {
            let _turn = state.rex_link().screen_turn.lock().await;
            let _ = find(&state).await;
        });
    }
}

/// Writes down where the screen is. The key that brings it forward reads that in Rex, because
/// starting a program for it would take the person ten times as long.
fn note(state: &DaemonState) {
    let mut now = state.rex_link().now();
    let pane = now.screen.as_ref().zip(now.layout.as_ref());
    let pane = pane.and_then(|(block, layout)| layout.pane(block));
    let words = pane.map(|pane| format!("{} {}\n", pane.group, pane.block));
    let words = words.unwrap_or_default();
    if now.noted.as_ref() == Some(&words) {
        return;
    }
    let file = place(&state.effective_home_dir());
    let written = !words.is_empty() || file.exists();
    if written
        && let Err(error) = vapor_telemetry::fsutil::write_private_atomic(&file, words.as_bytes())
    {
        eprintln!("vapord: could not write {}: {error}", file.display());
    }
    now.noted = Some(words);
}

/// Holds `<group> <block>` while the screen is open.
fn place(home: &Path) -> PathBuf {
    home.join(".local/state/vapor/rex-screen")
}

/// The pane that Vapor opened for its screen, also when Rex's answer got lost.
fn marked(marks: &Marks, layout: &Layout) -> Option<String> {
    let arrived = |asked: &Asked| {
        let mut panes = layout.panes.iter();
        let ours = |group: &String| marks.screen.id.as_ref() == Some(group);
        let pane = panes.find(|pane| ours(&pane.group) && !asked.before.contains(&pane.block));
        pane.map(|pane| pane.block.clone())
    };
    let known = marks.pane.id.clone();
    let block = known.or_else(|| marks.pane.asked.as_ref().and_then(arrived));
    block.filter(|block| layout.pane(block).is_some())
}

/// The pane in which the screen runs. After a restart of Rex there is a shell in it, and Vapor
/// takes its place, unless somebody used the shell. Hold the turn.
async fn find(state: &DaemonState) -> Result<Option<String>, No> {
    let link = state.rex_link();
    let now = layout(state).unwrap_or_default();
    let (running, marked) = {
        let known = link.now();
        (known.screen.clone(), marked(&known.marks, &now))
    };
    if running
        .as_ref()
        .is_some_and(|block| now.pane(block).is_some())
    {
        return Ok(running);
    }
    let Some(block) = marked else {
        return Ok(None);
    };
    let Some(pane) = now.pane(&block) else {
        return Ok(None);
    };
    let mut last = None;
    for _ in 0..LOOKS {
        let ask = json!({"group": pane.group, "block": block});
        let seen = match link.ask(JUMP, "look", ask).await {
            Ok(seen) => seen,
            Err(Miss::No(why)) if missing(&why) => return Ok(None),
            Err(_) => return Err(silent()),
        };
        if seen["vapor"] == true {
            opened(state, &block);
            return Ok(Some(block));
        }
        let shell = seen["shell"].as_u64();
        let text = seen["text"].as_str().map(str::to_owned);
        if let (Some(shell), Some(text)) = (shell, &text)
            && last.as_ref() == Some(text)
            && untouched(text)
        {
            return open(state, Some((block, shell))).await.map(Some);
        }
        last = text;
        tokio::time::sleep(BETWEEN_LOOKS).await;
    }
    // From here on the shell is the person's.
    let file = marks_file(&state.effective_home_dir());
    link.mark(&file, |marks| marks.pane = Made::default());
    Ok(None)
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

/// Opens the screen in the background, in the place of this pane and its shell if there is one.
/// Hold the turn.
async fn open(state: &DaemonState, instead: Option<(String, u64)>) -> Result<String, No> {
    let link = state.rex_link();
    let home = state.effective_home_dir();
    let file = marks_file(&home);
    let asked = {
        let now = link.now();
        let layout = now.layout.clone().unwrap_or_default();
        let ours = |group: &String| now.marks.screen.id.as_ref() == Some(group);
        let panes = layout.panes.iter().filter(|pane| ours(&pane.group));
        // Rex may have got the last request without Vapor hearing so. The same key brings
        // the same pane.
        now.marks.pane.asked.clone().unwrap_or_else(|| Asked {
            key: random(),
            before: panes.map(|pane| pane.block.clone()).collect(),
        })
    };
    let (instead, shell) = instead.unzip();
    let pane = NewPane {
        key: asked.key.clone(),
        group: OurGroup::Screen,
        title: OurGroup::Screen.name().into(),
        folder: home.to_string_lossy().into_owned(),
        command: state.rex_client().vapor_command(&["--here"]),
        instead,
    };
    link.mark(&file, |marks| marks.pane = Made::due(asked));
    match open_over(state, pane, shell).await {
        Ok(Opened::Pane { block, .. }) => {
            appears(state, &block).await;
            opened(state, &block);
            Ok(block)
        }
        Ok(Opened::Unsure) => Err(silent()),
        Err(no) => {
            link.mark(&file, |marks| marks.pane = Made::default());
            Err(no)
        }
    }
}

/// The screen runs in this pane.
fn opened(state: &DaemonState, block: &str) {
    let link = state.rex_link();
    let file = marks_file(&state.effective_home_dir());
    link.mark(&file, |marks| marks.pane = Made::is(block));
    link.now().screen = Some(block.into());
    note(state);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rex_link::focus;
    use crate::rex_link::tests::{FakeRex, groups, list, runs, tab, until, willing};
    use serde_json::Value;
    use std::fs;
    use vapor_proto::home::Rex;

    /// The person's groups, and Vapor's with these panes.
    fn with_screen(blocks: &[&str]) -> Value {
        let mut groups = groups();
        let tabs: Vec<_> = blocks.iter().map(|b| tab(&format!("w-{b}"), b)).collect();
        let screen = json!({"id": "made-Vapor", "name": "Vapor", "tabs": tabs});
        groups.as_array_mut().unwrap().push(screen);
        groups
    }

    /// Opens the screen in the pane `b-new`, and ends the connection when `b-3` is asked for.
    fn opens(ask: &Value) -> Option<Value> {
        let mut reply = willing(ask)?;
        if ask["block"] == "b-3" {
            return None;
        }
        if ask["run"] == "open" {
            reply["layout"] = json!({ "groups": with_screen(&["b-new"]) });
        }
        Some(reply)
    }

    fn shown(say: Option<&str>) -> Reply {
        Ok(HomeReply::Shown {
            group: "made-Vapor".into(),
            say: say.map(str::to_owned),
        })
    }

    fn noted(state: &DaemonState) -> String {
        fs::read_to_string(place(&state.effective_home_dir())).unwrap_or_default()
    }

    #[tokio::test]
    async fn vapor_has_one_screen_and_every_pane_goes_there() {
        let fake = FakeRex::new();
        let state = fake.daemon();
        let rex = fake.serve(groups(), opens);
        until(&state, Rex::Connected).await;
        assert_eq!(noted(&state), "");
        let from = |block: &str| show(&state, Some(block.to_owned()));
        let (one, two) = tokio::join!(from("b-1"), from("b-2"));
        let stays = "Rex didn't switch groups. Vapor is in the group \"Vapor\".";
        assert_eq!((one, two), (shown(Some(stays)), shown(Some(stays))));
        assert_eq!(noted(&state), "made-Vapor b-new\n");
        // Rex's key goes there by itself.
        assert_eq!(show(&state, None).await, shown(None));
        // Another Rex, or a pane that is gone.
        assert_eq!(from("b-9").await.unwrap_err().0, Refusal::Gone);
        let asked = list(&rex);
        assert_eq!(runs(&asked), ["group", "open", "focus", "focus", "focus"]);
        let open = &asked[1];
        assert_eq!(
            (&open["closes"], &open["title"]),
            (&json!(true), &json!("Vapor"))
        );
        assert_eq!(
            open["command"].as_array().unwrap().last().unwrap(),
            "--here"
        );
        let whom = asked[2..].iter().map(|ask| [&ask["show"], &ask["from"]]);
        let whom: Vec<_> = whom.collect();
        assert_eq!(json!(whom[2]), json!([false, null]));
        assert!(whom[..2].iter().all(|ask| *ask[0] == true), "{whom:?}");
    }

    #[tokio::test]
    async fn the_screen_takes_back_its_pane_after_a_restart_unless_the_shell_was_used() {
        let prompt = "Last login: today\nme@mac ~ % ";
        let shell = |text: &str| json!({"shell": 7, "text": text});
        for (inside, looks, instead) in [
            (json!({"vapor": true}), 1, None),
            (shell(prompt), 2, Some(json!(7))),
            (shell("me@mac ~ % git commit"), LOOKS, Some(Value::Null)),
            (
                shell("me@mac ~ % ls\nsrc\nme@mac ~ % "),
                LOOKS,
                Some(Value::Null),
            ),
            // A program runs in the shell.
            (json!({}), LOOKS, Some(Value::Null)),
        ] {
            let fake = FakeRex::new();
            let state = fake.daemon();
            let _first = fake.serve(groups(), opens);
            until(&state, Rex::Connected).await;
            show(&state, None).await.unwrap();
            assert!(focus(&state, "b-3", None).await.is_err());
            until(&state, Rex::Connecting).await;

            let look = json!({ "done": inside });
            let rex = fake.serve(with_screen(&["b-new"]), move |ask| {
                let mut reply = willing(ask)?;
                if ask["run"] == "look" {
                    return Some(look.clone());
                }
                if ask["run"] == "open" {
                    reply["done"]["block"] = "b-next".into();
                    reply["layout"] = json!({ "groups": with_screen(&["b-next"]) });
                }
                Some(reply)
            });
            until(&state, Rex::Connected).await;
            assert_eq!(show(&state, None).await, shown(None));
            let asked = list(&rex);
            let mut expected = vec!["look"; looks.into()];
            expected.extend(instead.iter().map(|_| "open"));
            expected.push("focus");
            assert_eq!(runs(&asked), expected, "{inside}");
            let block = if instead.is_some() { "b-next" } else { "b-new" };
            assert_eq!(noted(&state), format!("made-Vapor {block}\n"));
            if let Some(shell) = instead {
                let open = &asked[usize::from(looks)];
                assert_eq!(open["instead"]["shell"], shell, "{inside}");
            }
        }
    }

    #[tokio::test]
    async fn a_screen_whose_answer_was_lost_is_found_and_not_opened_again() {
        let fake = FakeRex::new();
        let state = fake.daemon();
        let _first = fake.serve(groups(), |ask| {
            (ask["run"] == "group").then(|| willing(ask).unwrap())
        });
        until(&state, Rex::Connected).await;
        assert_eq!(show(&state, None).await, Err(silent()));
        until(&state, Rex::Connecting).await;
        let rex = fake.serve(with_screen(&["b-late"]), |ask| {
            Some(json!({"done": {"vapor": ask["run"] == "look"}}))
        });
        until(&state, Rex::Connected).await;
        assert_eq!(show(&state, None).await, shown(None));
        assert_eq!(runs(&list(&rex)), ["look", "focus"]);
        assert_eq!(noted(&state), "made-Vapor b-late\n");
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

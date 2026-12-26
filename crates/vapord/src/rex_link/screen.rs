// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor's own screen has a Rex group to itself: one tab, one pane, and `vapor --here` in it.
//! There is one per Rex, and it closes when the person quits the screen.

use super::shell::{Inside, look};
use super::{
    Asked, Closes, Layout, Made, Marks, NewPane, No, Opened, OurGroup, appears, bring, layout,
    marks_file, random, ready, silent,
};
use crate::home::Reply;
use crate::state::DaemonState;
use std::path::{Path, PathBuf};
use vapor_proto::home::{HomeReply, Refusal};

fn idle_target(now: &super::Now, block: &str) -> bool {
    if let Some(known) = &now.screen {
        return known == block;
    }
    // A screen can survive an upgrade without a saved pane ID. Accept only
    // the sole pane of our recorded group, without taking ownership of it.
    // Rex verifies the requesting process in that pane before switching.
    let (Some(layout), Some(group)) = (&now.layout, &now.marks.screen.id) else {
        return false;
    };
    let mut panes = layout.panes.iter().filter(|p| p.group == *group);
    now.marks.pane.id.is_none()
        && now.marks.pane.asked.is_none()
        && panes.next().is_some_and(|p| p.block == block)
        && panes.next().is_none()
}

/// [queue.first] A missing screen, an unknown foreground app, or an unanswered
/// check leaves the item for the person. Never open a pane or retry this jump.
pub(crate) async fn show_need(
    state: &DaemonState,
    group: &str,
    block: &str,
    id: &str,
    seen: &str,
    screen_pid: u32,
) -> Option<HomeReply> {
    use crate::home::needs::idle_source;
    use std::time::Duration;
    use vapor_proto::home::IDLE_MS;
    use vapor_proto::settings::Setting;

    let link = state.rex_link();
    let _turn = link.screen_turn.try_lock().ok()?;
    if !idle_target(&link.now(), block) {
        return None;
    }
    // Measure the last check and dispatch on Rex's own clock. A busy
    // connection skips the switch, even if the screen has stopped waiting.
    let start = link
        .ask(
            Duration::from_millis(250),
            "review",
            serde_json::json!({"clock":true}),
        )
        .await
        .ok()?["at"]
        .as_f64()?;
    let store = state.clone();
    let (need, version) = (id.to_owned(), seen.to_owned());
    let check = crate::blocking::run(move || {
        if !crate::settings::is_on(&store, Setting::FocusNeeds) {
            return None;
        }
        let from = idle_source(&store, &need, &version, crate::notifications_v2::now())?;
        let pid = vapor_os::host::idle_rex(None, Duration::from_millis(IDLE_MS))?;
        Some((pid, from))
    });
    let (pid, from) = check.await.ok()??;
    let layout = layout(state)?;
    let target = layout.pane(block)?;
    let source = layout.pane(&from)?;
    if source.group != group || source.group == target.group || !idle_target(&link.now(), block) {
        return None;
    }
    let ask = serde_json::json!({
        "group": group, "from": from, "block": block, "screen": target.group,
        "pid": pid, "screen_pid": screen_pid, "at": start,
    });
    let done = link.ask(Duration::from_secs(1), "review", ask).await.ok()?;
    (done["shown"] == true).then(|| HomeReply::Shown {
        group: target.group.clone(),
        say: None,
    })
}

/// Makes sure that the screen is open. The app that shows the block `from` goes there. Without
/// a block, no app moves, unless the person asks for it in `front`.
pub(crate) async fn show(state: &DaemonState, from: Option<String>, front: bool) -> Reply {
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
    let follow = front || from.is_some();
    let elsewhere = bring(state, &block, from.as_deref(), follow, "Vapor").await?;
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

/// The pane in which the screen runs, also when Rex put a shell there after a restart. Hold the
/// turn.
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
    let home = state.effective_home_dir();
    match look(state, &pane.group, &block, &home).await? {
        Inside::Vapor => {
            opened(state, &block);
            Ok(Some(block))
        }
        Inside::Room => open(state, Some(block)).await.map(Some),
        Inside::Other => {
            // From here on the pane is the person's.
            link.mark(&marks_file(&home), |marks| marks.pane = Made::default());
            Ok(None)
        }
        Inside::Gone => Ok(None),
    }
}

/// Opens the screen in the background, in the place of this pane if there is one. Hold the turn.
async fn open(state: &DaemonState, instead: Option<String>) -> Result<String, No> {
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
    let pane = NewPane {
        key: asked.key.clone(),
        group: OurGroup::Screen,
        title: OurGroup::Screen.name().into(),
        folder: home.to_string_lossy().into_owned(),
        command: state
            .rex_client()
            .try_vapor_command(&["--here"])
            .map_err(|why| No::new(Refusal::Failed, why))?,
        instead,
        closes: Closes::Always,
    };
    link.mark(&file, |marks| marks.pane = Made::due(asked));
    match super::open(state, pane).await {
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
    use serde_json::{Value, json};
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

    // [queue.first] A screen that outlives its pane record can identify itself
    // in Vapor's own group. No other pane can claim the jump.
    #[test]
    fn the_only_screen_in_vapors_group_can_return_after_an_upgrade() {
        use crate::rex_link::{Now, arrange};
        let panes = |blocks: &[&str]| {
            let seen = serde_json::from_value(json!({"groups": with_screen(blocks)})).unwrap();
            Some(arrange(&seen, |_| false, |_| None).into())
        };
        let mut now = Now {
            layout: panes(&["screen"]),
            ..Now::default()
        };
        assert!(!idle_target(&now, "screen"));
        now.marks.screen = Made::is("made-Vapor");
        assert!(idle_target(&now, "screen"));
        assert!(!idle_target(&now, "b-1"));
        assert!(!idle_target(&now, "absent"));
        now.marks.pane = Made::is("other");
        assert!(!idle_target(&now, "screen"));
        now.marks.pane = Made::default();
        now.layout = panes(&["screen", "another"]);
        assert!(!idle_target(&now, "screen"));
        now.screen = Some("screen".into());
        assert!(idle_target(&now, "screen"));
        assert!(!idle_target(&now, "another"));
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
        let from = |block: &str| show(&state, Some(block.to_owned()), false);
        let (one, two) = tokio::join!(from("b-1"), from("b-2"));
        let stays = "Rex didn't switch groups. Vapor is in the group \"Vapor\".";
        assert_eq!((one, two), (shown(Some(stays)), shown(Some(stays))));
        assert_eq!(noted(&state), "made-Vapor b-new\n");
        // Rex's key goes there by itself.
        assert_eq!(show(&state, None, false).await, shown(None));
        // Another terminal has no block, and Rex goes there all the same. No app is open here.
        let there = "Vapor is in the group \"Vapor\".";
        assert_eq!(show(&state, None, true).await, shown(Some(there)));
        // Another Rex, or a pane that is gone.
        assert_eq!(from("b-9").await.unwrap_err().0, Refusal::Gone);
        let asked = list(&rex);
        assert_eq!(runs(&asked)[..2], ["group", "open"]);
        assert_eq!(runs(&asked)[2..], ["focus"; 4]);
        let open = &asked[1];
        assert_eq!(
            (&open["closes"], &open["title"]),
            (&json!("always"), &json!("Vapor"))
        );
        assert_eq!(
            open["command"].as_array().unwrap().last().unwrap(),
            "--here"
        );
        let whom = asked[2..].iter().map(|ask| [&ask["show"], &ask["from"]]);
        let whom: Vec<_> = whom.collect();
        assert_eq!(json!(whom[2..]), json!([[false, null], [true, null]]));
        assert!(whom[..2].iter().all(|ask| *ask[0] == true), "{whom:?}");
    }

    #[tokio::test]
    async fn the_screen_takes_back_its_pane_after_a_restart_unless_the_shell_was_used() {
        let prompt = "Last login: today\nme@mac ~ % ";
        let used = format!("{prompt}ls\nsrc\n{prompt}");
        let shell = |text: &str| json!({"shell": u32::MAX, "text": text, "ready": true});
        for (inside, instead, expected) in [
            (json!({"vapor": true}), None, &["look", "focus"][..]),
            (
                shell(prompt),
                Some("b-new"),
                &["look", "look", "leave", "look", "open", "focus"],
            ),
            (shell(&used), None, &["look", "look", "open", "focus"]),
        ] {
            let fake = FakeRex::new();
            let state = fake.daemon();
            let _first = fake.serve(groups(), opens);
            until(&state, Rex::Connected).await;
            show(&state, None, false).await.unwrap();
            assert!(focus(&state, "b-3", None).await.is_err());
            until(&state, Rex::Connecting).await;

            let mut look = json!({ "done": inside });
            let rex = fake.serve(with_screen(&["b-new"]), move |ask| {
                let mut reply = willing(ask)?;
                if ask["run"] == "look" {
                    return Some(look.clone());
                }
                if ask["run"] == "leave" {
                    // The pane closes with its shell.
                    look = json!({"no": "code=not_found"});
                }
                if ask["run"] == "open" {
                    reply["done"]["block"] = "b-next".into();
                    reply["layout"] = json!({ "groups": with_screen(&["b-next"]) });
                }
                Some(reply)
            });
            until(&state, Rex::Connected).await;
            assert_eq!(show(&state, None, false).await, shown(None));
            let asked = list(&rex);
            assert_eq!(runs(&asked), expected, "{inside}");
            let open = asked.iter().find(|ask| ask["run"] == "open");
            let block = if open.is_some() { "b-next" } else { "b-new" };
            assert_eq!(noted(&state), format!("made-Vapor {block}\n"));
            let old = open.map(|ask| ask["instead"]["block"].clone());
            assert_eq!(old.unwrap_or_default(), json!(instead), "{inside}");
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
        assert_eq!(show(&state, None, false).await, Err(silent()));
        until(&state, Rex::Connecting).await;
        let rex = fake.serve(with_screen(&["b-late"]), |ask| {
            Some(json!({"done": {"vapor": ask["run"] == "look"}}))
        });
        until(&state, Rex::Connected).await;
        assert_eq!(show(&state, None, false).await, shown(None));
        assert_eq!(runs(&list(&rex)), ["look", "focus"]);
        assert_eq!(noted(&state), "made-Vapor b-late\n");
    }
}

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
    if let Err(error) = vapor_telemetry::fsutil::write_private_atomic(&file, words.as_bytes()) {
        eprintln!("vapord: could not write {}: {error}", file.display());
    }
    now.noted = Some(words);
}

/// Holds `<group> <block>` while the screen is open, and is empty otherwise.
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
    let (open, marked) = {
        let known = link.now();
        (known.screen.clone(), marked(&known.marks, &now))
    };
    if open.as_ref().is_some_and(|block| now.pane(block).is_some()) {
        return Ok(open);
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

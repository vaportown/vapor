// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the person types in another terminal opens in Rex: the same command, in a tab of
//! Vapor's group for sessions.
//!
//! The words can be longer than what the link to Rex takes at once. So they wait in a private
//! file, and the program in the tab reads it, removes it, and becomes that command.

use super::{Closes, NewPane, No, Opened, OurGroup, appears, bring, open, random, ready};
use crate::home::Reply;
use crate::home::actions::{self, BACKGROUND, UNCLEAR};
use crate::state::DaemonState;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use vapor_proto::home::{Client, HomeReply, HomeRequest, Refusal};

/// No tab reads a file that is older than this.
const UNREAD: Duration = Duration::from_secs(60 * 60);

pub(crate) async fn run(
    state: &DaemonState,
    client: Client,
    args: Vec<String>,
    folder: String,
) -> Reply {
    actions::exists(&folder)?;
    vapor_core::dispatch::check_direct_prompt(&args.join(" "))
        .map_err(|why| No::new(Refusal::Failed, why))?;
    let state = state.clone();
    // It goes on when the terminal that asked for it is gone.
    let opened = crate::spawn_background(async move {
        // The terminal starts Rex after this refusal, and asks again. After any other it stops.
        ready(&state).await?;
        let typed = HomeRequest::Run {
            client,
            args,
            folder: folder.clone(),
        };
        let failed = |why: String| No::new(Refusal::Failed, why);
        let file = keep(&state.effective_home_dir(), &typed)
            .map_err(|error| failed(format!("Vapor couldn't write the command down: {error}")))?;
        let command = (state.rex_client())
            .try_vapor_command(&["rex", "typed", &file.to_string_lossy()])
            .map_err(|why| failed(why.into()))?;
        let pane = NewPane {
            key: random(),
            group: OurGroup::Sessions,
            // Vapor titles it once the session says what it is about. A label from here would
            // count as the person's own.
            title: String::new(),
            folder,
            command,
            instead: None,
            closes: Closes::Never,
        };
        let opened = {
            let _turn = state.session_turn().lock().await;
            open(&state, pane).await
        };
        let (group, block) = match opened {
            Ok(Opened::Pane { group, block }) => (group, block),
            // The tab may still open, and then it needs the file.
            Ok(Opened::Unsure) => return Err(failed(UNCLEAR.into())),
            Err(no) => {
                let _ = fs::remove_file(&file);
                return Err(failed(no.1));
            }
        };
        appears(&state, &block).await;
        let say = match bring(&state, &block, None, true, "The session").await {
            Ok(elsewhere) => elsewhere.map(|no| no.1),
            Err(no) => Some(format!("{BACKGROUND} {}", no.1)),
        };
        Ok(HomeReply::Shown { group, say })
    });
    let lost = |_| Err(No::new(Refusal::Failed, UNCLEAR));
    opened.await.unwrap_or_else(lost)
}

/// Writes a command down for its tab, and removes what no tab has read.
fn keep(home: &Path, typed: &HomeRequest) -> io::Result<PathBuf> {
    let folder = home.join(".local/state/vapor/typed");
    for old in fs::read_dir(&folder).into_iter().flatten().flatten() {
        let changed = old.metadata().and_then(|file| file.modified());
        if changed.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > UNREAD)) {
            let _ = fs::remove_file(old.path());
        }
    }
    let file = folder.join(random());
    vapor_telemetry::fsutil::write_private_atomic(&file, &serde_json::to_vec(typed)?)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::carry_out;
    use crate::rex_link::tests::{Asked, FakeRex, groups, list, runs, tab, until, willing};
    use serde_json::{Value, json};
    use std::time::SystemTime;
    use vapor_proto::home::Rex;

    /// A Rex that opens the tab `b-new` in Vapor's group.
    fn opens(ask: &Value) -> Option<Value> {
        let mut reply = willing(ask)?;
        if ask["run"] == "open" {
            let mut groups = groups();
            let ours =
                json!({"id": "made-Sessions", "name": "Sessions", "tabs": [tab("w-9", "b-new")]});
            groups.as_array_mut().unwrap().push(ours);
            reply["layout"] = json!({ "groups": groups });
        }
        Some(reply)
    }

    fn typed(args: &[&str], folder: &str) -> HomeRequest {
        HomeRequest::Run {
            client: Client::Codex,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            folder: folder.into(),
        }
    }

    /// The file that the tab of the last request reads.
    fn file(asked: &Asked) -> PathBuf {
        let asked = list(asked);
        let open = asked.iter().rfind(|ask| ask["run"] == "open").unwrap();
        let command: Vec<String> = serde_json::from_value(open["command"].clone()).unwrap();
        let [.., rex, typed, file] = &command[..] else {
            panic!("{command:?}")
        };
        assert_eq!((&**rex, &**typed), ("rex", "typed"));
        file.into()
    }

    // [sessions.by-hand]
    #[tokio::test]
    async fn what_is_typed_elsewhere_opens_in_a_tab_with_the_same_words() {
        let fake = FakeRex::new();
        let state = fake.daemon();
        let rex = fake.serve(groups(), opens);
        until(&state, Rex::Connected).await;
        let folder = state.effective_home_dir();
        let request = typed(
            &["-m", "it's $HOME; `ls`\n\"now\" \\"],
            folder.to_str().unwrap(),
        );
        let reply = carry_out(&state, request.clone()).await;
        // No app is open.
        let stays = "The session is in the group \"Sessions\".";
        let shown = HomeReply::Shown {
            group: "made-Sessions".into(),
            say: Some(stays.into()),
        };
        assert_eq!(reply, shown);
        let asked = list(&rex);
        assert_eq!(runs(&asked), ["group", "open", "focus"]);
        let open = &asked[1];
        let pane = json!([open["folder"], open["title"], open["closes"]]);
        assert_eq!(pane, json!([folder, "", "never"]));
        assert_eq!(asked[2]["show"], true);
        // The words don't travel through Rex.
        let file = file(&rex);
        let kept = serde_json::from_slice::<HomeRequest>(&fs::read(&file).unwrap());
        assert_eq!(kept.unwrap(), request);

        // A later command removes what no tab has read for an hour, and nothing younger.
        let old = file.with_file_name("old");
        fs::write(&old, "").unwrap();
        let hours = Duration::from_secs(2 * 60 * 60);
        let was = fs::File::options().write(true).open(&old).unwrap();
        was.set_modified(SystemTime::now() - hours).unwrap();
        carry_out(&state, request).await;
        assert!(!old.exists() && file.exists());
    }

    #[tokio::test]
    async fn a_command_that_cant_open_leaves_nothing_behind() {
        let fake = FakeRex::new();
        let state = fake.daemon();
        let rex = fake.serve(groups(), |ask| {
            Some(match ask["run"].as_str() {
                Some("open") => json!({"no": "code=refused status=409"}),
                _ => willing(ask)?,
            })
        });
        until(&state, Rex::Connected).await;
        let home = state.effective_home_dir();
        let here = home.to_str().unwrap();
        let long = "x".repeat(vapor_core::dispatch::MAX_DIRECT_PROMPT_BYTES);
        for (request, words) in [
            (typed(&[], "api"), "There is no folder api."),
            (typed(&[], "/no/such"), "There is no folder /no/such."),
            // The words together, as the client gets them.
            (typed(&["-m", &long], here), "supports up to"),
            (typed(&[], here), "Rex couldn't open a pane"),
        ] {
            let HomeReply::Refused { why, say } = carry_out(&state, request).await else {
                panic!("{words}")
            };
            assert_eq!(why, Refusal::Failed, "{say}");
            assert!(say.contains(words), "{say}");
        }
        assert_eq!(runs(&list(&rex)), ["group", "open"]);
        let mut left = fs::read_dir(home.join(".local/state/vapor/typed")).unwrap();
        assert!(left.next().is_none());
    }

    // The terminal asks again after trouble with Rex. It must not open a second tab.
    #[tokio::test]
    async fn a_tab_that_may_be_open_is_no_trouble_with_rex() {
        for lost in ["open", "focus"] {
            let fake = FakeRex::new();
            let state = fake.daemon();
            let _rex = fake.serve(groups(), move |ask| {
                (ask["run"] != lost).then(|| opens(ask).unwrap())
            });
            until(&state, Rex::Connected).await;
            let home = state.effective_home_dir();
            match carry_out(&state, typed(&[], home.to_str().unwrap())).await {
                HomeReply::Refused { why, say } if lost == "open" => {
                    assert_eq!((why, &*say), (Refusal::Failed, UNCLEAR));
                }
                HomeReply::Shown { say: Some(say), .. } if lost == "focus" => {
                    assert!(say.starts_with(BACKGROUND), "{say}");
                }
                reply => panic!("{lost}: {reply:?}"),
            }
        }
    }
}

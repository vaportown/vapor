// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a person does with a login.

use super::{No, Reply, files};
use crate::rex_link::{self, Closes, NewPane, OurGroup};
use crate::state::{DaemonState, PROBE_REPLY_WAIT, RemoveAccountStateError};
use std::io;
use vapor_core::RemoveAccountError;
use vapor_proto::home::{Client, HomeReply, LoginAct, Refusal};
use vapor_proto::{AccountId, ClaimResetResponse, ClaimResetStatus};
use vapor_providers::codex_rpc::ClaimRequester;
use vapor_providers::model_cache;

pub(crate) async fn act(state: &DaemonState, id: String, act: LoginAct) -> Reply {
    if !matches!(act, LoginAct::KeepSeparate | LoginAct::Remove { .. }) {
        crate::home::connections::logins(state)?;
    }
    let id = AccountId(id);
    let row = state.account(&id).await.ok_or_else(gone)?;
    match act {
        // [usage.actions] An older screen can send this request during an update.
        LoginAct::Hold { .. } => {
            return Err(No::new(
                Refusal::Failed,
                "Vapor handles usage limits automatically. Reopen Usage to see the available actions.",
            ));
        }
        LoginAct::Resume => {
            let resumed = state.unhold_account(&id).await;
            resumed.map_err(unsaved)?.ok_or_else(gone)?;
        }
        LoginAct::ReadAgain => read_again(state, &id).await?,
        LoginAct::ClaimReset => claim(state, id).await?,
        // The command also makes a login of Antigravity the active one.
        LoginAct::SignIn | LoginAct::MakeActive => {
            let client = model_cache::client(row.provider).name();
            sign_in(state, format!("Sign in to {client}"), id.0).await?;
        }
        LoginAct::Share => files::change(state, id, true).await.map_err(unsaved)?,
        LoginAct::KeepSeparate => files::change(state, id, false).await.map_err(unsaved)?,
        LoginAct::Remove { anyway } => remove(state, &id, anyway).await?,
    }
    Ok(HomeReply::Done)
}

/// Opens the sign-in that adds a login of `client`.
pub(crate) async fn add(state: &DaemonState, client: Client) -> Reply {
    crate::home::connections::logins(state)?;
    let login = match client {
        Client::Claude => "claude",
        Client::Codex => "codex",
        Client::Antigravity => "antigravity",
        Client::OpenCode => {
            let say = "Run `vapor opencode login` in a terminal to connect OpenCode.";
            return Err(No::new(Refusal::Failed, say));
        }
    };
    sign_in(
        state,
        format!("Add a {} login", client.name()),
        login.into(),
    )
    .await?;
    Ok(HomeReply::Done)
}

fn gone() -> No {
    No::new(Refusal::Gone, "That login is gone.")
}

fn unsaved(error: io::Error) -> No {
    eprintln!("vapord: could not save a change of a login: {error}");
    No::new(Refusal::Failed, "Vapor couldn't save that. Try again.")
}

async fn read_again(state: &DaemonState, id: &AccountId) -> Result<(), No> {
    state.resets().look_again();
    let pass = state.probe_local_usage_shared(PROBE_REPLY_WAIT).await;
    was_read(pass, state.usage_trouble().all().remove(id))
}

/// `pass` says whether every login has answered, and `trouble` why this one's answer had no
/// limits.
fn was_read(pass: io::Result<bool>, trouble: Option<String>) -> Result<(), No> {
    let say = match (pass, trouble) {
        (Ok(true), None) => return Ok(()),
        (Ok(true), Some(why)) => format!("{why}."),
        (Ok(false), _) => "This takes a while. The row changes when it's done.".into(),
        (Err(error), _) => {
            eprintln!("vapord: could not read the logins: {error}");
            "Vapor couldn't read the logins. Try again.".into()
        }
    };
    Err(No::new(Refusal::Failed, say))
}

async fn claim(state: &DaemonState, id: AccountId) -> Result<(), No> {
    let state = state.clone();
    // A claim goes on when the screen that asked for it is gone.
    let claimed = crate::spawn_background(async move {
        let answer = state.claim_reset(&id, ClaimRequester::Person).await?;
        crate::events_v2::record_reset_claimed_by_person(&state, &answer);
        Ok::<_, io::Error>(answer)
    });
    was_claimed(
        claimed
            .await
            .unwrap_or_else(|end| Err(io::Error::other(end))),
    )
}

fn was_claimed(answer: io::Result<ClaimResetResponse>) -> Result<(), No> {
    let say = match answer {
        Ok(answer) => match answer.status {
            ClaimResetStatus::Restored | ClaimResetStatus::Submitted => return Ok(()),
            ClaimResetStatus::NotOffered => None,
            ClaimResetStatus::NotClaimed | ClaimResetStatus::Unavailable => {
                let page = answer.claim_url;
                let by_hand = page.map(|page| format!(" You can claim it on {page}."));
                answer.reason.map(|why| why + &by_hand.unwrap_or_default())
            }
        },
        Err(error) => {
            eprintln!("vapord: could not claim a reset: {error}");
            // The claim may have gone through, and a second one would use another reset.
            Some("Vapor couldn't tell what came of it. Read the login again first.".into())
        }
    };
    let none = || "No reset is on offer for this login.".into();
    Err(No::new(Refusal::Failed, say.unwrap_or_else(none)))
}

/// Opens the client's own sign-in in a pane, and brings that forward.
async fn sign_in(state: &DaemonState, title: String, login: String) -> Result<(), No> {
    let state = state.clone();
    let opened = crate::spawn_background(async move {
        let turn = state.session_turn().lock().await;
        crate::home::connections::logins(&state)?;
        let command = ["harness", "login", &login];
        let pane = NewPane {
            key: rex_link::random(),
            group: OurGroup::Sessions,
            title,
            folder: state.effective_home_dir().to_string_lossy().into_owned(),
            command: state
                .rex_client()
                .try_vapor_command(&command)
                .map_err(|why| No::new(Refusal::Failed, why))?,
            instead: None,
            closes: Closes::AfterSuccess,
        };
        let block = rex_link::open_sign_in(&state, login, pane).await?;
        drop(turn);
        rex_link::focus_sign_in(&state, &block).await
    });
    let failed = |_| Err(No::new(Refusal::Failed, "Vapor couldn't open the sign-in."));
    opened.await.unwrap_or_else(failed)
}

async fn remove(state: &DaemonState, id: &AccountId, anyway: bool) -> Result<(), No> {
    use RemoveAccountStateError::{Io, Ledger};
    match state.remove_account(id, anyway).await {
        Ok(_) => Ok(()),
        Err(Ledger(RemoveAccountError::NotFound)) => Err(gone()),
        Err(Ledger(RemoveAccountError::ActiveSessions(count))) => {
            let who = match count {
                1 => "A session is".to_owned(),
                count => format!("{count} sessions are"),
            };
            let say = format!("{who} using it. Remove it anyway?");
            Err(No::new(Refusal::InUse, say))
        }
        Err(Io(error)) => Err(unsaved(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::carry_out;
    use crate::home::usage::{read, tests::request};
    use crate::rex_link::tests::{FakeRex, groups, list, runs, tab, until, willing};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use vapor_proto::home::{Changed, HomeRequest, LoginState, Rex};

    /// A daemon with one login of Codex.
    async fn daemon(fake: &FakeRex) -> DaemonState {
        let state = fake.daemon();
        let login = json!({
            "id": "codex:a", "label": "a", "provider": "codex", "readiness": "ready",
            "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
        });
        let login = serde_json::from_value(login).unwrap();
        state.upsert_account(login).await.unwrap();
        state
    }

    async fn ask(state: &DaemonState, act: LoginAct) -> HomeReply {
        let id = "codex:a".into();
        carry_out(state, HomeRequest::Login { id, act }).await
    }

    fn refused(why: Refusal, say: &str) -> HomeReply {
        let say = say.into();
        HomeReply::Refused { why, say }
    }

    #[tokio::test]
    async fn a_person_can_resume_an_old_pause_but_cannot_create_one() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let shown = || read(&state).logins;
        let changed = || {
            shown()[0]
                .changed
                .clone()
                .map(|change| (change.what, change.by))
        };
        assert_eq!(changed(), None);
        let id = AccountId("codex:a".into());
        for until in [Some(DaemonState::now_secs() + 3_600), None] {
            let before = state.account(&id).await;
            let result = ask(&state, LoginAct::Hold { until }).await;
            assert!(matches!(result, HomeReply::Refused { .. }));
            assert_eq!(state.account(&id).await, before);
            state
                .hold_account_until(&id, super::super::DEFAULT_HOLD_REASON.into(), until)
                .await
                .unwrap();
            let reason = String::new();
            assert_eq!(shown()[0].state, LoginState::OnHold { until, reason });
            assert_eq!(ask(&state, LoginAct::Resume).await, HomeReply::Done);
            assert_eq!(changed(), Some((Changed::Resumed, None)));
        }
        // Nothing has read its limits.
        assert_eq!(shown()[0].state, LoginState::Unknown);

        let lease = state.acquire_lease(request(&state)).await.unwrap();
        assert!(lease.is_some());
        let in_use = "A session is using it. Remove it anyway?";
        let remove = |anyway| ask(&state, LoginAct::Remove { anyway });
        assert_eq!(remove(false).await, refused(Refusal::InUse, in_use));
        assert_eq!(shown().len(), 1);
        assert_eq!(remove(true).await, HomeReply::Done);
        assert!(shown().is_empty());
        let gone = refused(Refusal::Gone, "That login is gone.");
        assert_eq!(remove(true).await, gone);
        assert_eq!(ask(&state, LoginAct::Resume).await, gone);
    }

    #[tokio::test]
    async fn a_lost_sign_in_reply_reuses_the_opening_key_and_confirms_the_pane() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let first = fake.serve(groups(), |ask| {
            if ask["run"] == "open" {
                None
            } else {
                willing(ask)
            }
        });
        until(&state, Rex::Connected).await;
        let reconnect = async {
            until(&state, Rex::Connecting).await;
            let ours =
                json!({"id":"made-Sessions", "name":"Sessions", "tabs":[tab("w-9", "b-new")]});
            fake.serve(json!([groups()[0], ours]), |ask| {
                let mut reply = willing(ask)?;
                if ask["run"] == "focus" {
                    reply["done"]["shown"] = true.into();
                }
                Some(reply)
            })
        };
        let request = HomeRequest::AddLogin {
            client: Client::Claude,
        };
        let (reply, second) = tokio::join!(carry_out(&state, request), reconnect);
        assert_eq!(reply, HomeReply::Done);
        let first = first.lock().unwrap();
        let second = second.lock().unwrap();
        let original = first.iter().find(|ask| ask["run"] == "open").unwrap();
        let retry = second.iter().find(|ask| ask["run"] == "open").unwrap();
        assert!(original["key"].is_string());
        assert_eq!(original["key"], retry["key"]);
        assert_eq!(original["group"], retry["group"]);
        let focus = second.last().unwrap();
        assert_eq!(focus["run"], "focus");
        assert_eq!(focus["block"], "b-new");
    }

    #[tokio::test]
    async fn two_unclear_answers_never_send_the_person_to_an_unconfirmed_sign_in() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let rex = fake.serve(groups(), |ask| {
            if ask["run"] == "open" {
                Some(json!({"done":{}}))
            } else {
                willing(ask)
            }
        });
        until(&state, Rex::Connected).await;
        let reply = ask(&state, LoginAct::SignIn).await;
        assert!(
            matches!(reply, HomeReply::Refused { why: Refusal::Rex, ref say, .. }
            if say.contains("couldn't tell") && say.contains("sign-in")),
            "{reply:?}"
        );
        let asked = rex.lock().unwrap();
        let mut opens = asked.iter().filter(|ask| ask["run"] == "open");
        assert_eq!(opens.next().unwrap()["key"], opens.next().unwrap()["key"]);
        assert!(opens.next().is_none());
        assert!(!asked.iter().any(|ask| ask["run"] == "focus"));
    }

    #[tokio::test]
    async fn a_missing_program_refuses_sign_in_and_the_screen_before_asking_rex() {
        struct Missing;
        impl crate::rex_client::RexClient for Missing {
            fn try_vapor_command(&self, _: &[&str]) -> Result<Vec<String>, &'static str> {
                Err("Run vapor update.")
            }
        }
        let fake = FakeRex::new();
        let connected = fake.daemon();
        let rex = fake.serve(groups(), willing);
        until(&connected, Rex::Connected).await;
        let state = connected.clone().with_rex_client(Arc::new(Missing));
        let no = No::new(Refusal::Failed, "Run vapor update.");
        assert_eq!(
            sign_in(&state, "Sign in".into(), "claude".into()).await,
            Err(no.clone())
        );
        assert_eq!(rex_link::show(&state, None, false).await, Err(no));
        assert!(rex.lock().unwrap().is_empty());
    }

    /// A Rex that shows the pane of a sign-in.
    fn shows(ask: &Value) -> Option<Value> {
        let mut answer = willing(ask)?;
        if ask["run"] == "focus" {
            answer["done"]["shown"] = true.into();
        }
        if ask["run"] == "open" {
            let tabs = [tab("w-9", "b-new")];
            let ours = json!({"id": "made-Sessions", "name": "Sessions", "tabs": tabs});
            answer["layout"] = json!({"groups": [groups()[0], ours]});
        }
        Some(answer)
    }

    #[tokio::test]
    async fn a_second_press_goes_on_with_the_sign_in_that_waits() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let waits = Arc::new(AtomicBool::new(true));
        let now = Arc::clone(&waits);
        let rex = fake.serve(groups(), move |ask| {
            let mut answer = shows(ask)?;
            if ask["run"] == "look" {
                let inside = if now.load(Relaxed) { "vapor" } else { "ended" };
                answer["done"][inside] = true.into();
            }
            Some(answer)
        });
        until(&state, Rex::Connected).await;
        let opened = || {
            let asked = rex.lock().unwrap();
            let last = asked.last().unwrap();
            assert_eq!([&last["run"], &last["block"]], ["focus", "b-new"]);
            let opens = asked.iter().filter(|ask| ask["run"] == "open");
            opens.cloned().collect::<Vec<_>>()
        };
        for _ in 0..2 {
            assert_eq!(ask(&state, LoginAct::SignIn).await, HomeReply::Done);
            assert_eq!(opened().len(), 1);
        }
        // One that failed stays readable until the next one takes its place.
        waits.store(false, Relaxed);
        assert_eq!(ask(&state, LoginAct::SignIn).await, HomeReply::Done);
        let opened = opened();
        assert_eq!(opened.len(), 2);
        let failed = json!({"group": "made-Sessions", "block": "b-new"});
        assert_eq!(opened[1]["instead"], failed);
        assert_ne!(opened[1]["key"], opened[0]["key"]);
    }

    /// The sign-in runs in Rex, so a daemon that starts again finds it there.
    #[tokio::test]
    async fn a_restart_of_the_daemon_opens_no_second_sign_in() {
        let waits = |ask: &Value| {
            let mut answer = shows(ask)?;
            if ask["run"] == "look" {
                answer["done"]["vapor"] = true.into();
            }
            Some(answer)
        };
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        fake.serve(groups(), waits);
        until(&state, Rex::Connected).await;
        assert_eq!(ask(&state, LoginAct::SignIn).await, HomeReply::Done);

        let tabs = [tab("w-9", "b-new")];
        let ours = json!([{"id": "made-Sessions", "name": "Sessions", "tabs": tabs}]);
        // When Rex starts again, the sign-in ends, and what runs in its pane is the person's.
        let another = ("2001-09-10T00:00:00Z", ["open", "focus"]);
        for (started, does) in [(fake.started, ["look", "focus"]), another] {
            let mut later = fake.after_restart();
            later.started = started;
            let state = daemon(&later).await;
            let rex = later.serve(ours.clone(), waits);
            until(&state, Rex::Connected).await;
            assert_eq!(ask(&state, LoginAct::SignIn).await, HomeReply::Done);
            assert_eq!(runs(&list(&rex)), does);
        }
    }

    #[tokio::test]
    async fn a_sign_in_opens_in_a_pane_and_comes_forward() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let rex = fake.serve(groups(), shows);
        until(&state, Rex::Connected).await;
        let again = HomeRequest::Login {
            id: "codex:a".into(),
            act: LoginAct::SignIn,
        };
        let more = |client| HomeRequest::AddLogin { client };
        for (request, title, login) in [
            (again, "Sign in to Codex", "codex:a"),
            (more(Client::Claude), "Add a Claude login", "claude"),
        ] {
            rex.lock().unwrap().clear();
            assert_eq!(carry_out(&state, request).await, HomeReply::Done);
            let asked = rex.lock().unwrap().clone();
            let open = asked.iter().find(|ask| ask["run"] == "open").unwrap();
            assert_eq!(open["title"], title);
            assert_eq!(open["closes"], "after_success");
            let command: Vec<_> = open["command"].as_array().unwrap().iter().collect();
            assert_eq!(command[command.len() - 3..], ["harness", "login", login]);
            // The command refuses to run inside a session.
            assert!(!open["command"].to_string().contains("VAPOR_TASK_ID"));
            let last = asked.last().unwrap();
            assert_eq!(last["run"], "focus");
            assert_eq!(last["block"], "b-new");
        }
        let say = "Run `vapor opencode login` in a terminal to connect OpenCode.";
        let reply = carry_out(&state, more(Client::OpenCode)).await;
        assert_eq!(reply, refused(Refusal::Failed, say));
    }

    #[test]
    fn a_reading_that_failed_says_why() {
        let slow = "Claude Code took more than 20 seconds";
        assert_eq!(was_read(Ok(true), None), Ok(()));
        for (pass, words) in [
            (Ok(true), "Claude Code took more than 20 seconds."),
            (
                Ok(false),
                "This takes a while. The row changes when it's done.",
            ),
            (
                Err(io::Error::other("/private/path")),
                "Vapor couldn't read the logins. Try again.",
            ),
        ] {
            let no = No::new(Refusal::Failed, words);
            assert_eq!(was_read(pass, Some(slow.into())), Err(no));
        }
    }

    #[test]
    fn a_claim_that_gave_no_reset_says_why() {
        let answer = |status, reason: Option<&str>| ClaimResetResponse {
            account_id: AccountId("codex:a".into()),
            provider: vapor_proto::ProviderKind::Codex,
            status,
            reason: reason.map(Into::into),
            reason_code: None,
            claim_url: None,
            source: "native:codex".into(),
        };
        for status in [ClaimResetStatus::Restored, ClaimResetStatus::Submitted] {
            assert_eq!(was_claimed(Ok(answer(status, Some("Done.")))), Ok(()));
        }
        let none = "No reset is on offer for this login.";
        let first = "Use this login first.";
        for (status, reason, words) in [
            (ClaimResetStatus::NotOffered, Some("no_credit"), none),
            (ClaimResetStatus::NotClaimed, None, none),
            (ClaimResetStatus::NotClaimed, Some(first), first),
        ] {
            let no = No::new(Refusal::Failed, words);
            assert_eq!(was_claimed(Ok(answer(status, reason))), Err(no));
        }
        let mut changed = answer(ClaimResetStatus::NotClaimed, Some("The page has changed."));
        changed.claim_url = Some("https://example.test".into());
        let words = "The page has changed. You can claim it on https://example.test.";
        assert_eq!(was_claimed(Ok(changed)).unwrap_err().1, words);
        let lost = was_claimed(Err(io::Error::other("cancelled"))).unwrap_err();
        assert!(lost.1.starts_with("Vapor couldn't tell"), "{lost:?}");
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Use the screen's settings and the same request that changes them.

use crate::client::{self, VaporClient};
use crate::shared::label;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes};
use std::time::Duration;
use vapor_proto::home::{self as wire, HomeEvent, HomeReply, HomeRequest};
use vapor_proto::settings::{LocalChoice, Quality, QualityRow, Row, Setting, Settings};

const USAGE: &str =
    "Run `vapor settings` to list settings or `vapor settings claim-resets` to read one.
Use `vapor settings claim-resets off` to change it. Add `--json` for the whole list.
For default effort, use `vapor settings model-quality best` or
`vapor settings model-quality balanced`. A saved effort wins for its model.
Choose subscription models in Settings > New sessions or under [defaults]
in ~/.config/vapor/config.toml. Connections use their own models.";
const PERSON: &str =
    "Only you can change Vapor's settings from a terminal outside an agent session.";
const START: &str = "Vapor can't reach the daemon. Run `vapor daemon start`.";
const LOST: &str = "Vapor lost the reply. Run `vapor settings` to check the current values.";
const OLD: &str =
    "Vapor's service is older than this command. Restart it with `vapor daemon restart`.";
const WAIT: Duration = Duration::from_secs(30);

enum Action {
    List,
    Show(Setting),
    Switch(Setting, bool),
    Quality(Option<Quality>),
}

fn parse(args: &[String]) -> Result<(Action, bool), String> {
    let mut words = Vec::new();
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" if !json => json = true,
            word if !word.starts_with('-') => words.push(word),
            _ => return Err(USAGE.into()),
        }
    }
    let named =
        |name: &str| Setting::named(name).ok_or("Run `vapor settings` to see the setting names.");
    let action = match words.as_slice() {
        [] => Action::List,
        [Quality::NAME] => Action::Quality(None),
        [Quality::NAME, value] => Action::Quality(Some(
            Quality::named(value).ok_or("Use `best` or `balanced` for model-quality.")?,
        )),
        [name] => Action::Show(named(name)?),
        [name, value] => switch(named(name)?, value)?,
        _ => return Err(USAGE.into()),
    };
    Ok((action, json))
}

fn switch(setting: Setting, value: &str) -> Result<Action, String> {
    match value {
        "on" => Ok(Action::Switch(setting, true)),
        "off" => Ok(Action::Switch(setting, false)),
        _ => Err(format!("Use `on` or `off` for {}.", setting.name())),
    }
}

fn check(status: u16) -> Result<(), String> {
    match status {
        200 => Ok(()),
        403 => Err(PERSON.into()),
        404 | 426 => Err(OLD.into()),
        _ => Err(format!(
            "The daemon refused the settings request with error {status}."
        )),
    }
}

/// A session can inspect saved model names, but never the person's feed.
pub(super) async fn model_board(daemon: &VaporClient) -> Option<Box<wire::Home>> {
    if client::in_a_session() {
        return None;
    }
    // Only use the managed service's local credential with that service.
    let token = match daemon.bearer_token() {
        Some(explicit) => explicit.to_owned(),
        None => {
            client::local_person_home("Model choice").ok()?;
            client::local_actor_token(Some(PERSON)).ok()?
        }
    };
    tokio::time::timeout(Duration::from_secs(1), read(daemon, &token))
        .await
        .ok()?
        .ok()
}

// [prompt.default] [sessions.by-hand]
#[test]
fn a_fresh_codex_command_uses_the_same_choice_as_the_prompt() {
    use vapor_proto::home::{Effort, Family};
    let mut home = vapor_home::sample::busy();
    let level = |home: &wire::Home| {
        vapor_home::picker::client_start(home, wire::Client::Codex).and_then(|s| s.word())
    };
    assert_eq!(level(&home), Some(Effort::Persistent));
    home.choices.quality = Quality::Balanced;
    assert_eq!(level(&home), Some(Effort::Medium));
    home.choices.efforts.push((Family::Astra, Effort::High));
    assert_eq!(level(&home), Some(Effort::High));
    home.models.clear();
    assert_eq!(level(&home), None);
}

/// The feed stays open. Stop at the first complete line, even if more arrive together.
async fn read(daemon: &VaporClient, token: &str) -> Result<Box<wire::Home>, String> {
    let endpoint = daemon.endpoint().ok_or(START)?;
    let socket = client::local_stream(endpoint).await.map_err(|_| START)?;
    let mut sender = crate::http1::sender(socket).await.map_err(|_| LOST)?;
    let request = Request::get(format!("{}?format={}", wire::FEED, wire::FORMAT))
        .header("Host", endpoint.host_header())
        .header("Authorization", format!("Bearer {token}"))
        .header(wire::PROCESS, std::process::id())
        .body(
            Empty::<Bytes>::new()
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .map_err(|_| "Vapor couldn't open the settings request.")?;
    let reply = sender.send_request(request).await.map_err(|_| LOST)?;
    check(reply.status().as_u16())?;
    let mut body = Limited::new(reply.into_body(), 64 * 1024 * 1024);
    let mut line = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| LOST)?.into_data() else {
            continue;
        };
        if let Some(end) = data.iter().position(|b| *b == b'\n') {
            line.extend_from_slice(&data[..end]);
            return match serde_json::from_slice(&line) {
                Ok(HomeEvent::All(home)) if home.settings.rows.is_empty() => Err(OLD.into()),
                Ok(HomeEvent::All(home)) => Ok(home),
                _ => Err(LOST.into()),
            };
        }
        line.extend_from_slice(&data);
    }
    Err(LOST.into())
}

fn show(settings: &Settings, action: Action) -> Result<(), String> {
    let width = if settings.quality.is_some() { 8 } else { 3 };
    let line = |title: &str, value: &str, name: &str, note: Option<&str>| {
        println!("{title:<29}  {value:<width$}  {name}");
        if let Some(why) = note {
            println!("  {}", label(why));
        }
    };
    let switch = |row: &Row| {
        let value = if row.on { "on" } else { "off" };
        line(
            row.setting.label(),
            value,
            row.setting.name(),
            row.fixed.as_deref().or(row.note.as_deref()),
        );
    };
    let quality = |row: &QualityRow| {
        line(
            Quality::LABEL,
            row.value.label(),
            Quality::NAME,
            row.fixed.as_deref().or(row.note.as_deref()),
        );
    };
    match action {
        Action::List => {
            if let Some(row) = &settings.quality {
                quality(row);
            }
            for row in &settings.rows {
                switch(row);
            }
            if let Some(model) = &settings.local_model {
                line("Local model", &label(model), "vapor local", None);
            }
        }
        Action::Show(setting) | Action::Switch(setting, _) => {
            let row = settings.row(setting).ok_or(OLD)?;
            switch(row);
            if matches!(action, Action::Show(_)) && row.note.is_none() {
                println!("{}", setting.says());
            }
        }
        Action::Quality(requested) => {
            let row = settings.quality.as_ref().ok_or(OLD)?;
            quality(row);
            if requested.is_none() {
                println!("{}", row.value.says());
                let means = row.means(row.value);
                if !means.is_empty() {
                    println!("{}", label(means));
                }
            }
        }
    }
    Ok(())
}

async fn fetch_home() -> Result<Box<wire::Home>, String> {
    client::require_person_context("Settings").map_err(|_| PERSON)?;
    let token = client::local_actor_token(Some(PERSON))?;
    let daemon = VaporClient::local_from_env()?;
    tokio::time::timeout(WAIT, read(&daemon, &token))
        .await
        .map_err(|_| LOST)?
}

pub(super) async fn fetch_settings() -> Result<Settings, String> {
    Ok(fetch_home().await?.settings)
}

pub(super) async fn apply_home_set(
    to: std::collections::BTreeMap<Setting, bool>,
    local_model: Option<LocalChoice>,
) -> Result<Settings, String> {
    save(HomeRequest::Set {
        to,
        quality: None,
        local_model,
        confirm: false,
    })
    .await
}

async fn save(change: HomeRequest) -> Result<Settings, String> {
    client::require_person_context("Settings").map_err(|_| PERSON)?;
    let token = client::local_actor_token(Some(PERSON))?;
    let daemon = VaporClient::local_from_env()?;
    let body = serde_json::to_vec(&change).map_err(|e| e.to_string())?;
    let (status, reply) = daemon
        .v2_send("POST", wire::ACT, Some(&body), Some(&token), WAIT)
        .await?;
    check(status)?;
    match serde_json::from_slice(&reply) {
        Ok(HomeReply::Done) => {}
        Ok(HomeReply::Refused { say, .. }) => return Err(label(&say)),
        _ => return Err(LOST.into()),
    }
    let home = tokio::time::timeout(WAIT, read(&daemon, &token))
        .await
        .map_err(|_| LOST)??;
    Ok(home.settings)
}

pub(super) async fn run(args: &[String]) -> Result<i32, String> {
    if matches!(args, [flag] if matches!(flag.as_str(), "-h" | "--help")) {
        println!("{USAGE}");
        return Ok(0);
    }
    client::require_person_context("Settings").map_err(|_| PERSON)?;
    let (action, json) = parse(args)?;
    let settings = match action {
        Action::Switch(setting, on) => {
            // Only the feed checks the screen format. Verify the setting
            // before an older service can apply a change we cannot read back.
            fetch_settings().await?.row(setting).ok_or(OLD)?;
            apply_home_set([(setting, on)].into(), None).await?
        }
        Action::Quality(Some(quality)) => {
            // An older service accepts Set but clears saved models. Read the
            // current format first and send only the revision we saw. A service
            // replaced between requests cannot mistake this edit for Set.
            let home = fetch_home().await?;
            let row = home.settings.quality.as_ref().ok_or(OLD)?;
            if let Some(why) = &row.fixed {
                return Err(label(why));
            }
            save(HomeRequest::ChangeDefault {
                revision: home.choices.personal.revision,
                edit: wire::DefaultEdit::Effort { quality },
            })
            .await?
        }
        _ => fetch_settings().await?,
    };
    if let Action::Show(setting) | Action::Switch(setting, _) = action
        && settings.row(setting).is_none()
    {
        return Err(OLD.into());
    }
    // Verify the value the service reports after the edit.
    if let Action::Quality(requested) = action {
        let row = settings.quality.as_ref().ok_or(OLD)?;
        if requested.is_some_and(|value| value != row.value) {
            return Err(OLD.into());
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string(&settings).map_err(|e| e.to_string())?
        );
    } else {
        show(&settings, action)?;
    }
    Ok(0)
}

#[test]
fn root_help_names_each_setting_and_its_values() {
    // The documentation checker needs literal names in the usage lines.
    let help = crate::embedded_text::help().unwrap();
    let usage = help
        .lines()
        .filter_map(|line| line.strip_prefix("  vapor settings "))
        .filter_map(|line| line.split_once(' '));
    let listed = |name: &str, values: &str| {
        usage
            .clone()
            .any(|(names, rest)| names.split('|').any(|word| word == name) && rest.contains(values))
    };
    for setting in Setting::ALL {
        assert!(
            listed(setting.name(), "on|off"),
            "missing {}",
            setting.name()
        );
    }
    assert!(listed(Quality::NAME, "best|balanced"));
}

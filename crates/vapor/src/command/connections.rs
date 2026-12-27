// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Inspect configured destinations offline. Only a person can add or bind one.

use crate::{client, shared::label};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::fmt::Write;
use std::path::Path;
use vapor_proto::ProviderKind;
use vapor_proto::connection::{Connection, Selection};
use vapor_providers::connections::{self, Catalog, Edit};

const HELP: &str = r#"Choose a connection without a subscription.

  vapor connections list
  vapor connections show ID
  vapor connections add ID --source SOURCE --model MODEL --payer LABEL [options]
  vapor connections remove ID
  vapor connections bind ID [DIR]
  vapor connections unbind [DIR]

  vapor connections add work --source codex-api --model gpt-5 --payer Work --credential-env WORK_API_KEY
  vapor connections show work
  vapor codex --connection work

Use the variable name with --credential-env. Keep its value outside Vapor.
The payer label describes your setup. Vapor doesn't verify a bill or test the service.

Sources and options
  codex-api, claude-api, agy-gemini   --credential-env NAME
  codex-provider                     --credential-env NAME --endpoint URL --provider NAME
  claude-gateway                     --credential-env NAME --endpoint URL
  foundry                            --credential-env NAME --project RESOURCE
  bedrock                            --cloud-profile NAME --location REGION
  vertex, agy-adc                    --project ID --location REGION [--credential-env NAME]

For Vertex and Antigravity ADC, the variable names a credentials file.
Antigravity uses a quota project in that file ahead of --project.
For agy-adc, --location takes global, us, or eu.
Use --profile NAME to choose a private profile within this connection.
Add --json to read the result as JSON.

Binding a folder selects the connection for new sessions there and below it.
Without DIR, bind and unbind use the current folder. The closest binding wins.
Sessions stay on the chosen connection. Unbind each folder before removing it.
The administrator's /etc/vapor/connections.json takes precedence over your
~/.config/vapor/connections.json."#;
const USAGE: &str = "Run `vapor connections --help` for the commands and options.";
const PERSON: &str =
    "Only you can change connections. Run this command in a terminal outside an agent session.";

enum Action {
    Read(Option<String>),
    Change(Box<Edit>),
}

fn parse(args: &[String]) -> Result<(Action, bool), String> {
    let mut words = Vec::new();
    let mut fields = Map::new();
    let mut json = false;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--json" && !json {
            json = true;
        } else if let Some(flag) = arg.strip_prefix("--") {
            let (flag, value) = match flag.split_once('=') {
                Some(pair) => pair,
                None => (flag, args.next().ok_or(USAGE)?),
            };
            if flag.contains('_')
                || flag == "id"
                || value.is_empty()
                || value.starts_with('-')
                || fields
                    .insert(flag.replace('-', "_"), Value::String(value.into()))
                    .is_some()
            {
                return Err(USAGE.into());
            }
        } else if arg.starts_with('-') || arg.is_empty() {
            return Err(USAGE.into());
        } else {
            words.push(arg);
        }
    }
    let action = match words.as_slice() {
        ["add", id] => {
            fields.insert("id".into(), Value::String((*id).into()));
            let connection: Connection = serde_json::from_value(Value::Object(fields)).map_err(|_| {
                "Use --source, --model, --payer, and the options listed for that source in `vapor connections --help`."
            })?;
            Action::Change(Box::new(Edit::Add(connection)))
        }
        _ if !fields.is_empty() => return Err(USAGE.into()),
        [] | ["list"] => Action::Read(None),
        ["show", id] => Action::Read(Some((*id).into())),
        ["remove", id] => Action::Change(Box::new(Edit::Remove((*id).into()))),
        ["bind", id, dir @ ..] if dir.len() <= 1 => Action::Change(Box::new(Edit::Bind {
            id: (*id).into(),
            path: dir.first().copied().unwrap_or(".").into(),
        })),
        ["unbind", dir @ ..] if dir.len() <= 1 => Action::Change(Box::new(Edit::Unbind(
            dir.first().copied().unwrap_or(".").into(),
        ))),
        _ => return Err(USAGE.into()),
    };
    Ok((action, json))
}

// Keep credential references, launch profiles, and private endpoints out of JSON.
#[derive(Serialize)]
struct Entry<'a> {
    #[serde(flatten)]
    selection: Selection,
    client: ProviderKind,
    switching: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    projects: Option<Vec<&'a Path>>,
}

fn preview(
    catalog: &Catalog,
    id: Option<&str>,
    json: bool,
    person: bool,
) -> Result<String, String> {
    let mut entries = Vec::new();
    let mut output = String::new();
    if catalog.managed {
        output.push_str("Your administrator manages these connections.\n");
    }
    for bound in &catalog.connections {
        let connection = &bound.connection;
        if id.is_some_and(|wanted| wanted != connection.id) {
            continue;
        }
        let entry = Entry {
            selection: bound.selection(),
            client: connection.source.provider(),
            switching: "pinned",
            projects: person.then(|| {
                catalog
                    .projects
                    .iter()
                    .filter_map(|(path, id)| (id == &connection.id).then_some(path.as_path()))
                    .collect()
            }),
        };
        if !json {
            let client = match entry.client {
                ProviderKind::Claude => "Claude Code",
                ProviderKind::Codex => "Codex",
                ProviderKind::Antigravity => "Antigravity",
            };
            let source = json!(connection.source);
            let _ = writeln!(
                output,
                "{}  {client}  {}  {}  Payer {}  Pinned",
                connection.id,
                source.as_str().unwrap_or_default(),
                connection.model,
                connection.payer
            );
            if id.is_some() {
                if person {
                    for (title, value) in [
                        ("Endpoint", &connection.endpoint),
                        ("Provider", &connection.provider),
                        ("Project", &connection.project),
                        ("Location", &connection.location),
                    ] {
                        if let Some(value) = value {
                            let _ = writeln!(output, "  {title:<10} {}", label(value));
                        }
                    }
                }
                if connection.source == vapor_proto::connection::Source::AgyAdc {
                    output.push_str(
                        "  Antigravity uses the quota project in the ADC file when present.\n",
                    );
                }
                let _ = writeln!(output, "  Revision   {}", entry.selection.revision);
                output.push_str("  The payer is a label. Vapor hasn't verified billing or tested the service.\n");
            }
            for path in entry.projects.iter().flatten() {
                let _ = writeln!(output, "  Folder     {}", label(&path.to_string_lossy()));
            }
        }
        entries.push(entry);
    }
    if id.is_some() && entries.is_empty() {
        return Err(
            "Unknown connection. Run `vapor connections list` to see the available names.".into(),
        );
    }
    if json {
        return Ok(if id.is_some() {
            json!({"managed": catalog.managed, "connection": entries[0]})
        } else {
            json!({"managed": catalog.managed, "connections": entries})
        }
        .to_string());
    }
    if entries.is_empty() {
        output.push_str(if catalog.managed {
            "No connections available. Ask your administrator to add one."
        } else {
            "No connections configured. Run `vapor connections --help` to add one."
        });
    }
    Ok(output.trim_end().into())
}

fn execute(home: &Path, action: Action, json: bool, person: bool) -> Result<String, String> {
    match action {
        Action::Read(id) => preview(&connections::read(home)?, id.as_deref(), json, person),
        Action::Change(_) if !person => Err(PERSON.into()),
        Action::Change(change) => {
            let message = match &*change {
                Edit::Add(_) => "Added connection",
                Edit::Remove(_) => "Removed connection. The client profile stays on this computer.",
                Edit::Bind { .. } => "Bound folder to",
                Edit::Unbind(_) => {
                    "Removed this folder's binding. A parent folder's binding can apply."
                }
            };
            let selection = connections::edit(home, *change)?;
            if json {
                Ok(json!({"changed": true, "selection": selection}).to_string())
            } else if let Some(selection) = selection {
                Ok(format!(
                    "{message} {}. Model {}. Payer {}. Switching stays off.",
                    selection.id, selection.model, selection.payer
                ))
            } else {
                Ok(message.into())
            }
        }
    }
}

pub(super) fn run(args: Vec<String>) -> Result<i32, String> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
        || args == ["help"]
    {
        println!("{HELP}");
        return Ok(0);
    }
    let (action, json) = parse(&args)?;
    let home = vapor_os::paths::local_client_home().ok_or("Set HOME to your home folder.")?;
    let person = !client::in_a_session() && std::env::var_os(client::AUTH_TOKEN_ENV).is_none();
    println!("{}", execute(&home, action, json, person)?);
    Ok(0)
}

#[cfg(test)]
mod tests;

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Inspect configured destinations offline. Only a person can add or bind one.

use crate::{client, shared::label};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::fmt::Write;
use std::io::{self, IsTerminal};
use std::path::Path;
use vapor_proto::ProviderKind;
use vapor_proto::connection::{Connection, Selection};
use vapor_providers::connections::{self, Catalog, Edit};

mod setup;

const HELP: &str = r#"Use an API key or cloud profile with Codex, Claude Code, or Antigravity.

  vapor connections here         Check what this folder requires
  vapor connections list         See saved connections
  vapor connections add          Set one up step by step
  vapor connections show NAME    Check its client, model, and payer label

These commands work offline. Saving a connection leaves your logins alone.
Vapor can switch subscription logins at a limit. It never switches to a
saved connection. Connections start on your chosen model and can incur charges.

Start one session in this terminal with the matching client
  vapor codex --connection work
  vapor claude --connection NAME
  vapor agy --connection NAME

Require a connection for new sessions in a folder and its subfolders
  vapor connections bind NAME [DIR]
  vapor connections unbind [DIR]
  vapor connections remove NAME

Without DIR, use the current folder. The closest binding wins. Other clients
and connections stop before launch. Unbind each folder before removing a name.

Set up without prompts
  vapor connections add work --source codex-api --model gpt-5 --payer Work \
    --credential-env WORK_API_KEY

Use the variable name only. Keep the key in your credential manager.
Choose a model your provider offers. Only the provider can confirm billing.

Sources and options
  codex-api, claude-api, agy-gemini   --credential-env NAME
  codex-provider                     --credential-env NAME --endpoint URL
                                     --provider NAME
  claude-gateway                     --credential-env NAME --endpoint URL
  foundry                            --credential-env NAME --project RESOURCE
  bedrock                            --cloud-profile NAME --location REGION
  vertex, agy-adc                    --project ID --location REGION
                                     [--credential-env NAME]

For Vertex and Antigravity ADC, the variable names a credentials file.
Antigravity uses a quota project in that file ahead of --project.
For agy-adc, --location takes global, us, or eu.
Use --profile NAME to choose a private profile within this connection.
Add --json to a noninteractive command for structured output.
The administrator's /etc/vapor/connections.json replaces your personal
~/.config/vapor/connections.json."#;
const USAGE: &str = "Run `vapor connections --help` for the commands and options.";
const PERSON: &str =
    "Only you can change connections. Run this command in a terminal outside an agent session.";

enum Action {
    Here,
    Setup,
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
        ["here"] => Action::Here,
        ["add"] if !json => Action::Setup,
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

fn client_name(client: ProviderKind) -> &'static str {
    match client {
        ProviderKind::Claude => "Claude Code",
        ProviderKind::Codex => "Codex",
        ProviderKind::Antigravity => "Antigravity",
    }
}

fn launch(client: ProviderKind) -> &'static str {
    match client {
        ProviderKind::Claude => "vapor claude",
        ProviderKind::Codex => "vapor codex",
        ProviderKind::Antigravity => "vapor agy",
    }
}

// Use the same physical folder lookup as launch. Never infer a subscription
// or a running session's payer from an unbound folder.
fn here(catalog: &Catalog, cwd: &Path, json: bool, person: bool) -> Result<String, String> {
    let binding = connections::project_binding(&catalog.projects, cwd)?;
    let mut output = String::new();
    if catalog.managed {
        output.push_str("Your administrator manages these connections.\n");
    }
    let Some((folder, id)) = binding else {
        if json {
            return Ok(json!({"managed":catalog.managed, "connection":null, "command":null, "inherited":false}).to_string());
        }
        output.push_str("This folder has no required connection.\nUse your usual login or choose a connection for one session.");
        if !catalog.connections.is_empty() {
            output.push_str("\nRun `vapor connections list` to see your choices.");
        } else if !catalog.managed && person {
            output.push_str("\nRun `vapor connections add` to set one up.");
        }
        return Ok(output);
    };
    let bound = catalog
        .connections
        .iter()
        .find(|b| b.connection.id == id)
        .ok_or("The required connection is missing. Run `vapor connections list`.")?;
    let connection = &bound.connection;
    let client = connection.source.provider();
    let command = launch(client);
    let inherited = folder != cwd;
    if json {
        let entry = Entry {
            selection: bound.selection(),
            client,
            switching: "pinned",
            projects: None,
        };
        return Ok(json!({"managed":catalog.managed, "connection":entry, "command":command, "inherited":inherited}).to_string());
    }
    let _ = writeln!(
        output,
        "This folder requires {id} for new sessions.\n  {} · {} · Payer label {} · No automatic switching",
        client_name(client),
        connection.model,
        connection.payer
    );
    if person {
        let _ = writeln!(
            output,
            "  {} {}",
            if inherited {
                "Inherited from"
            } else {
                "Bound at"
            },
            label(&folder.to_string_lossy())
        );
    }
    let _ = write!(
        output,
        "Start here with `{command}`. Other clients and connections are blocked."
    );
    if !catalog.managed && person {
        output.push_str(if inherited {
            "\nTo remove the requirement, run `vapor connections unbind` in the parent folder shown above."
        } else {
            "\nTo remove this binding, run `vapor connections unbind`."
        });
    }
    Ok(output)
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
            let client = client_name(entry.client);
            let source = json!(connection.source);
            let _ = writeln!(
                output,
                "{}  {client}  {}  {}  Payer label {}  No automatic switching",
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
                output.push_str(
                    "  Only your provider can confirm billing. Vapor hasn't tested access.\n",
                );
                let _ = writeln!(
                    output,
                    "  For one session, run `{} --connection {}` in a folder that allows it.",
                    launch(entry.client),
                    connection.id
                );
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
        } else if person {
            "No connections configured. Run `vapor connections add` to set one up."
        } else {
            "No connections configured. The person can run `vapor connections add` in their terminal."
        });
    } else if id.is_none() {
        output.push_str("Run `vapor connections here` to check this folder or `vapor connections show NAME` for a start command.");
    }
    Ok(output.trim_end().into())
}

fn execute(home: &Path, action: Action, json: bool, person: bool) -> Result<String, String> {
    match action {
        Action::Read(id) => preview(&connections::read(home)?, id.as_deref(), json, person),
        Action::Here => here(
            &connections::read(home)?,
            &std::env::current_dir().map_err(|_| "Open an accessible folder.")?,
            json,
            person,
        ),
        Action::Change(_) | Action::Setup if !person => Err(PERSON.into()),
        Action::Setup => {
            if connections::read(home)?.managed {
                return Err("Your administrator manages connections. Run `vapor connections list` to see your choices.".into());
            }
            if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                return Err("Use an interactive terminal for setup or see `vapor connections --help` for flags.".into());
            }
            let Some(connection) = setup::ask(io::stdin().lock(), io::stdout().lock())? else {
                return Ok("Canceled. Nothing saved.".into());
            };
            execute(
                home,
                Action::Change(Box::new(Edit::Add(connection))),
                false,
                person,
            )
        }
        Action::Change(change) => {
            let adding = matches!(*change, Edit::Add(_));
            let message = match &*change {
                Edit::Add(_) => "Added connection",
                Edit::Remove(_) => "Removed connection. The client profile stays on this computer.",
                Edit::Bind { .. } => "Bound folder to",
                Edit::Unbind(_) => {
                    "Removed this folder's binding. Run `vapor connections here` there to check for a parent binding."
                }
            };
            let selection = connections::edit(home, *change)?;
            if json {
                Ok(json!({"changed": true, "selection": selection}).to_string())
            } else if let Some(selection) = selection {
                let id = selection.id;
                let command = launch(selection.source.provider());
                let next = if adding {
                    format!(
                        "For one session, run `{command} --connection {id}`. Folder settings are unchanged."
                    )
                } else {
                    format!(
                        "Run `{command}` there. Other clients and connections are blocked in that folder and its subfolders unless a closer binding applies."
                    )
                };
                Ok(format!(
                    "{message} {id}. Model {}. Payer label {}. No automatic switching.\n{next}",
                    selection.model, selection.payer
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

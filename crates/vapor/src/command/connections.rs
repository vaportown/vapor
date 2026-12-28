// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Check new starts offline. Only the person can change a connection or default.

use crate::{client, shared::label};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::io::{self, IsTerminal};
use std::path::Path;
use vapor_proto::ProviderKind;
use vapor_proto::connection::{Bound, Connection, Selection};
use vapor_providers::connections::{self, Catalog, Decision, Edit};

mod setup;

const HELP: &str = r#"Use an API key or cloud profile with Codex, Claude Code, or Antigravity.

  vapor connections here         Check what each client would use here
  vapor connections list         See saved connections
  vapor connections add          Set one up step by step
  vapor connections show NAME    Check its client, model, and payer label

These commands work offline. Saving a connection leaves your logins alone.
Vapor can switch subscription logins at a limit. It never switches to a
saved connection. Connections start on your chosen model and can incur charges.

Start one session with the matching client
  vapor codex --connection work
  vapor claude --connection NAME
  vapor agy --connection NAME
  vapor codex --subscription

A connection opens in this terminal. Use --subscription with any of
the three clients to use a login once.
Choose either --subscription or --connection NAME. A folder rule takes
priority. If your administrator requires connections, logins are unavailable.

Remember a connection for its client across folders
  vapor connections default work
  vapor connections forget codex

After saving work for Codex, vapor codex uses it in folders without a rule.
Your administrator's default takes priority over yours. Check the payer
label before starting. Use codex, claude, or agy with forget to remove
your preference. Other clients and folder rules keep their settings.

Require a connection for new sessions in a folder and its subfolders
  vapor connections bind NAME [DIR]
  vapor connections unbind [DIR]
  vapor connections remove NAME

Without DIR, use the current folder. The closest binding wins. Other clients
and connections stop before launch. Before removing a name, forget its
default and unbind any folders that require it.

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
    Default(String),
    Forget(ProviderKind),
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
        ["default", id] => Action::Default((*id).into()),
        ["forget", name] => Action::Forget(
            CLIENTS
                .into_iter()
                .find(|&client| client_key(client) == *name)
                .ok_or("Use `vapor connections forget` with codex, claude, or agy.")?,
        ),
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
    default: Option<Route>,
    #[serde(skip_serializing_if = "Option::is_none")]
    projects: Option<Vec<&'a Path>>,
}

const CLIENTS: [ProviderKind; 3] = [
    ProviderKind::Codex,
    ProviderKind::Claude,
    ProviderKind::Antigravity,
];

fn client_key(client: ProviderKind) -> &'static str {
    match client {
        ProviderKind::Antigravity => "agy",
        _ => client.as_str(),
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Route {
    Folder,
    AdminDefault,
    PersonalDefault,
    Login,
    Choose,
    Unavailable,
    Stale,
    Blocked,
}

impl Entry<'_> {
    fn new(catalog: &Catalog, bound: &Bound) -> Self {
        let selection = bound.selection();
        let client = selection.source.provider();
        let default = catalog
            .policy
            .defaults
            .get(&client)
            .filter(|d| d.matches(&selection))
            .map(|d| {
                if d.admin {
                    Route::AdminDefault
                } else {
                    Route::PersonalDefault
                }
            });
        Self {
            selection,
            client,
            switching: "pinned",
            default,
            projects: None,
        }
    }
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

#[derive(Serialize)]
struct Start {
    route: Route,
    connection: Option<Entry<'static>>,
    command: Option<&'static str>,
}

// A null top-level connection means there is no folder binding. A client can
// nevertheless require an explicit choice, use a default, or be unavailable.
fn starts(
    catalog: &Catalog,
    cwd: &Path,
    required: Option<&Bound>,
) -> Result<BTreeMap<&'static str, Start>, String> {
    let mut clients = BTreeMap::new();
    for client in CLIENTS {
        let (route, connection) = match required {
            Some(bound) if bound.connection.source.provider() == client => {
                (Route::Folder, Some(Entry::new(catalog, bound)))
            }
            Some(_) => (Route::Blocked, None),
            None => match catalog.decide(cwd, client, None)? {
                Decision::Default(bound) => {
                    let entry = Entry::new(catalog, bound);
                    let route = entry
                        .default
                        .ok_or("The default changed. Run `vapor connections here` again.")?;
                    (route, Some(entry))
                }
                Decision::Login => (Route::Login, None),
                Decision::Choose => (Route::Choose, None),
                Decision::Unavailable => (Route::Unavailable, None),
                Decision::Stale => (Route::Stale, None),
                Decision::Folder(_) | Decision::Explicit(_) => {
                    return Err("The folder changed. Run `vapor connections here` again.".into());
                }
            },
        };
        let command =
            (connection.is_some() || matches!(route, Route::Login)).then(|| launch(client));
        clients.insert(
            client_key(client),
            Start {
                route,
                connection,
                command,
            },
        );
    }
    Ok(clients)
}

fn policy_note(catalog: &Catalog) -> String {
    if catalog.policy.connections_only {
        "Your administrator requires connections. Subscriptions are unavailable.\n".into()
    } else if catalog.policy.managed {
        "Your administrator manages these connections.\n".into()
    } else {
        String::new()
    }
}

fn stale_message(client: ProviderKind) -> String {
    format!(
        "Your {} default changed or is unavailable. Review the list or run `vapor connections forget {}`.",
        client_name(client),
        client_key(client)
    )
}

// Use the same physical folder lookup as launch. Never infer a subscription
// or a running session's payer from an unbound folder.
fn here(catalog: &Catalog, cwd: &Path, json: bool, person: bool) -> Result<String, String> {
    let binding = connections::project_binding(&catalog.projects, cwd)?;
    let mut output = policy_note(catalog);
    let Some((folder, id)) = binding else {
        let clients = starts(catalog, cwd, None)?;
        if json {
            return Ok(json!({
                "managed": catalog.policy.managed, "connections_only": catalog.policy.connections_only,
                "connection": null, "command": null, "inherited": false, "clients": clients,
            })
            .to_string());
        }
        output.push_str(if catalog.policy.connections_only {
            "No folder rule applies here."
        } else {
            "This folder has no required connection."
        });
        if catalog.policy.connections_only || !catalog.policy.defaults.is_empty() {
            for client in CLIENTS {
                let start = &clients[client_key(client)];
                let _ = write!(output, "\n  {}  ", launch(client));
                match &start.connection {
                    Some(entry) => {
                        let by = if matches!(start.route, Route::AdminDefault) {
                            "Team default"
                        } else {
                            "Your default"
                        };
                        let selected = &entry.selection;
                        let _ = write!(
                            output,
                            "{} · {} · Payer label {} · {by}",
                            selected.id, selected.model, selected.payer
                        );
                    }
                    None => match start.route {
                        Route::Login => output.push_str("Subscription login, if available"),
                        Route::Choose => {
                            output.push_str("Choose a connection with --connection NAME")
                        }
                        Route::Unavailable => {
                            output.push_str("No approved connection. Ask your administrator.")
                        }
                        Route::Stale => output.push_str(&stale_message(client)),
                        _ => {
                            return Err(
                                "The folder changed. Run `vapor connections here` again.".into()
                            );
                        }
                    },
                }
            }
            if !catalog.policy.connections_only {
                output.push_str("\nFor one session, use --subscription or --connection NAME.");
            }
        } else {
            output.push_str("\nUse your usual login or choose a connection for one session.");
        }
        if !catalog.connections.is_empty() {
            output.push_str("\nRun `vapor connections list` to see your choices.");
        } else if !catalog.policy.managed && person {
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
        let clients = starts(catalog, cwd, Some(bound))?;
        return Ok(json!({
            "managed": catalog.policy.managed, "connections_only": catalog.policy.connections_only,
            "connection": Entry::new(catalog, bound), "command": command,
            "inherited": inherited, "clients": clients,
        })
        .to_string());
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
    if !catalog.policy.managed && person {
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
    let mut output = policy_note(catalog);
    for bound in &catalog.connections {
        let connection = &bound.connection;
        if id.is_some_and(|wanted| wanted != connection.id) {
            continue;
        }
        let entry = Entry {
            projects: person.then(|| {
                catalog
                    .projects
                    .iter()
                    .filter_map(|(path, id)| (id == &connection.id).then_some(path.as_path()))
                    .collect()
            }),
            ..Entry::new(catalog, bound)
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
            if let Some(default) = entry.default {
                if matches!(default, Route::AdminDefault) {
                    let _ = writeln!(
                        output,
                        "  Your administrator chose this as the {client} default."
                    );
                } else {
                    let _ = writeln!(
                        output,
                        "  Your {client} default. To undo, run `vapor connections forget {}`.",
                        client_key(entry.client)
                    );
                }
            }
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
                if person && entry.default.is_none() && catalog.policy.can_remember(entry.client) {
                    let _ = writeln!(
                        output,
                        "  To remember it for {client}, run `vapor connections default {}`.",
                        connection.id
                    );
                }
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
    let stale: Vec<_> = CLIENTS
        .into_iter()
        .filter(|client| {
            catalog.policy.defaults.get(client).is_some_and(|d| d.stale)
                && (id.is_none() || entries.first().is_some_and(|entry| entry.client == *client))
        })
        .collect();
    if json {
        let stale: Vec<_> = stale.into_iter().map(client_key).collect();
        return Ok(if id.is_some() {
            json!({
                "managed": catalog.policy.managed, "connections_only": catalog.policy.connections_only,
                "connection": entries[0], "stale_defaults": stale,
            })
        } else {
            json!({
                "managed": catalog.policy.managed, "connections_only": catalog.policy.connections_only,
                "connections": entries, "stale_defaults": stale,
            })
        }
        .to_string());
    }
    for client in stale {
        let _ = writeln!(output, "{}", stale_message(client));
    }
    if entries.is_empty() {
        output.push_str(if catalog.policy.managed {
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
        Action::Change(_) | Action::Setup | Action::Default(_) | Action::Forget(_) if !person => {
            Err(PERSON.into())
        }
        Action::Default(id) => {
            let catalog = connections::read(home)?;
            let selected = catalog
                .connections
                .iter()
                .find(|b| b.connection.id == id)
                .ok_or(
                    "Unknown connection. Run `vapor connections list` to see the available names.",
                )?
                .selection();
            connections::set_default(home, &selected)?;
            let client = selected.source.provider();
            if json {
                return Ok(json!({
                    "changed": true, "client": client_key(client), "selection": selected, "scope": "personal",
                }).to_string());
            }
            Ok(format!(
                "Your {} default is {id}. Model {}. Payer label {}.\n`{}` uses it for new sessions in folders without a required connection.\nTo undo, run `vapor connections forget {}`.",
                client_name(client),
                selected.model,
                selected.payer,
                launch(client),
                client_key(client)
            ))
        }
        Action::Forget(client) => {
            connections::forget_default(home, client)?;
            if json {
                return Ok(json!({
                    "changed": true, "client": client_key(client), "selection": null, "scope": "personal",
                }).to_string());
            }
            Ok(format!(
                "Forgot your {} default. Connections and folder rules are unchanged.\nRun `vapor connections here` to check what starts next.",
                client_name(client)
            ))
        }
        Action::Setup => {
            if connections::read(home)?.policy.managed {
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
                        "For one session, run `{command} --connection {id}`. Folder settings are unchanged.\nTo remember it for {}, run `vapor connections default {id}`.",
                        client_name(selection.source.provider())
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

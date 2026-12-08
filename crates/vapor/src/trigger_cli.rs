//! `vapor trigger`: write, list, fire, and test triggers on this host's daemon.
use crate::VaporClient;
use serde_json::{Value, json};
use std::time::Duration;

const HELP: &str = "Run actions when events happen on this host.

  vapor trigger add <name> --on <type> [--match <json>] [--trust <mark>]...
                    (--emit <name> [--data <json>] | --notify <title>)...
                    [--overlap coalesce|skip|parallel:<n>] [--reentrant] [--disabled]
  vapor trigger add --file <definition.json> [--disabled]
  vapor trigger ls [--json]
  vapor trigger show <trigger>
  vapor trigger rm <trigger>
  vapor trigger enable <trigger>
  vapor trigger disable <trigger>
  vapor trigger fire <trigger> [--id <request-id>]
  vapor trigger test <trigger> --event <seq>
  vapor trigger firings <trigger> [--limit <n>] [--json]

A trigger fires when an event of its type is recorded and matches its --match
pattern, a JSON object over the event's data, as in '{\"exit_code\": [0]}'. Each
firing runs its actions in order: --emit records a trigger.emitted event that other
triggers can match, and --notify records a notification title on the firing. A
type ending in .* selects every type under it. Run `vapor event types` to list them.

Events that arrive through the v1 emit route are marked legacy, and no trigger
fires on them unless it names --trust legacy. A trigger never fires on an event
its own action caused unless you add --reentrant.

`test` shows what a recorded event would do, and runs nothing. `fire` fires by
hand; repeating it with the same --id fires once.";

#[derive(Debug, Clone, PartialEq)]
enum TriggerCommand {
    Help,
    Add {
        definition: Value,
        enabled: bool,
    },
    Ls {
        json: bool,
    },
    Show {
        trigger: String,
    },
    Change {
        trigger: String,
        command: &'static str,
    },
    Fire {
        trigger: String,
        id: Option<String>,
    },
    Test {
        trigger: String,
        event: u64,
    },
    Firings {
        trigger: String,
        limit: u64,
        json: bool,
    },
}

fn json_arg(flag: &str, text: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| format!("{flag} takes a JSON object, as in '{{\"exit_code\": [0]}}'."))
}

fn parse_overlap(text: &str, definition: &mut Value) -> Result<(), String> {
    match text.split_once(':') {
        Some(("parallel", n)) => {
            let n: u64 = n
                .parse()
                .map_err(|_| "Write --overlap parallel:<n> with a whole number.")?;
            definition["overlap"] = json!("parallel");
            definition["parallel"] = json!(n);
        }
        None if matches!(text, "coalesce" | "skip") => definition["overlap"] = json!(text),
        _ => return Err("Use --overlap coalesce, skip, or parallel:<n>.".into()),
    }
    Ok(())
}

fn parse(args: &[String]) -> Result<TriggerCommand, String> {
    let Some((verb, rest)) = args.split_first() else {
        return Ok(TriggerCommand::Help);
    };
    if matches!(verb.as_str(), "-h" | "--help" | "help")
        || rest.iter().any(|a| a == "-h" || a == "--help")
    {
        return Ok(TriggerCommand::Help);
    }
    let mut positional = Vec::new();
    let mut flags: Vec<(String, Option<String>)> = Vec::new();
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        let takes_value = matches!(
            arg.as_str(),
            "--on"
                | "--match"
                | "--trust"
                | "--emit"
                | "--data"
                | "--notify"
                | "--overlap"
                | "--file"
                | "--id"
                | "--event"
                | "--limit"
        );
        if takes_value {
            let value = iter
                .next()
                .ok_or_else(|| format!("{arg} needs a value. Run `vapor trigger --help`."))?;
            flags.push((arg.clone(), Some(value.clone())));
        } else if matches!(arg.as_str(), "--json" | "--reentrant" | "--disabled") {
            flags.push((arg.clone(), None));
        } else if arg.starts_with('-') {
            return Err(format!("Unknown option {arg}. Run `vapor trigger --help`."));
        } else {
            positional.push(arg.clone());
        }
    }
    let allowed: &[&str] = match verb.as_str() {
        "add" => &[
            "--on",
            "--match",
            "--trust",
            "--emit",
            "--data",
            "--notify",
            "--overlap",
            "--file",
            "--reentrant",
            "--disabled",
        ],
        "ls" | "list" => &["--json"],
        "fire" => &["--id"],
        "test" => &["--event"],
        "firings" => &["--limit", "--json"],
        _ => &[],
    };
    if let Some((flag, _)) = flags.iter().find(|(f, _)| !allowed.contains(&f.as_str())) {
        return Err(format!("{flag} does not go with `vapor trigger {verb}`."));
    }
    let has = |name: &str| flags.iter().any(|(f, _)| f == name);
    let value = |name: &str| {
        flags
            .iter()
            .find(|(f, _)| f == name)
            .and_then(|(_, v)| v.clone())
    };
    let one = |what: &str| -> Result<String, String> {
        match positional.as_slice() {
            [one] => Ok(one.clone()),
            _ => Err(format!("Name one trigger: vapor trigger {verb} <{what}>.")),
        }
    };
    let number = |name: &str| -> Result<Option<u64>, String> {
        value(name)
            .map(|v| {
                v.parse::<u64>()
                    .map_err(|_| format!("Use a whole number for {name}."))
            })
            .transpose()
    };
    Ok(match verb.as_str() {
        "add" => {
            let enabled = !has("--disabled");
            if let Some(path) = value("--file") {
                if flags.len() > 1 + usize::from(!enabled) || !positional.is_empty() {
                    return Err("Use --file alone, or the name and flags without it.".into());
                }
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("Could not read {path}: {e}."))?;
                let definition = serde_json::from_str::<Value>(&text)
                    .map_err(|e| format!("{path} is not a JSON definition: {e}."))?;
                return Ok(TriggerCommand::Add {
                    definition,
                    enabled,
                });
            }
            let name = one("name")?;
            let mut source =
                json!({ "event": value("--on").ok_or("Name the event type with --on.")? });
            let mut filter = serde_json::Map::new();
            if let Some(pattern) = value("--match") {
                filter.insert("data".into(), json_arg("--match", &pattern)?);
            }
            let marks: Vec<String> = flags
                .iter()
                .filter(|(f, _)| f == "--trust")
                .filter_map(|(_, v)| v.clone())
                .collect();
            if !marks.is_empty() {
                filter.insert("trust".into(), json!(marks));
            }
            if !filter.is_empty() {
                source["match"] = Value::Object(filter);
            }
            let mut actions = Vec::new();
            for (flag, v) in &flags {
                let v = v.clone().unwrap_or_default();
                match flag.as_str() {
                    "--emit" => actions.push(json!({ "emit": v })),
                    "--notify" => actions.push(json!({ "notify": v })),
                    "--data" => match actions.last_mut() {
                        Some(last) if last.get("emit").is_some() => {
                            last["data"] = json_arg("--data", &v)?
                        }
                        _ => return Err("Put --data after the --emit it belongs to.".into()),
                    },
                    _ => {}
                }
            }
            if actions.is_empty() {
                return Err("Name what the trigger does with --emit or --notify.".into());
            }
            let mut definition = json!({ "name": name, "on": [source], "do": actions });
            if let Some(overlap) = value("--overlap") {
                parse_overlap(&overlap, &mut definition)?;
            }
            if has("--reentrant") {
                definition["reentrant"] = json!(true);
            }
            TriggerCommand::Add {
                definition,
                enabled,
            }
        }
        "ls" | "list" => {
            if !positional.is_empty() {
                return Err("vapor trigger ls takes no trigger.".into());
            }
            TriggerCommand::Ls {
                json: has("--json"),
            }
        }
        "show" => TriggerCommand::Show {
            trigger: one("trigger")?,
        },
        "rm" | "remove" => TriggerCommand::Change {
            trigger: one("trigger")?,
            command: "remove",
        },
        "enable" => TriggerCommand::Change {
            trigger: one("trigger")?,
            command: "enable",
        },
        "disable" => TriggerCommand::Change {
            trigger: one("trigger")?,
            command: "disable",
        },
        "fire" => TriggerCommand::Fire {
            trigger: one("trigger")?,
            id: value("--id"),
        },
        "test" => TriggerCommand::Test {
            trigger: one("trigger")?,
            event: number("--event")?
                .filter(|n| *n > 0)
                .ok_or("Name the event's position with --event <seq>.")?,
        },
        "firings" => TriggerCommand::Firings {
            trigger: one("trigger")?,
            limit: number("--limit")?.unwrap_or(20),
            json: has("--json"),
        },
        other => {
            return Err(format!(
                "Unknown trigger command {other}. Run `vapor trigger --help`."
            ));
        }
    })
}

/// A request id the daemon has not seen: 16 random bytes in hex.
fn request_id() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    let random = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if random.is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        bytes[..16].copy_from_slice(&(nanos ^ u128::from(std::process::id())).to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The person's token for `/v2` writes: `VAPOR_AUTH_TOKEN` when set, else the local
/// token the daemon writes beside its database at each start.
fn token(client: &VaporClient) -> Result<String, String> {
    if let Some(token) = client.bearer_token() {
        return Ok(token.to_owned());
    }
    let home =
        std::env::var_os("HOME").ok_or("Set HOME so the CLI can find the daemon's local token.")?;
    let path = std::path::Path::new(&home).join(".local/share/vapor/local-token");
    std::fs::read_to_string(&path)
        .map(|t| t.trim().to_owned())
        .ok()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            format!(
                "Could not read the daemon's local token at {}. Start the daemon with `vapor daemon start`.",
                path.display()
            )
        })
}

fn answer(status: u16, body: &[u8], what: &str) -> Result<Value, String> {
    let value = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        return Ok(value);
    }
    let message = value["error"]
        .as_str()
        .map_or_else(|| format!("status {status}"), str::to_owned);
    Err(format!("The daemon refused to {what}: {message}."))
}

/// Checks that the daemon serves triggers, then sends one request: a write with
/// the person's token when there is a body, a read otherwise.
async fn exchange(
    client: &VaporClient,
    path: &str,
    body: Option<Value>,
    what: &str,
) -> Result<Value, String> {
    const RESTART: &str = "Install this version of Vapor and run `vapor daemon restart`.";
    let wait = Duration::from_secs(10);
    let (status, meta) = client.v2_get("/v2/meta", wait).await?;
    let meta = serde_json::from_slice::<Value>(&meta).unwrap_or(Value::Null);
    let serves = meta["features"]
        .as_array()
        .is_some_and(|list| list.iter().any(|f| f["name"] == "triggers"));
    match status {
        200..=299 if serves => {}
        200..=299 | 404 => return Err(format!("The running daemon predates triggers. {RESTART}")),
        403 => {
            return Err(
                "Triggers are reachable only on their own host, not through Cloud Relay.".into(),
            );
        }
        status => return Err(format!("The daemon answered {status} for /v2/meta.")),
    }
    let (status, reply) = match body {
        Some(body) => {
            let token = token(client)?;
            let bytes = body.to_string().into_bytes();
            client
                .v2_send("POST", path, Some(&bytes), Some(&token), wait)
                .await?
        }
        None => client.v2_get(path, wait).await?,
    };
    answer(status, &reply, what)
}

fn path_part(trigger: &str) -> Result<&str, String> {
    if trigger.is_empty()
        || !trigger
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(format!("{trigger:?} is not a trigger name or id."));
    }
    Ok(trigger)
}

fn summary(trigger: &Value) -> String {
    let def = &trigger["definition"];
    let on: Vec<&str> = def["on"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["event"].as_str())
        .collect();
    let actions: Vec<String> = def["do"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| match (a["emit"].as_str(), a["notify"].as_str()) {
            (Some(name), _) => format!("emit {name}"),
            (_, Some(_)) => "notify".into(),
            _ => "?".into(),
        })
        .collect();
    let state = if trigger["enabled"].as_bool() == Some(true) {
        "enabled"
    } else {
        "disabled"
    };
    format!(
        "{:<24}  {:<8}  {:<9}  on {}  do {}",
        trigger["name"].as_str().unwrap_or_default(),
        state,
        def["overlap"].as_str().unwrap_or("coalesce"),
        on.join(", "),
        actions.join(", ")
    )
}

fn firing_line(firing: &Value) -> String {
    let detail = firing["reason"].as_str().map_or_else(
        || match firing["result"].as_array().map_or(0, Vec::len) {
            1 => "1 action".to_owned(),
            n => format!("{n} actions"),
        },
        str::to_owned,
    );
    format!(
        "{}  {:<10}  x{:<3}  {:<22}  {detail}",
        firing["created"].as_str().unwrap_or_default(),
        firing["state"].as_str().unwrap_or_default(),
        firing["count"].as_u64().unwrap_or(0),
        firing["key"].as_str().unwrap_or_default(),
    )
}

/// What a command sends: the path, the body of a write, and what the request does,
/// for a refusal's message.
fn request(command: &TriggerCommand) -> Result<(String, Option<Value>, String), String> {
    let commands = "/v2/triggers/commands".to_owned();
    Ok(match command {
        TriggerCommand::Help => unreachable!("handled before any request"),
        TriggerCommand::Add {
            definition,
            enabled,
        } => (
            commands,
            Some(
                json!({ "request_id": request_id(), "command": "create", "definition": definition, "enabled": enabled }),
            ),
            "add the trigger".into(),
        ),
        TriggerCommand::Ls { .. } => ("/v2/triggers".into(), None, "list triggers".into()),
        TriggerCommand::Show { trigger } => (
            format!("/v2/triggers/{}", path_part(trigger)?),
            None,
            "show the trigger".into(),
        ),
        TriggerCommand::Change { trigger, command } => (
            commands,
            Some(
                json!({ "request_id": request_id(), "command": command, "trigger": path_part(trigger)? }),
            ),
            format!("{command} the trigger"),
        ),
        TriggerCommand::Fire { trigger, id } => (
            format!("/v2/triggers/{}/fire", path_part(trigger)?),
            Some(json!({ "request_id": id.clone().unwrap_or_else(request_id) })),
            "fire the trigger".into(),
        ),
        TriggerCommand::Test { trigger, event } => (
            format!("/v2/triggers/{}/test", path_part(trigger)?),
            Some(json!({ "event": event })),
            "test the trigger".into(),
        ),
        TriggerCommand::Firings { trigger, limit, .. } => (
            format!("/v2/triggers/{}/firings?limit={limit}", path_part(trigger)?),
            None,
            "list firings".into(),
        ),
    })
}

fn rows(answer: &Value, key: &str, json: bool, empty: &str, line: fn(&Value) -> String) {
    let rows = answer[key]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if json {
        println!("{}", answer[key]);
    } else if rows.is_empty() {
        println!("{empty}");
    } else {
        for row in rows {
            println!("{}", line(row));
        }
    }
}

/// Prints the daemon's answer to a command.
fn render(command: &TriggerCommand, answer: &Value) {
    let text = |key: &str| answer[key].as_str().unwrap_or_default().to_owned();
    match command {
        TriggerCommand::Help => {}
        TriggerCommand::Add { .. } => println!("Added trigger {} ({}).", text("name"), text("id")),
        TriggerCommand::Ls { json } => rows(
            answer,
            "triggers",
            *json,
            "No triggers. Add one with `vapor trigger add`.",
            summary,
        ),
        TriggerCommand::Show { .. } => println!("{answer:#}"),
        TriggerCommand::Change { trigger, command } => {
            let done = match *command {
                "remove" => "Removed",
                "enable" => "Enabled",
                _ => "Disabled",
            };
            println!("{done} trigger {trigger}.");
        }
        TriggerCommand::Fire { .. } => println!("{}", firing_line(answer)),
        TriggerCommand::Test { event, .. } => {
            let outcome = text("outcome");
            match (answer["source"].as_str(), answer["reason"].as_str()) {
                (Some(source), Some(reason)) => {
                    println!("Event {event}: {outcome} on source {source}: {reason}.")
                }
                (Some(source), None) => {
                    println!("Event {event}: {outcome} on source {source}. Nothing ran.")
                }
                (None, reason) => {
                    println!("Event {event}: no match: {}.", reason.unwrap_or_default())
                }
            }
            if answer["enabled"].as_bool() == Some(false) {
                println!("The trigger is disabled, so the evaluator would not fire it now.");
            }
        }
        TriggerCommand::Firings { trigger, json, .. } => rows(
            answer,
            "firings",
            *json,
            &format!("Trigger {trigger} has not fired."),
            firing_line,
        ),
    }
}

/// Runs `vapor trigger ...` and returns the exit code.
pub async fn run(args: &[String]) -> Result<i32, String> {
    let command = parse(args)?;
    if command == TriggerCommand::Help {
        println!("{HELP}");
        return Ok(0);
    }
    let (path, body, what) = request(&command)?;
    let client = VaporClient::from_env()?;
    let answer = exchange(&client, &path, body, &what).await?;
    render(&command, &answer);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn add_builds_a_definition_from_flags() {
        let mut parts = args("add on-end --on session.ended --trust legacy --emit done --data");
        parts.push("{\"kind\":\"build\"}".into());
        parts.extend(args("--notify Ended --overlap parallel:2 --disabled"));
        let TriggerCommand::Add {
            definition,
            enabled,
        } = parse(&parts).unwrap()
        else {
            panic!("not an add");
        };
        assert!(!enabled);
        assert_eq!(
            definition,
            json!({
                "name": "on-end",
                "on": [{"event": "session.ended", "match": {"trust": ["legacy"]}}],
                "do": [{"emit": "done", "data": {"kind": "build"}}, {"notify": "Ended"}],
                "overlap": "parallel",
                "parallel": 2
            })
        );
    }

    #[test]
    fn each_verb_parses_and_bad_input_is_refused() {
        assert_eq!(parse(&[]).unwrap(), TriggerCommand::Help);
        assert_eq!(parse(&args("ls --help")).unwrap(), TriggerCommand::Help);
        assert_eq!(
            parse(&args("ls --json")).unwrap(),
            TriggerCommand::Ls { json: true }
        );
        assert_eq!(
            parse(&args("rm on-end")).unwrap(),
            TriggerCommand::Change {
                trigger: "on-end".into(),
                command: "remove"
            }
        );
        assert_eq!(
            parse(&args("fire on-end --id r1")).unwrap(),
            TriggerCommand::Fire {
                trigger: "on-end".into(),
                id: Some("r1".into())
            }
        );
        assert_eq!(
            parse(&args("test on-end --event 42")).unwrap(),
            TriggerCommand::Test {
                trigger: "on-end".into(),
                event: 42
            }
        );
        assert_eq!(
            parse(&args("firings on-end")).unwrap(),
            TriggerCommand::Firings {
                trigger: "on-end".into(),
                limit: 20,
                json: false
            }
        );
        for bad in [
            "add x --on session.ended",
            "add x --emit done",
            "add x --on session.ended --data {}",
            "add x --on session.ended --emit e --overlap sometimes",
            "test on-end",
            "ls --event 3",
            "show",
            "explode x",
            "fire on-end --id",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad} must be refused");
        }
        assert!(path_part("../meta").is_err());
        assert_eq!(request_id().len(), 32);
    }
}

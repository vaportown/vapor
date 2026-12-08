//! `vapor trigger`: write, list, fire, and test triggers on this host's daemon.
//!
//! The daemon checks every definition and answers in JSON; the CLI builds one
//! request, prints the answer, and leaves the checking to the daemon.
use crate::VaporClient;
use serde_json::Value;
use std::time::Duration;

const HELP: &str = "Run actions when events happen on this host.

  vapor trigger add <name> --on <type> [--match <json>] (--emit <name> | --notify <title>)...
  vapor trigger add --file <definition.json>
  vapor trigger ls
  vapor trigger show <trigger>
  vapor trigger rm <trigger>
  vapor trigger enable <trigger>
  vapor trigger disable <trigger>
  vapor trigger fire <trigger> [--id <request-id>]
  vapor trigger test <trigger> --event <seq>
  vapor trigger firings <trigger> [--limit <n>]

A trigger fires when an event of its type is recorded and its data matches the
--match pattern, a JSON object such as '{\"exit_code\": [0]}'. A type ending in .*
selects every type under it; run `vapor event types` to list them. Each firing runs
its actions in order: --emit <name> records a user.<name> event other triggers can
match, and --notify records a title on the firing. add --disabled writes a trigger
switched off. A definition file also sets the overlap policy, trust marks, emit
data, and reentrant; see docs/triggers.md.

`test` shows what a recorded event would do, and runs nothing. `fire` fires by
hand; repeating it with the same --id fires once. Answers print as JSON.";

const USE: &str = "Run `vapor trigger --help` for the commands.";

/// `text` as a JSON string.
fn quote(text: &str) -> String {
    Value::from(text).to_string()
}

/// Reads `vapor trigger ...` into the path it requests and the body of a write, or
/// `None` for help.
fn parse(args: &[String]) -> Result<Option<(String, Option<String>)>, String> {
    let Some((verb, rest)) = args.split_first() else {
        return Ok(None);
    };
    if matches!(verb.as_str(), "-h" | "--help" | "help")
        || rest.iter().any(|a| a == "-h" || a == "--help")
    {
        return Ok(None);
    }
    let mut names = Vec::new();
    let mut flags: Vec<(&str, &str)> = Vec::new();
    let mut enabled = true;
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--disabled" if verb == "add" => enabled = false,
            flag if flag.starts_with("--") => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("{flag} needs a value. {USE}"))?;
                flags.push((flag, value));
            }
            _ => names.push(arg.as_str()),
        }
    }
    let allowed: &[&str] = match verb.as_str() {
        "add" => &["--on", "--match", "--emit", "--notify", "--file"],
        "fire" => &["--id"],
        "test" => &["--event"],
        "firings" => &["--limit"],
        _ => &[],
    };
    if let Some((flag, _)) = flags.iter().find(|(f, _)| !allowed.contains(f)) {
        return Err(format!(
            "{flag} does not go with `vapor trigger {verb}`. {USE}"
        ));
    }
    let value = |name: &str| flags.iter().find(|(f, _)| *f == name).map(|(_, v)| *v);
    let number = |name: &str, default: &str| match value(name).unwrap_or(default) {
        n if n.parse::<u64>().is_ok_and(|n| n > 0) => Ok(n.to_owned()),
        _ => Err(format!("{name} takes a whole number above 0. {USE}")),
    };
    let named = !matches!(verb.as_str(), "add" | "ls" | "list");
    let trigger = match names.as_slice() {
        [one]
            if named
                && one
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) =>
        {
            *one
        }
        _ if named => return Err(format!("Name one trigger by its name or id. {USE}")),
        [] => "",
        [name] if verb == "add" => name,
        _ => return Err(format!("Too many names. {USE}")),
    };
    let path = |suffix: &str| format!("/v2/triggers/{trigger}{suffix}");
    let commands = "/v2/triggers/commands".to_owned();
    let command = |command: &str| {
        let id = request_id();
        let body =
            format!(r#"{{"request_id":"{id}","command":"{command}","trigger":"{trigger}"}}"#);
        Ok(Some((commands.clone(), Some(body))))
    };
    match verb.as_str() {
        "add" => {
            let definition = add(trigger, &flags)?;
            let id = request_id();
            let body = format!(
                r#"{{"request_id":"{id}","command":"create","enabled":{enabled},"definition":{definition}}}"#
            );
            Ok(Some((commands, Some(body))))
        }
        "ls" | "list" => Ok(Some(("/v2/triggers".to_owned(), None))),
        "show" => Ok(Some((path(""), None))),
        "rm" | "remove" => command("remove"),
        "enable" => command("enable"),
        "disable" => command("disable"),
        "fire" => {
            let id = value("--id").map_or_else(request_id, str::to_owned);
            let body = format!(r#"{{"request_id":{}}}"#, quote(&id));
            Ok(Some((path("/fire"), Some(body))))
        }
        "test" => {
            let event = number("--event", "")?;
            Ok(Some((
                path("/test"),
                Some(format!(r#"{{"event":{event}}}"#)),
            )))
        }
        "firings" => {
            let limit = number("--limit", "20")?;
            Ok(Some((path(&format!("/firings?limit={limit}")), None)))
        }
        _ => Err(format!("Unknown trigger command {verb}. {USE}")),
    }
}

/// The definition `add` sends as JSON text: a file as written, or one source and
/// its actions from flags. The daemon checks it either way.
fn add(name: &str, flags: &[(&str, &str)]) -> Result<String, String> {
    if let Some((_, file)) = flags.iter().find(|(f, _)| *f == "--file") {
        if flags.len() > 1 || !name.is_empty() {
            return Err("Use --file alone, or a name and flags without it.".into());
        }
        return std::fs::read_to_string(file).map_err(|e| format!("Could not read {file}: {e}."));
    }
    let mut on = String::new();
    let mut matching = String::new();
    let mut actions = Vec::new();
    for (flag, value) in flags {
        match *flag {
            "--on" => on = quote(value),
            "--match" => matching = format!(r#","match":{{"data":{value}}}"#),
            "--emit" => actions.push(format!(r#"{{"emit":{}}}"#, quote(value))),
            _ => actions.push(format!(r#"{{"notify":{}}}"#, quote(value))),
        }
    }
    if name.is_empty() || on.is_empty() || actions.is_empty() {
        return Err(format!(
            "add needs a name, --on <type>, and --emit or --notify. {USE}"
        ));
    }
    Ok(format!(
        r#"{{"name":{},"on":[{{"event":{on}{matching}}}],"do":[{}]}}"#,
        quote(name),
        actions.join(",")
    ))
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
        bytes.copy_from_slice(&(nanos ^ u128::from(std::process::id())).to_le_bytes());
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
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            format!(
                "Could not read the daemon's local token at {}. Start the daemon with `vapor daemon start`.",
                path.display()
            )
        })
}

/// Checks that the daemon serves triggers, then sends one request: a write with
/// the person's token when there is a body, a read otherwise. Returns the answer.
async fn exchange(
    client: &VaporClient,
    path: &str,
    body: Option<String>,
) -> Result<String, String> {
    let wait = Duration::from_secs(10);
    let (status, meta) = client.v2_get("/v2/meta", wait).await?;
    let meta = serde_json::from_slice::<Value>(&meta).unwrap_or(Value::Null);
    let serves = meta["features"]
        .as_array()
        .is_some_and(|list| list.iter().any(|f| f["name"] == "triggers"));
    if !serves {
        return Err(match status {
            403 => "Triggers are reachable only on their own host, not through Cloud Relay.".into(),
            200..=299 | 404 => {
                "The running daemon predates triggers. Install this version of Vapor and run `vapor daemon restart`.".into()
            }
            status => format!("The daemon answered {status} for /v2/meta."),
        });
    }
    let (status, reply) = match body {
        Some(body) => {
            let token = token(client)?;
            client
                .v2_send("POST", path, Some(body.as_bytes()), Some(&token), wait)
                .await?
        }
        None => client.v2_get(path, wait).await?,
    };
    if (200..300).contains(&status) {
        return Ok(String::from_utf8_lossy(&reply).into_owned());
    }
    let value = serde_json::from_slice::<Value>(&reply).unwrap_or(Value::Null);
    let message = value["error"]
        .as_str()
        .map_or_else(|| format!("status {status}"), str::to_owned);
    Err(format!("The daemon refused the request: {message}."))
}

/// Runs `vapor trigger ...` and returns the exit code.
pub async fn run(args: &[String]) -> Result<i32, String> {
    let Some((path, body)) = parse(args)? else {
        println!("{HELP}");
        return Ok(0);
    };
    let client = VaporClient::from_env()?;
    println!("{}", exchange(&client, &path, body).await?);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    fn plan(text: &str) -> (String, Option<Value>) {
        let (path, body) = parse(&args(text)).unwrap().unwrap();
        (path, body.map(|b| serde_json::from_str(&b).unwrap()))
    }

    #[test]
    fn add_builds_a_definition_from_flags() {
        let mut parts = args("add on-end --on session.ended --match");
        parts.push("{\"exit_code\":[0]}".into());
        parts.extend(args("--emit done --notify Ended --disabled"));
        let (path, body) = parse(&parts).unwrap().unwrap();
        let body: Value = serde_json::from_str(&body.unwrap()).unwrap();
        assert_eq!(path, "/v2/triggers/commands");
        assert_eq!(body["command"], "create");
        assert_eq!(body["enabled"], false);
        assert_eq!(body["request_id"].as_str().unwrap().len(), 32);
        assert_eq!(
            body["definition"],
            json!({
                "name": "on-end",
                "on": [{"event": "session.ended", "match": {"data": {"exit_code": [0]}}}],
                "do": [{"emit": "done"}, {"notify": "Ended"}]
            })
        );
        // A title with quotes stays one JSON string.
        let mut quoted = args("add t --on session.ended --notify");
        quoted.push("say \"hi\"".into());
        let (_, body) = parse(&quoted).unwrap().unwrap();
        let body: Value = serde_json::from_str(&body.unwrap()).unwrap();
        assert_eq!(body["definition"]["do"][0]["notify"], "say \"hi\"");
    }

    #[test]
    fn each_verb_plans_its_request_and_bad_input_is_refused() {
        assert_eq!(parse(&[]).unwrap(), None);
        assert_eq!(parse(&args("ls --help")).unwrap(), None);
        assert_eq!(plan("ls"), ("/v2/triggers".into(), None));
        assert_eq!(plan("show on-end"), ("/v2/triggers/on-end".into(), None));
        assert_eq!(plan("rm on-end").1.unwrap()["command"], "remove");
        assert_eq!(plan("disable on-end").1.unwrap()["trigger"], "on-end");
        assert_eq!(
            plan("fire on-end --id r1"),
            (
                "/v2/triggers/on-end/fire".into(),
                Some(json!({"request_id": "r1"}))
            )
        );
        assert_eq!(
            plan("test on-end --event 42").1.unwrap(),
            json!({"event": 42})
        );
        assert_eq!(
            plan("firings on-end").0,
            "/v2/triggers/on-end/firings?limit=20"
        );
        for bad in [
            "add x --on session.ended",
            "add x --emit done",
            "add --on session.ended --emit done",
            "test on-end",
            "test on-end --event 0",
            "firings on-end --limit x",
            "ls --event 3",
            "ls extra",
            "show",
            "show a b",
            "show ../meta",
            "explode x",
            "fire on-end --id",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad} must be refused");
        }
    }
}

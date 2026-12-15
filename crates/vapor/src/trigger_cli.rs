// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor trigger`: write, list, fire, and test triggers on this host's daemon.
//!
//! The daemon checks every definition and answers in JSON; the CLI builds one
//! request, prints the answer, and leaves the checking to the daemon.
use crate::VaporClient;
use serde_json::{Value, json};
use std::path::Path;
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
data, reentrant, and actions that run a command or start a session; see
docs/triggers.md.

`test` shows what a recorded event would do, and runs nothing. `fire` fires by
hand; repeating it with the same --id fires once. Answers print as JSON.";

const USE: &str = "Run `vapor trigger --help` for the commands.";

/// Reads `vapor trigger ...` into the path it requests and the body of a write, or
/// `None` for help.
fn parse(args: &[String]) -> Result<Option<(String, Option<Value>)>, String> {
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
        let body = json!({"request_id": request_id(), "command": command, "trigger": trigger});
        Ok(Some((commands.clone(), Some(body))))
    };
    match verb.as_str() {
        "add" => {
            let definition = add(trigger, &flags)?;
            let body = json!({
                "request_id": request_id(),
                "command": "create",
                "enabled": enabled,
                "definition": definition,
            });
            Ok(Some((commands, Some(body))))
        }
        "ls" | "list" => Ok(Some(("/v2/triggers".to_owned(), None))),
        "show" => Ok(Some((path(""), None))),
        "rm" | "remove" => command("remove"),
        "enable" => command("enable"),
        "disable" => command("disable"),
        "fire" => {
            let id = value("--id").map_or_else(request_id, str::to_owned);
            Ok(Some((path("/fire"), Some(json!({"request_id": id})))))
        }
        "test" => {
            let event: u64 = number("--event", "")?.parse().unwrap_or_default();
            Ok(Some((path("/test"), Some(json!({"event": event})))))
        }
        "firings" => {
            let limit = number("--limit", "20")?;
            Ok(Some((path(&format!("/firings?limit={limit}")), None)))
        }
        _ => Err(format!("Unknown trigger command {verb}. {USE}")),
    }
}

/// JSON text a flag or a file holds, parsed, so it becomes one value of the
/// request and never adds keys to it.
fn json_object(text: &str, what: &str) -> Result<Value, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(format!("{what} must hold one JSON object.")),
    }
}

/// The definition `add` sends: a file as written, or one source and its actions
/// from flags. The daemon checks it either way.
fn add(name: &str, flags: &[(&str, &str)]) -> Result<Value, String> {
    if let Some((_, file)) = flags.iter().find(|(f, _)| *f == "--file") {
        if flags.len() > 1 || !name.is_empty() {
            return Err("Use --file alone, or a name and flags without it.".into());
        }
        let text =
            std::fs::read_to_string(file).map_err(|e| format!("Could not read {file}: {e}."))?;
        return json_object(&text, file);
    }
    let mut source = json!({});
    let mut actions = Vec::new();
    for (flag, value) in flags {
        match *flag {
            "--on" => source["event"] = json!(value),
            "--match" => source["match"] = json!({"data": json_object(value, "--match")?}),
            "--emit" => actions.push(json!({"emit": value})),
            _ => actions.push(json!({"notify": value})),
        }
    }
    if name.is_empty() || source.get("event").is_none() || actions.is_empty() {
        return Err(format!(
            "add needs a name, --on <type>, and --emit or --notify. {USE}"
        ));
    }
    Ok(json!({"name": name, "on": [source], "do": actions}))
}

/// A request id the daemon has not seen: 16 random bytes in hex.
pub(crate) fn request_id() -> String {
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

/// The token for a trigger write. Writes go only to a daemon on this machine: the
/// person's local token never leaves it, and a cloud token is never sent to it.
/// Inside a session, the token is the session's own (`VAPOR_SESSION_TOKEN` or
/// `VAPOR_SESSION_CREDENTIAL`), and the local token is never read or sent.
/// Otherwise it is `VAPOR_AUTH_TOKEN` when set (the daemon's `--auth-token`),
/// else the local token the daemon writes beside its database at each start.
pub(crate) fn write_token(
    local: bool,
    session: Option<String>,
    auth: Option<String>,
    home: Option<&Path>,
) -> Result<String, String> {
    if !local {
        return Err("Triggers are written only on their own host, and the local token never leaves it. Unset VAPOR_DAEMON_URL, or run this command on that host.".into());
    }
    if let Some(token) = session {
        return Ok(token);
    }
    if let Some(token) = auth.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) {
        return Ok(token);
    }
    let home = home.ok_or("Set HOME so the CLI can find the daemon's local token.")?;
    let path = crate::client::local_token_path(home);
    crate::client::read_token(&path)
        .ok_or_else(|| {
            format!(
                "Could not read the daemon's local token at {}. Start the daemon with `vapor daemon start`.",
                path.display()
            )
        })
}

pub(crate) fn token(client: &VaporClient) -> Result<String, String> {
    let local = client.endpoint().is_some_and(|e| e.is_local());
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let session = crate::client::session_token_from_env_strict()?;
    write_token(
        local,
        session,
        std::env::var("VAPOR_AUTH_TOKEN").ok(),
        home.as_deref(),
    )
}

/// Checks that the daemon serves triggers, then sends one request: a write with
/// the person's token when there is a body, a read otherwise. Returns the answer.
async fn exchange(client: &VaporClient, path: &str, body: Option<Value>) -> Result<String, String> {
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
            let body = body.to_string();
            client
                .v2_send("POST", path, Some(body.as_bytes()), Some(&token), wait)
                .await?
        }
        None => client.v2_get(path, wait).await?,
    };
    answer(status, &reply)
}

/// What `vapor trigger` prints for the daemon's answer: the body on success, the
/// refusal's reason otherwise, both through [`terminal_safe`].
pub(crate) fn answer(status: u16, reply: &[u8]) -> Result<String, String> {
    if (200..300).contains(&status) {
        return Ok(terminal_safe(&String::from_utf8_lossy(reply)));
    }
    let value = serde_json::from_slice::<Value>(reply).unwrap_or(Value::Null);
    let message = value["error"]
        .as_str()
        .map_or_else(|| format!("status {status}"), terminal_safe);
    Err(format!("The daemon refused the request: {message}."))
}

/// Text the daemon sent, made safe to print: newlines and tabs stay, and every
/// other C0 and C1 control character, ESC and DEL included, is dropped. Firings
/// carry a command's output, and nothing a daemon or a command sends may drive the
/// terminal.
pub(crate) fn terminal_safe(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !(c.is_control()))
        .collect()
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
        parse(&args(text)).unwrap().unwrap()
    }

    #[test]
    fn add_builds_a_definition_from_flags() {
        let mut parts = args("add on-end --on session.ended --match");
        parts.push("{\"exit_code\":[0]}".into());
        parts.extend(args("--emit done --notify Ended --disabled"));
        let (path, body) = parse(&parts).unwrap().unwrap();
        let body = body.unwrap();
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
        assert_eq!(body.unwrap()["definition"]["do"][0]["notify"], "say \"hi\"");
        // --match text is one value: it cannot add keys to the request.
        let mut spliced = args("add t --on session.ended --notify x --match");
        spliced.push(r#"{"a":1}},"command":"remove","trigger":"other"#.into());
        assert!(parse(&spliced).is_err());
        let mut list = args("add t --on session.ended --notify x --match");
        list.push("[1]".into());
        assert!(parse(&list).is_err());
    }

    #[test]
    fn a_file_is_sent_as_one_parsed_definition() {
        let dir = std::env::temp_dir().join(format!("vapor-trigger-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.json");
        std::fs::write(&file, r#"{"name": "t"}, "command": "remove""#).unwrap();
        let add = |file: &Path| parse(&args(&format!("add --file {}", file.display())));
        assert!(add(&file).is_err(), "text past the object is refused");
        std::fs::write(&file, r#"{"name": "t", "command": "remove"}"#).unwrap();
        let body = add(&file).unwrap().unwrap().1.unwrap();
        assert_eq!(body["command"], "create");
        assert_eq!(
            body["definition"]["command"], "remove",
            "it stays inside the definition"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_local_token_goes_only_to_this_machine() {
        let home = std::env::temp_dir().join(format!("vapor-trigger-home-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".local/share/vapor")).unwrap();
        std::fs::write(
            home.join(".local/share/vapor/local-token"),
            "local-secret\n",
        )
        .unwrap();
        let refused = write_token(false, None, None, Some(&home)).unwrap_err();
        assert!(refused.contains("never leaves"), "{refused}");
        assert!(write_token(false, None, Some("chosen".into()), Some(&home)).is_err());
        assert!(write_token(false, Some("session".into()), None, Some(&home)).is_err());
        assert_eq!(
            write_token(true, None, None, Some(&home)).unwrap(),
            "local-secret"
        );
        assert_eq!(
            write_token(true, None, Some("chosen".into()), Some(&home)).unwrap(),
            "chosen"
        );
        // Inside a session the session token goes, never the local one, even with no
        // home folder to read it from.
        assert_eq!(
            write_token(
                true,
                Some("session".into()),
                Some("chosen".into()),
                Some(&home)
            )
            .unwrap(),
            "session"
        );
        assert_eq!(
            write_token(true, Some("session".into()), None, None).unwrap(),
            "session"
        );
        let _ = std::fs::remove_dir_all(home);
    }

    // A command's output reaches `firings` through the daemon's JSON; whatever the
    // daemon sends, no control sequence reaches the terminal.
    // What is printed for an answer, success or refusal, carries no escape byte,
    // whether the daemon sent it raw or as a JSON escape that decodes to one.
    #[test]
    fn an_answer_is_printed_without_control_characters() {
        let ok = answer(200, b"{\"stdout\": \"a\x1b[2Jb\xc2\x9b\"}").unwrap();
        assert_eq!(ok, "{\"stdout\": \"a[2Jb\"}");
        let refused = answer(400, br#"{"error": "bad \u001b]52;c;eA==\u0007 name"}"#).unwrap_err();
        assert_eq!(
            refused,
            "The daemon refused the request: bad ]52;c;eA== name."
        );
        assert!(!ok.contains('\u{1b}') && !refused.contains('\u{1b}'));
    }

    #[test]
    fn daemon_text_loses_its_control_characters() {
        let sent = "{\"stdout\": \"a\u{1b}]52;c;eA==\u{7}b\u{9b}2J\u{7f}\"}\n\tok\r";
        assert_eq!(
            terminal_safe(sent),
            "{\"stdout\": \"a]52;c;eA==b2J\"}\n\tok"
        );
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

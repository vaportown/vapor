// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor connection`: register credentials with this computer's daemon, list them,
//! and change or remove them. Only the person runs these, at the computer that holds
//! the connection. The CLI refuses to run where the environment shows a session or an
//! agent (several variables are checked), and the daemon refuses a session's token and
//! a request from a process that descends from a running session's wrapper. Both are
//! attribution, not proof that the person typed the command.
//!
//! A value is read from a hidden prompt on the terminal, or from standard input with
//! `--value-stdin`; never from an argument or an environment variable. The CLI checks
//! that the daemon offers connections before it reads a value, sends the value once
//! to a daemon on this computer, and keeps every copy it makes in a buffer that is
//! zeroed when dropped: the bytes read, their base64, the JSON body, and the HTTP
//! request built from it.

use std::time::Duration;

use serde_json::{Map, Value, json};
use vapor_os::secrets::{SecretBytes, Zeroizing};

use crate::VaporClient;
use crate::client::DaemonEndpoint;
use crate::trigger_cli::{answer, terminal_safe, write_token};

const HELP: &str = "Register credentials with this computer's daemon. Each value is kept in the
computer's secret store with the hosts it may go to, and no command prints it back.

  vapor connection add <name> --kind bearer|header|basic|query --host <host>...
        [--header <name>] [--prefix <text>] [--user <user>] [--param <name>]
        [--port <port>] [--via request,helper:git]
        [--extra-header <name>]... [--idempotency-header <name>] [--daily-cap <n>]
        [--unsafe-get <host>]... [--sensitive] [--private] [--about <text>] [--value-stdin]
  vapor connection ls
  vapor connection show <name>
  vapor connection edit <name> [the options of add but --kind] [--not-sensitive] [--not-private] [--value-stdin]
  vapor connection rotate <name> [--keep-id] [--value-stdin]
  vapor connection rm <name> | --id <id>
  vapor connection forget <name> | --id <id> --now

The value is read from a hidden prompt, or from standard input with --value-stdin;
it is 12 bytes to 8 KiB. No command prints a value: ls and show print each
connection's hosts, settings, and a short fingerprint you can compare.

Hosts are exact names: no wildcards, IP addresses, or local names.

edit changes where a value may be sent and how, and asks for the value again.
After 5 wrong values in a row, checks of that connection wait, longer after each
further wrong value; a right value clears the count.

rotate replaces the value. With --keep-id it first asks for the current value at
the terminal, and the connection keeps its id. Without it, the connection gets a
new id, and nothing that named the old id applies to the new value. Either way the
fingerprint changes.

rm removes the connection; its value is kept for 90 days so echoes of it can still
be found. forget --now drops a connection's kept values at once: those of the live
connection with that name, or of a removed one when none has the name, or those of
one id. rm --id removes one item by its id, for when two carry one name or one
cannot be read. A connection added again under the same name is a new connection.

Connections are added and changed only at the computer that holds them, never from
inside a session. The daemon offers them only when started with VAPOR_CONNECTIONS=1.";

const USE: &str = "Run `vapor connection --help` for the commands.";

/// What a command asks of the person before it sends.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Ask {
    /// Nothing.
    Nothing,
    /// A new value, typed twice at a terminal.
    NewValue,
    /// The stored value, typed again.
    CurrentValue,
    /// The stored value at the terminal, then a new value.
    CurrentThenNew,
}

/// One request to the daemon.
#[derive(Debug, PartialEq)]
enum Plan {
    Help,
    Send {
        route: &'static str,
        body: Map<String, Value>,
        ask: Ask,
        /// Read the value from standard input instead of the terminal.
        stdin: bool,
    },
}

/// The flags each command takes, and whether each takes a value.
const ADD_FLAGS: &[(&str, bool)] = &[
    ("--kind", true),
    ("--host", true),
    ("--header", true),
    ("--prefix", true),
    ("--user", true),
    ("--param", true),
    ("--port", true),
    ("--via", true),
    ("--extra-header", true),
    ("--idempotency-header", true),
    ("--daily-cap", true),
    ("--unsafe-get", true),
    ("--sensitive", false),
    ("--private", false),
    ("--about", true),
    ("--value-stdin", false),
];

fn edit_flags() -> Vec<(&'static str, bool)> {
    ADD_FLAGS
        .iter()
        .copied()
        .filter(|(f, _)| *f != "--kind")
        .chain([("--not-sensitive", false), ("--not-private", false)])
        .collect()
}

type Flags<'a> = Vec<(&'a str, Option<&'a str>)>;

/// Splits `rest` into words and flags, refusing a flag `allowed` does not list. A
/// value is never accepted as an argument.
fn split<'a>(
    rest: &'a [String],
    allowed: &[(&'static str, bool)],
    what: &str,
) -> Result<(Vec<&'a str>, Flags<'a>), String> {
    let mut words = Vec::new();
    let mut flags = Vec::new();
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        let arg = arg.as_str();
        if matches!(arg, "--value" | "--secret" | "--token" | "--password")
            || arg.starts_with("--value=")
        {
            return Err("A value is never taken from the command line, where shell history and other programs can read it. Type it at the prompt, or pipe it with --value-stdin.".into());
        }
        if !arg.starts_with("--") {
            words.push(arg);
            continue;
        }
        let Some(&(flag, takes)) = allowed.iter().find(|(f, _)| *f == arg) else {
            return Err(format!(
                "{arg} does not go with `vapor connection {what}`. {USE}"
            ));
        };
        let value = if takes {
            Some(
                iter.next()
                    .map(String::as_str)
                    .ok_or_else(|| format!("{flag} needs a value."))?,
            )
        } else {
            None
        };
        flags.push((flag, value));
    }
    Ok((words, flags))
}

fn one(flags: &Flags<'_>, name: &str) -> Option<String> {
    flags
        .iter()
        .rev()
        .find(|(f, _)| *f == name)
        .and_then(|(_, v)| v.map(str::to_owned))
}

fn many(flags: &Flags<'_>, name: &str) -> Option<Vec<String>> {
    let list: Vec<String> = flags
        .iter()
        .filter(|(f, _)| *f == name)
        .filter_map(|(_, v)| *v)
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect();
    (!list.is_empty()).then_some(list)
}

fn has(flags: &Flags<'_>, name: &str) -> bool {
    flags.iter().any(|(f, _)| *f == name)
}

fn name(words: &[&str]) -> Result<String, String> {
    match words {
        [name] => Ok((*name).to_owned()),
        [] => Err(format!("Name the connection. {USE}")),
        _ => Err(format!("Name one connection. {USE}")),
    }
}

/// The settings fields an add or an edit sends.
fn fields(flags: &Flags<'_>, body: &mut Map<String, Value>) -> Result<(), String> {
    for (flag, key) in [
        ("--header", "header"),
        ("--prefix", "prefix"),
        ("--user", "user"),
        ("--param", "param"),
        ("--idempotency-header", "idempotency_header"),
        ("--about", "about"),
    ] {
        if let Some(value) = one(flags, flag) {
            body.insert(key.into(), json!(value));
        }
    }
    for (flag, key) in [
        ("--host", "hosts"),
        ("--via", "via"),
        ("--extra-header", "extra_headers"),
        ("--unsafe-get", "unsafe_get"),
    ] {
        if let Some(list) = many(flags, flag) {
            body.insert(key.into(), json!(list));
        }
    }
    if let Some(port) = one(flags, "--port") {
        let port: u16 = port
            .parse()
            .ok()
            .filter(|p| *p > 0)
            .ok_or("--port takes a number from 1 to 65535.")?;
        body.insert("port".into(), json!(port));
    }
    if let Some(cap) = one(flags, "--daily-cap") {
        let cap: u32 = cap
            .parse()
            .map_err(|_| "--daily-cap takes a whole number of uses.")?;
        body.insert("daily_cap".into(), json!(cap));
    }
    for (on, off, key) in [
        ("--sensitive", "--not-sensitive", "sensitive"),
        ("--private", "--not-private", "private"),
    ] {
        match (has(flags, on), has(flags, off)) {
            (true, true) => return Err(format!("Use {on} or {off}, not both.")),
            (true, false) => {
                body.insert(key.into(), json!(true));
            }
            (false, true) => {
                body.insert(key.into(), json!(false));
            }
            (false, false) => {}
        }
    }
    Ok(())
}

fn parse(args: &[String]) -> Result<Plan, String> {
    let Some((verb, rest)) = args.split_first() else {
        return Ok(Plan::Help);
    };
    if matches!(verb.as_str(), "help" | "-h" | "--help")
        || rest.iter().any(|a| a == "-h" || a == "--help")
    {
        return Ok(Plan::Help);
    }
    let send = |route, body: Map<String, Value>, ask, stdin| {
        Ok(Plan::Send {
            route,
            body,
            ask,
            stdin,
        })
    };
    let mut body = Map::new();
    match verb.as_str() {
        "ls" | "list" => {
            let (words, _) = split(rest, &[], "ls")?;
            if !words.is_empty() {
                return Err(format!("ls takes no names. {USE}"));
            }
            send("list", body, Ask::Nothing, false)
        }
        "show" => {
            let (words, _) = split(rest, &[], verb)?;
            body.insert("name".into(), json!(name(&words)?));
            send("show", body, Ask::Nothing, false)
        }
        "rm" | "remove" => {
            let (words, flags) = split(rest, &[("--id", true)], verb)?;
            name_or_id(&words, &flags, &mut body)?;
            send("remove", body, Ask::Nothing, false)
        }
        "forget" => {
            let (words, flags) = split(rest, &[("--now", false), ("--id", true)], "forget")?;
            name_or_id(&words, &flags, &mut body)?;
            if !has(&flags, "--now") {
                return Err(
                    "forget drops a connection's kept values at once; say so with --now.".into(),
                );
            }
            body.insert("now".into(), json!(true));
            send("forget", body, Ask::Nothing, false)
        }
        "add" => {
            let (words, flags) = split(rest, ADD_FLAGS, "add")?;
            body.insert("name".into(), json!(name(&words)?));
            let kind =
                one(&flags, "--kind").ok_or("add needs --kind bearer, header, basic, or query.")?;
            body.insert("kind".into(), json!(kind));
            if !has(&flags, "--host") {
                return Err("add needs at least one --host.".into());
            }
            fields(&flags, &mut body)?;
            send("add", body, Ask::NewValue, has(&flags, "--value-stdin"))
        }
        "edit" => {
            let allowed = edit_flags();
            let (words, flags) = split(rest, &allowed, "edit")?;
            body.insert("name".into(), json!(name(&words)?));
            fields(&flags, &mut body)?;
            if body.len() == 1 {
                return Err(format!("Say what to change. {USE}"));
            }
            send(
                "edit",
                body,
                Ask::CurrentValue,
                has(&flags, "--value-stdin"),
            )
        }
        "rotate" => {
            let (words, flags) = split(
                rest,
                &[("--value-stdin", false), ("--keep-id", false)],
                "rotate",
            )?;
            body.insert("name".into(), json!(name(&words)?));
            let ask = if has(&flags, "--keep-id") {
                Ask::CurrentThenNew
            } else {
                Ask::NewValue
            };
            send("rotate", body, ask, has(&flags, "--value-stdin"))
        }
        _ => Err(format!("Unknown connection command {verb}. {USE}")),
    }
}

/// `--id <id>` or one name, into `body`.
fn name_or_id(
    words: &[&str],
    flags: &Flags<'_>,
    body: &mut Map<String, Value>,
) -> Result<(), String> {
    match (one(flags, "--id"), words.is_empty()) {
        (Some(id), true) => {
            body.insert("id".into(), json!(id));
            Ok(())
        }
        (Some(_), false) => Err(format!("Name the connection or give --id, not both. {USE}")),
        (None, _) => {
            body.insert("name".into(), json!(name(words)?));
            Ok(())
        }
    }
}

/// The JSON body with each value's base64 as its first fields, built in one buffer of
/// exactly the size it needs, so no smaller copy is left behind by growth.
fn body_with_values(
    rest: &Map<String, Value>,
    values: &[(&str, &SecretBytes)],
) -> Result<Zeroizing<Vec<u8>>, String> {
    let rest = serde_json::to_vec(rest).map_err(|e| e.to_string())?;
    let encoded: Vec<(&str, Zeroizing<String>)> =
        values.iter().map(|(k, v)| (*k, v.to_base64())).collect();
    let fields: usize = encoded.iter().map(|(k, e)| k.len() + e.len() + 6).sum();
    let tail_len = if rest.len() > 2 { rest.len() } else { 1 };
    // Per field: its quotes, colon, and a comma or the opening brace.
    let mut out = Zeroizing::new(Vec::with_capacity(fields + tail_len));
    out.push(b'{');
    for (i, (key, text)) in encoded.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.push(b'"');
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(b"\":\"");
        out.extend_from_slice(text.as_bytes());
        out.push(b'"');
    }
    if rest.len() > 2 {
        // `rest` is `{...}`: continue after its opening brace.
        out.push(b',');
        out.extend_from_slice(&rest[1..]);
    } else {
        out.push(b'}');
    }
    debug_assert!(out.len() <= out.capacity());
    Ok(out)
}

fn read_failed(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::Interrupted {
        "Cancelled; nothing was sent.".into()
    } else {
        format!("Could not read the value: {e}.")
    }
}

fn read_value(ask: Ask, stdin: bool, name: &str) -> Result<SecretBytes, String> {
    let value = if stdin {
        vapor_os::secrets::read_stdin().map_err(read_failed)?
    } else {
        let prompt = match ask {
            Ask::CurrentValue => format!("Current value of {name} (hidden): "),
            _ => format!("New value for {name} (hidden): "),
        };
        let value = vapor_os::secrets::read_hidden(&prompt).map_err(read_failed)?;
        if matches!(ask, Ask::NewValue | Ask::CurrentThenNew) {
            let again = vapor_os::secrets::read_hidden("Type it again: ").map_err(read_failed)?;
            if !value.same_as(&again) {
                return Err("The two entries differ; nothing was sent.".into());
            }
        }
        value
    };
    if value.is_empty() {
        return Err("No value was given; nothing was sent.".into());
    }
    Ok(value)
}

/// The current value, always from the terminal.
fn read_current(name: &str) -> Result<SecretBytes, String> {
    if !vapor_os::secrets::has_terminal() {
        return Err("--keep-id asks for the current value at a terminal; there is none.".into());
    }
    let value = vapor_os::secrets::read_hidden(&format!("Current value of {name} (hidden): "))
        .map_err(read_failed)?;
    if value.is_empty() {
        return Err("No value was typed; nothing was sent.".into());
    }
    Ok(value)
}

/// Variables whose presence shows the command runs inside a Vapor session or under a
/// coding agent.
const SESSION_MARKERS: &[&str] = &[
    "VAPOR_SESSION_TOKEN",
    "VAPOR_SESSION_CREDENTIAL",
    crate::client::session_access::LINK_ENV,
    "VAPOR_SESSION_ID",
    "VAPOR_ACCOUNT_ID",
    "VAPOR_SESSION_LINES",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
];

/// The first marker `lookup` finds set and not empty.
fn session_marker(lookup: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    SESSION_MARKERS
        .iter()
        .copied()
        .find(|name| lookup(name).is_some_and(|v| !v.trim().is_empty()))
}

/// Checks everything that can be checked before a value is read: not inside a
/// session, a daemon on this computer, and one that offers connections.
async fn ready(client: &VaporClient) -> Result<(), String> {
    if let Some(marker) = session_marker(|name| std::env::var(name).ok()) {
        return Err(format!(
            "Connections are added and changed by the person at this computer, not from inside a session or an agent ({marker} is set)."
        ));
    }
    match client.endpoint() {
        Some(DaemonEndpoint::Tcp { tls: true, .. }) | None => {
            return Err("Connections are reached only on a daemon on this computer. Unset VAPOR_DAEMON_URL, or run this command there.".into());
        }
        Some(ep) if !ep.is_local() => {
            return Err("Connections are reached only on a daemon on this computer. Unset VAPOR_DAEMON_URL, or run this command there.".into());
        }
        Some(_) => {}
    }
    let (status, meta) = client.v2_get("/v2/meta", Duration::from_secs(10)).await?;
    let meta = serde_json::from_slice::<Value>(&meta).unwrap_or(Value::Null);
    let offered = meta["features"]
        .as_array()
        .is_some_and(|list| list.iter().any(|f| f["name"] == "connections"));
    if !offered {
        return Err(match status {
            200..=299 | 404 => "Connections are not available on this daemon.".into(),
            status => format!("The daemon answered {status} for /v2/meta."),
        });
    }
    Ok(())
}

/// Runs `vapor connection ...` and returns the exit code.
pub async fn run(args: &[String]) -> Result<i32, String> {
    let Plan::Send {
        route,
        body,
        ask,
        stdin,
    } = parse(args)?
    else {
        println!("{HELP}");
        return Ok(0);
    };
    let client = VaporClient::from_env()?;
    ready(&client).await?;
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let token = write_token(
        true,
        None,
        std::env::var("VAPOR_AUTH_TOKEN").ok(),
        home.as_deref(),
    )?;
    let label = body["name"].as_str().unwrap_or_default().to_owned();
    let request: Zeroizing<Vec<u8>> = match ask {
        Ask::Nothing => Zeroizing::new(serde_json::to_vec(&body).map_err(|e| e.to_string())?),
        Ask::CurrentThenNew => {
            let current = read_current(&label)?;
            let value = read_value(ask, stdin, &label)?;
            body_with_values(&body, &[("value_b64", &value), ("current_b64", &current)])?
        }
        ask => {
            let value = read_value(ask, stdin, &label)?;
            body_with_values(&body, &[("value_b64", &value)])?
        }
    };
    let (status, reply) = client
        .v2_send(
            "POST",
            &format!("/v2/connections/{route}"),
            Some(&request),
            Some(&token),
            Duration::from_secs(30),
        )
        .await?;
    drop(request);
    let text = answer(status, &reply)?;
    let pretty = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or(text);
    println!("{}", terminal_safe(&pretty));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    fn sent(text: &str) -> (&'static str, Value, Ask, bool) {
        match parse(&args(text)).unwrap() {
            Plan::Send {
                route,
                body,
                ask,
                stdin,
            } => (route, Value::Object(body), ask, stdin),
            Plan::Help => panic!("help"),
        }
    }

    #[test]
    fn each_command_names_one_route() {
        assert_eq!(parse(&args("")).unwrap(), Plan::Help);
        assert_eq!(parse(&args("add --help")).unwrap(), Plan::Help);
        let (route, body, ask, stdin) = sent(
            "add forge --kind header --header X-Api-Key --host api.example.com --host up.example.com \
             --via request,helper:git --extra-header X-Api-Version --sensitive --daily-cap 50 --value-stdin",
        );
        assert_eq!(route, "add");
        assert_eq!(ask, Ask::NewValue);
        assert!(stdin);
        assert_eq!(
            body,
            json!({
                "name": "forge", "kind": "header", "header": "X-Api-Key",
                "hosts": ["api.example.com", "up.example.com"], "via": ["request", "helper:git"],
                "extra_headers": ["X-Api-Version"], "sensitive": true, "daily_cap": 50
            })
        );
        assert_eq!(sent("ls").0, "list");
        assert_eq!(sent("show forge").1, json!({"name": "forge"}));
        assert_eq!(sent("rm forge").0, "remove");
        assert_eq!(
            sent("forget forge --now").1,
            json!({"name": "forge", "now": true})
        );
        let (route, body, ask, stdin) = sent("edit forge --host a.example.com --not-private");
        assert_eq!((route, ask, stdin), ("edit", Ask::CurrentValue, false));
        assert_eq!(
            body,
            json!({"name": "forge", "hosts": ["a.example.com"], "private": false})
        );
        assert_eq!(sent("rotate forge").2, Ask::NewValue);
        assert_eq!(sent("rotate forge --keep-id").2, Ask::CurrentThenNew);
        assert_eq!(sent("rm --id cn_x").1, json!({"id": "cn_x"}));
        assert_eq!(
            sent("forget --id cn_x --now").1,
            json!({"id": "cn_x", "now": true})
        );
    }

    #[test]
    fn a_session_or_an_agent_is_seen_by_more_than_one_variable() {
        let only = |set: &'static str| move |name: &str| (name == set).then(|| "1".to_owned());
        for marker in SESSION_MARKERS {
            assert_eq!(session_marker(only(marker)), Some(*marker));
        }
        assert!(SESSION_MARKERS.len() > 1);
        assert_eq!(session_marker(|_| None), None);
        assert_eq!(session_marker(|_| Some(" ".into())), None);
    }

    #[test]
    fn a_value_is_never_taken_from_an_argument() {
        for line in [
            "add forge --kind bearer --host a.example.com --value abcdefghijklmnop",
            "add forge --kind bearer --host a.example.com --value=abcdefghijklmnop",
            "rotate forge --token abcdefghijklmnop",
            "edit forge --password abcdefghijklmnop",
        ] {
            let err = parse(&args(line)).unwrap_err();
            assert!(err.contains("never taken from the command line"), "{err}");
            assert!(!err.contains("abcdefghijklmnop"));
        }
    }

    #[test]
    fn mistakes_are_named() {
        for (line, part) in [
            ("add forge --host a.example.com", "--kind"),
            ("add forge --kind bearer", "--host"),
            ("edit forge", "Say what to change"),
            ("edit forge --kind basic", "does not go with"),
            ("forget forge", "--now"),
            ("show", "Name the connection"),
            ("show a b", "Name one"),
            (
                "add forge --kind bearer --host a.example.com --port 0",
                "--port",
            ),
            ("edit forge --sensitive --not-sensitive", "not both"),
            ("rm forge --id cn_x", "not both"),
            (
                "add forge --kind bearer --host a.example.com --via env --exposed-env X",
                "does not go with",
            ),
            ("frobnicate", "Unknown"),
        ] {
            let err = parse(&args(line)).unwrap_err();
            assert!(err.contains(part), "{line}: {err}");
        }
    }

    #[test]
    fn the_body_carries_the_value_once_as_base64_in_a_buffer_of_its_size() {
        let value = SecretBytes::copy_of(b"vcanary_0123456789abcdef");
        let mut rest = Map::new();
        rest.insert("name".into(), json!("forge"));
        let body = body_with_values(&rest, &[("value_b64", &value)]).unwrap();
        assert_eq!(body.len(), body.capacity());
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["name"], "forge");
        assert_eq!(parsed["value_b64"], value.to_base64().as_str());
        assert!(!String::from_utf8_lossy(&body).contains("vcanary"));
        let alone = body_with_values(&Map::new(), &[("value_b64", &value)]).unwrap();
        assert_eq!(alone.len(), alone.capacity());
        let parsed: Value = serde_json::from_slice(&alone).unwrap();
        assert_eq!(parsed.as_object().unwrap().len(), 1);
        let current = SecretBytes::copy_of(b"vcanary_current_0123456789");
        let both =
            body_with_values(&rest, &[("value_b64", &value), ("current_b64", &current)]).unwrap();
        assert_eq!(both.len(), both.capacity());
        let parsed: Value = serde_json::from_slice(&both).unwrap();
        assert_eq!(parsed["current_b64"], current.to_base64().as_str());
        assert_eq!(parsed["name"], "forge");
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor presence`: whether the person at this host is free to be interrupted.
use std::time::{Duration, Instant};

use crate::VaporClient;
use vapor_events::presence::{Reading, State};

const HELP: &str = "Check whether the person at this host is free before you interrupt them.

  vapor presence [--json]
  vapor presence wait [--until STATE[,STATE...]] [--timeout SECS] [--json]

The daemon reads the host's session lock, input idle time, displays, microphone,
camera, screen sharing, and video, and reports one state: unknown, away, on_call,
sharing, watching, typing, idle, or available. Typing means a key press in the
last 1.5 seconds. Idle means no input for 5 minutes. A probe the host cannot read
counts as busy and is listed as unread. Presence names no app, window, or process,
and is readable only on its own host.

`wait` returns when the state is one of --until (default: available), and exits 2
with the state at that moment once --timeout passes (default: 600 seconds; 0 checks
once).";

/// The longest one request waits; the daemon refuses more.
const REQUEST_WAIT_SECS: u64 = 60;
/// How long `wait` waits without --timeout.
const DEFAULT_TIMEOUT_SECS: u64 = 600;
/// The exit code when the wait ends before the state arrives.
const TIMED_OUT: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
enum PresenceCommand {
    Help,
    Show {
        json: bool,
    },
    Wait {
        until: Vec<State>,
        timeout: Duration,
        json: bool,
    },
}

fn parse(args: &[String]) -> Result<PresenceCommand, String> {
    let (wait, rest) = match args.split_first() {
        Some((verb, rest)) if verb == "wait" => (true, rest),
        _ => (false, args),
    };
    let mut json = false;
    let mut until = None;
    let mut timeout = None;
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| {
            iter.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value. Run `vapor presence --help`."))
        };
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(PresenceCommand::Help),
            "--json" => json = true,
            "--until" if wait => until = Some(State::parse_set(&value("--until")?)?),
            "--timeout" if wait => {
                timeout = Some(
                    value("--timeout")?
                        .parse::<u64>()
                        .map_err(|_| "Use a whole number of seconds for --timeout.")?,
                )
            }
            other => {
                return Err(format!(
                    "Unknown argument {other}. Run `vapor presence --help`."
                ));
            }
        }
    }
    Ok(if wait {
        PresenceCommand::Wait {
            until: until.unwrap_or_else(|| vec![State::Available]),
            timeout: Duration::from_secs(timeout.unwrap_or(DEFAULT_TIMEOUT_SECS)),
            json,
        }
    } else {
        PresenceCommand::Show { json }
    })
}

/// `available since 14:02:11Z (3m)`, from the reading's own times.
fn line(reading: &Reading) -> String {
    let since = reading.since.to_string();
    let clock = since.get(11..19).unwrap_or(&since);
    let held = reading
        .sampled_at
        .millis()
        .saturating_sub(reading.since.millis())
        / 1000;
    let held = match held {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s => format!("{}h{:02}m", s / 3600, (s / 60) % 60),
    };
    let mut text = format!("{} since {clock}Z ({held})", reading.state);
    if !reading.unread.is_empty() {
        let names: Vec<_> = reading
            .unread
            .iter()
            .map(|s| {
                serde_json::to_value(s)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            })
            .collect();
        text.push_str(&format!(", unread: {}", names.join(", ")));
    }
    text
}

async fn read(client: &VaporClient, query: &str, wait: u64) -> Result<Reading, String> {
    let path = if query.is_empty() {
        "/v2/presence".to_owned()
    } else {
        format!("/v2/presence?{query}")
    };
    let (status, body) = client.v2_get(&path, Duration::from_secs(wait + 10)).await?;
    match status {
        200..=299 => serde_json::from_slice(&body)
            .map_err(|e| format!("The daemon returned an unreadable presence reading: {e}.")),
        404 => Err("The running daemon predates presence. Install this version of Vapor and run `vapor daemon restart`.".into()),
        403 => Err("Presence is readable only on its own host, not through Cloud Relay.".into()),
        status => {
            let message = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("status {status}"));
            Err(format!("The daemon refused the presence read: {message}."))
        }
    }
}

fn print(reading: &Reading, json: bool) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::to_string(reading).map_err(|e| e.to_string())?
        );
    } else {
        println!("{}", line(reading));
    }
    Ok(())
}

/// Runs `vapor presence ...` and returns the exit code.
// spec[impl person.presence.wait]
pub async fn run(args: &[String]) -> Result<i32, String> {
    let command = parse(args)?;
    let (until, timeout, json) = match command {
        PresenceCommand::Help => {
            println!("{HELP}");
            return Ok(0);
        }
        PresenceCommand::Show { json } => {
            let client = VaporClient::from_env()?;
            print(&read(&client, "", 0).await?, json)?;
            return Ok(0);
        }
        PresenceCommand::Wait {
            until,
            timeout,
            json,
        } => (until, timeout, json),
    };
    let client = VaporClient::from_env()?;
    let states: Vec<_> = until.iter().map(|s| s.as_str()).collect();
    let started = Instant::now();
    loop {
        let left = timeout.saturating_sub(started.elapsed()).as_secs();
        let wait = left.min(REQUEST_WAIT_SECS);
        let query = format!("until={}&wait={wait}", states.join(","));
        let reading = read(&client, &query, wait).await?;
        if until.contains(&reading.state) {
            print(&reading, json)?;
            return Ok(0);
        }
        if started.elapsed() >= timeout || left == 0 {
            print(&reading, json)?;
            if !json {
                eprintln!(
                    "The person did not reach {} within {}s.",
                    states.join(" or "),
                    timeout.as_secs()
                );
            }
            return Ok(TIMED_OUT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_events::Timestamp;
    use vapor_events::presence::Signal;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_show_wait_and_refuses_the_rest() {
        assert_eq!(parse(&[]), Ok(PresenceCommand::Show { json: false }));
        assert_eq!(
            parse(&args(&["--json"])),
            Ok(PresenceCommand::Show { json: true })
        );
        assert_eq!(parse(&args(&["--help"])), Ok(PresenceCommand::Help));
        assert_eq!(
            parse(&args(&["wait"])),
            Ok(PresenceCommand::Wait {
                until: vec![State::Available],
                timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
                json: false
            })
        );
        assert_eq!(
            parse(&args(&[
                "wait",
                "--until",
                "available,idle",
                "--timeout",
                "8",
                "--json"
            ])),
            Ok(PresenceCommand::Wait {
                until: vec![State::Available, State::Idle],
                timeout: Duration::from_secs(8),
                json: true
            })
        );
        for bad in [
            &["--until", "available"][..],
            &["wait", "--until", "busy"],
            &["wait", "--timeout", "-1"],
            &["wait", "--timeout"],
            &["later"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_line_names_the_state_its_start_and_unread_probes() {
        let reading = Reading {
            state: State::OnCall,
            since: Timestamp::from_millis(3_600_000),
            sampled_at: Timestamp::from_millis(3_600_000 + 185_000),
            unread: vec![Signal::Camera, Signal::ScreenSharing],
        };
        assert_eq!(
            line(&reading),
            "on_call since 01:00:00Z (3m), unread: camera, screen_sharing"
        );
        let fresh = Reading {
            state: State::Available,
            since: Timestamp::from_millis(0),
            sampled_at: Timestamp::from_millis(42_000),
            unread: vec![],
        };
        assert_eq!(line(&fresh), "available since 00:00:00Z (42s)");
    }
}

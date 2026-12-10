// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor event`: read the daemon's event log.
use crate::VaporClient;
use std::time::Duration;
use vapor_events::query::valid_type_filter;
use vapor_events::{Event, Meta, Page, PageQuery, StreamFrame, Subject};

const HELP: &str = "Read what happened on this host, in the order it was recorded.

  vapor event ls [--after SEQ] [--limit N] [--type TYPE] [--subject KIND/ID] [--json]
  vapor event show <seq>
  vapor event tail [--after SEQ] [--type TYPE] [--subject KIND/ID] [--json]
  vapor event types [--json]

Each event has a position (SEQ) in the host's log. `ls` prints one page after a
position, and its last line names the position to continue from. `tail` prints new
events as the daemon records them, or every event after --after. A TYPE ending in
`.` matches every type under it, as in `--type session.`.

Events hold ids, states, counts, and times. They never hold prompt text, titles,
folders, or model output.";

/// How long a `tail` request waits for a new event before asking again.
const TAIL_WAIT_SECS: u64 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventCommand {
    Tail {
        query: PageQuery,
        from_head: bool,
        json: bool,
    },
    Show {
        seq: u64,
    },
    Ls {
        query: PageQuery,
        json: bool,
    },
    Help,
    Types {
        json: bool,
    },
}

fn parse(args: &[String]) -> Result<EventCommand, String> {
    let Some((verb, rest)) = args.split_first() else {
        return Ok(EventCommand::Help);
    };
    let mut query = PageQuery::default();
    let mut json = false;
    let mut after = None;
    let mut positional = Vec::new();
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| {
            iter.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value. Run `vapor event --help`."))
        };
        match arg.as_str() {
            "-h" | "--help" => return Ok(EventCommand::Help),
            "--json" => json = true,
            "--after" => {
                after = Some(
                    value("--after")?
                        .parse::<u64>()
                        .map_err(|_| "Use a whole number for --after.")?,
                )
            }
            "--limit" => {
                let limit = value("--limit")?
                    .parse::<usize>()
                    .map_err(|_| "Use a whole number for --limit.")?;
                if !(1..=vapor_events::MAX_PAGE).contains(&limit) {
                    return Err(format!(
                        "Use a --limit from 1 to {}.",
                        vapor_events::MAX_PAGE
                    ));
                }
                query.limit = limit;
            }
            "--type" => {
                let event_type = value("--type")?;
                if !valid_type_filter(&event_type) {
                    return Err(format!(
                        "{event_type:?} is not an event type. Run `vapor event types` to list them."
                    ));
                }
                query.event_type = Some(event_type);
            }
            "--subject" => {
                let subject = value("--subject")?;
                Subject::parse(&subject).map_err(|_| {
                    format!("Write the subject as kind/id, as in session/{subject}.")
                })?;
                query.subject = Some(subject);
            }
            other if other.starts_with('-') => {
                return Err(format!("Unknown option {other}. Run `vapor event --help`."));
            }
            other => positional.push(other.to_owned()),
        }
    }
    query.after = after.unwrap_or(0);
    let no_positional = |cmd: EventCommand| {
        if positional.is_empty() {
            Ok(cmd)
        } else {
            Err(format!(
                "Unexpected argument {}. Run `vapor event --help`.",
                positional[0]
            ))
        }
    };
    match verb.as_str() {
        "-h" | "--help" | "help" => Ok(EventCommand::Help),
        "ls" | "list" => no_positional(EventCommand::Ls { query, json }),
        "tail" => no_positional(EventCommand::Tail {
            query,
            from_head: after.is_none(),
            json,
        }),
        "types" => no_positional(EventCommand::Types { json }),
        "show" => match positional.as_slice() {
            [seq] => Ok(EventCommand::Show {
                seq: seq
                    .parse::<u64>()
                    .ok()
                    .filter(|seq| *seq > 0)
                    .ok_or("Use the event's position, a whole number above 0.")?,
            }),
            _ => Err("Name one event position: vapor event show <seq>.".into()),
        },
        other => Err(format!(
            "Unknown event command {other}. Run `vapor event --help`."
        )),
    }
}

/// What to tell a person whose daemon does not serve the event log.
// spec[impl naming.compat.features]
fn meta_refusal(status: u16, meta: Option<&Meta>) -> Option<String> {
    const RESTART: &str = "Install this version of Vapor and run `vapor daemon restart`.";
    match (status, meta) {
        (404, _) => Some(format!(
            "The running daemon predates the event log: it answered 404 for /v2/meta. {RESTART}"
        )),
        (200..=299, Some(meta)) if meta.has_feature(vapor_events::EVENTS_FEATURE) => None,
        (200..=299, Some(_)) => Some(format!(
            "The running daemon does not list the events feature. {RESTART}"
        )),
        (403, _) => Some(
            "The daemon refused the request. The event log is readable only on its own host, not through Cloud Relay.".into(),
        ),
        (status, _) => Some(format!("The daemon answered {status} for /v2/meta.")),
    }
}

fn line(event: &Event) -> String {
    format!(
        "{:>8}  {}  {:<26}  {:<28}  {}",
        event.seq,
        event.time,
        event.event_type,
        event.subject,
        event.trust.as_str()
    )
}

/// `true` when a page comes from another log than the one the reader started on:
/// the daemon's database was made again, and the reader's position means nothing.
fn log_changed(known: &str, page: &Page) -> bool {
    !page.log.is_empty() && page.log != known
}

fn restart_line() -> &'static str {
    "The daemon's event log was made again; reading it from the beginning."
}

fn gap_line(from: u64, to: u64) -> String {
    format!("Events {from} to {to} were removed by retention.")
}

async fn read_meta(client: &VaporClient) -> Result<Meta, String> {
    let (status, body) = client.v2_get("/v2/meta", Duration::from_secs(5)).await?;
    let meta = serde_json::from_slice::<Meta>(&body).ok();
    match meta_refusal(status, meta.as_ref()) {
        Some(message) => Err(message),
        None => meta.ok_or_else(|| "The daemon returned an unreadable /v2/meta.".into()),
    }
}

async fn read_page(client: &VaporClient, query: &PageQuery) -> Result<Page, String> {
    let timeout = Duration::from_secs(query.wait_secs + 10);
    let (status, body) = client
        .v2_get(&format!("/v2/events?{}", query.to_query()), timeout)
        .await?;
    if !(200..300).contains(&status) {
        let message = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("status {status}"));
        return Err(format!("The daemon refused the event page: {message}."));
    }
    let page: Page = serde_json::from_slice(&body)
        .map_err(|e| format!("The daemon returned an unreadable event page: {e}."))?;
    page.check(query.after, query.limit)?;
    Ok(page)
}

fn print_json<T: serde::Serialize>(value: &T, pretty: bool) -> Result<(), String> {
    let text = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    };
    println!("{}", text.map_err(|e| e.to_string())?);
    Ok(())
}

/// Runs `vapor event ...` and returns the exit code.
pub async fn run(args: &[String]) -> Result<i32, String> {
    let command = parse(args)?;
    if command == EventCommand::Help {
        println!("{HELP}");
        return Ok(0);
    }
    let client = VaporClient::from_env()?;
    let meta = read_meta(&client).await?;
    match command {
        EventCommand::Help => unreachable!("handled above"),
        EventCommand::Types { json } => {
            if json {
                return print_json(&meta.event_types, true).map(|()| 0);
            }
            for spec in &meta.event_types {
                let note = if spec.emitted { "" } else { "not emitted yet" };
                let row = format!(
                    "{:<32}  {:<5}  {:<8}  {note}",
                    spec.name,
                    spec.class.as_str(),
                    spec.guarantee
                );
                println!("{}", row.trim_end());
            }
            Ok(0)
        }
        EventCommand::Ls { query, json } => {
            let page = read_page(&client, &query).await?;
            if json {
                return print_json(&page, false).map(|()| 0);
            }
            if let Some(gap) = page.gap {
                println!("{}", gap_line(gap.from, gap.to));
            }
            for event in &page.events {
                println!("{}", line(event));
            }
            if page.next < page.head {
                println!(
                    "More after {}: vapor event ls --after {}",
                    page.next, page.next
                );
            } else if page.events.is_empty() {
                println!("No events after {}.", query.after);
            }
            Ok(0)
        }
        EventCommand::Show { seq } => {
            let query = PageQuery {
                after: seq - 1,
                limit: 1,
                ..PageQuery::default()
            };
            let page = read_page(&client, &query).await?;
            match page.events.into_iter().next() {
                Some(event) if event.seq == seq => print_json(&event, true).map(|()| 0),
                _ => Err(format!(
                    "Event {seq} is not in the log: it was never recorded, or retention removed it."
                )),
            }
        }
        EventCommand::Tail {
            mut query,
            from_head,
            json,
        } => {
            if from_head {
                let head = read_page(
                    &client,
                    &PageQuery {
                        after: 0,
                        limit: 1,
                        ..PageQuery::default()
                    },
                )
                .await
                .map(|page| page.head)?;
                query.after = head;
            }
            query.wait_secs = TAIL_WAIT_SECS;
            let mut log = meta.log.id.clone();
            loop {
                let page = read_page(&client, &query).await?;
                if log_changed(&log, &page) {
                    eprintln!("{}", restart_line());
                    log = page.log;
                    query.after = 0;
                    continue;
                }
                if let Some(gap) = page.gap {
                    if json {
                        print_json(
                            &StreamFrame::Gap {
                                from: gap.from,
                                to: gap.to,
                            },
                            false,
                        )?;
                    } else {
                        println!("{}", gap_line(gap.from, gap.to));
                    }
                }
                for event in &page.events {
                    if json {
                        print_json(event, false)?;
                    } else {
                        println!("{}", line(event));
                    }
                }
                query.after = page.next;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn parses_each_verb_and_refuses_bad_options() {
        assert_eq!(parse(&[]).unwrap(), EventCommand::Help);
        assert_eq!(
            parse(&args(
                "ls --after 40 --limit 5 --type session. --subject harness/claude:work --json"
            ))
            .unwrap(),
            EventCommand::Ls {
                query: PageQuery {
                    after: 40,
                    limit: 5,
                    event_type: Some("session.".into()),
                    subject: Some("harness/claude:work".into()),
                    wait_secs: 0,
                },
                json: true,
            }
        );
        assert_eq!(
            parse(&args("show 7")).unwrap(),
            EventCommand::Show { seq: 7 }
        );
        assert!(matches!(
            parse(&args("tail")).unwrap(),
            EventCommand::Tail {
                from_head: true,
                ..
            }
        ));
        assert!(matches!(
            parse(&args("tail --after 0")).unwrap(),
            EventCommand::Tail {
                from_head: false,
                ..
            }
        ));
        assert_eq!(
            parse(&args("types")).unwrap(),
            EventCommand::Types { json: false }
        );
        assert_eq!(parse(&args("ls --help")).unwrap(), EventCommand::Help);
        for bad in [
            "show",
            "show 0",
            "show x",
            "ls --limit 0",
            "ls --limit 501",
            "ls --type Session",
            "ls --type session",
            "ls --subject session",
            "ls --after",
            "ls extra",
            "ls --since 3",
            "emit x",
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad} must be refused");
        }
    }

    // A command learns what the daemon serves from /v2/meta: an older daemon
    // answers 404, and one without the feature lacks `events`.
    // spec[verify naming.compat.features]
    #[test]
    fn an_older_daemon_is_explained_from_the_feature_list() {
        let older = meta_refusal(404, None).unwrap();
        assert!(older.contains("predates the event log"), "{older}");
        assert!(older.contains("vapor daemon restart"), "{older}");
        let mut meta = Meta::for_host("h", vapor_events::LogStatus::default());
        assert_eq!(meta_refusal(200, Some(&meta)), None);
        meta.features.clear();
        assert!(
            meta_refusal(200, Some(&meta))
                .unwrap()
                .contains("events feature")
        );
        assert!(meta_refusal(403, None).unwrap().contains("Cloud Relay"));
    }

    // A reader whose daemon made its database again starts over: its position in
    // the old log would otherwise wait forever past the new log's head.
    #[test]
    fn tail_starts_over_when_the_log_is_made_again() {
        let page = |log: &str| Page {
            host: "h".into(),
            log: log.into(),
            events: Vec::new(),
            next: 900,
            head: 3,
            gap: None,
        };
        assert!(!log_changed("aaa", &page("aaa")));
        assert!(log_changed("aaa", &page("bbb")));
        assert!(
            !log_changed("aaa", &page("")),
            "an older daemon names no log"
        );
        assert!(restart_line().contains("from the beginning"));
    }

    #[test]
    fn a_line_shows_position_time_type_subject_and_trust() {
        let event = Event::decode(
            br#"{"seq":12,"id":"12","source":"daemon","type":"session.ended",
            "time":"2026-12-07T21:04:11.120Z","received":"2026-12-07T21:04:11.131Z",
            "host":"h","subject":"session/sess-01","trust":"legacy","data":{}}"#,
        )
        .unwrap();
        assert_eq!(
            line(&event),
            "      12  2026-12-07T21:04:11.120Z  session.ended               session/sess-01               legacy"
        );
    }
}

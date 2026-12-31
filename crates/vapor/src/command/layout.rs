// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Read-only layout inspection. A preview never opens a saved screen or a socket.
//! The screen owns the only way to apply a choice.

use serde::Serialize;
use vapor_home::appearance::{self, Style};
use vapor_home::keys::Input;
use vapor_home::link::FromDaemon;
use vapor_home::sample;
use vapor_home::screen::{self, Screen};
use vapor_home::view::{Code, Key};
use vapor_proto::home::{Home, HomeEvent};

const HELP: &str = "\
Preview the session list before changing it.

  vapor layout list [--json]
  vapor layout show [--json]
  vapor layout preview <default|checks|pull> [--size COLSxROWS] [--search] [--keep-model] [--json]

List the choices, read the saved preference, or compare sample rows with
the default. Repeat --size for up to 12 views. Use 30–360 columns and 8–120
rows. --search opens the sample session search before comparing.
Use --keep-model with checks or pull to fill only unused space.

A preview uses sample sessions and makes no changes. Press Ctrl+O in
Vapor to review your own rows. Tab compares the two views. Enter applies
the choice from the review. Esc cancels.";

const SIZES: &[(u16, u16)] = &[(40, 24), (60, 30), (80, 30), (92, 30), (144, 40), (219, 60)];

#[derive(Debug, PartialEq, Eq)]
enum Request {
    List,
    Show,
    Preview {
        choice: Style,
        sizes: Vec<(u16, u16)>,
        search: bool,
        keep_model: bool,
    },
}

fn parse_size(word: &str) -> Option<(u16, u16)> {
    let (a, b) = word.split_once('x')?;
    if ![a, b]
        .iter()
        .all(|s| s.len() <= 3 && s.bytes().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let (width, height) = (a.parse().ok()?, b.parse().ok()?);
    ((30..=360).contains(&width) && (8..=120).contains(&height)).then_some((width, height))
}

fn parse(args: &[String]) -> Result<Request, &'static str> {
    let mut words = args.iter().map(String::as_str).filter(|w| *w != "--json");
    match words.next() {
        Some("list") if words.next().is_none() => Ok(Request::List),
        Some("show") if words.next().is_none() => Ok(Request::Show),
        Some("preview") => {
            let choice = words
                .next()
                .and_then(Style::named)
                .ok_or("Choose default, checks, or pull after preview.")?;
            let mut sizes = Vec::new();
            let mut search = false;
            let mut keep_model = false;
            while let Some(flag) = words.next() {
                match flag {
                    "--size" => {
                        if sizes.len() >= 12 {
                            return Err("Compare at most 12 sizes at once.");
                        }
                        let size = words
                            .next()
                            .and_then(parse_size)
                            .ok_or("Use --size 60x30 with 30–360 columns and 8–120 rows.")?;
                        sizes.push(size);
                    }
                    "--search" if !search => search = true,
                    "--keep-model" if !keep_model && choice != Style::Default => keep_model = true,
                    "--keep-model" => return Err("Use --keep-model once with checks or pull."),
                    _ => {
                        return Err(
                            "Use --size COLSxROWS, --search, --keep-model, or --json with preview.",
                        );
                    }
                }
            }
            if sizes.is_empty() {
                sizes.extend_from_slice(SIZES);
            }
            Ok(Request::Preview {
                choice,
                sizes,
                search,
                keep_model,
            })
        }
        _ => Err(
            "Use vapor layout list, show, or preview. Only a person can apply a layout in Vapor.",
        ),
    }
}

#[derive(Serialize)]
struct Row {
    session: String,
    tap_session: Option<String>,
    row: u16,
    column: u16,
    before: Option<String>,
    after: String,
}

#[derive(Serialize)]
struct Comparison {
    columns: u16,
    rows: u16,
    eligible: usize,
    shown: usize,
    hidden: usize,
    models_replaced: usize,
    behavior_unchanged: bool,
    changes: Vec<Row>,
}

// [screen.widths]
fn compare(
    home: &Home,
    choice: Style,
    (columns, rows): (u16, u16),
    search: bool,
    keep_model: bool,
) -> Comparison {
    let mut screen = Screen::new(screen::parts(), None, None);
    screen.clock(sample::NOW, 0);
    screen.resize(columns, rows);
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))), 0);
    screen.learned(0);
    screen.frame();
    if search {
        let key = Key {
            ctrl: true,
            ..Key::plain(Code::Char('f'))
        };
        screen.input(Input::Key(key), 1000);
        screen.settle(1500);
    }
    let before = screen.frame();
    let mut after = before.clone();
    let report = appearance::fit(&mut after, home, choice, keep_model);
    let mut behavior_unchanged = report.safe && appearance::same_behavior(before, &after);
    let changes = report
        .changes
        .into_iter()
        .map(|change| {
            let tap_session = appearance::tap_session(&after, change.col, change.row);
            behavior_unchanged &= tap_session.as_ref() == Some(&change.session)
                && tap_session == appearance::tap_session(before, change.col, change.row);
            Row {
                tap_session,
                session: change.session,
                row: change.row,
                column: change.col,
                before: (!change.before.is_empty()).then_some(change.before),
                after: change.after,
            }
        })
        .collect();
    Comparison {
        columns,
        rows,
        eligible: report.eligible,
        shown: report.visible,
        hidden: report.hidden,
        models_replaced: report.replaced,
        behavior_unchanged,
        changes,
    }
}

fn reject(json: bool, reason: &str) -> Result<i32, String> {
    if json {
        println!(
            "{}",
            serde_json::json!({"version":1,"ok":false,"error":reason})
        );
        Ok(2)
    } else {
        Err(format!("{reason} Run `vapor layout --help` for examples."))
    }
}

pub(super) fn run(args: &[String]) -> Result<i32, String> {
    if args.is_empty() || super::asks_for_help(args) {
        println!("{HELP}");
        return Ok(0);
    }
    let json = args.iter().any(|s| s == "--json");
    if args.iter().filter(|s| *s == "--json").count() > 1 {
        return reject(true, "Use --json once.");
    }
    let request = match parse(args) {
        Ok(request) => request,
        Err(e) => return reject(json, e),
    };
    match request {
        Request::List => {
            let choices = [Style::Default, Style::Checks, Style::Pull];
            if json {
                let styles = choices.map(|s| serde_json::json!({"id":s.name(),"label":s.label()}));
                println!(
                    "{}",
                    serde_json::json!({"version":1,"ok":true,"styles":styles,"apply":"Ctrl+O"})
                );
            } else {
                for style in choices {
                    println!("{:<10} {}", style.name(), style.label());
                }
                println!("Run `vapor layout preview checks` to compare sample rows.");
            }
        }
        Request::Show => {
            let Some(dir) = vapor_os::paths::state_dir() else {
                return reject(json, "Vapor couldn’t find its state folder.");
            };
            let Ok((style, keep_model)) = Style::read(&dir) else {
                return reject(
                    json,
                    "Vapor couldn’t read the saved layout. Choose it again with Ctrl+O.",
                );
            };
            if json {
                println!(
                    "{}",
                    serde_json::json!({"version":1,"ok":true,"saved":style.name(),"keep_model":keep_model})
                );
            } else {
                println!("Saved layout   {}", style.label());
                if style != Style::Default {
                    println!("Keep model     {}", if keep_model { "On" } else { "Off" });
                }
            }
        }
        Request::Preview {
            choice,
            sizes,
            search,
            keep_model,
        } => {
            let home = match crate::embedded_text::session_sample() {
                Ok(home) => home,
                Err(reason) => return reject(json, &reason),
            };
            let samples = sizes
                .into_iter()
                .map(|size| compare(&home, choice, size, search, keep_model))
                .collect::<Vec<_>>();
            let ok = samples.iter().all(|sample| sample.behavior_unchanged);
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "version":1,"ok":ok,"source":"sample","from":"default","to":choice.name(),
                        "search":search,"keep_model":keep_model,"applied":false,"samples":samples
                    })
                );
            } else {
                let mode = if keep_model { " · keep model" } else { "" };
                println!("Sample sessions   Default → {}{mode}", choice.label());
                for s in samples {
                    let summary = if !s.behavior_unchanged {
                        "Blocked. An action changed.".to_owned()
                    } else if s.eligible == 0 {
                        "No matching change".to_owned()
                    } else {
                        format!(
                            "{} shown · {} won’t fit · {} {} hidden",
                            s.shown,
                            s.hidden,
                            s.models_replaced,
                            if s.models_replaced == 1 {
                                "model"
                            } else {
                                "models"
                            }
                        )
                    };
                    println!("{:<10} {summary}", format!("{}x{}", s.columns, s.rows));
                    for row in s.changes {
                        println!(
                            "           {}   {} → {}",
                            row.session,
                            row.before.as_deref().unwrap_or("space"),
                            row.after
                        );
                    }
                }
                if ok {
                    println!(
                        "Keys, taps, and answers unchanged. Press Ctrl+O in Vapor to review your rows."
                    );
                }
            }
            if !ok {
                return Ok(1);
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_is_bounded_and_never_applies() {
        let parse =
            |s: &str| super::parse(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(
            parse("preview pull --json --search --size 60x30 --size 219x60"),
            Ok(Request::Preview {
                choice: Style::Pull,
                sizes: vec![(60, 30), (219, 60)],
                search: true,
                keep_model: false,
            })
        );
        for text in [
            "apply checks",
            "preview",
            "preview CHECKS",
            "preview default --keep-model",
            "preview pull --keep-model --keep-model",
            "show --apply",
            "preview checks --size",
            "preview pull --search --search",
            "preview checks --size 40x0",
            "preview checks --size 4294967296x1",
            "preview checks --size 400x90",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        assert!(parse(&format!("preview checks {}", "--size 80x24 ".repeat(13))).is_err());
    }
    #[test]
    fn sample_changes_the_label_without_redirecting_a_tap() {
        let home = crate::embedded_text::session_sample().unwrap();
        let checks = compare(&home, Style::Checks, (218, 60), false, false);
        assert!(checks.behavior_unchanged);
        assert!(
            checks
                .changes
                .iter()
                .any(|r| r.session == "s2" && r.after == "2/7")
        );
        let pr = compare(&home, Style::Pull, (60, 30), false, false);
        assert!(pr.behavior_unchanged);
        assert!(pr.changes.iter().any(|r| r.after == "#418"));
        // The smaller grid has room for #421. At 218×60, #402 fits too.
        for (size, number, id) in [((156, 40), "#421", "s10"), ((218, 60), "#402", "s5")] {
            let search = compare(&home, Style::Pull, size, true, false);
            assert!(search.behavior_unchanged);
            assert!(
                search
                    .changes
                    .iter()
                    .any(|r| r.after == number && r.tap_session.as_deref() == Some(id))
            );
        }
    }
    #[test]
    fn optional_model_can_be_kept_at_both_sizes() {
        let home = crate::embedded_text::session_sample().unwrap();
        let narrow = compare(&home, Style::Checks, (60, 30), false, true);
        assert_eq!((narrow.shown, narrow.models_replaced), (1, 0));
        let search = compare(&home, Style::Checks, (60, 30), true, true);
        assert_eq!((search.hidden, search.models_replaced), (1, 0));
        assert!(search.behavior_unchanged);
        let wide = compare(&home, Style::Checks, (218, 60), false, true);
        assert_eq!((wide.shown, wide.models_replaced), (1, 0));
        assert!(narrow.behavior_unchanged && wide.behavior_unchanged);
    }
    proptest::proptest! {
        #[test]
        fn invalid_dimensions_never_allocate_an_unbounded_frame(word in ".{0,48}") {
            if let Some((cols,rows))=parse_size(&word){
                proptest::prop_assert!((30..=360).contains(&cols) && (8..=120).contains(&rows));
            }
        }
    }
}

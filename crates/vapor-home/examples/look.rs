// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Prints one frame of the screen, from a made-up day, so that a person can review it.
//!
//! ```text
//! cargo run -p vapor-home --example look -- --width 80 --height 30 --state busy
//! cargo run -p vapor-home --example look -- --keys "ctrl+f l o c k" --svg lock.svg --light
//! cargo run -p vapor-home --example look -- --color --overlay pictures.svg > cells.ansi
//! cargo run -p vapor-home --example look -- --all target/look
//! ```

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::cell::RefCell;
use std::collections::HashMap;
use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::OnceLock;
use std::thread::sleep;
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;
use vapor_home::columns::HIGH;
use vapor_home::first_run::{FirstRun, Found, Here, Startup};
use vapor_home::grid::sgr;
use vapor_home::keys::Input;
use vapor_home::link::FromDaemon;
use vapor_home::paint::Canvas;
use vapor_home::pictures::Picture;
use vapor_home::prompt::Prompt;
use vapor_home::queue::Queue;
use vapor_home::sample;
use vapor_home::saved::Saved;
use vapor_home::screen::{self, Effect, Screen};
use vapor_home::theme::{Colors, Depth, Look, Paint, Rgb, Theme};
use vapor_home::view::{CellWidth, Code, Key, Which};
use vapor_home::voice::Voice;
use vapor_proto::dispatch::Launched;
use vapor_proto::home::{
    Answer, Choice, Client, Effort, Family, Home, HomeEvent, HomeReply, HomeRequest, Instead,
    LoginState, MomentKind, Need, NeedKind, Outlook, Reply, Rex, Room, SessionState, Target,
};
use vapor_proto::views::{Edit, Subject, Submission, View};

/// From the first answer to Other, then the key that speaks.
const SPEAK: &str = "right right right f2";

/// Up wraps past Mission and the four connections to payments. The number
/// of model rows above payments depends on the width.
const MIXED_CONNECTION: &str = "tab up up up up up";

const HELP: &str = "look [--width N] [--height N] [--dark | --light] [--plain] [--color]
     [--frame N] [--state busy|view|proposal|widgets|activity|markdown|landing|projects|team|nine|eleven|too-soon|evening|answered|one|many|crowd|stopped|old-daemon|rough|morning|quiet|awake|unlocked|low]
     [--state careful|queue|needs|dialog|twenty|long-request|spoken|download|offline|prompt|fuel|packed]
     [--state started|uncounted|voice|voice-paused|voice-asks|voice-denied|used-up|instead]
     [--state first-run|sign-in|no-rex|defaults|key|remote-control]
     [--state connections|mixed|bound|blocked|managed|managed-empty|managed-invalid|managed-stale|mixed-defaults]
     [--type TEXT] [--tap WORDS] [--keys \"tab right ctrl+f\"] [--point WORDS] [--drag \"FROM|TO\"]
     [--svg FILE] [--overlay FILE]
look --all FOLDER";

struct Shot {
    cols: u16,
    rows: u16,
    frame: usize,
    light: bool,
    /// As in a terminal that shows no pictures.
    plain: bool,
    /// How many colors the terminal has.
    depth: Depth,
    color: bool,
    overlay: Option<String>,
    state: String,
    /// Which request a queue capture starts on, counting from zero.
    request: usize,
    text: Option<String>,
    /// Words on screen to tap, before the keys. `@claude-b` is the login with this ID.
    tap: String,
    keys: String,
    /// Words that the pointer comes to in the end.
    point: String,
    /// Words that the pointer drags over in the end. A `|` stands between the first and the last.
    drag: String,
}

impl Default for Shot {
    fn default() -> Self {
        Self {
            cols: 80,
            frame: 0,
            rows: 30,
            light: false,
            plain: false,
            depth: Depth::Full,
            color: false,
            overlay: None,
            state: "busy".into(),
            request: 0,
            text: None,
            tap: String::new(),
            keys: String::new(),
            point: String::new(),
            drag: String::new(),
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut shot = Shot::default();
    let mut svg = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value.\n{HELP}"));
        match arg.as_str() {
            "--frame" => shot.frame = value()?.parse()?,
            "--width" => shot.cols = value()?.parse()?,
            "--height" => shot.rows = value()?.parse()?,
            "--dark" => shot.light = false,
            "--light" => shot.light = true,
            "--plain" => shot.plain = true,
            "--color" => shot.color = true,
            "--state" => shot.state = value()?,
            "--type" => shot.text = Some(value()?),
            "--tap" => shot.tap = value()?,
            "--keys" => shot.keys = value()?,
            "--point" => shot.point = value()?,
            "--drag" => shot.drag = value()?,
            "--overlay" => shot.overlay = Some(value()?),
            "--svg" => svg = Some(value()?),
            "--all" => return all(Path::new(&value()?)),
            _ => return Err(HELP.into()),
        }
    }
    let (canvas, theme) = shot.draw()?;
    if let Some(path) = &shot.overlay {
        std::fs::write(path, overlay(&canvas, &shot))?;
    }
    if shot.color {
        print!("{}", in_color(&canvas));
    } else {
        print!("{}", canvas.grid.text());
    }
    if let Some(path) = svg {
        std::fs::write(path, draw_svg(&canvas, &theme, &shot))?;
    }
    Ok(())
}

/// The views worth a review, each at the sizes that matter, with a page that shows them all.
fn all(folder: &Path) -> Result<(), Box<dyn Error>> {
    std::fs::create_dir_all(folder)?;
    // The name, the state, what to tap, the keys, and where the pointer is.
    let small = [
        ("busy", "busy", "", "", ""),
        ("session-fuel", "fuel", "Fix", "", ""),
        ("mission-fuel", "fuel", "Move", "", ""),
        ("packed", "packed", "", "", ""),
        ("view", "view", "", "", ""),
        ("proposal", "proposal", "", "", ""),
        ("widgets", "widgets", "", "", ""),
        ("activity", "activity", "", "", ""),
        ("markdown", "markdown", "Release", "", ""),
        ("landing", "landing", "", "", ""),
        ("projects", "projects", "", "", ""),
        ("quiet", "quiet", "", "", ""),
        ("unlocked", "unlocked", "", "", ""),
        ("keys", "busy", "", "down ?", ""),
        ("issue", "quiet", "", "? ctrl+b", ""),
        ("first-run", "first-run", "", "", ""),
        ("sign-in", "sign-in", "", "", ""),
        ("no-rex", "no-rex", "", "", ""),
        ("key", "key", "", "", ""),
        ("queue", "queue", "", "", ""),
        ("queue-open", "busy", "NEEDS YOU", "", ""),
        ("offline", "offline", "", "", ""),
        ("board", "busy", "", "tab", ""),
        ("connections", "connections", "", "tab down", ""),
        ("choose-connection", "connections", "", "tab", ""),
        ("mixed", "mixed", "", "tab", ""),
        ("mixed-connection", "mixed", "", MIXED_CONNECTION, ""),
        ("bound", "bound", "", "tab", ""),
        ("blocked", "blocked", "", "tab", ""),
        ("managed", "managed", "", "tab", ""),
        ("managed-default", "managed", "", "tab down", ""),
        ("managed-save", "managed", "", "tab down down down down", ""),
        ("managed-empty", "managed-empty", "", "tab", ""),
        ("managed-invalid", "managed-invalid", "", "tab", ""),
        ("managed-stale", "managed-stale", "", "tab", ""),
        ("mixed-defaults", "mixed-defaults", "", "tab", ""),
        ("used-up", "busy", "", "tab down down enter", ""),
        ("names", "busy", "", "space @ s", ""),
        ("folders", "busy", "", "space @ f o l d e r enter", ""),
        ("sessions", "busy", "", "ctrl+f", ""),
        ("search", "busy", "", "ctrl+f l o c k", ""),
        ("logins", "low", "Add a login", "esc", ""),
        ("login", "busy", "@claude-b", "", ""),
        ("login-old", "low", "@claude-b", "", ""),
        ("login-remove", "busy", "@claude-b", REMOVE, ""),
        ("rough", "rough", "", "", ""),
    ];
    let large = [
        ("busy", "busy", "", "", ""),
        ("session-fuel", "fuel", "Fix", "", ""),
        ("mission-fuel", "fuel", "Move", "", ""),
        ("activity", "activity", "", "", ""),
        ("markdown", "markdown", "Release", "", ""),
        ("landing", "landing", "", "", ""),
        ("projects", "projects", "", "", ""),
        ("quiet", "quiet", "", "", ""),
        ("unlocked", "unlocked", "", "", ""),
        ("many", "many", "", "", ""),
        ("morning", "morning", "", "", ""),
        ("rough", "rough", "", "", ""),
        ("queue", "queue", "", "", ""),
        ("needs", "needs", "", "", ""),
        ("keys", "busy", "", "down ?", ""),
        ("first-run", "first-run", "", "", ""),
        ("board", "busy", "", "tab", ""),
        ("connections", "connections", "", "tab down", ""),
        ("choose-connection", "connections", "", "tab", ""),
        ("mixed", "mixed", "", "tab", ""),
        ("mixed-connection", "mixed", "", MIXED_CONNECTION, ""),
        ("bound", "bound", "", "tab", ""),
        ("blocked", "blocked", "", "tab", ""),
        ("managed", "managed", "", "tab", ""),
        ("managed-default", "managed", "", "tab down", ""),
        ("managed-save", "managed", "", "tab down down down down", ""),
        ("managed-empty", "managed-empty", "", "tab", ""),
        ("managed-invalid", "managed-invalid", "", "tab", ""),
        ("managed-stale", "managed-stale", "", "tab", ""),
        ("mixed-defaults", "mixed-defaults", "", "tab", ""),
        ("search", "busy", "", "ctrl+f l o c k", ""),
        ("tile", "busy", "", "ctrl+u right right down", ""),
        ("session", "busy", "", "", "Found the race"),
        ("mission", "busy", "", "", "Move billing"),
        ("login", "busy", "", "", "@codex-a"),
        ("login-open", "busy", "@claude-b", "", ""),
        ("login-remove", "busy", "@claude-b", REMOVE, ""),
        ("logins", "low", "", "", "@claude-b"),
    ];
    let windows = [
        (99, 82, false),
        (104, 39, false),
        (156, 82, false),
        (219, 60, false),
        (315, 87, true),
        (360, 93, false),
    ];
    let panes = [
        (30, 24, false),
        (36, 24, false),
        (40, 24, false),
        (54, 30, false),
        (54, 60, false),
        (60, 24, true),
        (84, 40, false),
        (80, 30, false),
        (80, 30, true),
        (80, 12, false),
    ];
    // The queue in the panes that people have beside their sessions.
    let needs = [
        ("queue", "queue", "", "", ""),
        ("needs", "needs", "", "", ""),
        ("needs-edit", "needs", "", "", ""),
        ("needs-question", "needs", "", "", ""),
        ("needs-dialog", "dialog", "", "", ""),
        ("needs-dialog-read", "dialog", "Read message", "", ""),
        ("needs-sign-in", "needs", "", "", ""),
        ("needs-twenty", "twenty", "", "", ""),
        ("needs-long", "long-request", "", "", ""),
        ("needs-long-read", "long-request", "", "enter", ""),
        ("needs-long-choices", "long-request", "", "enter up", ""),
        ("needs-spoken", "spoken", "", SPEAK, ""),
        ("needs-download", "download", "", SPEAK, ""),
    ];
    let beside = [
        (36, 20, false),
        (54, 24, false),
        (54, 40, false),
        (84, 40, false),
        (219, 14, false),
        (219, 32, false),
    ];
    // What Vapor does by itself, before the first session and later.
    let settings = [
        ("defaults", "defaults", "", "", ""),
        ("defaults-off", "defaults", "", "up space", ""),
        ("settings", "busy", "Settings", "", ""),
        ("settings-off", "careful", "Settings", "down down", ""),
        ("settings-saved", "rough", "Settings", "", ""),
        // Somebody who updates in the middle of their work.
        ("defaults-busy", "update", "", "", ""),
    ];
    let both = [
        (40, 24, false),
        (40, 52, false),
        (40, 52, true),
        (54, 24, false),
        (54, 24, true),
        (54, 40, false),
        (60, 40, false),
        (60, 40, true),
        (80, 24, false),
        (80, 30, false),
        (80, 30, true),
        (156, 50, false),
        (156, 50, true),
    ];
    // Nine logins, at the sizes that decide how their rows look, and with one of them open. In
    // a low pane, the fourth row says how many more there are.
    let nine = [
        ("nine", "nine", "", "", ""),
        ("nine-row", "nine", "@codex-ana", "esc", ""),
        (
            "nine-fourth",
            "nine",
            "@claude-alex",
            "esc down down down",
            "",
        ),
        ("nine-login", "nine", "@claude-alex", "", ""),
        ("nine-empty", "nine", "2×0", "", ""),
    ];
    let usage = [
        (36, 24, false),
        (36, 60, false),
        (54, 24, false),
        (54, 40, false),
        (54, 60, false),
        (54, 60, true),
        (84, 40, false),
        (84, 60, false),
        // The narrowest lists beside a preview, and the widest.
        (92, 40, false),
        (200, 60, false),
        (99, 82, false),
        (104, 39, false),
        (156, 82, false),
        (315, 87, true),
        (360, 93, false),
    ];
    // The missions as they are, all of them, and one with its details.
    let missions = [
        ("missions", "busy", "", "", ""),
        ("missions-all", "busy", "5 active", "", ""),
        ("missions-details", "busy", "5 active", "home enter", ""),
        ("missions-rough", "rough", "5 active", "", ""),
        ("missions-uncounted", "uncounted", "5 active", "", ""),
    ];
    let lists = [
        (36, 60, false),
        (54, 40, false),
        (54, 24, false),
        (84, 45, false),
        (99, 82, false),
        (104, 39, false),
        (156, 82, false),
        (315, 87, true),
        (360, 93, false),
    ];
    // The list of the sessions in all of its forms, in panes that people have.
    let list = [
        ("list", "busy", "", "", ""),
        ("list-team", "team", "Fix upload", "", ""),
        ("list-answered", "answered", "", "", ""),
        ("list-one", "one", "", "", ""),
        ("list-many", "many", "", "", ""),
        ("list-crowd", "crowd", "", "", ""),
        ("list-stopped", "stopped", "", "", ""),
        ("list-old-daemon", "old-daemon", "", "", ""),
        ("list-projects", "projects", "", "", ""),
        ("list-closed", "busy", "closed in the last", "", ""),
        ("list-chapters", "busy", "Draft", "", ""),
        ("list-outside", "busy", "Outside Rex", "", ""),
    ];
    let real = [
        (36, 20, false),
        (54, 24, false),
        (54, 40, false),
        (54, 44, false),
        (54, 45, true),
        (99, 82, false),
        (104, 39, false),
        (156, 82, false),
    ];
    // Panes so low that the lists have to give way.
    let short = [
        ("short", "busy", "", "", ""),
        ("short-quiet", "quiet", "", "", ""),
        ("short-crowd", "crowd", "", "down", ""),
    ];
    let low = [
        (36, 12, false),
        (54, 8, false),
        (54, 15, false),
        (156, 15, false),
    ];
    // Every login of one client is empty, first as one row and then each by itself.
    let evening = [
        ("evening", "evening", "", "", ""),
        ("evening-each", "evening", "3×0", "", ""),
    ];
    let evenings = [
        (36, 40, false),
        (54, 60, false),
        (80, 30, true),
        (99, 82, false),
        (200, 60, false),
    ];
    // For the README: a session with its preview, narrow enough that people can read it there.
    let readme = [("readme", "nine", "", "down down down down down", "")];
    let page_wide = [(132, 56, false), (132, 56, true)];
    // The prompt at the widths of a pane in Rex.
    let prompt = [
        ("prompt", "prompt", "", "", ""),
        ("prompt-models", "prompt", "", "tab", ""),
        (
            "prompt-levels",
            "prompt",
            "",
            "tab right right right right",
            "",
        ),
        ("prompt-ultra", "prompt", "", "shift+tab", ""),
        ("prompt-names", "prompt", "", "@ s", ""),
        ("prompt-commands", "prompt", "", "/", ""),
        ("prompt-started", "started", "", "enter", ""),
        ("prompt-used-up", "used-up", "", "", ""),
        ("prompt-instead", "instead", "", "", ""),
        ("prompt-instead-models", "instead", "", "tab", ""),
        ("prompt-voice", "voice", "", "", ""),
        ("prompt-voice-paused", "voice-paused", "", "", ""),
        ("prompt-voice-asks", "voice-asks", "", "", ""),
    ];
    let in_rex = [
        (30, 24, false),
        (36, 40, false),
        (54, 40, false),
        (54, 24, false),
        (54, 40, true),
        (84, 40, false),
        (99, 82, false),
        (104, 39, false),
        (156, 82, false),
        (315, 87, true),
        (360, 93, false),
    ];
    let small = small.iter().map(|view| (view, &panes[..]));
    let views = small
        .chain(large.iter().map(|view| (view, &windows[..])))
        .chain(nine.iter().map(|view| (view, &usage[..])))
        .chain(evening.iter().map(|view| (view, &evenings[..])))
        .chain(prompt.iter().map(|view| (view, &in_rex[..])))
        .chain(needs.iter().map(|view| (view, &beside[..])))
        .chain(list.iter().map(|view| (view, &real[..])))
        .chain(settings.iter().map(|view| (view, &both[..])))
        .chain(missions.iter().map(|view| (view, &lists[..])))
        .chain(short.iter().map(|view| (view, &low[..])))
        .chain(readme.iter().map(|view| (view, &page_wide[..])));
    let (mut text, mut page) = (String::new(), String::from(PAGE));
    for (&(view, state, tap, keys, point), sizes) in views {
        let _ = writeln!(page, "<h2>{view}</h2>");
        for &(cols, rows, light) in sizes {
            let mut shot = Shot {
                cols,
                rows,
                light,
                state: state.into(),
                request: match view {
                    "needs-edit" => 1,
                    "needs-question" | "needs-spoken" | "needs-download" => 2,
                    "needs-sign-in" | "needs-twenty" => 3,
                    _ => 0,
                },
                tap: tap.into(),
                keys: keys.into(),
                point: point.into(),
                ..Shot::default()
            };
            let name = format!("{view}-{cols}x{rows}{}", if light { "-light" } else { "" });
            let (canvas, theme) = match shot.draw() {
                Ok(drawn) => drawn,
                // A pane may have no room for the words to tap. The others are still worth it.
                Err(why) => {
                    println!("{name} is missing. {why}");
                    continue;
                }
            };
            std::fs::write(
                folder.join(format!("{name}.svg")),
                draw_svg(&canvas, &theme, &shot),
            )?;
            let _ = writeln!(page, "<img src=\"{name}.svg\" alt=\"{name}\">");
            shot.plain = true;
            let (canvas, _) = shot.draw()?;
            let edge = "─".repeat(usize::from(cols));
            let _ = writeln!(text, "{name}\n{edge}\n{}{edge}\n", canvas.grid.text());
            // The same with color codes, for a page that shows a terminal.
            std::fs::write(folder.join(format!("{name}.ansi")), in_color(&canvas))?;
        }
    }
    // The same day in terminals that can do less.
    for (name, depth) in [
        ("no-pictures", Depth::Full),
        ("few-colors", Depth::Few),
        ("no-colors", Depth::None),
    ] {
        for (cols, rows) in [(54, 40), (156, 82)] {
            let shot = Shot {
                cols,
                rows,
                plain: true,
                depth,
                keys: "down".into(),
                ..Shot::default()
            };
            let (canvas, theme) = shot.draw()?;
            let name = format!("{name}-{cols}x{rows}.svg");
            std::fs::write(folder.join(&name), draw_svg(&canvas, &theme, &shot))?;
            let _ = writeln!(page, "<img src=\"{name}\" alt=\"{name}\">");
        }
    }
    // The start page of vapor.town shows these in the theme of whoever reads it, each as tall as
    // what is in it.
    for cols in [150, 80, 40] {
        let mut shot = Shot {
            cols,
            rows: HIGH - 1,
            plain: true,
            state: "site".into(),
            ..Shot::default()
        };
        while let Some(free) = free_rows(&shot.draw()?.0.grid.text()) {
            shot.rows -= free;
        }
        for (light, theme) in [(false, ""), (true, "-light")] {
            shot.light = light;
            let frame = in_color(&shot.draw()?.0);
            std::fs::write(folder.join(format!("site-{cols}{theme}.ansi")), frame)?;
        }
    }
    std::fs::write(folder.join("all.txt"), text)?;
    std::fs::write(folder.join("index.html"), page)?;
    Ok(())
}

/// How many rows a pane could do without: all but one of its longest run of empty rows, which
/// is above the missions.
fn free_rows(text: &str) -> Option<u16> {
    let rows: Vec<_> = text.lines().map(|row| row.trim().is_empty()).collect();
    let runs = rows.chunk_by(|one, next| one == next);
    let longest = runs.filter(|run| run[0]).map(<[bool]>::len).max()?;
    u16::try_from(longest - 1).ok().filter(|free| *free > 0)
}

/// From the first action of a login to its last one, which asks first.
const REMOVE: &str = "right right right right enter";

const PAGE: &str = "<!doctype html>\n<meta charset=\"utf-8\">\n<title>Vapor</title>\n<style>\
    body { background: #888; font: 14px system-ui; margin: 24px }\
    img { margin: 0 16px 16px 0; vertical-align: top; border-radius: 8px }</style>\n";

impl Shot {
    /// The computer that setup shows.
    fn here(&self) -> Here {
        let (rex, found) = match self.state.as_str() {
            "no-rex" => (Rex::NotInstalled, Found::Asking),
            "sign-in" | "connections" | "blocked" => (Rex::Connected, Found::SignedOut),
            _ => (Rex::Connected, Found::SignedIn),
        };
        Here {
            rex,
            startup: if matches!(
                self.state.as_str(),
                "defaults"
                    | "update"
                    | "key"
                    | "remote-control"
                    | "connections"
                    | "blocked"
                    | "managed"
                    | "managed-empty"
                    | "managed-invalid"
                    | "managed-stale"
            ) {
                Startup::Automatic
            } else {
                Startup::Install
            },
            login: false,
            clients: vec![
                (Client::Claude, found),
                (Client::Codex, found),
                (Client::Antigravity, Found::NotInstalled),
            ],
        }
    }

    fn draw(&self) -> Result<(Canvas, Theme), Box<dyn Error>> {
        let (mut home, text) = match self.state.as_str() {
            "busy" | "queue" | "offline" | "view" | "proposal" | "widgets" => {
                (sample::busy(), "Fix the flaky upload test")
            }
            "team" => (team(), ""),
            "activity" => (activity(), ""),
            "fuel" => (fuel(), ""),
            "packed" => (sample::packed(), ""),
            "markdown" => (sample::markdown(), ""),
            "landing" => (landing(), ""),
            "projects" => (projects(), ""),
            "nine" => (sample::nine(), "Fix the flaky upload test"),
            "eleven" => (sample::eleven(), ""),
            "too-soon" => (sample::too_soon(), ""),
            "evening" => (sample::evening(), ""),
            "prompt" | "voice" | "voice-paused" | "voice-asks" | "voice-denied" => (people(), ""),
            "started" => (people(), "Fix the flaky upload test"),
            "many" => (sample::many(40), ""),
            "crowd" => (sample::many(400), ""),
            "answered" => (answered(), ""),
            "one" => (one(), ""),
            "stopped" => (stopped(), ""),
            "old-daemon" => (old_daemon(), ""),
            "morning" => (sample::morning(41), ""),
            "rough" => (sample::rough(), ""),
            "needs" | "spoken" | "download" => (needs(), "Fix the flaky upload test"),
            "dialog" => (dialog(), ""),
            "twenty" => (twenty(), ""),
            "long-request" => (long_request(), ""),
            "site" => (site(), "Fix the flaky upload test"),
            "low" => (low(), ""),
            "uncounted" => (uncounted(), ""),
            "used-up" => (full(None), ""),
            "instead" => (full(Some(Family::Astra)), ""),
            "careful" => (sample::careful(), ""),
            "quiet" | "awake" | "unlocked" | "key" | "remote-control" => (sample::quiet(), ""),
            "first-run" | "sign-in" | "no-rex" => (sample::first_run(), ""),
            "connections" => (sample::connections(), "Check the build"),
            "managed" | "managed-empty" | "managed-invalid" | "managed-stale"
            | "mixed-defaults" => {
                let mut home = match self.state.as_str() {
                    "mixed-defaults" => {
                        let mut home = sample::quiet();
                        home.choices.connections = sample::connections().choices.connections;
                        home
                    }
                    "managed-empty" | "managed-invalid" => sample::first_run(),
                    _ => sample::connections(),
                };
                home.choices.connection_policy.managed = true;
                home.choices.connection_policy.managed_preferences = true;
                home.choices.connection_policy.connections_only = self.state != "mixed-defaults";
                home.choices.connections_invalid = self.state == "managed-invalid";
                if !home.choices.connections.is_empty() {
                    for index in [1, 2] {
                        let c = &home.choices.connections[index];
                        let stale = self.state == "managed-stale" && index == 2;
                        let default = vapor_proto::connection::ConnectionDefault {
                            id: c.id.clone(),
                            revision: if stale {
                                "b".repeat(64)
                            } else {
                                c.revision.clone()
                            },
                            admin: index == 1,
                            stale,
                        };
                        home.choices
                            .connection_policy
                            .defaults
                            .insert(c.source.provider(), default);
                    }
                }
                (home, "Check the build")
            }
            "mixed" | "bound" => {
                let mut home = sample::quiet();
                home.choices.connections = sample::connections().choices.connections;
                if self.state == "bound" {
                    home.choices
                        .connection_projects
                        .insert("/src".into(), "tools".into());
                }
                (home, "Check the build")
            }
            "blocked" => {
                let mut home = sample::first_run();
                home.choices.connections_invalid = true;
                (home, "Check the build")
            }
            "defaults" => (sample::defaults(), ""),
            "update" => {
                let mut home = sample::busy();
                home.settings.confirmed = false;
                (home, "")
            }
            other => return Err(format!("There is no state {other}.\n{HELP}").into()),
        };
        if self.state != "old-daemon" {
            use vapor_proto::home::{WakeMode, WakeSupport};
            home.wake.support = WakeSupport::Display;
            home.wake.mode = match self.state.as_str() {
                "unlocked" => WakeMode::Unlocked,
                "awake" => WakeMode::Awake,
                _ => WakeMode::Automatic,
            };
        }
        if home.usage.curve.is_some() || self.state == "too-soon" {
            use vapor_proto::home::{TokenRate, Trend};
            home.usage.rates = Some([
                TokenRate {
                    tokens: 84_200,
                    trend: Some(Trend::Up),
                },
                TokenRate {
                    tokens: 1_730_000,
                    trend: Some(Trend::Down),
                },
                TokenRate {
                    tokens: 12_800_000,
                    trend: Some(Trend::Record),
                },
            ]);
        }
        // Use the same files an author gets with vapor view sample. Replay the screen's
        // own navigation and answer its read from memory, without contacting a daemon.
        let mut view = View::default();
        let showing_view = matches!(self.state.as_str(), "view" | "proposal" | "widgets");
        if showing_view {
            let raw = include_str!("../../vapor-proto/fixtures/view-compare-v1.json");
            view.submit(
                "build",
                Submission {
                    base: 0,
                    publish: false,
                    document: serde_json::from_str(raw)?,
                },
                sample::NOW - 300,
            )?;
            if self.state != "proposal" {
                view.edit(1, Edit::Accept)?;
                view.edit(2, Edit::Pin(true))?;
            }
            let subject = Subject::Mission(home.missions[0].id.clone());
            home.views.push(view.card(subject).expect("sample view"));
        }
        // Rows show three letters of a login.
        let of = |words: &str| {
            let id = words.strip_prefix('@');
            let login = |id| home.usage.logins.iter().find(|login| login.id == id);
            let code = id.and_then(login).map(|login| format!(" {} ", login.code));
            code.unwrap_or_else(|| words.to_owned())
        };
        let (tap, point) = (of(&self.tap), of(&self.point));
        let mut parts = screen::parts();
        if home.usage.outlook == Outlook::NotSetUp || self.here().startup == Startup::Automatic {
            let here = self.here();
            home.rex = here.rex;
            let setup = match self.state.as_str() {
                "key" => FirstRun::without_key(here),
                "remote-control" => FirstRun::without_remote_control(here),
                _ => FirstRun::showing(here),
            };
            parts[Which::Setup as usize] = Box::new(setup);
        }
        // As on a Mac, where both have a voice.
        let spoken = voice(&self.state).unwrap_or_else(Voice::pretend);
        let prompt = Prompt::default().with_voice(spoken, true);
        parts[Which::Prompt as usize] = Box::new(prompt);
        let voice = Voice::pretend();
        let queue = Queue::default().with_voice(voice.clone(), true);
        parts[Which::Queue as usize] = Box::new(queue);
        let heard = heard(&self.state);
        let request = home.needs.get(self.request).map(vapor_home::queue::key);
        let saved = Saved::new(Some(home.clone()), serde_json::Map::new(), None);
        let mut screen = Screen::new(parts, Some(saved), None);
        screen.clock(sample::NOW, 0);
        screen.resize(self.cols, self.rows);
        screen.learned(0);
        if matches!(self.state.as_str(), "defaults" | "update") {
            // Nobody is asked because of what an earlier screen has saved.
            screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        }
        if self.state == "offline" {
            let words = "The daemon isn't running. Run `vapor daemon start`.".into();
            screen.daemon(FromDaemon::Offline { words, stuck: true }, 1_000);
        }
        // Long enough after each other that no key counts as a repeat.
        screen.frame();
        let mut ms = 10_000;
        let mut give = |screen: &mut Screen, input| {
            screen.input(input, ms);
            screen.frame();
            ms += 1_000;
            ms
        };
        let text = self.text.as_deref().unwrap_or(text);
        if !text.is_empty() {
            give(&mut screen, Input::Paste(text.into()));
        }
        if showing_view {
            give(
                &mut screen,
                Input::Key(Key {
                    ctrl: true,
                    ..Key::plain(Code::Char('t'))
                }),
            );
            screen.frame();
            if self.state != "widgets" {
                give(&mut screen, Input::Key(Key::plain(Code::Enter)));
                let n = screen
                    .effects()
                    .into_iter()
                    .find_map(|effect| match effect {
                        Effect::Ask(n, HomeRequest::View { edit: None, .. }) => Some(n),
                        _ => None,
                    })
                    .ok_or("No view selected")?;
                let reply = HomeReply::View {
                    item: Box::new(view),
                };
                screen.daemon(FromDaemon::Reply(n, reply), 11_500);
                screen.frame();
            }
        }
        let queue = [
            "queue",
            "needs",
            "dialog",
            "twenty",
            "long-request",
            "spoken",
            "download",
        ];
        if queue.contains(&self.state.as_str()) {
            give(&mut screen, Input::Key(Key::plain(Code::Down)));
            // The same request can be one or several Down presses away.
            if self.request > 0 {
                let target = request.ok_or("Missing sample request")?;
                let reached = (0..usize::from(self.rows) * self.request).any(|_| {
                    give(&mut screen, Input::Key(Key::plain(Code::Down)));
                    let frame = screen.frame();
                    frame.target().is_some_and(|i| frame.rows[i].key == target)
                });
                if !reached {
                    return Err(format!("Down did not reach request {}", self.request).into());
                }
            }
        }
        // Follow the bottom tabs before looking for a row. Login codes also
        // occur in the prompt and in session rows.
        let tab = match self.tap.as_str() {
            "5 active" => Some("Missions"),
            "Settings" | "Add a login" | "2×0" | "3×0" => Some("Usage"),
            word if word.starts_with('@') => Some("Usage"),
            _ => None,
        };
        if let Some(tab) = tab
            && let Ok((col, row)) = find(&mut screen, self.rows, tab)
            && row + 1 == self.rows
        {
            give(&mut screen, Input::Tap { col, row });
        }
        if !self.tap.is_empty() {
            // The words may be below the end of a short pane. A high one has other words.
            let rows = self.rows.max(HIGH - 1);
            // Expand compact Usage before looking for a login. Its letters
            // also appear on the session cards above the chart.
            screen.resize(self.cols, rows);
            if tab == Some("Usage")
                && let Ok((col, row)) = find(&mut screen, rows, "USAGE")
            {
                give(&mut screen, Input::Tap { col, row });
            }
            // Wrapping can put a session below the last visible row.
            // Try a taller window before giving up on a capture.
            let mut locate = |rows| {
                screen.resize(self.cols, rows);
                // A login has the bar after its letters.
                find(&mut screen, rows, &format!("{tap}━"))
                    .or_else(|_| find(&mut screen, rows, &format!("{tap} ━")))
                    .or_else(|_| find(&mut screen, rows, &tap))
            };
            let (col, row) = locate(rows).or_else(|_| locate(rows.max(2 * HIGH)))?;
            give(&mut screen, Input::Tap { col, row });
            screen.resize(self.cols, self.rows);
        }
        let mut after_keys = 20_000;
        for name in self.keys.split_whitespace() {
            after_keys = after_keys.max(give(&mut screen, Input::Key(key(name)?)));
        }
        if !heard.is_empty() {
            heard.iter().for_each(|line| voice.say(line));
            screen.learned(after_keys);
        }
        if self.state == "started" {
            for effect in screen.effects() {
                if let Effect::Ask(number, HomeRequest::Start { .. }) = effect {
                    let reply = HomeReply::Started { id: "s0".into() };
                    screen.daemon(FromDaemon::Reply(number, reply), 20_000);
                }
            }
        }
        // A small pane has no preview, and may not show the words.
        if let Ok((col, row)) = find(&mut screen, self.rows, &point)
            && !self.point.is_empty()
        {
            give(&mut screen, Input::Point { col, row });
        }
        if !self.drag.is_empty() {
            let (from, to) = self
                .drag
                .split_once('|')
                .unwrap_or((&self.drag, &self.drag));
            let (col, row) = find(&mut screen, self.rows, from)?;
            give(&mut screen, Input::Press { col, row });
            let (col, row) = find(&mut screen, self.rows, to)?;
            let col = col + to.width() as u16 - 1;
            give(&mut screen, Input::Drag { col, row });
            give(&mut screen, Input::Release { col, row });
        }
        let (ink, paper) = if self.light {
            ([28, 28, 30], [255, 255, 255])
        } else {
            ([230, 230, 230], [20, 20, 20])
        };
        let theme = Theme {
            colors: Some(Colors {
                ink: Rgb(ink),
                paper: Rgb(paper),
            }),
            depth: self.depth,
            pictures: !self.plain && (!self.color || self.overlay.is_some()),
            motion: true,
        };
        screen.show_pictures(theme.draws());
        let mut canvas = Canvas::new(screen.frame(), self.rows, &theme);
        if self.state != "offline" {
            canvas.turn(self.frame);
        }
        Ok((canvas, theme))
    }
}

/// Somebody who speaks. The level moves only with the clock, so one voice is in all pictures
/// that show it.
fn voice(state: &str) -> Option<Voice> {
    const LISTENING: &str = r#"{"is":"listening"}"#;
    static LISTENS: OnceLock<Voice> = OnceLock::new();
    let opened = |lines: &[&str]| {
        let voice = Voice::pretend();
        voice.start();
        for line in lines {
            voice.say(line);
        }
        voice
    };
    match state {
        "voice" => {
            let voice = LISTENS.get_or_init(|| {
                let voice = opened(&[LISTENING]);
                for level in [1, 3, 5, 7, 6, 4, 2] {
                    sleep(Duration::from_millis(110));
                    voice.say(&format!(r#"{{"is":"level","level":{level}}}"#));
                }
                voice
            });
            voice.say(r#"{"is":"words","text":"Fix the flaky upload test."}"#);
            voice.say(r#"{"is":"draft","text":"Then add a case for an empty file"}"#);
            Some(voice.clone())
        }
        "voice-paused" => {
            let voice = opened(&[
                LISTENING,
                r#"{"is":"words","text":"Fix the flaky upload test."}"#,
            ]);
            voice.pause();
            Some(voice)
        }
        "voice-asks" => Some(opened(&[
            r#"{"is":"missing","language":"German","megabytes":600}"#,
        ])),
        "voice-denied" => Some(opened(&[r#"{"is":"failed","why":"denied"}"#])),
        _ => None,
    }
}

/// The cell where these words begin.
fn find(screen: &mut Screen, rows: u16, words: &str) -> Result<(u16, u16), String> {
    let canvas = Canvas::new(screen.frame(), rows, &Theme::default());
    let text = canvas.grid.text();
    let mut lines = (0..).zip(text.lines());
    let found = lines.find_map(|(row, line)| Some((line[..line.find(words)?].width() as u16, row)));
    found.ok_or(format!("Nothing on screen says {words}."))
}

/// A busy day with four logins, named the way people name them.
fn site() -> Home {
    let mut home = sample::busy();
    home.usage.logins.retain_mut(|login| {
        let name = match login.name.as_str() {
            "Codex A" => "Codex team",
            "Claude B" => "Claude work",
            "Claude A" => "Claude personal",
            "Antigravity A" => "Antigravity work",
            _ => return false,
        };
        login.name = name.into();
        true
    });
    home
}

/// Seven sessions started in the same folder under the same Rex heading.
fn projects() -> Home {
    let mut home = activity();
    home.choices.folders = ["desk", "studio", "lake.page", "atlas"]
        .map(|name| format!("/src/{name}"))
        .into();
    home.groups[0].name = vapor_proto::home::OurGroup::Sessions.label();
    home.groups[0].ours = true;
    let titles = [
        "Check Studio uploads on staging",
        "Check lake.page uploads in production",
        "Add rate limits to the public API",
        "Choose a layout for Studio settings",
        "Compare map libraries for Atlas",
        "[docs] Publish release notes",
        "Test the migration from Studio to Atlas",
    ];
    for (s, title) in home.sessions.iter_mut().zip(titles) {
        s.folder = "/src/desk".into();
        s.title = title.into();
    }
    home
}

/// Activity in a single session and a week of work on a mission.
fn fuel() -> Home {
    use vapor_proto::home::{FuelEvent::*, FuelHistory};
    use vapor_proto::work::Subject;
    let mut home = sample::busy();
    home.needs.clear();
    home.sessions
        .retain(|s| s.id == "s0" || s.mission.as_deref() == Some("m1"));
    home.missions.retain(|m| m.id == "m1");
    let now = sample::NOW;
    let start = now - 15 * 300;
    let week = now / 86_400 * 86_400 - 6 * 86_400;
    home.fuel = vec![
        FuelHistory {
            subject: Subject::Session("s0".into()),
            start,
            step: 300,
            microfuel: [3, 6, 5, 22, 12, 0, 0, 3, 5, 12, 14, 7, 0, 2, 7, 1]
                .map(|n| n * 1_000_000)
                .to_vec(),
            partial: false,
            events: vec![(start + 1500, NeedsYou), (start + 3450, Switched)],
        },
        FuelHistory {
            subject: Subject::Mission("m1".into()),
            start: week,
            step: 86_400,
            microfuel: [0, 5, 26, 18, 41, 16, 12].map(|n| n * 1_000_000).to_vec(),
            partial: false,
            events: vec![(week + 230_000, Switched), (now - 86_400, NeedsYou)],
        },
    ];
    home
}

/// Two destinations with the same title prefix. Compare a reported burst
/// with a quieter turn, a review in progress, and a hand back to the person.
fn activity() -> Home {
    use vapor_proto::home::{Live, Now, TurnEnd};
    let mut home = sample::busy();
    home.missions.clear();
    home.sessions.truncate(7);
    home.recently_closed = 0;
    home.needs
        .retain(|need| need.session.as_deref() == Some("s2"));
    home.live.clear();
    home.recent.clear();
    home.chapters.clear();
    for (i, s) in home.sessions.iter_mut().enumerate() {
        let (folder, title) = [
            (
                "uploads",
                "Check the upload worker after the retry on staging",
            ),
            (
                "uploads",
                "Check the upload worker after the retry on production",
            ),
            ("api", "Add rate limits to the public API"),
            ("site", "Choose a layout for the settings page"),
            ("maps", "Compare the two map libraries"),
            ("site", "Publish the release notes"),
            ("api", "Check the migration on a fresh database"),
        ][i];
        s.folder = format!("/src/{folder}");
        s.title = title.into();
        s.branch = None;
        s.summary.clear();
        match i {
            2 => continue,
            3 | 5 | 6 => {
                s.state = SessionState::Done;
                if i == 6 {
                    s.updated = sample::NOW - 4;
                }
                s.turn_end = match i {
                    3 => Some(TurnEnd::Input),
                    6 => Some(TurnEnd::Checking),
                    _ => None,
                };
            }
            _ => {
                s.state = SessionState::Working;
                let mut live = vec![Live::Doing(
                    [
                        "Checking retries",
                        "Checking retries",
                        "",
                        "",
                        "Running tests",
                    ][i]
                        .into(),
                )];
                if i < 2 {
                    live.push(Live::Output {
                        at: sample::NOW - 2,
                        count: [410, 68][i],
                    });
                }
                home.live.push(Now {
                    id: s.id.clone(),
                    live,
                });
            }
        }
    }
    home
}

/// Two agents at work above four pull requests that are landing.
fn landing() -> Home {
    let mut home = activity();
    home.live.truncate(2);
    let pulls = [
        (
            "Choose a layout for the settings page",
            "demo/site#8 checks passed",
        ),
        (
            "Compare the two map libraries",
            "demo/maps#17 2/3 checks passed",
        ),
        (
            "Publish the release notes",
            "demo/site#9 checks passed · demo/docs#103 merging",
        ),
        (
            "Check the migration on a fresh database",
            "demo/api#42 checks running after a failure",
        ),
    ];
    for (s, (title, summary)) in home.sessions[3..].iter_mut().zip(pulls) {
        s.title = title.into();
        s.state = SessionState::Done;
        s.turn_end = Some(vapor_proto::home::TurnEnd::Landing);
        s.summary = summary.into();
    }
    home
}

/// Two agents at work and one finished while a command repeats.
fn team() -> Home {
    use vapor_proto::home::{Moment, MomentKind::*};
    let mut home = sample::busy();
    let upload = home.sessions.iter_mut().find(|s| s.id == "s0").unwrap();
    upload.title = "Fix upload".into();
    upload.summary = "The retry failed in three of 50 runs.".into();
    let recent = home.recent.iter_mut().find(|r| r.session == "s0").unwrap();
    let mut add = |kind, text: &str, open| {
        recent.moments.push(Moment {
            kind,
            text: text.into(),
            open,
            at: sample::NOW,
            lines: vec![],
            added: None,
            removed: None,
        });
    };
    add(
        Said,
        "The retry starts while the first upload has the lock. I reproduced it three times in 50 runs.",
        false,
    );
    add(Asked, "Try both workers.", false);
    add(Agent, "retry", false);
    add(Agent, "review", true);
    add(Agent, "tests", true);
    add(ReasoningSummary, "Checking the order of the writes", false);
    add(
        Update,
        "One worker passed. I’m running the pair together.",
        false,
    );
    for _ in 0..8 {
        add(Read, "src/upload.rs", false);
        add(Ran, "cargo test upload", false);
    }
    home
}

/// A busy day of someone who signs in with several addresses. The first session has just
/// started on one of them.
fn people() -> Home {
    let mut home = sample::busy();
    for login in &mut home.usage.logins {
        let (name, code) = match login.name.as_str() {
            "Claude A" => ("kim@example.com", "kim"),
            "Claude B" => ("alex@example.com", "alx"),
            "Codex A" => ("sam@example.com", "sam"),
            "Codex B" => ("lee@example.com", "lee"),
            _ => continue,
        };
        (login.name, login.code) = (name.into(), code.into());
    }
    sample::name_models(&mut home);
    if let Some(first) = home.sessions.iter_mut().find(|s| s.id == "s0") {
        first.login = Some("claude-b".into());
        first.launch = Some(Launched {
            client: Client::Claude,
            model: "claude-opus-5-6".into(),
            effort: Some(Effort::Max),
            changed: false,
        });
    }
    home
}

/// The same person while Claude, their default, is used up until 6pm. This model starts in its
/// place.
fn full(instead: Option<Family>) -> Home {
    let mut home = people();
    let until = Some(sample::NOW + 9_600);
    for model in &mut home.models[0].models {
        model.room = Room::UsedUp { until };
    }
    let logins = home.usage.logins.iter_mut();
    for login in logins.filter(|login| login.client == Client::Claude) {
        login.state = LoginState::Empty;
        for window in &mut login.windows {
            window.left = 0;
        }
    }
    home.choices.instead = instead.map(|family| Instead {
        choice: Choice {
            target: Target::Model(family),
            ..home.choices.default.clone()
        },
        why: "Claude is full until 6pm".into(),
    });
    home
}

/// Missions of a daemon that hasn't counted what they use.
fn uncounted() -> Home {
    let mut home = sample::busy();
    for mission in &mut home.missions {
        (mission.code, mission.fuel, mission.limit) = Default::default();
    }
    home
}

/// One of each kind of request: a risky command, an edit, a question that ends by itself, a step
/// in the browser, a login, and finished work.
fn needs() -> Home {
    let mut home = sample::busy();
    let one = |labels: &[&str]| {
        let answers = labels.iter().map(|label| Answer {
            id: label.to_lowercase(),
            label: (*label).into(),
            covers: None,
            opens: *label == "Open browser",
        });
        Reply::One {
            answers: answers.collect(),
        }
    };
    let [keys, store, page, browser] = &mut home.needs[..] else {
        return home;
    };
    let caches =
        "Run rm -rf ~/.cache/keys && ./scripts/rotate-keys.sh --env staging | tee keys.log";
    keys.text = caches.into();
    keys.held = Some("rm -rf outside the project".into());
    keys.care = true;
    page.kind = NeedKind::Permission;
    page.text = "Edit file: README.md\n 9  ## Install\n10 - npm install\n10 + bun install".into();
    page.held = Some("The task didn't name this file.".into());
    page.reply = one(&["Allow once", "Reject"]);
    store.until = Some(sample::NOW + 50);
    browser.text = "Vapor Browser waits at github.com.".into();
    browser.reply = one(&["Open browser", "Dismiss"]);
    let login = Need {
        id: "need-login".into(),
        kind: NeedKind::Usage,
        from: "Codex C".into(),
        session: None,
        text: "One free reset is ready.".into(),
        reply: one(&["Use it", "Keep it"]),
        ..browser.clone()
    };
    let work = Need {
        id: "need-work".into(),
        kind: NeedKind::Review,
        from: "Draft the 2.4 release notes".into(),
        session: Some("s5".into()),
        text: "The notes are ready to read.".into(),
        reply: Reply::Pane,
        ..browser.clone()
    };
    let error = Need {
        id: "need-error".into(),
        failed: true,
        from: "Move billing to its own service".into(),
        session: Some("s6".into()),
        text: "The checks failed twice, so nothing was merged.".into(),
        ..work.clone()
    };
    home.needs.swap(1, 2);
    home.needs.extend([login, work, error]);
    for need in &mut home.needs {
        // The daemon takes the client from the session, and a login's item has none.
        let mut sessions = home.sessions.iter();
        let session = sessions.find(|session| need.session.as_ref() == Some(&session.id));
        need.client = session.map(|session| session.client);
    }
    home
}

/// The client only reported a dialog. The latest update ends with a question.
fn dialog() -> Home {
    let mut home = needs();
    let prompt = &mut home.needs[0];
    prompt.kind = NeedKind::CheckSession;
    prompt.text = vapor_proto::CLIENT_DIALOG.into();
    prompt.reply = Reply::Pane;
    prompt.care = false;
    prompt.held = None;
    let recent = home
        .recent
        .iter_mut()
        .find(|r| Some(&r.session) == prompt.session.as_ref())
        .unwrap();
    let last = recent.moments.last_mut().unwrap();
    last.kind = MomentKind::Update;
    last.text = "The test run finished. Both hosts accepted the new key.\n\n\
        The backup host uses the old key for its nightly upload. I can switch it after the next upload, \
        or I can pause the job for a minute and switch it today.\n\n\
        Should I wait for the next upload or pause the job?".into();
    home
}

/// What the voice says in this state, once somebody has pressed F2.
fn heard(state: &str) -> &'static [&'static str] {
    match state {
        "spoken" => &[
            r#"{"is":"listening"}"#,
            r#"{"is":"level","level":5}"#,
            r#"{"is":"words","text":"Postgres, because it is there already."}"#,
            r#"{"is":"draft","text":"we can move to"}"#,
        ],
        "download" => &[r#"{"is":"missing","language":"German","megabytes":600}"#],
        _ => &[],
    }
}

/// Twenty requests, with titles of one letter, of eighty cells, and with signs of two cells.
fn twenty() -> Home {
    let mut home = needs();
    let titles = [
        "a",
        "👩‍🚀 鍵を回す 🇧🇷",
        "Rotate every signing key on each host that still uses the old one, then tell all",
        "Name the new settings page",
    ];
    let some = std::mem::take(&mut home.needs);
    let needs = (0..20).map(|n| Need {
        id: format!("need-{n}"),
        from: titles[n % titles.len()].into(),
        ..some[n % some.len()].clone()
    });
    home.needs = needs.collect();
    home
}

/// A request with far more lines than any pane has rows.
fn long_request() -> Home {
    let mut home = needs();
    let lines = (1..=400).map(|n| format!("rm -f build/part-{n:03}.o"));
    home.needs[0].text = lines.collect::<Vec<_>>().join("\n");
    home.needs[0].held = None;
    home.needs[0].care = false;
    home
}

/// The same day while nothing needs the person.
fn answered() -> Home {
    let mut home = sample::busy();
    home.needs.clear();
    let sessions = home.sessions.iter_mut();
    for session in sessions.filter(|s| s.state == SessionState::NeedsYou) {
        session.state = SessionState::Working;
    }
    home
}

/// One session, which works.
fn one() -> Home {
    let mut home = sample::busy();
    home.sessions.truncate(1);
    home.needs.clear();
    home.missions.clear();
    home
}

/// A day on which some sessions were cut off, and others wait for usage.
fn stopped() -> Home {
    let mut home = sample::busy();
    home.needs.clear();
    for (n, session) in home.sessions.iter_mut().enumerate() {
        match n {
            1 | 8 => (session.state, session.cut_off) = (SessionState::Done, true),
            2 | 3 | 9 => {
                let until = Some(sample::NOW + 47 * 3_600 * n as u64 / 2);
                session.state = SessionState::WaitingForUsage { until };
            }
            4 => session.state = SessionState::Done,
            _ => {}
        }
    }
    home
}

/// What an earlier daemon sends. It doesn't know what goes on, nor how many were closed.
fn old_daemon() -> Home {
    let mut home = sample::busy();
    home.live.clear();
    home.recently_closed = 0;
    home
}

/// A day on which nearly every login has stopped, each for another reason.
fn low() -> Home {
    let mut home = sample::busy();
    let read = sample::NOW - 42 * 60;
    for login in &mut home.usage.logins {
        match login.name.as_str() {
            "Codex A" => {
                login.state = LoginState::Empty;
                login.windows[1].left = 0;
            }
            "Codex B" => {
                login.state = LoginState::OnHold {
                    until: Some(sample::NOW + 18 * 3_600),
                    reason: "the release tonight".into(),
                };
            }
            "Claude B" => {
                login.read = Some(read);
                login.trouble = Some("Claude Code took over 20 seconds".into());
            }
            "Claude A" => {
                login.state = LoginState::Empty;
                login.windows[0].left = 0;
                login.to_claim = 1;
                login.claim_by = Some(sample::NOW + 20 * 3_600);
            }
            _ => {}
        }
    }
    // The daemon would sum it up like this: Codex goes on after the five hours of Codex A, and
    // the only login of Claude with room has an old reading. Neither has a next one.
    let usage = &mut home.usage;
    usage.outlook = Outlook::Stale { read };
    let back = usage.logins[0].windows[1].resets;
    for client in &mut usage.clients {
        (client.outlook, client.left, client.next) = match client.client {
            Client::Codex => {
                let outlook = Outlook::Empty {
                    resets: back,
                    to_claim: 0,
                };
                (outlook, Some(30), None)
            }
            Client::Claude => (Outlook::Stale { read }, Some(14), None),
            _ => continue,
        };
    }
    home
}

/// `tab`, `ctrl+f`, or a letter.
fn key(name: &str) -> Result<Key, String> {
    let mut parts: Vec<&str> = name.split('+').collect();
    let last = parts.pop().unwrap_or_default();
    let code = match last {
        "enter" => Code::Enter,
        "tab" => Code::Tab,
        "esc" => Code::Esc,
        "up" => Code::Up,
        "down" => Code::Down,
        "left" => Code::Left,
        "right" => Code::Right,
        "home" => Code::Home,
        "end" => Code::End,
        "pageup" => Code::PageUp,
        "pagedown" => Code::PageDown,
        "backspace" => Code::Backspace,
        "delete" => Code::Delete,
        "space" => Code::Char(' '),
        "f2" => Code::F2,
        _ => {
            let mut letters = last.chars();
            match (letters.next(), letters.next()) {
                (Some(c), None) => Code::Char(c),
                _ => return Err(format!("There is no key {name}.")),
            }
        }
    };
    Ok(Key {
        code,
        ctrl: parts.contains(&"ctrl"),
        alt: parts.contains(&"alt"),
        shift: parts.contains(&"shift"),
    })
}

/// Rows of text with color codes, and the text cursor as a reversed cell. Nothing in it moves
/// the cursor, so it can be printed anywhere.
fn in_color(canvas: &Canvas) -> String {
    let mut out = String::new();
    for run in canvas.grid.runs() {
        if run.x == 0 && run.y > 0 {
            out.push('\n');
        }
        let mut x = run.x;
        for letter in run.text.graphemes(true) {
            let here = canvas.cursor == Some((x, run.y));
            if here || x == run.x || canvas.cursor == Some((x.wrapping_sub(1), run.y)) {
                let look = Look {
                    swap: run.look.swap || here,
                    ..run.look
                };
                sgr(look, &mut out);
            }
            out.push_str(letter);
            x += letter.width() as u16;
        }
    }
    out.push_str("\x1b[0m\n");
    out
}

/// The picture as a page can hold it. Packing one takes a while, and most frames have the same.
fn png(picture: &Picture) -> String {
    thread_local! {
        static KNOWN: RefCell<HashMap<Picture, String>> = RefCell::default();
    }
    let pack = || STANDARD.encode(picture.draw((34, 72)).png());
    KNOWN.with_borrow_mut(|known| known.entry(picture.clone()).or_insert_with(pack).clone())
}

/// How wide the line is that a terminal draws for this sign, from edge to edge of a cell.
fn hairline(sign: char) -> Option<f32> {
    match sign {
        '─' => Some(1.2),
        '━' => Some(2.4),
        _ => None,
    }
}

/// A cell, in the units of the drawing. The letters of the font are 0.602 em wide.
const CELL: (f32, f32) = (8.43, 18.0);
const FONT: f32 = 14.0;

/// The same layer of PNGs as the terminal, on a transparent cell grid.
fn overlay(canvas: &Canvas, shot: &Shot) -> String {
    // Use whole pixels at two per CSS pixel. A capture reader can pack
    // the rows into a single bitmap without resampling the edges.
    let (w, h) = (16_u16, 34_u16);
    let width = u32::from(shot.cols) * u32::from(w);
    let height = u32::from(shot.rows) * u32::from(h);
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" preserveAspectRatio="none">"#
    );
    for shown in &canvas.pictures {
        let x = u32::from(shown.x) * u32::from(w);
        let y = u32::from(shown.y) * u32::from(h);
        let picture = shown.picture.draw((w, h));
        let (wide, high) = picture.size;
        let _ = writeln!(
            out,
            r#"<image x="{x}" y="{y}" width="{wide}" height="{high}" href="data:image/png;base64,{}"/>"#,
            STANDARD.encode(picture.png()),
        );
    }
    out.push_str("</svg>\n");
    out
}

fn pictures(out: &mut String, canvas: &Canvas) {
    let place = |x: u16, y: u16| (f32::from(x) * CELL.0, f32::from(y) * CELL.1);
    for shown in &canvas.pictures {
        let (x, y) = place(shown.x, shown.y);
        let _ = writeln!(
            out,
            "<image x=\"{x:.2}\" y=\"{y:.2}\" width=\"{:.2}\" height=\"{}\" \
             preserveAspectRatio=\"none\" href=\"data:image/png;base64,{}\"/>",
            f32::from(shown.picture.cells()) * CELL.0,
            CELL.1,
            png(&shown.picture),
        );
    }
}

fn draw_svg(canvas: &Canvas, theme: &Theme, shot: &Shot) -> String {
    // The numbered colors that a theme uses, as most terminals show them.
    let indexed = |index| match index {
        1 => Rgb([205, 49, 49]),
        2 => Rgb([13, 188, 121]),
        3 => Rgb([229, 229, 16]),
        98 => Rgb([135, 95, 215]),
        _ => Rgb([0, 0, 0]),
    };
    let hex = |Rgb([r, g, b]): Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    let colors = theme.colors.expect("the example sets its colors");
    let (ink, paper) = (hex(colors.ink), hex(colors.paper));
    let (cols, rows) = (f32::from(shot.cols), f32::from(shot.rows));
    let (width, height) = (cols * CELL.0, rows * CELL.1);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width:.0}\" height=\"{height:.0}\" \
         viewBox=\"0 0 {width:.2} {height:.2}\" font-family=\"Menlo, 'DejaVu Sans Mono', \
         monospace\" font-size=\"{FONT}\" xml:space=\"preserve\">\n\
         <rect width=\"100%\" height=\"100%\" fill=\"{paper}\"/>\n"
    );
    let color = |paint: Option<Paint>, own: &str| match paint {
        Some(Paint::Rgb(color)) => hex(color),
        Some(Paint::Index(index)) => hex(indexed(index)),
        None => own.to_owned(),
    };
    let runs = canvas.grid.runs();
    let place = |x: u16, y: u16| (f32::from(x) * CELL.0, f32::from(y) * CELL.1);
    // As in the terminal: the cells' own color, the pictures, and the words above them. A pill
    // comes after the shades, or the next one covers its end.
    let pill = theme.look(vapor_home::view::Tone::On).paper;
    let shades = runs.iter().filter(|run| run.look.paper != pill);
    let pills = runs.iter().filter(|run| run.look.paper == pill);
    for run in shades.chain(pills) {
        let (x, y) = place(run.x, run.y);
        if run.look.paper.is_some() || run.look.swap {
            let fill = if run.look.swap {
                color(run.look.ink, &ink)
            } else {
                color(run.look.paper, &paper)
            };
            let _ = writeln!(
                out,
                "<rect x=\"{:.2}\" y=\"{y:.2}\" width=\"{:.2}\" height=\"{}\" fill=\"{fill}\"/>",
                // Half a pixel more on both sides, or a hairline shows before a pill's round ends.
                x - 0.5,
                f32::from(run.width) * CELL.0 + 1.0,
                CELL.1
            );
        }
    }
    pictures(&mut out, canvas);
    for run in &runs {
        let (x, y) = place(run.x, run.y);
        let fill = if run.look.swap {
            color(run.look.paper, &paper)
        } else {
            color(run.look.ink, &ink)
        };
        let bold = if run.look.bold {
            " font-weight=\"bold\""
        } else {
            ""
        };
        let faint = if run.look.faint {
            " opacity=\"0.6\""
        } else {
            ""
        };
        let italic = if run.look.italic {
            " font-style=\"italic\""
        } else {
            ""
        };
        let decoration = match (run.look.underline, run.look.strike) {
            (true, true) => " text-decoration=\"underline line-through\"",
            (true, false) => " text-decoration=\"underline\"",
            (false, true) => " text-decoration=\"line-through\"",
            _ => "",
        };
        // Each word starts at its own cell, so a font that is a little wider can't drift.
        let mut at = 0_usize;
        for word in run.text.split_inclusive(' ') {
            let letters = word.trim_end();
            // A terminal fills its cell with these, whatever the font.
            let block = match letters {
                "▕" => Some((0.875, 0.125)),
                _ => None,
            };
            let lines: Option<Vec<f32>> = letters.chars().map(hairline).collect();
            if let Some(lines) = lines.filter(|lines| !lines.is_empty()) {
                let mut start = x + at as f32 * CELL.0;
                for same in lines.chunk_by(|a, b| a == b) {
                    let end = start + same.len() as f32 * CELL.0;
                    let _ = writeln!(
                        out,
                        "<path d=\"M{start:.2} {:.2}H{end:.2}\" stroke=\"{fill}\" \
                         stroke-width=\"{}\"{faint}/>",
                        y + CELL.1 / 2.0,
                        same[0],
                    );
                    start = end;
                }
            } else if let Some((from, part)) = block {
                let _ = writeln!(
                    out,
                    "<rect x=\"{:.2}\" y=\"{y:.2}\" width=\"{:.2}\" height=\"{}\" fill=\"{fill}\"/>",
                    x + (at as f32 + from) * CELL.0,
                    part * CELL.0,
                    CELL.1,
                );
            } else if !letters.is_empty() {
                let _ = writeln!(
                    out,
                    "<text x=\"{:.2}\" y=\"{:.2}\" fill=\"{fill}\"{bold}{faint}{italic}{decoration}>{}</text>",
                    x + at as f32 * CELL.0,
                    y + CELL.1 * 0.74,
                    letters
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;"),
                );
            }
            at += word.width();
        }
    }
    if let Some((x, y)) = canvas.cursor {
        let (x, y) = place(x, y);
        let _ = writeln!(
            out,
            "<rect x=\"{x:.2}\" y=\"{:.2}\" width=\"2\" height=\"{:.2}\" fill=\"{}\"/>",
            y + 1.0,
            CELL.1 - 2.0,
            hex(colors.accent())
        );
    }
    out.push_str("</svg>\n");
    out
}

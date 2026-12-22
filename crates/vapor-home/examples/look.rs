// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Prints one frame of the screen, from a made-up day, so that a person can review it.
//!
//! ```text
//! cargo run -p vapor-home --example look -- --width 80 --height 30 --state busy
//! cargo run -p vapor-home --example look -- --keys "ctrl+f l o c k" --svg lock.svg --light
//! cargo run -p vapor-home --example look -- --all target/look
//! ```

use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;
use vapor_home::grid::Grid;
use vapor_home::keys::Input;
use vapor_home::paint::Canvas;
use vapor_home::sample;
use vapor_home::saved::Saved;
use vapor_home::screen::{self, Screen};
use vapor_home::theme::{Colors, Depth, Paint, Rgb, Theme};
use vapor_home::view::{Code, Key};

const HELP: &str = "look [--width N] [--height N] [--dark | --light] [--color]
     [--state busy|quiet|first-run|queue] [--type TEXT] [--keys \"tab right ctrl+f\"]
     [--svg FILE]
look --all FOLDER";

struct Look {
    cols: u16,
    rows: u16,
    light: bool,
    color: bool,
    state: String,
    text: Option<String>,
    keys: String,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 30,
            light: false,
            color: false,
            state: "busy".into(),
            text: None,
            keys: String::new(),
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut look = Look::default();
    let mut svg = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value.\n{HELP}"));
        match arg.as_str() {
            "--width" => look.cols = value()?.parse()?,
            "--height" => look.rows = value()?.parse()?,
            "--dark" => look.light = false,
            "--light" => look.light = true,
            "--color" => look.color = true,
            "--state" => look.state = value()?,
            "--type" => look.text = Some(value()?),
            "--keys" => look.keys = value()?,
            "--svg" => svg = Some(value()?),
            "--all" => return all(Path::new(&value()?)),
            _ => return Err(HELP.into()),
        }
    }
    let (canvas, theme) = look.draw()?;
    if look.color {
        print!("{}", in_color(&canvas));
    } else {
        print!("{}", canvas.grid.text());
    }
    if let Some(path) = svg {
        std::fs::write(path, draw_svg(&canvas, &theme, &look))?;
    }
    Ok(())
}

/// The views worth a review, each at the sizes that matter.
fn all(folder: &Path) -> Result<(), Box<dyn Error>> {
    std::fs::create_dir_all(folder)?;
    let views = [
        ("busy", "busy", ""),
        ("quiet", "quiet", ""),
        ("first-run", "first-run", ""),
        ("queue", "queue", ""),
        ("board", "busy", "tab"),
        ("sessions", "busy", "ctrl+f"),
        ("search", "busy", "ctrl+f l o c k"),
    ];
    let mut text = String::new();
    for (name, state, keys) in views {
        for (cols, rows) in [(30, 24), (40, 24), (60, 24), (80, 30), (80, 12), (160, 50)] {
            let look = Look {
                cols,
                rows,
                light: cols == 60,
                state: state.into(),
                keys: keys.into(),
                ..Look::default()
            };
            let (canvas, theme) = look.draw()?;
            let file = folder.join(format!("{name}-{cols}x{rows}.svg"));
            std::fs::write(file, draw_svg(&canvas, &theme, &look))?;
            let edge = "─".repeat(usize::from(cols));
            let _ = writeln!(text, "{name}, {cols} by {rows}\n{edge}");
            let _ = writeln!(text, "{}{edge}\n", canvas.grid.text());
        }
    }
    std::fs::write(folder.join("all.txt"), text)?;
    Ok(())
}

impl Look {
    fn draw(&self) -> Result<(Canvas, Theme), Box<dyn Error>> {
        let (home, text) = match self.state.as_str() {
            "busy" | "queue" => (sample::busy(), "Fix the flaky upload test"),
            "quiet" => (sample::quiet(), ""),
            "first-run" => (sample::first_run(), ""),
            other => return Err(format!("There is no state {other}.\n{HELP}").into()),
        };
        let saved = Saved::new(Some(home), serde_json::Map::new(), None);
        let mut screen = Screen::new(screen::parts(), Some(saved), None);
        screen.clock(sample::NOW, 0);
        screen.resize(self.cols, self.rows);
        // Long enough after each other that no key counts as a repeat.
        let mut ms = 10_000;
        let mut give = |screen: &mut Screen, input| {
            screen.input(input, ms);
            ms += 1_000;
        };
        let text = self.text.as_deref().unwrap_or(text);
        if !text.is_empty() {
            give(&mut screen, Input::Paste(text.into()));
        }
        if self.state == "queue" {
            give(&mut screen, Input::Key(Key::plain(Code::Down)));
        }
        for name in self.keys.split_whitespace() {
            give(&mut screen, Input::Key(key(name)?));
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
            depth: Depth::Full,
        };
        Ok((Canvas::new(screen.frame(), self.rows, &theme), theme))
    }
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

/// Rows of text with color codes, and the text cursor as a reversed cell.
fn in_color(canvas: &Canvas) -> String {
    let mut out = String::new();
    let cursor = canvas.cursor;
    for run in canvas.grid.runs() {
        if run.x == 0 && run.y > 0 {
            out.push('\n');
        }
        out.push_str("\x1b[0");
        for (on, code) in [
            (run.look.bold, ";1"),
            (run.look.faint, ";2"),
            (run.look.swap, ";7"),
        ] {
            if on {
                out.push_str(code);
            }
        }
        for (paint, layer) in [(run.look.ink, 38), (run.look.paper, 48)] {
            let _ = match paint {
                Some(Paint::Rgb(Rgb([r, g, b]))) => write!(out, ";{layer};2;{r};{g};{b}"),
                Some(Paint::Index(n)) => write!(out, ";{layer};5;{n}"),
                None => Ok(()),
            };
        }
        out.push('m');
        match cursor {
            Some((x, y)) if y == run.y && (run.x..run.x + run.width).contains(&x) => {
                let at = usize::from(x - run.x);
                let start = run
                    .text
                    .char_indices()
                    .nth(at)
                    .map_or(run.text.len(), |c| c.0);
                let (before, rest) = run.text.split_at(start);
                let end = rest.chars().next().map_or(0, char::len_utf8);
                let _ = write!(
                    out,
                    "{before}\x1b[7m{}\x1b[27m{}",
                    &rest[..end],
                    &rest[end..]
                );
            }
            _ => out.push_str(&run.text),
        }
    }
    out.push_str("\x1b[0m\n");
    out
}

/// A cell, in the units of the drawing. The letters of the font are 0.602 em wide.
const CELL: (f32, f32) = (8.43, 18.0);
const FONT: f32 = 14.0;

fn draw_svg(canvas: &Canvas, theme: &Theme, look: &Look) -> String {
    let hex = |Rgb([r, g, b]): Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    let colors = theme.colors.expect("the example sets its colors");
    let (ink, paper) = (hex(colors.ink), hex(colors.paper));
    let (cols, rows) = (f32::from(look.cols), f32::from(look.rows));
    let (width, height) = (cols * CELL.0, rows * CELL.1);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width:.0}\" height=\"{height:.0}\" \
         viewBox=\"0 0 {width:.2} {height:.2}\" font-family=\"Menlo, 'DejaVu Sans Mono', \
         monospace\" font-size=\"{FONT}\" xml:space=\"preserve\">\n\
         <rect width=\"100%\" height=\"100%\" fill=\"{paper}\"/>\n"
    );
    let color = |paint: Option<Paint>, own: &str| match paint {
        Some(Paint::Rgb(color)) => hex(color),
        _ => own.to_owned(),
    };
    draw_cells(
        &mut out,
        &canvas.grid,
        |look| {
            let (fg, bg) = (color(look.ink, &ink), color(look.paper, &paper));
            if look.swap { (bg, fg) } else { (fg, bg) }
        },
        &paper,
    );
    if let Some((x, y)) = canvas.cursor {
        let (x, y) = (f32::from(x) * CELL.0, f32::from(y) * CELL.1);
        let _ = writeln!(
            out,
            "<rect x=\"{x:.2}\" y=\"{:.2}\" width=\"2\" height=\"{:.2}\" fill=\"#e85d2a\"/>",
            y + 1.0,
            CELL.1 - 2.0
        );
    }
    out.push_str("</svg>\n");
    out
}

fn draw_cells(
    out: &mut String,
    grid: &Grid,
    colors: impl Fn(vapor_home::theme::Look) -> (String, String),
    paper: &str,
) {
    for run in grid.runs() {
        let (x, y) = (f32::from(run.x) * CELL.0, f32::from(run.y) * CELL.1);
        let (fg, bg) = colors(run.look);
        if bg != paper {
            let _ = writeln!(
                out,
                "<rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{:.2}\" height=\"{}\" fill=\"{bg}\"/>",
                f32::from(run.width) * CELL.0,
                CELL.1
            );
        }
        // Each word starts at its own cell, so a font that is a little wider can't drift.
        let mut at = 0_usize;
        for word in run.text.split_inclusive(' ') {
            let words = word.trim_end();
            if !words.is_empty() {
                let text = words
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let _ = writeln!(
                    out,
                    "<text x=\"{:.2}\" y=\"{:.2}\" fill=\"{fg}\"{}{}>{text}</text>",
                    x + at as f32 * CELL.0,
                    y + CELL.1 * 0.74,
                    if run.look.bold {
                        " font-weight=\"bold\""
                    } else {
                        ""
                    },
                    if run.look.faint {
                        " opacity=\"0.6\""
                    } else {
                        ""
                    },
                );
            }
            at += vapor_home::grid::Safe::new(word).width();
        }
    }
}

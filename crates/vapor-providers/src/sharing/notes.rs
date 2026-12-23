// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Brings what Claude Code learned in one login to the notes that all of them read.
//!
//! Each project has a folder with notes, and `MEMORY.md` there lists them, one in each line.
//! Claude Code reads the beginning of that list at a start and nothing else, so a note needs its
//! line there. Two lists that are too long together stay two: the one that was written last is
//! `MEMORY.md`, and its first line leads to the other one.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::SystemTime;

use vapor_os::private_file::Create;

use super::*;

const LIST: &str = "MEMORY.md";
/// The line that leads to another list begins like this, and the name of that list follows.
const MORE: &str = "- [More notes](";
/// Claude Code reads 200 lines or 25 KB of the list. It has the agent shorten a longer one, so
/// this leaves some room for new notes.
const MOST_LINES: usize = 180;
const MOST_BYTES: usize = 22_000;

/// The new names of notes, by the names that the list has for them.
type Renamed = BTreeMap<String, String>;

/// Whether `folder` has a note that `from` lacks or has in other words.
pub(super) fn any(folder: &Path, from: &Path) -> bool {
    unequal(folder, from).next().is_some()
}

/// Adds the notes in `folder` to those in `from`. Nothing that is there changes, and a second
/// call adds nothing.
pub(super) fn bring(folder: &Path, from: &Path) -> io::Result<()> {
    for (here, there) in unequal(folder, from) {
        let mut renamed = Renamed::new();
        copy(&here, &there, Path::new(""), &mut renamed)?;
        list(&here.join(LIST), &there.join(LIST), &renamed)?;
    }
    Ok(())
}

/// Both folders of each project about which this login knows something more.
fn unequal(folder: &Path, from: &Path) -> impl Iterator<Item = (PathBuf, PathBuf)> {
    let both = move |project| {
        let notes = Path::new("projects").join(project).join("memory");
        (folder.join(&notes), from.join(&notes))
    };
    let projects = names(&folder.join("projects")).into_iter().map(both);
    projects.filter(|(here, there)| {
        let mut notes = notes(here).into_iter();
        !notes.all(|name| is_covered(&here.join(&name), &there.join(&name), DEEPEST))
    })
}

/// The names of the notes in a folder. Claude Code has files of its own there, such as a lock.
fn notes(folder: &Path) -> Vec<OsString> {
    let mut names = names(folder);
    names.retain(|name| !name.to_string_lossy().starts_with('.'));
    names
}

fn copy(here: &Path, there: &Path, below: &Path, renamed: &mut Renamed) -> io::Result<()> {
    make_folder(&there.join(below))?;
    for name in notes(&here.join(below)) {
        let place = below.join(&name);
        if place == Path::new(LIST) {
            continue;
        }
        let note = here.join(&place);
        let Ok(at) = note.metadata() else {
            continue;
        };
        if at.is_dir() {
            copy(here, there, &place, renamed)?;
        } else if at.is_file() {
            let got = add(&fs::read(note)?, &there.join(&place), at.modified()?, 1)?;
            if got != name {
                let got = below.join(got);
                renamed.insert(place.display().to_string(), got.display().to_string());
            }
        }
    }
    Ok(())
}

/// Writes a note under its own name, or under the next free one if somebody wrote other words
/// there. Returns the name that has it. The first name has no number, and `number` can leave it
/// out.
fn add(note: &[u8], place: &Path, written: SystemTime, mut number: usize) -> io::Result<OsString> {
    let part = |part: Option<&OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
    let (stem, end) = (part(place.file_stem()), part(place.extension()));
    loop {
        let name = match number {
            1 => part(place.file_name()),
            _ if end.is_empty() => format!("{stem}-{number}"),
            _ => format!("{stem}-{number}.{end}"),
        };
        let at = place.with_file_name(&name);
        match private_file::open(&at, Create::New) {
            Ok(mut file) => {
                // Claude Code tells the agent how old a note is.
                let done = file
                    .write_all(note)
                    .and_then(|()| file.set_modified(written));
                if done.is_err() {
                    let _ = fs::remove_file(&at);
                }
                return done.map(|()| name.into());
            }
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) if fs::read(&at).is_ok_and(|other| other == note) => return Ok(name.into()),
            Err(_) => number += 1,
        }
    }
}

/// Adds the lines that the lists there lack. One about a note that is listed there in other words
/// stays out.
fn list(here: &Path, there: &Path, renamed: &Renamed) -> io::Result<()> {
    let read = |list: &Path| match fs::read_to_string(list) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        text => text,
    };
    let (ours, theirs) = (with_new_names(&read(here)?, renamed), read(there)?);
    let was = theirs.clone();
    // The person can keep the list elsewhere, with a link to it here.
    let file = there.canonicalize().unwrap_or_else(|_| there.to_owned());
    let more = match theirs.trim().is_empty() {
        true => ours.clone(),
        false => lacking(&ours, &format!("{theirs}\n{}", others(&theirs, there))),
    };
    if more.is_empty() {
        return Ok(());
    }
    let lines = theirs.lines().count() + more.lines().count();
    let fits = theirs.len() + more.len() <= MOST_BYTES && lines <= MOST_LINES;
    if theirs.trim().is_empty() || fits {
        let end = match theirs.is_empty() || theirs.ends_with('\n') {
            true => "",
            false => "\n",
        };
        // A session can write there at the same moment. This only adds to what it wrote.
        let mut list = private_file::open(&file, Create::Append)?;
        return list.write_all(format!("{end}{more}").as_bytes());
    }
    let written = |list: &Path| list.metadata()?.modified();
    let (our_time, their_time) = (written(here)?, written(there)?);
    let (leads, theirs): (Vec<_>, Vec<_>) =
        (theirs.split_inclusive('\n')).partition(|line| line.starts_with(MORE));
    let theirs = theirs.concat();
    let (first, second) = match our_time >= their_time {
        true => ((ours, our_time), (theirs, their_time)),
        false => ((theirs, their_time), (ours, our_time)),
    };
    let name = add(second.0.as_bytes(), there, second.1, 2)?;
    let name = name.to_string_lossy();
    let lead = format!("{MORE}{name}): another list like this one. Read it, too.\n");
    let text = [lead, leads.concat(), first.0].concat();
    // Nothing gets lost if this ends here, and the next time finds the second list again.
    crate::stage::stage_atomic_with(&file, |list| {
        list.write_all(text.as_bytes())?;
        list.set_modified(first.1)?;
        match read(there)? == was {
            true => Ok(()),
            false => Err(io::Error::other("a session is writing its notes")),
        }
    })
}

/// The list with the new names of its notes. One of them can be what another note was called.
pub(super) fn with_new_names(list: &str, renamed: &Renamed) -> String {
    let mut parts = list.split("](");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        text.push_str("](");
        let named = part.split_once(')');
        match named.and_then(|(old, rest)| Some((renamed.get(old)?, rest))) {
            Some((new, rest)) => text.extend([new.as_str(), ")", rest]),
            None => text.push_str(part),
        }
    }
    text
}

/// The lines of a list about notes that the other list lacks.
fn lacking(list: &str, other: &str) -> String {
    let mut more = String::new();
    let mut is_new = false;
    for line in list.lines().filter(|line| !line.trim().is_empty()) {
        // A line that is set in belongs to the one before.
        if !line.starts_with([' ', '\t']) {
            let note = line
                .split_once("](")
                .and_then(|(_, note)| note.split_once(')'));
            is_new = match note {
                Some((note, _)) => !other.contains(&format!("]({note})")),
                None => !other
                    .lines()
                    .any(|other| other.trim_end() == line.trim_end()),
            };
        }
        if is_new {
            more.push_str(line);
            more.push('\n');
        }
    }
    more
}

/// The text of the other lists to which this one leads.
fn others(list: &str, place: &Path) -> String {
    let leads = list.lines().filter_map(|line| line.strip_prefix(MORE));
    let names = leads.filter_map(|lead| Some(lead.split_once(')')?.0));
    let lists = names.filter_map(|name| fs::read_to_string(place.with_file_name(name)).ok());
    lists.collect::<Vec<_>>().join("\n")
}

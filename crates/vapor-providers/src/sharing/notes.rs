// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Brings what Claude Code learned in one login to the notes that all of them read.
//!
//! Each project has a folder with notes, and `MEMORY.md` there lists them, one in each line.
//! That list is all that Claude Code reads at a start, so a note needs its line there.

use std::io::Write;
use std::time::SystemTime;

use vapor_os::private_file::Create;

use super::*;

const LIST: &str = "MEMORY.md";

/// Notes that got another name, with both names as they are in the list.
type Renamed = Vec<(String, String)>;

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
            let got = add(&fs::read(note)?, &there.join(&place), at.modified()?)?;
            if got != name {
                let got = below.join(got);
                renamed.push((place.display().to_string(), got.display().to_string()));
            }
        }
    }
    Ok(())
}

/// Writes a note under its own name, or under the next free one if somebody wrote other words
/// there. Returns the name that has it.
fn add(note: &[u8], place: &Path, written: SystemTime) -> io::Result<OsString> {
    let part = |part: Option<&OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
    let (stem, end) = (part(place.file_stem()), part(place.extension()));
    let mut number = 1;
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

/// Adds the lines that the list there lacks. One about a note that is listed there in other
/// words stays out.
fn list(here: &Path, there: &Path, renamed: &Renamed) -> io::Result<()> {
    let read = |list: &Path| match fs::read_to_string(list) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        text => text,
    };
    let (mut ours, theirs) = (read(here)?, read(there)?);
    for (old, new) in renamed {
        ours = ours.replace(&format!("]({old})"), &format!("]({new})"));
    }
    let mut more = String::new();
    if theirs.is_empty() {
        more = ours;
    } else {
        let mut is_new = false;
        for line in ours.lines().filter(|line| !line.trim().is_empty()) {
            // A line that is set in belongs to the one before.
            if !line.starts_with([' ', '\t']) {
                let note = line
                    .split_once("](")
                    .and_then(|(_, note)| note.split_once(')'));
                is_new = match note {
                    Some((note, _)) => !theirs.contains(&format!("]({note})")),
                    None => !theirs
                        .lines()
                        .any(|other| other.trim_end() == line.trim_end()),
                };
            }
            if is_new {
                more.push_str(line);
                more.push('\n');
            }
        }
        if !more.is_empty() && !theirs.ends_with('\n') {
            more.insert(0, '\n');
        }
    }
    if more.is_empty() {
        return Ok(());
    }
    // A session can write there at the same moment. This only adds to what it wrote.
    private_file::open(there, Create::Append)?.write_all(more.as_bytes())
}

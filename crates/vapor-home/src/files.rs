// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! File and folder names for the prompt's @ picker and project matcher.
//! Only background readers touch disk.

use crate::run::Event;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::ops::Range;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc::Sender};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};
use vapor_os::process;

const LIMIT: usize = 100_000;
// The matcher streams names without keeping a picker entry per path.
const TRACKED: usize = 250_000;
const BYTES: usize = 16_000_000;
const PAGE: usize = 256;
const TIME: Duration = Duration::from_secs(5);
// A Unicode name can fold to ASCII. Only those names set all 32 bits.
const NON_ASCII: u32 = u32::MAX;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Relative to the chosen folder. A folder ends in a slash.
    pub path: String,
    /// One byte range per matched letter in the original path.
    pub marks: Vec<Range<usize>>,
}

/// Drop the last copy on send or when the folder changes. The reader holds only a weak link.
#[derive(Debug, Clone)]
pub struct Files(Arc<Index>);

#[derive(Debug)]
struct Index {
    pages: Vec<OnceLock<Box<[Name]>>>,
    done: AtomicBool,
    git: Arc<Mutex<Option<Child>>>,
}

#[derive(Debug)]
struct Name {
    path: Arc<str>,
    changed: u64,
    mask: u32,
    base: u16,
    words: u8,
    folders: u8,
}

impl Files {
    pub fn of(folder: impl AsRef<Path>) -> Self {
        Self::start(folder.as_ref(), None)
    }

    /// Like `of`, with one wake for the terminal loop, even for an empty folder.
    pub fn with_wake(folder: impl AsRef<Path>, wake: Sender<Event>) -> Self {
        Self::start(folder.as_ref(), Some(wake))
    }

    /// These names without a disk, for tests of the list.
    #[cfg(test)]
    pub(crate) fn named(paths: &[&str]) -> Self {
        let files = Self::empty();
        let mut reader = Reader::new(&files);
        for path in paths {
            reader.add(path, 0);
        }
        reader.publish();
        files.0.finish(None);
        files
    }

    fn empty() -> Self {
        Self(Arc::new(Index {
            // Publish the first name immediately, then one page at a time.
            pages: (0..=LIMIT.div_ceil(PAGE))
                .map(|_| OnceLock::new())
                .collect(),
            done: AtomicBool::new(false),
            git: Arc::default(),
        }))
    }

    fn start(folder: &Path, wake: Option<Sender<Event>>) -> Self {
        let files = Self::empty();
        let mut reader = Reader::new(&files);
        let folder = folder.to_owned();
        let notify = wake.clone();
        if thread::Builder::new()
            .spawn(move || {
                reader.read(&folder);
                reader.publish();
                if let Some(index) = reader.index.upgrade() {
                    index.finish(notify);
                }
            })
            .is_err()
        {
            files.0.finish(wake);
        }
        files
    }

    pub fn is_reading(&self) -> bool {
        !self.0.done.load(Ordering::Acquire)
    }

    pub fn find(&self, letters: &str, most: usize) -> Vec<Found> {
        if most == 0 || letters.len() > u16::MAX as usize {
            return Vec::new();
        }
        let query = Query {
            letters,
            exact: letters.chars().any(char::is_uppercase),
            mask: mask(letters),
            first: letters.bytes().next().map_or(0, initial),
        };
        // Keep just the rows that fit. Only those rows need copies and highlights.
        let mut best = BinaryHeap::<(u8, usize, Reverse<u64>, &str, usize)>::new();
        for name in self.0.pages.iter().map_while(OnceLock::get).flatten() {
            if name.mask & query.mask != query.mask {
                continue;
            }
            let path = &*name.path;
            let length = path.len();
            let changed = Reverse(name.changed);
            // Once the rows fill up, a longer path needs a better kind of match.
            let mut ceiling = 3;
            if best.len() == most {
                let &(kind, len, date, last, _) = best.peek().unwrap();
                ceiling = if (length, changed, path) < (len, date, last) {
                    kind
                } else if kind == 0 {
                    continue;
                } else {
                    kind - 1
                };
            }
            if let Some((kind, at)) = query.locate(name, ceiling) {
                if best.len() == most {
                    best.pop();
                }
                best.push((kind, length, changed, path, at));
            }
        }
        best.into_sorted_vec()
            .into_iter()
            .map(|(_, _, _, path, at)| {
                let mut marks = Vec::new();
                query.ordered(path, at, |mark| marks.push(mark));
                Found {
                    path: path.into(),
                    marks,
                }
            })
            .collect()
    }
}

impl Index {
    fn finish(&self, wake: Option<Sender<Event>>) {
        self.done.store(true, Ordering::Release);
        if let Some(wake) = wake {
            let _ = wake.send(Event::Learned);
        }
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        // The terminal may exit before the reader polls again. Signal Git now.
        // Only the reader waits for it, and it never holds this lock while reading.
        if let Some(child) = self.git.lock().unwrap().as_mut() {
            kill(child);
        }
    }
}

// Reject missing ASCII letters before touching the path.
fn mask(text: &str) -> u32 {
    text.bytes()
        .filter(u8::is_ascii_alphabetic)
        .fold(0, |bits, b| bits | (1 << (b & 31)))
}

// Keep digits and punctuation apart from letters. Collisions only cost a comparison.
fn initial(b: u8) -> u8 {
    if b.is_ascii_alphabetic() {
        1 << (b.to_ascii_lowercase() % 7)
    } else {
        1 << 7
    }
}

fn word_start(before: char, ch: char) -> bool {
    !before.is_alphanumeric() || (before.is_lowercase() && ch.is_uppercase())
}

struct Query<'a> {
    letters: &'a str,
    exact: bool,
    mask: u32,
    first: u8,
}

impl Query<'_> {
    fn same(&self, a: char, b: char) -> bool {
        a == b || (!self.exact && a.to_lowercase().eq(b.to_lowercase()))
    }

    fn prefix(&self, text: &str, ascii: bool) -> bool {
        if self.exact {
            text.starts_with(self.letters)
        } else if ascii {
            text.as_bytes()
                .get(..self.letters.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(self.letters.as_bytes()))
        } else {
            let mut chars = text.chars();
            self.letters
                .chars()
                .all(|b| chars.next().is_some_and(|a| self.same(a, b)))
        }
    }

    fn ordered(&self, path: &str, at: usize, mut mark: impl FnMut(Range<usize>)) -> bool {
        let mut chars = path[at..].char_indices();
        self.letters.chars().all(|b| {
            let Some((i, a)) = chars.find(|&(_, a)| self.same(a, b)) else {
                return false;
            };
            mark(at + i..at + i + a.len_utf8());
            true
        })
    }

    fn locate(&self, name: &Name, ceiling: u8) -> Option<(u8, usize)> {
        let path = &*name.path;
        let base = name.base as usize;
        let ascii = name.mask != NON_ASCII;
        let starts = |i| self.prefix(&path[i..], ascii);
        if self.letters.is_empty() || (base < path.len() && starts(base)) {
            return Some((0, base));
        }
        // A common folder like src/ can match every path. Once the list is
        // full, most of those paths can only win on a word in the filename.
        if ceiling >= 1 && name.words & self.first != 0 {
            let mut previous = None;
            let first = self.letters.as_bytes()[0];
            for (i, ch) in path[base..].char_indices() {
                if (!ascii || (ch as u8).eq_ignore_ascii_case(&first))
                    && previous.is_some_and(|p| word_start(p, ch))
                    && starts(base + i)
                {
                    return Some((1, base + i));
                }
                previous = Some(ch);
            }
        }
        if ceiling >= 2 && name.folders & self.first != 0 && base > 0 {
            let folders = path[..base - 1].rmatch_indices('/').map(|(i, _)| i + 1);
            if let Some(i) = folders.chain([0]).find(|&i| starts(i)) {
                return Some((2, i));
            }
        }
        if ceiling < 3 {
            return None;
        }
        if ascii {
            let mut rest = path.as_bytes();
            for letter in self.letters.bytes() {
                let i = rest.iter().position(|b| {
                    *b == letter || (!self.exact && b.eq_ignore_ascii_case(&letter))
                })?;
                rest = &rest[i + 1..];
            }
        } else if !self.ordered(path, 0, |_| {}) {
            return None;
        }
        Some((3, 0))
    }
}

struct Reader {
    index: Weak<Index>,
    until: Instant,
    page: Vec<Name>,
    next: usize,
    seen: HashSet<Arc<str>>,
    bytes: usize,
}

impl Reader {
    fn new(files: &Files) -> Self {
        Self {
            index: Arc::downgrade(&files.0),
            until: Instant::now() + TIME,
            page: Vec::new(),
            next: 0,
            seen: HashSet::new(),
            // Reserve the entry table and the reader's temporary set of shared paths.
            bytes: LIMIT * size_of::<Name>() + 2_500_000,
        }
    }

    fn stopped(&self) -> bool {
        self.seen.len() >= LIMIT
            || self.bytes >= BYTES
            || self.index.strong_count() == 0
            || Instant::now() >= self.until
    }

    fn publish(&mut self) {
        if !self.page.is_empty()
            && let Some(index) = self.index.upgrade()
        {
            let names = std::mem::take(&mut self.page).into_boxed_slice();
            let _ = index.pages[self.next].set(names);
            self.next += 1;
        }
    }

    fn add(&mut self, path: &str, changed: u64) {
        if path.is_empty()
            || path.len() > u16::MAX as usize
            || self.seen.len() >= LIMIT
            || self.seen.contains(path)
            || path.chars().any(char::is_control)
        {
            return;
        }
        // Two reference counts, space for the allocator, and the bytes of the name.
        let cost = 32 + path.len().next_multiple_of(16);
        if cost > BYTES - self.bytes {
            self.bytes = BYTES;
            return;
        }
        self.bytes += cost;
        let base = path.rfind('/').map_or(0, |i| i + 1) as u16;
        let (mask, words, folders) = if path.is_ascii() {
            let mut folders = 0;
            for folder in path[..base as usize].split_terminator('/') {
                if let Some(&first) = folder.as_bytes().first() {
                    folders |= initial(first);
                }
            }
            let words = path.as_bytes()[base as usize..]
                .windows(2)
                .filter(|w| word_start(w[0] as char, w[1] as char))
                .fold(0, |bits, w| bits | initial(w[1]));
            (mask(path), words, folders)
        } else {
            (NON_ASCII, u8::MAX, u8::MAX)
        };
        let path: Arc<str> = path.into();
        self.seen.insert(path.clone());
        self.page.push(Name {
            path,
            changed,
            mask,
            base,
            words,
            folders,
        });
        if self.next == 0 || self.page.len() == PAGE {
            self.publish();
        }
    }

    #[cfg(unix)]
    fn read(&mut self, folder: &Path) {
        use std::os::unix::fs::MetadataExt;
        let Some(root) = Root::open(folder, self) else {
            return;
        };
        if self.stopped() {
            return;
        }
        let mut git = list_files(folder);
        git.args(["-o", "--exclude-standard"]);
        if self.git(&mut git, folder) || self.stopped() {
            return;
        }
        // A broken repository must not expose ignored files through the fallback.
        if folder
            .ancestors()
            .any(|dir| dir.join(".git").symlink_metadata().is_ok())
        {
            return;
        }
        let Ok(entries) = folder.read_dir() else {
            return;
        };
        let mut stack = vec![entries];
        while let Some(entries) = stack.last_mut() {
            if self.stopped() {
                break;
            }
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            let Ok(entry) = entry else { continue };
            let Ok(meta) = entry.metadata() else { continue };
            if meta.dev() != root.device {
                continue;
            }
            let path = entry.path();
            let Some(relative) = path.strip_prefix(folder).ok().and_then(Path::to_str) else {
                continue;
            };
            if relative.chars().any(char::is_control) {
                continue;
            }
            if meta.is_file() {
                self.add(relative, changed(&meta));
            } else if root.allows(&meta) {
                let leaf = relative.rsplit('/').next().unwrap_or_default();
                if leaf.starts_with('.') || matches!(leaf, "node_modules" | "target") {
                    continue;
                }
                self.add(&format!("{relative}/"), changed(&meta));
                if let Ok(more) = path.read_dir() {
                    stack.push(more);
                }
            }
        }
    }

    #[cfg(not(unix))]
    fn read(&mut self, _: &Path) {}

    // Read in chunks so a partial name, a full pipe, or a child that closed stdout
    // without exiting cannot keep the reader alive after the prompt goes away.
    fn git(&mut self, command: &mut Command, folder: &Path) -> bool {
        let child = process::own_group(command)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn();
        let Ok(mut child) = child else { return false };
        let mut pipe = child.stdout.take().unwrap();
        let Some(index) = self.index.upgrade() else {
            kill(&mut child);
            let _ = child.wait();
            return true;
        };
        let running = index.git.clone();
        *running.lock().unwrap() = Some(child);
        drop(index);
        let mut pending = Vec::new();
        let mut chunk = [0; 8192];
        let poll = Duration::from_millis(5);
        'read: while !self.stopped() {
            match process::wait_readable(&pipe, poll) {
                Ok(false) => continue,
                Err(_) => break,
                Ok(true) => {}
            }
            match pipe.read(&mut chunk) {
                Ok(0) => {
                    while !self.stopped() {
                        let status = {
                            let mut slot = running.lock().unwrap();
                            let status = slot.as_mut().unwrap().try_wait();
                            if matches!(status, Ok(Some(_))) {
                                *slot = None;
                            }
                            status
                        };
                        match status {
                            Ok(Some(status)) => return status.success() || !self.seen.is_empty(),
                            Ok(None) => thread::park_timeout(poll),
                            Err(_) => break,
                        }
                    }
                    break;
                }
                Ok(n) => {
                    for part in chunk[..n].split_inclusive(|b| *b == 0) {
                        pending.extend_from_slice(part);
                        if pending.len() > u16::MAX as usize + 1 || self.stopped() {
                            break 'read;
                        }
                        if pending.last() == Some(&0) {
                            pending.pop();
                            if let Ok(path) = std::str::from_utf8(&pending) {
                                self.git_path(folder, path);
                            }
                            pending.clear();
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let mut child = running.lock().unwrap().take().unwrap();
        kill(&mut child);
        let _ = child.wait();
        true
    }

    fn git_path(&mut self, folder: &Path, path: &str) {
        if !safe_path(path) {
            return;
        }
        let modified = folder
            .join(path)
            .symlink_metadata()
            .map_or(0, |meta| changed(&meta));
        self.add(path, modified);
        for (i, _) in path.match_indices('/') {
            self.add(&path[..=i], 0);
        }
    }
}

fn list_files(folder: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(folder)
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "-c",
            "-z",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE");
    #[cfg(test)]
    git.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", folder);
    git
}

fn safe_path(path: &str) -> bool {
    !path.chars().any(char::is_control) && !path.split('/').any(|s| matches!(s, "" | "." | ".."))
}

/// [prompt.choice] Only visit names from the checkout's index. Never open
/// the listed files, search a parent repository, or fall back to a walk.
pub(crate) fn tracked(folder: &Path, until: Instant, visit: impl FnMut(&str)) -> bool {
    use vapor_os::paths::checkout_identity;
    let Some(identity) = checkout_identity(folder) else {
        return false;
    };
    if Instant::now() >= until
        || folder.join(".git/index").is_symlink()
        || folder.join(".git/config").is_symlink()
    {
        return false;
    }
    let mut git = list_files(folder);
    git.env("GIT_DIR", ".git")
        .env("GIT_WORK_TREE", ".")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS");
    let Ok(output) = vapor_os::command_output::capture(&mut git, BYTES, || Instant::now() >= until)
    else {
        return false;
    };
    output.status.success()
        && checkout_identity(folder) == Some(identity)
        && tracked_paths(&output.stdout, until, visit)
}

fn tracked_paths(bytes: &[u8], until: Instant, mut visit: impl FnMut(&str)) -> bool {
    if (!bytes.is_empty() && !bytes.ends_with(&[0]))
        || bytes.iter().filter(|b| **b == 0).take(TRACKED + 1).count() > TRACKED
    {
        return false;
    }
    // Skipping a path could make a name in another checkout appear unique.
    let Ok(paths) = std::str::from_utf8(bytes) else {
        return false;
    };
    for path in paths.split_terminator('\0') {
        if Instant::now() >= until || !safe_path(path) {
            return false;
        }
        visit(path);
    }
    Instant::now() < until
}

fn kill(child: &mut Child) {
    let _ = process::kill_group(child.id());
    let _ = child.kill();
}

fn changed(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(unix)]
struct Root {
    owner: u32,
    device: u64,
    excluded: Vec<(u64, u64)>,
}

#[cfg(unix)]
impl Root {
    fn open(folder: &Path, reader: &Reader) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        use vapor_os::{command_output::capture, paths};
        let meta = folder.symlink_metadata().ok()?;
        let id = capture(Command::new("/usr/bin/id").arg("-u"), 64, || {
            reader.stopped()
        })
        .ok()?;
        if !id.status.success() {
            return None;
        }
        let owner = std::str::from_utf8(&id.stdout).ok()?.trim().parse().ok()?;
        let excluded = [
            Some("/".into()),
            paths::account_home(),
            paths::local_client_home(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|path| path.metadata().ok())
        .map(|m| (m.dev(), m.ino()))
        .collect();
        let root = Self {
            owner,
            device: meta.dev(),
            excluded,
        };
        root.allows(&meta).then_some(root)
    }

    fn allows(&self, meta: &fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        meta.is_dir()
            && meta.uid() == self.owner
            && meta.dev() == self.device
            && !self.excluded.contains(&(meta.dev(), meta.ino()))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::sync::mpsc;

    fn sample(names: &[(&str, u64)]) -> Files {
        let files = Files::empty();
        let mut reader = Reader::new(&files);
        for &(path, time) in names {
            reader.add(path, time);
        }
        reader.publish();
        files.0.finish(None);
        files
    }

    fn paths(files: &Files, letters: &str) -> Vec<String> {
        files
            .find(letters, usize::MAX)
            .into_iter()
            .map(|f| f.path)
            .collect()
    }

    #[test]
    fn the_filename_beats_a_word_then_a_folder_then_scattered_letters() {
        let files = sample(&[
            ("s_w_a", 0),
            ("swa/a", 0),
            ("fix-swap.rs", 0),
            ("crates/vapor/src/swap.rs", 0),
            ("aSwap", 0),
            ("swa/", 0),
        ]);
        assert_eq!(
            paths(&files, "swa"),
            [
                "crates/vapor/src/swap.rs",
                "aSwap",
                "fix-swap.rs",
                "swa/",
                "swa/a",
                "s_w_a"
            ]
        );
        assert_eq!(paths(&files, "Sw"), ["aSwap"]);
        assert_eq!(files.find("swa", 2)[1].marks, [1..2, 2..3, 3..4]);
        assert_eq!(files.find("swa", 9)[5].marks, [0..1, 2..3, 4..5]);
    }

    #[test]
    fn a_common_folder_does_not_make_every_filename_a_word_candidate() {
        let files = sample(&[
            ("src/a.rs", 0),
            ("src/main_30.rs", 0),
            ("src/fromSrc.rs", 0),
            ("src/from_src.rs", 0),
            ("src/src.rs", 0),
        ]);
        let names = files.0.pages.iter().map_while(OnceLock::get).flatten();
        for name in names.take(2) {
            assert_eq!(name.words & initial(b's'), 0);
            assert_ne!(name.folders & initial(b's'), 0);
        }
        // Even after a folder fills the list, a longer word or filename wins.
        let hits = files.find("src", 3);
        assert_eq!(hits[0].path, "src/src.rs");
        assert_eq!(hits[1].path, "src/fromSrc.rs");
        assert_eq!(hits[1].marks, [8..9, 9..10, 10..11]);
        assert_eq!(hits[2].path, "src/from_src.rs");
        assert_eq!(files.find("src", 1), hits[..1]);
        assert_eq!(files.find("Src", 1), hits[1..2]);
        assert_eq!(paths(&files, "30"), ["src/main_30.rs"]);
    }

    #[test]
    fn shorter_paths_win_then_newer_files_and_marks_keep_the_original_bytes() {
        let files = sample(&[("a/Été", 1), ("b/été", 2), ("abc/été", 3)]);
        assert_eq!(paths(&files, "été"), ["b/été", "a/Été", "abc/été"]);
        let hit = files.find("Éé", 1).pop().unwrap();
        assert_eq!(hit.path, "a/Été");
        assert_eq!(hit.marks, [2..4, 5..7]);
        assert!(files.find("éT", 1).is_empty());
        assert!(files.find("", 0).is_empty());
    }

    fn read(folder: &Path) -> Files {
        let (wake, events) = mpsc::channel();
        let files = Files::with_wake(folder, wake);
        assert!(matches!(events.recv_timeout(TIME * 2), Ok(Event::Learned)));
        assert!(!files.is_reading());
        assert!(events.try_recv().is_err());
        files
    }

    fn bad_names(folder: &Path) {
        for name in ["bad\nline", "bad\x1b[31m"] {
            fs::write(folder.join(name), []).unwrap();
        }
    }

    #[test]
    fn git_keeps_tracked_and_new_files_and_derives_each_folder_once() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let home = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(dir)
                    .args(args)
                    .env("HOME", home.path())
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "--quiet"]);
        fs::create_dir(dir.join("lib")).unwrap();
        fs::write(dir.join("lib/old"), []).unwrap();
        git(&["add", "lib/old"]);
        fs::write(dir.join(".gitignore"), "old\nskip\n").unwrap();
        fs::write(dir.join("lib/new"), []).unwrap();
        fs::write(dir.join("lib/skip"), []).unwrap();
        bad_names(dir);
        let files = read(dir);
        let mut found = paths(&files, "");
        found.sort();
        assert_eq!(found, [".gitignore", "lib/", "lib/new", "lib/old"]);
        assert_eq!(paths(&read(&dir.join("lib")), "new"), ["new"]);

        // [prompt.choice] Learn from the index even when the file is missing
        // on disk, and never learn from the picker's untracked results.
        fs::remove_file(dir.join("lib/old")).unwrap();
        let root = dir.canonicalize().unwrap();
        let mut learned = Vec::new();
        assert!(tracked(&root, Instant::now() + TIME, |path| {
            learned.push(path.to_owned())
        }));
        assert_eq!(learned, ["lib/old"]);
        assert!(!tracked(&root, Instant::now(), |_| panic!()));
        assert!(!tracked(
            &root.join("lib"),
            Instant::now() + TIME,
            |_| panic!()
        ));
        let alias = home.path().canonicalize().unwrap().join("alias");
        symlink(&root, &alias).unwrap();
        assert!(!tracked(&alias, Instant::now() + TIME, |_| panic!()));
        let other = home.path().canonicalize().unwrap();
        symlink(root.join(".git"), other.join(".git")).unwrap();
        assert!(!tracked(&other, Instant::now() + TIME, |_| panic!()));
        fs::rename(root.join(".git/index"), root.join(".git/other")).unwrap();
        symlink("other", root.join(".git/index")).unwrap();
        assert!(!tracked(&root, Instant::now() + TIME, |_| panic!()));
    }

    // [prompt.choice]
    #[test]
    fn an_unreadable_tracked_name_invalidates_the_scan() {
        let until = Instant::now() + TIME;
        for input in [
            b"src/ok.rs\0bad\xff/fruit-tray.rs\0".as_slice(),
            b"src/ok.rs\0../other\0",
            b"src/ok.rs\0bad\nline\0",
            b"src/ok.rs\0\0",
        ] {
            assert!(!tracked_paths(input, until, |_| {}));
        }
    }

    // [prompt.choice]
    #[test]
    fn tracked_paths_accept_empty_indexes_and_stop_at_the_cap() {
        let until = Instant::now() + TIME;
        assert!(tracked_paths(b"", until, |_| panic!()));
        let input = b"src/ok.rs\0src/other.rs\0";
        let mut names = Vec::new();
        assert!(tracked_paths(input, until, |path| names.push(path.to_owned())));
        assert_eq!(names, ["src/ok.rs", "src/other.rs"]);
        let overflow = b"x\0".repeat(TRACKED + 1);
        assert!(!tracked_paths(&overflow, until, |_| panic!()));
        assert!(!tracked_paths(b"partial", until, |_| panic!()));
    }

    #[test]
    fn plain_folders_skip_links_build_trees_hidden_folders_and_unsafe_text() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        for sub in ["target", "node_modules", ".build", ".hidden", "lib"] {
            fs::create_dir(dir.join(sub)).unwrap();
            fs::write(dir.join(sub).join("new"), []).unwrap();
        }
        bad_names(dir);
        symlink(dir, dir.join("loop")).unwrap();
        symlink(dir.join("lib/new"), dir.join("link")).unwrap();
        assert_eq!(paths(&read(dir), ""), ["lib/", "lib/new"]);
        assert!(paths(&read(&dir.join("loop")), "").is_empty());
    }

    #[test]
    fn a_home_by_another_name_a_foreign_owner_or_another_device_stops_the_walk() {
        let temp = tempfile::tempdir().unwrap();
        let meta = temp.path().join(".").metadata().unwrap();
        let mut root = Root {
            device: meta.dev(),
            owner: meta.uid(),
            excluded: vec![],
        };
        assert!(root.allows(&meta));
        root.owner ^= 1;
        assert!(!root.allows(&meta));
        root.owner ^= 1;
        root.device ^= 1;
        assert!(!root.allows(&meta));
        root.device ^= 1;
        root.excluded.push((meta.dev(), meta.ino()));
        assert!(!root.allows(&meta));
        let files = Files::empty();
        assert!(Root::open(Path::new("/"), &Reader::new(&files)).is_none());
    }

    #[test]
    fn a_broken_repository_never_falls_back_to_ignored_files() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join(".git"), "not a repository").unwrap();
        fs::write(temp.path().join("ignored"), []).unwrap();
        assert!(paths(&read(temp.path()), "").is_empty());
    }

    #[test]
    fn a_partial_list_is_searchable_and_dropping_it_cancels_a_stalled_child() {
        let temp = tempfile::tempdir().unwrap();
        let files = Files::empty();
        let mut reader = Reader::new(&files);
        let dir = temp.path().to_owned();
        let (done, end) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "printf 'bad\\377\\0%s\\0' $$; while :; do :; done"]);
            reader.git(&mut command, &dir);
            done.send(()).unwrap();
        });
        let until = Instant::now() + TIME;
        let pid = loop {
            if let Some(hit) = files.find("", 1).first() {
                break hit.path.parse().unwrap();
            }
            assert!(Instant::now() < until);
            thread::yield_now();
        };
        assert!(files.is_reading());
        assert_eq!(process::is_alive(pid), Some(true));
        drop(files);
        end.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
        assert_eq!(process::is_alive(pid), Some(false));
    }

    #[test]
    fn the_reader_stops_at_its_deadline_or_memory_limit() {
        let files = Files::empty();
        let mut reader = Reader::new(&files);
        reader.until = Instant::now();
        assert!(reader.stopped());
        let mut reader = Reader::new(&files);
        reader.bytes = BYTES - 1;
        reader.add("longer", 0);
        assert_eq!(reader.bytes, BYTES);
        assert!(reader.stopped());
        assert!(reader.seen.is_empty());
    }

    proptest! {
        #[test]
        fn arbitrary_names_and_queries_return_only_complete_matching_letters(
            names in prop::collection::vec("(?s).{0,50}", 0..30),
            letters in "(?s).{0,8}", most in 0usize..32,
        ) {
            let mut all: Vec<_> = names.iter().map(|s| (s.as_str(), 0)).collect();
            all.push((&letters, 0));
            let files = sample(&all);
            let found = files.find(&letters, most);
            prop_assert!(found.len() <= most);
            let mut complete = files.find(&letters, usize::MAX);
            complete.truncate(most);
            prop_assert_eq!(&found, &complete);
            for hit in found {
                prop_assert!(!hit.path.chars().any(char::is_control));
                prop_assert_eq!(hit.marks.len(), letters.chars().count());
                let mut end = 0;
                for (mark, ch) in hit.marks.into_iter().zip(letters.chars()) {
                    prop_assert!(mark.start >= end);
                    end = mark.end;
                    let matched = &hit.path[mark];
                    if letters.chars().any(char::is_uppercase) {
                        prop_assert_eq!(matched, ch.to_string());
                    } else {
                        prop_assert_eq!(matched.to_lowercase(), ch.to_lowercase().to_string());
                    }
                }
            }
        }
    }

    #[test]
    fn a_hundred_thousand_names_fit_and_the_next_one_stays_out() {
        let files = Files::empty();
        let mut reader = Reader::new(&files);
        for n in 0..=LIMIT {
            reader.add(&format!("crates/sample/src/models/model_{n:06}.rs"), 0);
        }
        reader.publish();
        assert_eq!(reader.seen.len(), LIMIT);
        assert!(reader.bytes <= BYTES);
        assert!(reader.stopped());
        assert!(files.find("model_100000", 1).is_empty());
    }

    #[test]
    #[ignore = "Measure the picker in a release build."]
    fn each_key_searches_fifty_thousand_paths() {
        let files = Files::empty();
        let mut reader = Reader::new(&files);
        for n in 0..50_000 {
            let stem = [
                "swap",
                "main",
                "password",
                "new_state",
                "answer",
                "settings",
                "rows",
            ][n % 7];
            reader.add(
                &format!("crates/module_{}/src/{stem}_{n}.rs", n / 100),
                n as u64,
            );
        }
        reader.publish();
        drop(reader);
        for key in ["s", "sw", "swa", "swap", "src", "nwt", "zzz"] {
            let mut times = [Duration::ZERO; 11];
            for time in &mut times {
                let start = Instant::now();
                let found = std::hint::black_box(files.find(key, 10));
                *time = start.elapsed();
                assert_eq!(found.len(), if key == "zzz" { 0 } else { 10 });
            }
            times.sort_unstable();
            let elapsed = times[times.len() / 2];
            println!(
                "PERF_METRIC home_files_{key}_ms={:.3}",
                elapsed.as_secs_f64() * 1000.0
            );
            assert!(
                elapsed < Duration::from_millis(20),
                "{key} took {elapsed:?}"
            );
        }
    }
}

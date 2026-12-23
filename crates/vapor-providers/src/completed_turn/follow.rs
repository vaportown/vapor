// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Following a conversation's file while the client writes it.
//!
//! The first look reads the whole file, and each later one reads what was added. A long
//! read happens on a thread of its own, so that the terminal never waits for it.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use super::claude::Fold;
use crate::stage::TranscriptRevision;

/// The most that a caller who can't wait reads by itself.
const AT_ONCE: u64 = 512 * 1024;

/// How many bytes before the place reached so far must be the same at the next look.
const SEAM: u64 = 4096;

/// How many conversations stay in memory. The daemon looks at its workers in turn.
const MAX_FOLLOWED: usize = 64;

static FOLLOWED: Mutex<VecDeque<(PathBuf, Arc<Followed>)>> = Mutex::new(VecDeque::new());

#[derive(Default)]
struct Followed {
    /// A thread reads a long part of the file.
    reading: AtomicBool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    fold: Fold,
    /// The end of the last whole row taken in, and the bytes before it.
    offset: u64,
    seam: Vec<u8>,
    /// The file at the last look, and why that look gave no answer.
    seen: Option<TranscriptRevision>,
    failed: Option<ErrorKind>,
}

/// The rows of Claude's conversation at `path` that a reader needs, in order.
///
/// `WouldBlock` asks for a later look: the client is writing, or a thread is reading. The
/// second happens only if the caller doesn't `wait`. `UnexpectedEof` says that the last row
/// is unfinished.
pub(super) fn claude(path: &Path, wait: bool) -> io::Result<String> {
    let followed = followed(path);
    let mut state = if wait {
        followed
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    } else {
        if followed.reading.load(Ordering::Acquire) {
            return Err(ErrorKind::WouldBlock.into());
        }
        match followed.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(state)) => state.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(ErrorKind::WouldBlock.into()),
        }
    };
    if let Some(text) = state.look(path, if wait { u64::MAX } else { AT_ONCE })? {
        return Ok(text);
    }
    followed.reading.store(true, Ordering::Release);
    drop(state);
    let reading = Reading(followed);
    let path = path.to_owned();
    std::thread::Builder::new()
        .name("vapor-conversation".into())
        .spawn(move || {
            let mut state = (reading.0.state.lock()).unwrap_or_else(PoisonError::into_inner);
            // An error is kept for the next look at the same bytes.
            let _ = state.look(&path, u64::MAX);
        })?;
    Err(ErrorKind::WouldBlock.into())
}

/// Ends with the thread, however that ends.
struct Reading(Arc<Followed>);

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.reading.store(false, Ordering::Release);
    }
}

fn followed(path: &Path) -> Arc<Followed> {
    let mut all = FOLLOWED.lock().unwrap_or_else(PoisonError::into_inner);
    let known = all.iter().position(|(known, _)| known == path);
    let entry = known
        .and_then(|at| all.remove(at))
        .unwrap_or_else(|| (path.to_owned(), Arc::default()));
    let followed = Arc::clone(&entry.1);
    all.push_back(entry);
    if all.len() > MAX_FOLLOWED {
        all.pop_front();
    }
    followed
}

impl State {
    /// Takes in what the file has gained. `None` if that is more than `most` bytes.
    fn look(&mut self, path: &Path, most: u64) -> io::Result<Option<String>> {
        let now = TranscriptRevision::read(path)?;
        // An unfinished row stays one until the file grows. Any other error can pass, so it
        // is reported once and the next look reads again.
        let failed = (self.failed).take_if(|kind| *kind != ErrorKind::UnexpectedEof);
        if let Some(failed) = failed.or(self.failed)
            && self.seen.as_ref() == Some(&now)
        {
            return Err(failed.into());
        }
        let result = self.take_in(&now, most);
        self.failed = (result.as_ref().err())
            .map(io::Error::kind)
            .filter(|kind| *kind != ErrorKind::WouldBlock);
        self.seen = Some(now);
        result
    }

    fn take_in(&mut self, now: &TranscriptRevision, most: u64) -> io::Result<Option<String>> {
        let mut file = vapor_os::private_file::open_regular(now.path())?;
        if !self.continues(&mut file, now)? {
            *self = Self::default();
        }
        let added = now.watermark.byte_len.saturating_sub(self.offset);
        if added > most {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut rows = BufReader::with_capacity(256 * 1024, (&mut file).take(added));
        let mut line = Vec::new();
        while rows.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
            self.fold.push(&String::from_utf8_lossy(&line));
            self.offset += line.len() as u64;
            line.clear();
        }
        let seam = self.offset.min(SEAM);
        file.seek(SeekFrom::Start(self.offset - seam))?;
        self.seam.clear();
        (&mut file).take(seam).read_to_end(&mut self.seam)?;
        if TranscriptRevision::read(now.path())? != *now {
            return Err(ErrorKind::WouldBlock.into());
        }
        if self.offset != now.watermark.byte_len {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(Some(self.fold.text()))
    }

    /// Whether the file still begins with the rows taken in. The client only adds rows, so a
    /// file that is shorter, or that changed at the same length, was written anew.
    fn continues(&self, file: &mut File, now: &TranscriptRevision) -> io::Result<bool> {
        let Some(seen) = &self.seen else {
            return Ok(false);
        };
        let (old, new) = (&seen.watermark, &now.watermark);
        if old.inode != new.inode || (seen != now && new.byte_len <= old.byte_len) {
            return Ok(false);
        }
        let mut seam = Vec::with_capacity(self.seam.len());
        file.seek(SeekFrom::Start(self.offset - self.seam.len() as u64))?;
        file.take(self.seam.len() as u64).read_to_end(&mut seam)?;
        Ok(seam == self.seam)
    }
}

#[cfg(test)]
mod tests {
    use super::super::claude::compact;
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use std::fs;
    use std::io::Write as _;

    fn request(text: &str) -> String {
        let row = json!({"type": "user", "message": {"role": "user", "content": text}});
        format!("{row}\n")
    }

    fn answer(text: &str) -> String {
        let row = json!({"type": "assistant", "message": {"id": text, "role": "assistant",
            "stop_reason": "end_turn", "content": [{"type": "text", "text": text}]}});
        format!("{row}\n")
    }

    #[test]
    fn a_file_that_was_replaced_cut_or_written_anew_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        let look = |text: &str| {
            assert_eq!(claude(&path, false).unwrap(), compact(text).unwrap());
        };
        let first = [request("One"), answer("Done")].concat();
        fs::write(&path, &first).unwrap();
        look(&first);
        // Written anew in place, longer than before.
        let anew = [request("Two"), answer("Finished"), answer("Checked")].concat();
        fs::write(&path, &anew).unwrap();
        look(&anew);
        // Cut to its first row.
        fs::write(&path, request("Two")).unwrap();
        look(&request("Two"));
        // Another file under the same name, as long as the last one.
        let other = dir.path().join("other.jsonl");
        fs::write(&other, request("Six")).unwrap();
        fs::rename(&other, &path).unwrap();
        look(&request("Six"));
        fs::remove_file(&path).unwrap();
        assert_eq!(
            claude(&path, false).unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn a_long_read_happens_elsewhere_and_its_answer_comes_with_a_later_look() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        let result = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t", "content": "x".repeat(AT_ONCE as usize)}
        ]}});
        let text = format!("{}{result}\n{}", request("Build it."), answer("Built."));
        fs::write(&path, &text).unwrap();
        assert_eq!(
            claude(&path, false).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        let kept = claude(&path, true).unwrap();
        assert_eq!(kept, compact(&text).unwrap());
        assert!(kept.len() < 1024);
    }

    #[test]
    fn a_read_that_failed_once_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        let text = [request("Build it."), answer("Built.")].concat();
        fs::write(&path, &text).unwrap();
        claude(&path, false).unwrap();
        // As after a read on the thread that found no free file handle.
        followed(&path).state.lock().unwrap().failed = Some(ErrorKind::Other);
        assert_eq!(claude(&path, false).unwrap_err().kind(), ErrorKind::Other);
        // The client waits at its limit, so the file stays as it is.
        assert_eq!(claude(&path, false).unwrap(), compact(&text).unwrap());
    }

    #[test]
    fn an_unfinished_row_is_no_answer_until_the_client_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.jsonl");
        let text = [request("Build it."), answer("Built.")].concat();
        let (begun, rest) = text.split_at(text.len() - 1);
        fs::write(&path, begun).unwrap();
        for _ in 0..2 {
            assert_eq!(
                claude(&path, false).unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        }
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(rest.as_bytes()).unwrap();
        assert_eq!(claude(&path, false).unwrap(), compact(&text).unwrap());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        #[test]
        fn following_a_file_in_pieces_gives_what_one_read_gives(
            rows in prop::collection::vec(super::super::claude::tests::any_row(), 1..24),
            cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..6),
        ) {
            let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
            let mut cuts: Vec<_> = cuts.iter().map(|cut| cut.index(text.len() + 1)).collect();
            cuts.push(text.len());
            cuts.sort_unstable();
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("conversation.jsonl");
            let mut file = File::create(&path).unwrap();
            let mut written = 0;
            for cut in cuts {
                file.write_all(&text.as_bytes()[written..cut]).unwrap();
                written = cut;
                match claude(&path, false) {
                    Ok(kept) => prop_assert_eq!(kept, compact(&text[..cut]).unwrap_or_default()),
                    Err(error) => {
                        prop_assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
                        prop_assert!(!text.as_bytes()[..cut].ends_with(b"\n"));
                    }
                }
            }
            prop_assert_eq!(claude(&path, false).unwrap(), compact(&text).unwrap());
        }
    }
}

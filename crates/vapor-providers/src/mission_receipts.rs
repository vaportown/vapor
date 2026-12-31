// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One opening of a session runs one client.
//!
//! The daemon asks Rex for a pane, and it may never hear whether that pane opened. The pane
//! can still appear much later. The wrapper calls [`try_claim`] before it starts the
//! client, and the daemon calls [`fence`] before it tries again. At most one succeeds.
use sha2::{Digest, Sha256};
use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use vapor_os::private_file::{self, Create};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Cost, OpenRouterReview};
use vapor_proto::{SessionId, TaskRecord, TaskState};

pub mod timing;

/// What the file of a stopped opening holds. A claimed one holds its wrapper's process ID.
const VOID: &str = "void";
/// Before the key of the only opening that may still be claimed.
const NEXT: &str = "next ";
const OPENROUTER: &str = "openrouter-v1 ";

/// The variable in a pane that holds the key of its opening.
pub const OPENING: &str = "VAPOR_OPENING";

/// More than a mark ever takes.
const LONGEST: u64 = 256;

const STARTS: &str = ".local/state/vapor/starts";

/// The same failure can reach the person in a pane or in the log.
pub fn start_error(error: &io::Error) -> String {
    match error.kind() {
        ErrorKind::StorageFull => {
            "The disk is full, so Vapor couldn't start this session. Free some space and try again."
                .into()
        }
        ErrorKind::QuotaExceeded => {
            "You've reached your disk quota. Free some space and start the session again.".into()
        }
        ErrorKind::PermissionDenied => format!(
            "Vapor couldn't save the session record. Check that you have write access to ~/{STARTS}."
        ),
        ErrorKind::ReadOnlyFilesystem => {
            format!("The disk is read-only. Try again when Vapor can write to ~/{STARTS}.")
        }
        ErrorKind::IsADirectory => format!(
            "A folder is in the way of the session record. Check the folders inside ~/{STARTS}."
        ),
        _ => format!(
            "Vapor couldn't save the session record ({error}). Check ~/{STARTS} and try again."
        ),
    }
}

/// Checks that the daemon can open the receipt before asking Rex for a pane.
/// A repeated request must leave an existing claim or fence intact.
pub fn prepare(home: &Path, session: &str) -> io::Result<()> {
    open(home, session).map(drop)
}

/// The local screen reviewed this opening. Keep the binding in the private
/// receipt, never in a task facet, an argument, or a restartable draft.
pub fn prepare_openrouter(
    home: &Path,
    task: &TaskRecord,
    review: &OpenRouterReview,
) -> io::Result<()> {
    let mark = review_mark(task, review).ok_or(ErrorKind::InvalidInput)?;
    let (file, prior) = locked(home, &task.id)?.ok_or(ErrorKind::WouldBlock)?;
    save_review(file, &prior, &mark)
}

/// Ends the lock in every case. Closing the file doesn't, while a program that another thread
/// starts has a copy of the descriptor.
fn save_review(mut file: File, prior: &str, mark: &str) -> io::Result<()> {
    let saved = if prior.is_empty() {
        write_mark(&mut file, mark).and_then(|()| file.sync_data())
    } else {
        Err(ErrorKind::AlreadyExists.into())
    };
    saved.and(release(&file))
}

fn review_mark(task: &TaskRecord, review: &OpenRouterReview) -> Option<String> {
    let choice = Started::of(task)?;
    if !task.origin.is_dispatch()
        || task.state != TaskState::Launching
        || task.session_id.is_some()
        || task.account_id.is_some()
        || task.facets.contains_key(vapor_proto::missions::FACET)
        || task.facets.contains_key(vapor_proto::RESUME_FACET)
        || task.facets.contains_key(vapor_proto::NATIVE_SESSION_FACET)
        || Cost::for_family(choice.family) != Cost::PerRequest
        || choice.release.as_deref() != Some(review.model.as_str())
    {
        return None;
    }
    let bytes = serde_json::to_vec(&(
        &task.id,
        task.created_at_secs,
        &task.host_id,
        &task.cwd,
        &task.prompt,
        task.facets.get(vapor_proto::home::PROJECT_IDENTITY),
        choice,
        review,
    ))
    .ok()?;
    Some(format!("{OPENROUTER}{:x}", Sha256::digest(bytes)))
}

/// Keeps the opening locked for the lifetime of the wrapper. The mark on disk
/// is already the process ID, so an interruption cannot replay the review.
#[derive(Debug)]
pub struct OpenCodeClaim {
    _lock: File,
    review: Option<String>,
}

impl OpenCodeClaim {
    /// End the claim immediately, even if a fork copied the descriptor.
    /// The receipt keeps its process ID so the review cannot be reused.
    pub fn release(self) -> io::Result<()> {
        release(&self._lock)
    }

    pub fn reviewed(&self) -> bool {
        self.review.is_some()
    }

    /// Match the two-minute window in which Rex may open the first pane.
    pub fn matches(&self, task: &TaskRecord, review: &OpenRouterReview, now: u64) -> bool {
        now.checked_sub(task.created_at_secs)
            .is_some_and(|age| age < 120)
            && self.review.is_some()
            && self.review == review_mark(task, review)
    }
}

pub fn claim_opencode(
    home: &Path,
    session: &str,
    opening: Option<&str>,
    pid: u32,
) -> io::Result<Option<OpenCodeClaim>> {
    take(
        home,
        session,
        opening.unwrap_or(session),
        pid,
        opening == Some(session),
    )
}

/// Whether this wrapper may start the client of `session`. Call it once, before the
/// client starts. Report an error to the daemon so it can retry a failed launch.
///
/// The key of the opening that this program's pane belongs to. The first opening of a session
/// has the session's ID.
pub fn opening(session: &str) -> String {
    std::env::var(OPENING).unwrap_or_else(|_| session.to_owned())
}

/// One wrapper gets a yes for each opening. A second pane gets a no, also after the first
/// client ended, because its work would start again from the beginning. An opening that
/// [`fence`] stopped gets a no too. The next yes comes after [`allow`].
pub fn try_claim(home: &Path, session: &str, opening: &str, pid: u32) -> io::Result<bool> {
    let Some(lock) = hold(home, session, opening, pid)? else {
        return Ok(false);
    };
    // The lock has to last as long as this process.
    std::mem::forget(lock);
    Ok(true)
}

/// Claims the first opening of a session, which has the session's ID as its key. Any error
/// refuses the start.
pub fn claim(home: &Path, session: &str, pid: u32) -> bool {
    try_claim(home, session, session, pid).unwrap_or(false)
}

/// Stops an opening that no wrapper has claimed. After a yes its pane may still appear, but
/// the wrapper in it won't start a client. No means that a wrapper claimed it, even if that
/// wrapper has ended since, or that the file can't be used.
pub fn fence(home: &Path, session: &str) -> bool {
    let stop = || {
        let Some((mut file, mark)) = locked(home, session)? else {
            return Ok(false);
        };
        let free = mark.is_empty() || mark.starts_with(NEXT) || mark.starts_with(OPENROUTER);
        if free {
            write_mark(&mut file, VOID)?;
        }
        release(&file)?;
        io::Result::Ok(free || mark == VOID)
    };
    stop().unwrap_or(false)
}

/// Lets a session be opened again, after [`fence`] stopped its last opening or its wrapper
/// ended. Rex may still open the pane of an earlier request, so only this `opening` can claim
/// the session. No means that its wrapper is still running.
pub fn allow(home: &Path, session: &str, opening: &str) -> io::Result<bool> {
    let Some((mut file, _)) = locked(home, session)? else {
        return Ok(false);
    };
    write_mark(&mut file, &format!("{NEXT}{opening}"))?;
    release(&file)?;
    Ok(true)
}

/// Whether the wrapper that claimed this session is still running.
pub fn runs(home: &Path, session: &str) -> bool {
    match locked(home, session) {
        Ok(Some((file, _))) => release(&file).is_err(),
        Ok(None) => true,
        Err(_) => false,
    }
}

// Reading takes no lock, so it never keeps another wrapper from its claim.
fn read_mark(home: &Path, session: &str) -> io::Result<String> {
    let mut mark = String::new();
    let file = private_file::open_regular(&path(home, session)?)?;
    file.take(LONGEST).read_to_string(&mut mark)?;
    Ok(mark)
}

/// Whether the daemon stopped this opening before its wrapper claimed it.
pub fn fenced(home: &Path, session: &str) -> bool {
    read_mark(home, session).is_ok_and(|mark| mark == VOID)
}

/// Whether the wrapper that claimed this session is the process `pid`, and still runs.
pub fn holds(home: &Path, session: &str, pid: u32) -> bool {
    read_mark(home, session).is_ok_and(|mark| mark == pid.to_string()) && runs(home, session)
}

// The opening can be reused. Tie an exit to the exact wrapper instead,
// and let the same sweep retire receipts the daemon no longer needs.
fn exit_key(session: &SessionId, pid: u32) -> String {
    format!("exit-{pid}-{}", crate::rex_recovery::reference(session))
}

/// Leave the exit code when the daemon couldn't confirm the final report.
pub fn record_exit(home: &Path, session: &SessionId, pid: u32, code: i32) -> io::Result<()> {
    write_exit(home, session, pid, &format!("exit {code}\n"))
}

const WORKSPACE_TIMEOUT: &str = "exit 1 codex-workspace-timeout\n";

/// Save the cause before reporting the exit. The fallback uses Create::New too,
/// so a lost reply cannot replace the cause with a bare exit code.
pub fn record_workspace_timeout(home: &Path, session: &SessionId, pid: u32) -> io::Result<()> {
    write_exit(home, session, pid, WORKSPACE_TIMEOUT)
}

fn write_exit(home: &Path, session: &SessionId, pid: u32, mark: &str) -> io::Result<()> {
    let receipt = path(home, &exit_key(session, pid))?;
    private_file::create_dir(&starts(home), true)?;
    private_file::open(&receipt, Create::New)?.write_all(mark.as_bytes())
}

/// A partial write must never turn a failed exit into a successful one.
pub fn exit_code(home: &Path, session: &SessionId, pid: u32) -> Option<i32> {
    let mark = read_exit(home, session, pid)?;
    if mark == WORKSPACE_TIMEOUT {
        return Some(1);
    }
    mark.strip_prefix("exit ")?.strip_suffix('\n')?.parse().ok()
}

pub fn workspace_timed_out(home: &Path, session: &SessionId, pid: u32) -> bool {
    read_exit(home, session, pid).as_deref() == Some(WORKSPACE_TIMEOUT)
}

fn read_exit(home: &Path, session: &SessionId, pid: u32) -> Option<String> {
    let receipt = path(home, &exit_key(session, pid)).ok()?;
    let file = private_file::open_regular(&receipt).ok()?;
    if !private_file::owned_private_regular(&file).ok()? {
        return None;
    }
    let mut mark = String::new();
    file.take(LONGEST).read_to_string(&mut mark).ok()?;
    Some(mark)
}

/// Closing the file would release it too, but not at once: a program that the daemon starts
/// at this moment has a copy of it.
fn release(file: &File) -> io::Result<()> {
    file.unlock()
}

/// Removes what sessions left here that nobody has started for `age`.
pub fn sweep(home: &Path, age: Duration) -> io::Result<()> {
    timing::sweep(home, age);
    let old = |info: &fs::Metadata| -> io::Result<bool> {
        Ok(info.modified()?.elapsed().unwrap_or_default() >= age)
    };
    let clean = |entry: fs::DirEntry| {
        if let Some(session) = entry.file_name().to_str()
            && path(home, session).is_ok()
            && let Some(info) = private_file::owned_single_file(&entry.path())?
            && old(&info)?
            && let Some((file, _)) = locked(home, session)?
        {
            // A reopen can write a fresh claim between the scan and the lock.
            if old(&file.metadata()?)? {
                fs::remove_file(entry.path())?;
            }
            release(&file)?;
        }
        Ok(())
    };
    // An unreadable entry must not keep every later session's record.
    let mut result = Ok(());
    for entry in fs::read_dir(starts(home))? {
        if let Err(error) = entry.and_then(clean) {
            result = Err(error);
        }
    }
    result
}

fn starts(home: &Path) -> PathBuf {
    home.join(STARTS)
}

fn path(home: &Path, session: &str) -> io::Result<PathBuf> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    if !home.is_absolute()
        || session.is_empty()
        || session.len() > 200
        || !session.bytes().all(plain)
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(starts(home).join(session))
}

/// Like [`try_claim`], returning the locked file so a wrapper can keep it across
/// an update. Keep the file open for the whole session.
pub fn hold(home: &Path, session: &str, opening: &str, pid: u32) -> io::Result<Option<File>> {
    Ok(take(home, session, opening, pid, false)?.map(|claim| claim._lock))
}

fn take(
    home: &Path,
    session: &str,
    opening: &str,
    pid: u32,
    first_opencode: bool,
) -> io::Result<Option<OpenCodeClaim>> {
    let result = claim_locked(home, session, opening, pid, first_opencode);
    let stage = match &result {
        Ok(Some(_)) => timing::Stage::Claimed,
        Ok(None) => timing::Stage::ClaimDenied,
        Err(_) => timing::Stage::ClaimError,
    };
    timing::Trace::for_opening(home, opening).record(stage);
    result
}

fn claim_locked(
    home: &Path,
    session: &str,
    opening: &str,
    pid: u32,
    first_opencode: bool,
) -> io::Result<Option<OpenCodeClaim>> {
    let Some((mut file, mark)) = locked(home, session)? else {
        return Ok(None);
    };
    let reviewed = first_opencode && mark.starts_with(OPENROUTER);
    if !reviewed && !mark.is_empty() && mark.strip_prefix(NEXT) != Some(opening) {
        release(&file)?;
        return Ok(None);
    }
    write_mark(&mut file, &pid.to_string())?;
    // A buffered write can report a full disk only when the data is flushed.
    file.sync_data()?;
    Ok(Some(OpenCodeClaim {
        _lock: file,
        review: reviewed.then_some(mark),
    }))
}

fn open(home: &Path, session: &str) -> io::Result<File> {
    let path = path(home, session)?;
    private_file::create_dir(&starts(home), true)?;
    let file = private_file::open(&path, Create::OpenOrCreate)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("The session record isn't a regular file."));
    }
    Ok(file)
}

/// The session's file and what it holds, or nothing while another process has it.
fn locked(home: &Path, session: &str) -> io::Result<Option<(File, String)>> {
    lock_opened(home, session, open(home, session)?)
}

fn lock_opened(home: &Path, session: &str, mut file: File) -> io::Result<Option<(File, String)>> {
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    // A sweep can unlink a file between open and try_lock. A claim on the
    // unlinked file would let another wrapper start under the same name.
    if let Some(id) = private_file::file_identity(&file.metadata()?)
        && private_file::file_identity(&fs::symlink_metadata(path(home, session)?)?) != Some(id)
    {
        return Err(ErrorKind::NotFound.into());
    }
    let mut mark = String::new();
    (&mut file).take(LONGEST).read_to_string(&mut mark)?;
    Ok(Some((file, mark)))
}

fn write_mark(file: &mut File, mark: &str) -> io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(mark.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    // [prompt.start] Losing Rex before it opens the pane must cancel the review.
    #[test]
    fn fence_cancels_a_paid_opening_before_the_pane_claims_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let mut file = open(home, "delayed").unwrap();
        write_mark(&mut file, &format!("openrouter-v1 {}", "a".repeat(64))).unwrap();
        drop(file);
        assert!(fence(home, "delayed"));
        assert!(fenced(home, "delayed"));
    }

    // [prompt.start]
    #[test]
    fn a_review_leaves_the_opening_free_also_when_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let review = format!("{OPENROUTER}{}", "a".repeat(64));
        let save = |file: File, prior: &str| {
            // A program that starts at this moment has a copy of the descriptor until its exec.
            let _inherited = file.try_clone().unwrap();
            let saved = save_review(file, prior, &review);
            assert!(!runs(home, "once"));
            saved.map_err(|error| error.kind())
        };
        let (file, prior) = locked(home, "once").unwrap().unwrap();
        assert_eq!(save(file, &prior), Ok(()));
        let (file, prior) = locked(home, "once").unwrap().unwrap();
        assert_eq!(save(file, &prior), Err(ErrorKind::AlreadyExists));
        // Nothing can be written through this one.
        let file = File::open(path(home, "once").unwrap()).unwrap();
        file.try_lock().unwrap();
        assert!(save(file, "").is_err());
        let claim = claim_opencode(home, "once", Some("once"), 22).unwrap();
        assert!(claim.unwrap().reviewed());
    }

    // [prompt.start] Only the first pane of the exact reviewed request can
    // skip the question. A task record from another endpoint is insufficient.
    #[test]
    fn paid_review_is_private_exact_and_consumed_once() {
        use vapor_proto::{TaskRecord, home::OpenRouterReview};
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let task: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"once","prompt":"Check the build","title":"","provider":"claude",
            "cwd":"/src","project":"src","rex_session":"","state":"launching",
            "headline":"","created_at_secs":42,"updated_at_secs":42,
            "facets":{"vapor.choice":{"family":"openrouter","release":"lab/model"}}
        }))
        .unwrap();
        let review = OpenRouterReview {
            fallback: false,
            model: "lab/model".to_owned().try_into().unwrap(),
            terms: [7; 32],
            permissions: vapor_proto::session_approval::PermissionMode::Review,
            continue_turns: false,
        };
        prepare(home, &task.id).unwrap();
        prepare_openrouter(home, &task, &review).unwrap();
        assert!(prepare_openrouter(home, &task, &review).is_err());
        let mark = read_mark(home, &task.id).unwrap();
        assert!(!mark.contains("lab/model") && !mark.contains("build"));
        assert!(hold(home, &task.id, &task.id, 22).unwrap().is_none());
        assert!(
            claim_opencode(home, &task.id, Some("other"), 22)
                .unwrap()
                .is_none()
        );
        assert!(claim_opencode(home, &task.id, None, 22).unwrap().is_none());
        let start = claim_opencode(home, &task.id, Some(&task.id), 22)
            .unwrap()
            .unwrap();
        assert!(start.reviewed());
        assert!(start.matches(&task, &review, 43));
        assert!(!start.matches(&task, &review, 41));
        assert!(!start.matches(&task, &review, 200));
        assert!(!start.matches(
            &task,
            &OpenRouterReview {
                terms: [8; 32],
                ..review.clone()
            },
            43
        ));
        for (field, value) in [
            ("prompt", "New request"),
            ("id", "other"),
            ("cwd", "/elsewhere"),
        ] {
            let mut changed = serde_json::to_value(&task).unwrap();
            changed[field] = value.into();
            assert!(!start.matches(&serde_json::from_value(changed).unwrap(), &review, 43));
        }
        let mut resumed = task.clone();
        resumed
            .facets
            .insert(vapor_proto::RESUME_FACET.into(), true.into());
        assert!(!start.matches(&resumed, &review, 43));
        assert!(!fence(home, &task.id));
        // A concurrent fork can keep a copy of the descriptor until exec.
        let inherited = start._lock.try_clone().unwrap();
        assert!(runs(home, &task.id));
        start.release().unwrap();
        assert!(!runs(home, &task.id));
        drop(inherited);
        assert!(
            claim_opencode(home, &task.id, Some(&task.id), 23)
                .unwrap()
                .is_none()
        );
        allow(home, &task.id, "again").unwrap();
        let again = claim_opencode(home, &task.id, Some("again"), 23)
            .unwrap()
            .unwrap();
        assert!(!again.reviewed());
        let fresh = claim_opencode(home, "ordinary", None, 23).unwrap().unwrap();
        assert!(!fresh.reviewed());
        let mut cancelled = task;
        cancelled.id = "cancelled".into();
        prepare_openrouter(home, &cancelled, &review).unwrap();
        assert!(fence(home, &cancelled.id));
        assert!(
            claim_opencode(home, &cancelled.id, Some(&cancelled.id), 23)
                .unwrap()
                .is_none()
        );
    }

    fn temporary(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vapor-{name}-{:032x}", rand::random::<u128>()))
    }

    #[test]
    fn a_codex_workspace_timeout_is_a_failed_exit_even_after_an_outage() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let session = SessionId::new(12, 100);
        let receipt = path(home, &exit_key(&session, 12)).unwrap();
        record_exit(home, &session, 12, 1).unwrap();
        for mark in [
            "exit 1 codex-workspace-timeout",
            "exit 0 codex-workspace-timeout\n",
        ] {
            fs::write(&receipt, mark).unwrap();
            assert_eq!(exit_code(home, &session, 12), None);
            assert!(!workspace_timed_out(home, &session, 12));
        }
        fs::remove_file(receipt).unwrap();
        record_workspace_timeout(home, &session, 12).unwrap();
        assert!(record_exit(home, &session, 12, 1).is_err());
        assert!(workspace_timed_out(home, &session, 12));
        assert_eq!(exit_code(home, &session, 12), Some(1));
        assert_eq!(exit_code(home, &session, 13), None);
        assert!(!workspace_timed_out(home, &session, 13));
    }

    #[test]
    fn an_exit_belongs_to_one_wrapper_and_an_incomplete_write_is_not_a_success() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let session = SessionId::new(12, 100);
        record_exit(home, &session, 12, 130).unwrap();
        assert_eq!(exit_code(home, &session, 12), Some(130));
        assert_eq!(exit_code(home, &session, 13), None);
        assert_eq!(exit_code(home, &SessionId::new(12, 200), 12), None);
        let receipt = path(home, &exit_key(&session, 12)).unwrap();
        fs::write(&receipt, "exit 0").unwrap();
        assert_eq!(exit_code(home, &session, 12), None);
        sweep(home, Duration::ZERO).unwrap();
        assert!(!receipt.exists());
    }

    #[test]
    fn a_failed_start_explains_what_to_fix_in_the_pane() {
        let full = start_error(&ErrorKind::StorageFull.into());
        assert!(full.starts_with("The disk is full"), "{full}");
        assert!(full.contains("Free some space"), "{full}");
        let denied = start_error(&ErrorKind::PermissionDenied.into());
        assert!(denied.contains("write access"), "{denied}");
        assert!(denied.contains("~/.local/state/vapor/starts"), "{denied}");
        let read_only = start_error(&ErrorKind::ReadOnlyFilesystem.into());
        assert!(read_only.contains("read-only"), "{read_only}");
        for reason in [full, denied, read_only] {
            assert!(!reason.to_lowercase().contains("mission"), "{reason}");
            assert!(!reason.contains("already running"), "{reason}");
        }
    }

    #[test]
    fn a_receipt_error_grants_neither_wrapper_a_start() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let session = "docs-w1";
        // A directory at the receipt path fails even for a privileged test user.
        let receipt = path(home, session).unwrap();
        fs::create_dir_all(&receipt).unwrap();
        assert!(!claim(home, session, 11));
        assert!(!claim(home, session, 12));
        assert!(try_claim(home, session, session, 13).is_err());
        fs::remove_dir(receipt).unwrap();
        assert!(try_claim(home, session, session, 14).unwrap());
        prepare(home, session).unwrap();
        assert!(holds(home, session, 14));
        assert!(!try_claim(home, session, session, 15).unwrap());
    }

    #[test]
    fn one_opening_runs_one_client() {
        let home = temporary("starts");
        let (session, other) = ("docs-w1", "docs-w2");
        let first = hold(&home, session, session, 11).unwrap();
        assert!(first.is_some());
        // A second pane, the daemon, and a new opening all find it taken.
        assert!(hold(&home, session, session, 12).unwrap().is_none());
        assert!(!claim(&home, session, 12));
        assert!(!fence(&home, session));
        assert!(!allow(&home, session, "again").unwrap());
        assert!(runs(&home, session));
        assert!(holds(&home, session, 11));
        assert!(!holds(&home, session, 12));
        assert!(claim(&home, other, 12), "sessions don't share a claim");
        first.unwrap().unlock().unwrap();
        assert!(!runs(&home, session));
        // Another program can have this process ID by now.
        assert!(!holds(&home, session, 11));
        // Its client ran. A second pane must not start the work again, and this opening
        // can't be called one that never started.
        assert!(!claim(&home, session, 12));
        assert!(!fence(&home, session));
        assert!(allow(&home, session, "again").unwrap());
        assert!(try_claim(&home, session, "again", 13).unwrap());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_late_pane_finds_its_opening_stopped() {
        let home = temporary("late");
        let session = "docs-w1";
        assert!(fence(&home, session));
        assert!(fence(&home, session), "asking again gives the same answer");
        assert!(fenced(&home, session));
        prepare(&home, session).unwrap();
        assert!(!claim(&home, session, 11));
        assert!(!claim(&home, session, 12), "it stays stopped");
        // The next opening works, also when the pane of the first one comes before it.
        assert!(allow(&home, session, "again").unwrap());
        assert!(!fenced(&home, session));
        assert!(!claim(&home, session, 11));
        assert!(!try_claim(&home, session, "agai", 11).unwrap());
        assert!(try_claim(&home, session, "again", 12).unwrap());
        assert!(!claim(&home, session, 11));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_reopened_session_can_be_stopped_before_it_starts() {
        let home = temporary("again");
        let session = "docs-w1";
        let first = hold(&home, session, session, 11).unwrap().unwrap();
        first.unlock().unwrap();
        assert!(!fence(&home, session));
        assert!(allow(&home, session, "again").unwrap());
        assert!(fence(&home, session));
        assert!(!try_claim(&home, session, "again", 12).unwrap());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn only_a_record_id_names_a_start() {
        let home = temporary("names");
        for bad in ["", "../docs", "a/b", "a b", "a_b", "é", &"a".repeat(201)] {
            assert!(!claim(&home, bad, 11), "{bad:?}");
            assert!(!fence(&home, bad), "{bad:?}");
        }
        assert!(!home.exists());
    }

    #[test]
    fn a_wrapper_cannot_claim_a_receipt_removed_between_open_and_lock() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let old = open(home, "one").unwrap();
        sweep(home, Duration::ZERO).unwrap();
        let _next = hold(home, "one", "one", 42).unwrap().unwrap();
        assert!(lock_opened(home, "one", old).is_err());
        assert!(holds(home, "one", 42));
    }

    #[test]
    fn sweep_skips_unrelated_entries_and_files_with_another_name() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        prepare(home, "ended").unwrap();
        prepare(home, "other").unwrap();
        let dir = starts(home);
        fs::hard_link(dir.join("other"), dir.join("alias")).unwrap();
        fs::create_dir(dir.join("directory")).unwrap();
        fs::write(dir.join(".tool"), "").unwrap();
        sweep(home, Duration::ZERO).unwrap();
        assert!(!dir.join("ended").exists());
        for name in ["other", "alias", "directory", ".tool"] {
            assert!(dir.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn old_starts_are_removed_unless_their_wrapper_runs() {
        let home = temporary("sweep");
        let running = hold(&home, "running", "running", 11).unwrap();
        let ended = hold(&home, "ended", "ended", 12).unwrap().unwrap();
        ended.unlock().unwrap();
        sweep(&home, Duration::from_secs(3600)).unwrap();
        assert!(starts(&home).join("ended").exists());
        sweep(&home, Duration::ZERO).unwrap();
        assert!(!starts(&home).join("ended").exists());
        assert!(starts(&home).join("running").exists());
        drop(running);
        fs::remove_dir_all(home).unwrap();
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Project-owned examples and local replay records. Opening a catalog, querying
//! Field and evaluating a mission never execute a project's test command.

use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use vapor_os::{command_output::capture, time::now_secs};
use vapor_proto::{
    field::{Query, valid_topic},
    verification::{
        Action, Attempt, Catalog, Check, CheckOutcome, Finding, ReplayImpact, Report, Requirement,
        Runner, State,
    },
};
use vapor_store::{VaporStore, verification::Fence};

const FILE: &str = ".vapor/checks.json";
const INVALID: &str = "Check .vapor/checks.json. Use version 1, unique lowercase topics, project paths, a test command, and the exact case names.";
const UNAVAILABLE: &str = "Open a Git worktree with a .vapor/checks.json file.";
const CHANGED: &str =
    "The required tests changed. Review the definition and set --require-checks again.";

fn root(folder: &str) -> Result<PathBuf, String> {
    vapor_os::paths::dot_git(Path::new(folder))
        .ok()
        .flatten()
        .and_then(|d| d.parent().map(Path::to_owned))
        .ok_or_else(|| UNAVAILABLE.into())
}

/// A session may read its board from elsewhere. Refuse to supersede a result
/// in its starting worktree when the command would run in another one.
pub fn same_worktree(start: &str, requested: &str) -> bool {
    matches!((root(start), root(requested)), (Ok(a), Ok(b)) if a == b)
}

fn read(root: &Path, path: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut file = root.to_owned();
    for part in path.split('/') {
        file.push(part);
        let meta = file.symlink_metadata().map_err(|_| UNAVAILABLE)?;
        if meta.is_symlink() {
            return Err(INVALID.into());
        }
    }
    if !file.is_file() {
        return Err(INVALID.into());
    }
    let mut bytes = Vec::new();
    fs::File::open(file)
        .map_err(|_| UNAVAILABLE)?
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.len() as u64 > max {
        return Err("Field check input exceeds its size limit.".into());
    }
    Ok(bytes)
}

fn valid_text(s: &str) -> bool {
    !s.is_empty()
        && s.trim() == s
        && s.len() <= 1024
        && !s.chars().any(char::is_control)
        && vapor_core::secrets::redact_secrets(s) == s
        && vapor_store::scrub_text_secrets(s).1 == 0
}

fn distinct(list: &[String]) -> bool {
    let mut seen = HashSet::new();
    (1..=64).contains(&list.len()) && list.iter().all(|s| valid_text(s) && seen.insert(s))
}

fn valid_path(file: &str) -> bool {
    Query {
        file: Some(file.to_string()),
        ..Query::default()
    }
    .check()
    .is_ok()
}

fn valid(check: &Check) -> bool {
    let argv = &check.command;
    valid_topic(&check.id)
        && [
            &check.id,
            &check.claim,
            &check.counterexample,
            &check.control,
        ]
        .into_iter()
        .all(|s| valid_text(s))
        && check.counterexample != check.control
        && distinct(&check.files)
        && distinct(&check.tests)
        && distinct(&check.cases)
        && check.files.iter().all(|s| valid_path(s))
        && check.tests.len() <= 16
        && check.tests.iter().all(|s| check.files.contains(s))
        && (3..=48).contains(&argv.len())
        && argv.iter().all(|s| {
            valid_text(s)
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"./:@_-=+".contains(&b))
        })
        && match check.runner {
            Runner::Rust => {
                argv[0] == "cargo"
                    && argv[1] == "test"
                    && argv.iter().any(|s| s == "--locked")
                    && argv.windows(2).any(|a| a == ["--format", "pretty"])
            }
            Runner::Node => {
                argv[0] == "node"
                    && argv.iter().any(|s| s == "--test")
                    && argv.iter().any(|s| s == "--test-reporter=tap")
                    && check.tests.iter().any(|s| argv.contains(s))
            }
        }
}

fn catalog(root: &Path) -> Result<Vec<Check>, String> {
    let data = read(root, FILE, 64 * 1024)?;
    let catalog: Catalog = serde_json::from_slice(&data).map_err(|_| INVALID)?;
    let mut seen = HashSet::new();
    if catalog.version != 1
        || !(1..=32).contains(&catalog.checks.len())
        || !catalog
            .checks
            .iter()
            .all(|c| seen.insert(&c.id) && valid(c))
    {
        return Err(INVALID.into());
    }
    Ok(catalog.checks)
}

fn digest(root: &Path, check: &Check) -> Result<String, String> {
    let mut hash = Sha256::new();
    // An older reader could accept an escaped spelling as a literal case.
    // Refresh only pins whose meaning depends on TAP name escaping.
    if check.runner == Runner::Node && check.cases.iter().any(|name| name.contains(['#', '\\'])) {
        hash.update(b"vapor-field-check-node-tap-v2\0");
    } else {
        hash.update(b"vapor-field-check-v1\0");
    }
    hash.update(serde_json::to_vec(check).map_err(|_| INVALID)?);
    for path in &check.tests {
        hash.update(Sha256::digest(read(root, path, 1024 * 1024)?));
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    cmd.current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    let start = Instant::now();
    let output = capture(&mut cmd, 1024 * 1024, || {
        start.elapsed() > Duration::from_secs(10)
    })
    .map_err(|_| UNAVAILABLE)?;
    if !output.status.success() {
        return Err("Field could not verify the Git revision and tracked test inputs.".into());
    }
    String::from_utf8(output.stdout).map_err(|_| UNAVAILABLE.into())
}

fn worktree(dir: &Path) -> String {
    format!("{:x}", Sha256::digest(dir.as_os_str().as_encoded_bytes()))
}

fn clean_worktree(dir: &Path) -> Result<bool, String> {
    Ok(git(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty())
}

struct Snapshot {
    dir: PathBuf,
    project: String,
    revision: String,
    clean: bool,
    checks: Vec<Check>,
}

impl Snapshot {
    fn load(folder: &str) -> Result<Self, String> {
        let dir = root(folder)?;
        let project = crate::project(folder).ok_or(UNAVAILABLE)?;
        let revision = git(&dir, &["rev-parse", "--verify", "HEAD"])?
            .trim()
            .to_owned();
        if !matches!(revision.len(), 40 | 64) || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(UNAVAILABLE.into());
        }
        let checks = catalog(&dir)?;
        let clean = clean_worktree(&dir)?;
        if clean {
            let mut args = vec!["ls-files", "--error-unmatch", "--", FILE];
            for check in &checks {
                args.extend(check.tests.iter().map(String::as_str));
            }
            git(&dir, &args)?;
        }
        Ok(Self {
            dir,
            project,
            revision,
            clean,
            checks,
        })
    }

    // A new commit can keep the checkout clean. Read HEAD last so a commit
    // during status or while hashing the pinned files invalidates this sample.
    fn confirm(&self) -> Result<(), String> {
        if (self.clean && !clean_worktree(&self.dir)?)
            || git(&self.dir, &["rev-parse", "--verify", "HEAD"])?.trim() != self.revision
        {
            return Err("The worktree changed while Field read the check. Run it again.".into());
        }
        Ok(())
    }

    fn lookup(&self, id: &str) -> Result<&Check, String> {
        self.checks.iter().find(|c| c.id == id).ok_or_else(|| {
            "Unknown check. Run vapor field checks to list this project's checks.".into()
        })
    }
    fn finding(&self, db: &VaporStore, check: &Check, all: bool) -> Result<Finding, String> {
        let digest = digest(&self.dir, check)?;
        let (decision, attempts) = db.check_history(&self.project, &check.id, all)?;
        let state = match attempts.first() {
            None => State::Missing,
            Some(a)
                if a.revision != self.revision || a.digest != digest || a.decision != decision =>
            {
                State::Stale
            }
            Some(a) if a.finished.is_none() || a.outcome == CheckOutcome::Incomplete => {
                State::Incomplete
            }
            Some(a) if !self.clean || !a.clean => State::Stale,
            Some(a) if a.outcome == CheckOutcome::Failed => State::Failed,
            Some(a) if a.author.is_some() => State::Advisory,
            Some(_) => State::Passed,
        };
        Ok(Finding {
            check: check.clone(),
            digest,
            decision,
            state,
            attempts,
            replay_impact: None,
        })
    }
}

pub fn pin_checks(folder: &str, ids: &[String]) -> Result<Vec<Requirement>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    if ids.len() > 16 || !distinct(ids) {
        return Err("Use 1 to 16 distinct check IDs.".into());
    }
    let snapshot = Snapshot::load(folder)?;
    if !snapshot.clean {
        return Err("Commit the check definitions and tests before requiring them.".into());
    }
    let pins = ids
        .iter()
        .map(|id| {
            let check = snapshot.lookup(id)?;
            Ok(Requirement {
                id: id.clone(),
                digest: digest(&snapshot.dir, check)?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    snapshot.confirm()?;
    Ok(pins)
}

pub fn require_checks(db: &VaporStore, folder: &str, pins: &[Requirement]) -> Result<(), String> {
    check_fence(db, folder, pins).map(drop)
}

pub fn check_fence(db: &VaporStore, folder: &str, pins: &[Requirement]) -> Result<Fence, String> {
    if pins.is_empty() {
        return Ok(Fence::default());
    }
    if pins.len() > 16 {
        return Err(INVALID.into());
    }
    let snapshot = Snapshot::load(folder)?;
    if !snapshot.clean {
        return Err("Commit or set aside project changes before the required replay.".into());
    }
    let mut numbers = Vec::new();
    for pin in pins {
        let finding = snapshot.finding(db, snapshot.lookup(&pin.id)?, false)?;
        if finding.digest != pin.digest {
            return Err(CHANGED.into());
        }
        if finding.state != State::Passed {
            return Err(format!(
                "{} is {}. Review vapor field checks {} and replay it from a terminal outside a session.",
                pin.id,
                label(finding.state),
                pin.id
            ));
        }
        numbers.push(finding.attempts[0].number)
    }
    let fence = db.check_fence(folder, snapshot.project.clone(), pins, numbers)?;
    snapshot.confirm()?;
    Ok(fence)
}

pub fn answer(
    db: &VaporStore,
    folder: &str,
    author: Option<&str>,
    action: Action,
) -> Result<Report, String> {
    let snapshot = Snapshot::load(folder)?;
    let mut selected = Vec::new();
    let all;
    match action {
        Action::Inspect { id, file, history } => {
            if let Some(id) = &id {
                snapshot.lookup(id)?;
            }
            if file.as_ref().is_some_and(|path| !valid_path(path)) {
                return Err(INVALID.into());
            }
            all = history;
            selected.extend(snapshot.checks.iter().filter(|c| {
                id.as_ref().is_none_or(|id| *id == c.id)
                    && file.as_ref().is_none_or(|f| c.files.contains(f))
            }));
        }
        action => {
            let id = match &action {
                Action::Begin { id, .. } | Action::Finish { id, .. } => id,
                _ => unreachable!(),
            };
            let check = snapshot.lookup(id)?;
            let mut a = Attempt {
                worktree: worktree(&snapshot.dir),
                number: 0,
                author: author.map(str::to_owned),
                revision: snapshot.revision.clone(),
                clean: snapshot.clean,
                digest: digest(&snapshot.dir, check)?,
                decision: None,
                started: now_secs(),
                finished: None,
                outcome: CheckOutcome::Incomplete,
                failed_case: None,
            };
            let expected = match action {
                Action::Begin { command, .. } => {
                    if command != check.command {
                        return Err(
                            "Review the check, then supply its exact command after --.".into()
                        );
                    }
                    snapshot.confirm()?;
                    db.begin_check(&snapshot.project, &check.id, &a)?
                }
                Action::Finish {
                    number,
                    outcome,
                    failed_case,
                    ..
                } => {
                    if !vapor_proto::field::valid_id(number)
                        || failed_case.as_ref().is_some_and(|s| {
                            outcome != CheckOutcome::Failed || !check.cases.contains(s)
                        })
                    {
                        return Err(INVALID.into());
                    }
                    a.number = number;
                    a.finished = Some(a.started);
                    a.outcome = outcome;
                    a.failed_case = failed_case;
                    snapshot.confirm()?;
                    db.finish_check(&snapshot.project, &check.id, &a)?;
                    number
                }
                _ => unreachable!(),
            };
            let finding = snapshot.finding(db, check, false)?;
            if finding
                .attempts
                .first()
                .is_none_or(|a| a.number != expected)
            {
                return Err("A newer replay took precedence. Read the check history.".into());
            }
            return Ok(Report {
                worktree: worktree(&snapshot.dir),
                revision: snapshot.revision,
                clean: snapshot.clean,
                checks: vec![finding],
            });
        }
    }
    let mut checks = selected
        .into_iter()
        .map(|check| snapshot.finding(db, check, all))
        .collect::<Result<Vec<_>, _>>()?;
    preview(db, &snapshot, &mut checks, author);
    snapshot.confirm()?;
    Ok(Report {
        worktree: worktree(&snapshot.dir),
        revision: snapshot.revision,
        clean: snapshot.clean,
        checks,
    })
}

// Field shares the latest start by project and check ID, even when the
// definition changed. A preview never decides whether a check counts.
fn preview(db: &VaporStore, snapshot: &Snapshot, checks: &mut [Finding], author: Option<&str>) {
    if checks.is_empty() {
        return;
    }
    let tree = worktree(&snapshot.dir);
    let mut folders = HashMap::new();
    let mut counts = HashMap::<String, (usize, usize)>::new();
    // A missing dependency list must not prevent inspection of the replay history.
    for (folder, id) in db.check_dependents(&snapshot.project).unwrap_or_default() {
        if !checks.iter().any(|f| f.check.id == id) {
            continue;
        }
        let (missions, requests) = counts.entry(id).or_default();
        match folder {
            Some(folder) => {
                if *folders.entry(folder).or_insert_with_key(|path| {
                    crate::project(path).as_ref() == Some(&snapshot.project)
                }) {
                    *missions += 1;
                }
            }
            None => *requests += 1,
        }
    }
    for finding in checks {
        let latest = finding.attempts.first();
        let other_revision = latest.is_some_and(|a| a.revision != snapshot.revision);
        let other_worktree = latest.is_some_and(|a| a.worktree != tree);
        let (missions, requests) = counts.remove(&finding.check.id).unwrap_or_default();
        let demotes_pass = author.is_some() && finding.state == State::Passed;
        finding.replay_impact =
            (other_revision || other_worktree || missions + requests > 0 || demotes_pass)
                .then_some(ReplayImpact {
                    other_revision,
                    other_worktree,
                    missions,
                    requests,
                    in_session: author.is_some(),
                });
    }
}

fn label(state: State) -> &'static str {
    match state {
        State::Passed => "passed",
        State::Failed => "failed",
        State::Incomplete => "incomplete",
        State::Advisory => "advisory",
        State::Missing => "missing",
        State::Stale => "stale",
    }
}

pub struct Options {
    action: Action,
    diagnostic: bool,
    pub json: bool,
    pub review: bool,
}

/// The CLI can only request a shared start after reading the preview.
pub enum Plan {
    Show(String, bool),
    Record(Action),
}

impl Options {
    pub fn is_replay(&self) -> bool {
        matches!(self.action, Action::Begin { .. })
    }

    pub fn inspect(&self) -> Action {
        match &self.action {
            Action::Begin { id, .. } => Action::Inspect {
                id: Some(id.clone()),
                file: None,
                history: false,
            },
            _ => self.action.clone(),
        }
    }

    /// A diagnostic issues only the inspection RPC. Its result has neither
    /// an attempt number nor a finish message the daemon could accept.
    pub fn plan(&self, folder: &str, report: &Report, cli: &str) -> Result<Plan, String> {
        let Action::Begin { id, command } = &self.action else {
            return Ok(Plan::Show(display(report, self, cli)?, true));
        };
        let [finding] = report.checks.as_slice() else {
            return Err(INVALID.into());
        };
        if finding.check.id != *id || command != &finding.check.command {
            return Err("Review the check, then supply its exact command after --.".into());
        }
        if self.diagnostic {
            if report.worktree.is_empty() {
                return Err("Update the Vapor service to run a diagnostic.".into());
            }
            let (outcome, failed_case) = run(folder, report, finding, command, &report.worktree)?;
            let text = if self.json {
                serde_json::json!({
                    "id":id, "revision":report.revision,"clean":report.clean,
                    "digest":finding.digest, "outcome":outcome,"failed_case":failed_case,
                    "recorded":false,
                })
                .to_string()
            } else {
                let case = failed_case.map_or_else(String::new, |s| format!(" · {s}"));
                format!(
                    "Diagnostic for {id} {}{case}. No result saved.",
                    outcome_name(outcome)
                )
            };
            return Ok(Plan::Show(text, outcome == CheckOutcome::Passed));
        }
        let warning = impact_text(finding, cli);
        if !warning.is_empty() {
            eprintln!("{}", warning.trim_end());
        }
        Ok(Plan::Record(self.action.clone()))
    }
}

pub fn options(args: &[String]) -> Result<Option<Options>, String> {
    let Some((verb, args)) = args.split_first() else {
        return Ok(None);
    };
    if !matches!(verb.as_str(), "checks" | "replay") {
        return Ok(None);
    }
    let mut review = false;
    let mut rest = args.iter();
    let (mut id, mut file, mut history, mut json) = (None, None, false, false);
    let mut diagnostic = false;
    let usage = "Use vapor field checks [ID] [--file PATH] [--history | --review] or vapor field replay ID [--diagnostic] -- COMMAND. Add --json before --.";
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--json" if !json && !review => json = true,
            "--diagnostic" if verb == "replay" && !diagnostic => diagnostic = true,
            "--review" if verb == "checks" && !history && !json => {
                review = true;
                history = true;
            }
            "--file" if verb == "checks" && file.is_none() => {
                file = Some(rest.next().ok_or(usage)?.clone())
            }
            "--history" if verb == "checks" && !history => history = true,
            "--" if verb == "replay" && rest.len() > 0 => {
                return Ok(Some(Options {
                    review,
                    json,
                    diagnostic,
                    action: Action::Begin {
                        id: id.ok_or(usage)?,
                        command: rest.cloned().collect(),
                    },
                }));
            }
            s if id.is_none() && valid_topic(s) => id = Some(arg.clone()),
            _ => return Err(usage.into()),
        }
    }
    if verb == "replay" {
        return Err(usage.into());
    }
    Ok(Some(Options {
        action: Action::Inspect { id, file, history },
        diagnostic,
        review,
        json,
    }))
}

/// Only the CLI runs a command. The executable and every argument come from
/// the invocation after --. Never substitute text from Field or a catalog.
pub fn replay(folder: &str, action: &Action, report: &Report) -> Result<Action, String> {
    let Action::Begin { id, command } = action else {
        return Err(INVALID.into());
    };
    let [finding] = report.checks.as_slice() else {
        return Err(INVALID.into());
    };
    let attempt = finding.attempts.first().ok_or(INVALID)?;
    if &finding.check.id != id {
        return Err(INVALID.into());
    }
    let (outcome, failed_case) = run(folder, report, finding, command, &attempt.worktree)?;
    Ok(Action::Finish {
        id: id.clone(),
        number: attempt.number,
        outcome,
        failed_case,
    })
}

fn run(
    folder: &str,
    report: &Report,
    finding: &Finding,
    command: &[String],
    tree: &str,
) -> Result<(CheckOutcome, Option<String>), String> {
    let dir = root(folder)?;
    let check = catalog(&dir)?
        .into_iter()
        .find(|c| c.id == finding.check.id)
        .ok_or(INVALID)?;
    if worktree(&dir) != tree
        || check != finding.check
        || command != check.command
        || digest(&dir, &check)? != finding.digest
        || git(&dir, &["rev-parse", "--verify", "HEAD"])?.trim() != report.revision
    {
        return Err("Run the replay in the same worktree as the Field request.".into());
    }
    let mut cmd = Command::new(&command[0]);
    cmd.current_dir(dir)
        .args(&command[1..])
        .env_remove("NODE_TEST_CONTEXT")
        .env("NO_COLOR", "1");
    let start = Instant::now();
    let (outcome, failed_case) = match capture(&mut cmd, 4 * 1024 * 1024, || {
        start.elapsed() >= Duration::from_secs(900)
    }) {
        Ok(out) if out.status.code().is_some() => vapor_core::verification::classify(
            check.runner,
            &check.cases,
            out.status.success(),
            &out.stdout,
        ),
        _ => (CheckOutcome::Incomplete, None),
    };
    Ok((outcome, failed_case))
}

fn outcome_name(outcome: CheckOutcome) -> &'static str {
    match outcome {
        CheckOutcome::Passed => "passed",
        CheckOutcome::Failed => "failed",
        CheckOutcome::Incomplete => "incomplete",
    }
}

/// An indented Markdown block keeps paths and project-authored examples literal.
/// Compare only observations of one definition, decision and kind of writer.
fn review(report: &Report) -> String {
    use std::fmt::Write;
    let mut out = format!("    Field review at {}\n", report.revision);
    if report.checks.is_empty() {
        out.push_str("    No checks match this file.\n")
    }
    for f in &report.checks {
        let _ = writeln!(
            out,
            "\n    {}  {}\n    {}",
            f.check.id,
            label(f.state),
            f.check.claim
        );
        let _ = writeln!(
            out,
            "    Example  {}\n    Control  {}",
            f.check.counterexample, f.check.control
        );
        let _ = writeln!(
            out,
            "    Scope  {} named cases in {}",
            f.check.cases.len(),
            f.check.tests.join(", ")
        );
        let _ = writeln!(out, "    Definition  {}", f.digest);
        if let Some(number) = f.decision {
            let _ = writeln!(out, "    Decision  #{number}");
        }
        if let Some(prior) = f.attempts.iter().find(|a| {
            a.clean
                && (a.revision != report.revision
                    || a.digest != f.digest
                    || a.decision != f.decision)
        }) {
            if prior.digest != f.digest {
                let _ = writeln!(
                    out,
                    "    Definition or pinned tests differ from {}",
                    prior.revision
                );
            }
            if prior.decision != f.decision {
                let _ = writeln!(
                    out,
                    "    Decision differs from {} (attempt #{})",
                    prior.revision, prior.number
                );
            }
        }
        if let Some(latest) = f
            .attempts
            .first()
            .filter(|_| matches!(f.state, State::Passed | State::Advisory | State::Failed))
        {
            let source = if latest.author.is_none() {
                "terminal"
            } else {
                "advisory"
            };
            let _ = writeln!(
                out,
                "    Current  {} ({source})",
                outcome_name(latest.outcome)
            );
            if let Some(name) = &latest.failed_case {
                let _ = writeln!(out, "    First failure  {name}");
            }
            let previous = f.attempts.iter().skip(1).find(|a| {
                a.revision != report.revision
                    && a.clean
                    && a.decision == f.decision
                    && a.digest == f.digest
                    && a.author.is_none() == latest.author.is_none()
            });
            if let Some(old) = previous {
                let _ = writeln!(
                    out,
                    "    Earlier  {}  {} ({source})",
                    old.revision,
                    outcome_name(old.outcome)
                );
                if let Some(name) = &old.failed_case {
                    let _ = writeln!(out, "    Earlier failure  {name}");
                }
            } else {
                out.push_str("    No comparable earlier revision in the last 20 attempts.\n");
            }
        } else {
            out.push_str("    A new replay is needed for this revision.\n");
        }
    }
    out.trim_end().to_owned()
}

// Only counts and a checked commit prefix go to stderr before the start.
fn impact_text(f: &Finding, cli: &str) -> String {
    use std::fmt::Write;
    let Some(impact) = &f.replay_impact else {
        return String::new();
    };
    let mut out = String::new();
    if let Some(latest) = f.attempts.first() {
        let elsewhere = if impact.other_worktree {
            " in another worktree"
        } else {
            ""
        };
        let _ = write!(out, "Starting a replay supersedes #{}", latest.number);
        if latest.revision.bytes().all(|b| b.is_ascii_hexdigit()) && latest.revision.len() >= 12 {
            let _ = write!(out, " at {}", &latest.revision[..12]);
        }
        let _ = writeln!(out, "{elsewhere}.");
    }
    let mut needs = Vec::new();
    for (n, noun) in [(impact.missions, "mission"), (impact.requests, "request")] {
        if n > 0 {
            needs.push(format!("{n} {noun}{}", if n == 1 { "" } else { "s" }));
        }
    }
    if !needs.is_empty() {
        let _ = write!(out, "Required by {}.", needs.join(" and "));
        if impact.in_session || cli.starts_with("vapor-field") {
            out.push_str(" Only a replay with vapor field outside a session can satisfy it.");
        }
        out.push('\n');
    } else if impact.in_session && f.state == State::Passed {
        out.push_str(
            "Even a passing replay here replaces the current pass with an advisory result.\n",
        );
    }
    out.push_str("Use --diagnostic before -- to test without replacing the shared result.\n");
    out
}

pub fn display(report: &Report, opts: &Options, cli: &str) -> Result<String, String> {
    use std::fmt::Write;
    use vapor_os::time::rfc3339;
    if opts.review {
        return Ok(review(report));
    }
    if opts.json {
        return serde_json::to_string(report).map_err(|e| e.to_string());
    }
    let short = |s: &str| s.chars().take(12).collect::<String>();
    let mut out = format!(
        "Revision {}{}\n",
        short(&report.revision),
        if report.clean {
            ""
        } else {
            " (uncommitted changes)"
        }
    );
    if report.checks.is_empty() {
        out.push_str("No checks match this file.\n")
    }
    for f in &report.checks {
        let c = &f.check;
        let _ = writeln!(
            out,
            "\n{}  {}  definition {}",
            c.id,
            label(f.state),
            short(&f.digest)
        );
        if let Some(id) = f.decision
            && valid_topic(&c.id)
        {
            let read = cli.split(" --as ").next().unwrap_or(cli);
            let _ = writeln!(out, "Decision #{id}  {read} find --topic {}", c.id);
        }
        let _ = writeln!(
            out,
            "{}\nCounterexample  {}\nControl  {}\nFiles  {}\nPinned tests  {}",
            c.claim,
            c.counterexample,
            c.control,
            c.files.join(", "),
            c.tests.join(", ")
        );
        for name in &c.cases {
            let _ = writeln!(out, "  • {name}");
        }
        out.push_str(&impact_text(f, cli));
        if valid(c) {
            let _ = writeln!(out, "{cli} replay {} -- {}", c.id, c.command.join(" "));
        }
        for a in &f.attempts {
            let outcome = outcome_name(a.outcome);
            let _ = write!(
                out,
                "  #{}  {}  {}{}  {}  {}  definition {}",
                a.number,
                rfc3339(a.started),
                short(&a.revision),
                if a.clean {
                    ""
                } else {
                    " (uncommitted changes)"
                },
                outcome,
                a.author.as_deref().unwrap_or("terminal"),
                short(&a.digest)
            );
            if let Some(id) = a.decision {
                let _ = write!(out, "  decision #{id}");
            }
            if let Some(name) = &a.failed_case {
                let _ = write!(out, "  {name}");
            }
            if a.finished.is_none() {
                out.push_str("  no finish recorded");
            }
            out.push('\n');
        }
        if f.state == State::Advisory {
            out.push_str(
                "For a required check, replay with vapor field in a terminal outside a session.\n",
            )
        }
    }
    Ok(out.trim_end().into())
}

pub fn exit_ok(action: &Action, report: &Report) -> bool {
    matches!(action, Action::Inspect { .. })
        || matches!(report.checks.as_slice(),[finding] if matches!(finding.state,State::Passed|State::Advisory))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [field.project]
    #[test]
    fn only_the_latest_clean_replay_for_these_inputs_can_pass() {
        use vapor_proto::field::{Draft, Kind};
        use vapor_store::field::Author;

        let db = VaporStore::open_in_memory("fixture").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fixture");
        fs::write(&file, "source").unwrap();
        let mut check =
            serde_json::from_str::<Catalog>(include_str!("../../../.vapor/checks.json"))
                .unwrap()
                .checks
                .remove(0);
        check.tests = vec!["fixture".into()];
        let mut snapshot = Snapshot {
            dir: dir.path().to_owned(),
            project: "test".into(),
            revision: "a".repeat(40),
            clean: true,
            checks: vec![],
        };
        let state = |s: &Snapshot| s.finding(&db, &check, false).unwrap().state;
        let mut attempt = Attempt {
            number: 0,
            worktree: worktree(dir.path()),
            revision: snapshot.revision.clone(),
            clean: true,
            digest: digest(dir.path(), &check).unwrap(),
            decision: None,
            author: None,
            started: 10,
            finished: Some(11),
            outcome: CheckOutcome::Passed,
            failed_case: None,
        };
        let replay = |a: &mut Attempt| {
            a.number = db.begin_check("test", &check.id, a).unwrap();
            db.finish_check("test", &check.id, a).unwrap();
        };

        assert_eq!(state(&snapshot), State::Missing);
        replay(&mut attempt);
        assert_eq!(state(&snapshot), State::Passed);
        snapshot.clean = false;
        assert_eq!(state(&snapshot), State::Stale);
        snapshot.clean = true;
        snapshot.revision = "b".repeat(40);
        assert_eq!(state(&snapshot), State::Stale);
        snapshot.revision.clone_from(&attempt.revision);
        fs::write(&file, "changed").unwrap();
        assert_eq!(state(&snapshot), State::Stale);
        fs::write(&file, "source").unwrap();
        assert_eq!(state(&snapshot), State::Passed);

        // An interrupted replay retires the previous pass as soon as it starts.
        attempt.number = db.begin_check("test", &check.id, &attempt).unwrap();
        assert_eq!(state(&snapshot), State::Incomplete);
        attempt.outcome = CheckOutcome::Incomplete;
        db.finish_check("test", &check.id, &attempt).unwrap();
        assert_eq!(state(&snapshot), State::Incomplete);
        attempt.outcome = CheckOutcome::Failed;
        replay(&mut attempt);
        assert_eq!(state(&snapshot), State::Failed);
        attempt.outcome = CheckOutcome::Passed;
        attempt.clean = false;
        replay(&mut attempt);
        assert_eq!(state(&snapshot), State::Stale);
        attempt.clean = true;
        attempt.author = Some("worker".into());
        replay(&mut attempt);
        assert_eq!(state(&snapshot), State::Advisory);
        attempt.author = None;
        replay(&mut attempt);
        assert_eq!(state(&snapshot), State::Passed);
        db.field_write(
            "test",
            Author::Person,
            &Draft {
                topic: check.id.clone(),
                text: "Wait for a new run".into(),
                kind: Kind::Decision,
                file: None,
                replaces: None,
                source: None,
            },
            || 12,
        )
        .unwrap();
        assert_eq!(state(&snapshot), State::Stale);
    }

    // [field.project]
    #[test]
    fn only_node_names_with_tap_escapes_need_a_new_pin() {
        let mut check: Check =
            serde_json::from_str::<Catalog>(include_str!("../../../.vapor/checks.json"))
                .unwrap()
                .checks
                .remove(0);
        let temp = tempfile::tempdir().unwrap();
        check.tests = vec!["fixture".into()];
        fs::write(temp.path().join("fixture"), "source").unwrap();
        for (runner, case, unchanged) in [
            (Runner::Node, "abc", true),
            (Runner::Rust, r"issue \#42", true),
            (Runner::Node, "issue #42", false),
            (Runner::Node, r"a\b", false),
        ] {
            check.runner = runner;
            check.cases = vec![case.into()];
            let mut old = Sha256::new();
            old.update(b"vapor-field-check-v1\0");
            old.update(serde_json::to_vec(&check).unwrap());
            old.update(Sha256::digest(b"source"));
            assert_eq!(
                digest(temp.path(), &check).unwrap() == format!("{:x}", old.finalize()),
                unchanged
            );
        }
    }

    // [field.project]
    #[test]
    fn a_subdirectory_can_start_a_replay_but_a_linked_worktree_cannot_replace_it() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::create_dir(dir.join(".git")).unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        fs::create_dir(dir.join("peer")).unwrap();
        fs::write(dir.join("peer/.git"), "gitdir: ../.git/worktrees/peer").unwrap();
        let start = dir.to_str().unwrap();
        assert!(same_worktree(start, dir.join("sub").to_str().unwrap()));
        assert!(!same_worktree(start, dir.join("peer").to_str().unwrap()));
        assert!(!same_worktree(start, dir.join("gone").to_str().unwrap()));
    }

    // [field.project]
    #[test]
    fn shipped_catalog_pins_the_scenarios_and_rejects_ambiguous_inputs() {
        let data = include_str!("../../../.vapor/checks.json");
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::create_dir(dir.join(".vapor")).unwrap();
        fs::write(dir.join(FILE), data).unwrap();
        let mut check = catalog(dir).unwrap().remove(0);
        assert_eq!(check.id, "mission.worker.wait");
        assert_eq!(check.cases.len(), 2);
        let source = include_str!("../../vapor-core/src/missions/stop_tests.rs");
        for name in &check.cases {
            assert!(source.contains(&format!("fn {}()", name.split("::").last().unwrap())));
        }
        let path = dir.join(&check.tests[0]);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, source).unwrap();
        let before = digest(dir, &check).unwrap();
        fs::write(&path, "fn unrelated() {}").unwrap();
        assert_ne!(before, digest(dir, &check).unwrap());
        check.files.push("../other".into());
        assert!(!valid(&check));
        check.files.pop();
        check.command.push("run;exit".into());
        assert!(!valid(&check));
        check.command.pop();
        check.cases.push(check.cases[0].clone());
        assert!(!valid(&check));
        fs::write(
            dir.join(FILE),
            data.replace("\"version\": 1", "\"version\": 2"),
        )
        .unwrap();
        assert!(catalog(dir).is_err());
    }

    // [field.project]
    #[test]
    fn review_identifies_a_changed_test_or_replaced_decision_without_comparing_results() {
        let mut catalog: Catalog =
            serde_json::from_str(include_str!("../../../.vapor/checks.json")).unwrap();
        let current = Attempt {
            number: 2,
            worktree: "test".into(),
            revision: "second".into(),
            clean: true,
            digest: "new".into(),
            decision: Some(8),
            author: None,
            started: 3,
            finished: Some(4),
            outcome: CheckOutcome::Passed,
            failed_case: None,
        };
        let previous = Attempt {
            number: 1,
            revision: "first".into(),
            digest: "old".into(),
            decision: Some(7),
            outcome: CheckOutcome::Failed,
            ..current.clone()
        };
        let mut report = Report {
            worktree: "test".into(),
            revision: current.revision.clone(),
            clean: true,
            checks: vec![Finding {
                check: catalog.checks.remove(0),
                digest: current.digest.clone(),
                decision: current.decision,
                state: State::Passed,
                attempts: vec![current, previous],
                replay_impact: None,
            }],
        };
        let summary = review(&report);
        assert!(summary.contains("Definition or pinned tests differ from first"));
        assert!(summary.contains("Decision differs from first"));
        assert!(!summary.contains("failed"));
        report.checks[0].attempts[1].digest = "new".into();
        let summary = review(&report);
        assert!(!summary.contains("Definition or pinned tests differ"));
        assert!(summary.contains("Decision differs"));
        assert!(!summary.contains("failed"));
        report.checks[0].attempts[1].decision = Some(8);
        assert!(review(&report).contains("Earlier  first  failed (terminal)"));
    }

    // [field.project]
    #[test]
    fn inspection_warns_only_about_the_latest_start_and_matching_project_pins() {
        use vapor_proto::missions::Author;
        use vapor_store::missions::NewMission;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::create_dir(dir.join(".git")).unwrap();
        let folder = dir.to_str().unwrap();
        let mut catalog: Catalog =
            serde_json::from_str(include_str!("../../../.vapor/checks.json")).unwrap();
        let snapshot = Snapshot {
            dir: dir.to_owned(),
            project: crate::project(folder).unwrap(),
            revision: "a".repeat(40),
            clean: true,
            checks: vec![],
        };
        let mut latest = Attempt {
            number: 2,
            worktree: worktree(dir),
            revision: snapshot.revision.clone(),
            clean: true,
            digest: "b".repeat(64),
            decision: None,
            author: None,
            started: 9,
            finished: None,
            outcome: CheckOutcome::Incomplete,
            failed_case: None,
        };
        let older = Attempt {
            number: 1,
            worktree: "peer".into(),
            revision: "c".repeat(40),
            ..latest.clone()
        };
        let mut checks = vec![Finding {
            check: catalog.checks.remove(0),
            digest: latest.digest.clone(),
            decision: None,
            state: State::Incomplete,
            attempts: vec![latest.clone(), older],
            replay_impact: None,
        }];
        let standalone = VaporStore::field_open(&dir.join("board.db")).unwrap();
        assert!(
            standalone
                .check_dependents(&snapshot.project)
                .unwrap()
                .is_empty()
        );
        preview(&standalone, &snapshot, &mut checks, None);
        assert!(checks[0].replay_impact.is_none());
        let mut passed = [checks[0].clone()];
        passed[0].attempts[0].outcome = CheckOutcome::Passed;
        passed[0].attempts[0].finished = Some(10);
        passed[0].state = State::Passed;
        preview(&standalone, &snapshot, &mut passed, Some("peer"));
        let warning = impact_text(&passed[0], "vapor field");
        assert!(warning.contains("advisory") && warning.contains("--diagnostic"));
        preview(&standalone, &snapshot, &mut passed, None);
        assert!(passed[0].replay_impact.is_none());
        checks[0].attempts[0].worktree = "peer".into();
        preview(&standalone, &snapshot, &mut checks, None);
        let impact = checks[0].replay_impact.as_ref().unwrap();
        assert!(impact.other_worktree && !impact.other_revision);
        latest.revision = "d".repeat(40);
        checks[0].attempts[0] = latest.clone();
        preview(&standalone, &snapshot, &mut checks, None);
        let impact = checks[0].replay_impact.as_ref().unwrap();
        assert!(impact.other_revision && !impact.other_worktree);

        checks[0].attempts[0]
            .revision
            .clone_from(&snapshot.revision);
        let db = VaporStore::open_in_memory("fixture").unwrap();
        let pin = Requirement {
            id: checks[0].check.id.clone(),
            digest: latest.digest,
        };
        let unrelated = tempfile::tempdir().unwrap();
        for (key, path) in [
            ("same", folder),
            ("other", unrelated.path().to_str().unwrap()),
        ] {
            let new = NewMission {
                key: key.into(),
                title: "Private title".into(),
                brief: "Recheck the upload.".into(),
                folder: path.into(),
                by: Author::Person,
                auto_stop: None,
            };
            db.create_mission_with_checks(&new, 10, None, std::slice::from_ref(&pin))
                .unwrap();
        }
        let mut other = checks[0].clone();
        other.check.id = "unrelated".into();
        checks.push(other);
        preview(&db, &snapshot, &mut checks, Some("caller"));
        assert!(checks[1].replay_impact.is_none());
        let report = Report {
            worktree: worktree(dir),
            revision: snapshot.revision,
            clean: true,
            checks,
        };
        let opts = options(&["checks".into()]).unwrap().unwrap();
        let text = display(&report, &opts, "vapor field").unwrap();
        assert_eq!(text.matches("supersedes #2").count(), 1);
        assert!(text.contains("Required by 1 mission.") && text.contains("outside a session"));
        assert!(!review(&report).contains("Required by"));
        let json = serde_json::to_string(&report).unwrap();
        assert_eq!(json.matches("replay_impact").count(), 1);
        assert!(
            !json.contains("Private title") && !json.contains("caller") && !json.contains(folder)
        );
        assert!(
            db.check_history(&snapshot.project, &pin.id, true)
                .unwrap()
                .1
                .is_empty()
        );
    }

    // [field.project]
    #[test]
    fn explicit_arguments_only_and_no_results_for_unrelated_files() {
        let parse = |s: &str| options(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
        assert!(parse("replay retry").is_err());
        assert!(parse("replay retry --").is_err());
        assert!(parse("checks retry --diagnostic").is_err());
        assert!(parse("replay retry --diagnostic --diagnostic -- cmd").is_err());
        let diagnostic = parse("replay retry --diagnostic --json -- node --test")
            .unwrap()
            .unwrap();
        assert!(diagnostic.json && diagnostic.diagnostic);
        assert!(matches!(diagnostic.inspect(),Action::Inspect {id:Some(id),..} if id=="retry"));
        assert!(
            parse("replay retry --json -- node --test")
                .unwrap()
                .unwrap()
                .json
        );
        assert!(parse("checks a b").is_err());
        assert!(parse("checks --review").unwrap().unwrap().review);
        assert!(parse("checks --review --json").is_err());
        assert!(
            parse("checks --file src/main.rs --history")
                .unwrap()
                .is_some()
        );
        assert!(parse("find retry").unwrap().is_none());
    }
}

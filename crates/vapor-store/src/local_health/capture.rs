// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    DispatchOutcome, Interval, MAX_ROWS, Report, Sample, Scope, WINDOW_SECS, Window,
    compare::Comparisons,
};
use crate::sqlite_ffi::{SqlVal, SqliteConn};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_os::private_file;

const DATABASE: &str = "observations-v1.db";

// Minimums within MAX_ROWS. Any one class can use the window when alone.
const RESERVED_APPROVALS: u64 = MAX_ROWS / 8;
const RESERVED_SWITCHES: u64 = MAX_ROWS / 16;
const RESERVED_RECOVERIES: u64 = MAX_ROWS / 16;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS development (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL,
    generation BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS membership (
    seq INTEGER PRIMARY KEY,
    session BLOB UNIQUE NOT NULL,
    mission BLOB NOT NULL,
    joined INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS samples (
    seq INTEGER PRIMARY KEY,
    at_secs INTEGER NOT NULL,
    build TEXT NOT NULL,
    session BLOB,
    mission BLOB,
    harness BLOB,
    model BLOB,
    client BLOB,
    operation BLOB,
    origin BLOB,
    submitted INTEGER,
    stage INTEGER NOT NULL,
    data TEXT NOT NULL,
    review_timing TEXT,
    review_end TEXT,
    turn_clock TEXT,
    review_display TEXT,
    review_details TEXT,
    codex_review INTEGER,
    recovery TEXT,
    switch_details TEXT,
    UNIQUE (build, operation)
);
CREATE INDEX IF NOT EXISTS expiry ON samples(at_secs);
CREATE INDEX IF NOT EXISTS sample_class ON samples((data GLOB '{\"approval\":*'), at_secs);
CREATE INDEX IF NOT EXISTS membership_expiry ON membership(joined);
CREATE INDEX IF NOT EXISTS origins ON samples(origin,build) WHERE origin IS NOT NULL;
CREATE TABLE IF NOT EXISTS build_order (
    ordinal INTEGER PRIMARY KEY,
    build TEXT NOT NULL UNIQUE
);
INSERT OR IGNORE INTO build_order(build)
    SELECT build FROM samples GROUP BY build ORDER BY MIN(seq);
-- A delayed observation can be the row evicted by bound_samples. SQLite
-- can run either insert trigger first. Only remember a retained build.
DROP TRIGGER IF EXISTS remember_build;
CREATE TRIGGER remember_build AFTER INSERT ON samples
WHEN NOT EXISTS (SELECT 1 FROM build_order WHERE build=NEW.build)
 AND EXISTS (SELECT 1 FROM samples WHERE seq=NEW.seq)
BEGIN
    INSERT INTO build_order(build) VALUES (NEW.build);
END;
CREATE TRIGGER IF NOT EXISTS forget_build AFTER DELETE ON samples
WHEN NOT EXISTS (SELECT 1 FROM samples WHERE build=OLD.build)
BEGIN
    DELETE FROM build_order WHERE build=OLD.build;
END;";

fn optional_json<T: serde::Serialize>(value: Option<T>) -> Result<SqlVal, String> {
    match value {
        Some(item) => serde_json::to_string(&item)
            .map(SqlVal::from)
            .map_err(|e| e.to_string()),
        None => Ok(SqlVal::Null),
    }
}

// The wrapper and daemon may span an update. Old samples and writers
// continue to use the original strict JSON schema, including on rollback.
fn ensure_schema(db: &SqliteConn) -> Result<(), String> {
    db.exec_batch(SCHEMA)?;
    for column in [
        "review_timing",
        "review_end",
        "turn_clock",
        "review_display",
        "review_details",
        "codex_review",
        "recovery",
        "switch_details",
    ] {
        if db
            .query(
                "SELECT 1 FROM pragma_table_info('samples') WHERE name=?1",
                &[column.into()],
            )?
            .is_empty()
        {
            let ty = if column == "codex_review" {
                "INTEGER"
            } else {
                "TEXT"
            };
            db.exec_batch(&format!("ALTER TABLE samples ADD COLUMN {column} {ty};"))?;
        }
    }
    // spec[impl health.local.bounded-records]
    // Keep the bound in SQLite. Wrappers from before an update still insert
    // v1 rows and apply their old pruning rule only if the table is too big.
    // Pick the oldest dispensable row across four indexed queues.
    let class = r#"CASE WHEN data GLOB '{"approval":*' THEN 1
                        WHEN data GLOB '{"switch":*' THEN 2
                        WHEN recovery IS NOT NULL THEN 3 ELSE 0 END"#;
    let candidates = [
        0,
        RESERVED_APPROVALS,
        RESERVED_SWITCHES,
        RESERVED_RECOVERIES,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, reserve)| {
        format!(
            "SELECT * FROM (SELECT seq,at_secs FROM samples WHERE ({class})={index}
               AND EXISTS (SELECT 1 FROM samples WHERE ({class})={index} LIMIT 1 OFFSET {reserve})
               ORDER BY at_secs,seq LIMIT 1)"
        )
    })
    .collect::<Vec<_>>()
    .join(" UNION ALL ");
    db.exec_batch(&format!(
        "CREATE INDEX IF NOT EXISTS recovery_class ON samples(({class}),at_secs);
         CREATE TRIGGER IF NOT EXISTS bound_samples AFTER INSERT ON samples
         WHEN (SELECT COUNT(*) FROM samples) > {MAX_ROWS}
         BEGIN
           DELETE FROM samples WHERE seq=(
               SELECT seq FROM ({candidates}) ORDER BY at_secs,seq LIMIT 1
           );
         END;"
    ))
}

/// A development window belongs to the process that emitted the observation.
/// A new CLI can coexist with an older daemon while the daemon drains sessions.
pub fn build() -> String {
    let revision = option_env!("VAPOR_BUILD_COMMIT")
        .filter(|s| s.len() >= 12 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .map_or("local", |s| &s[..12]);
    format!("{}@{revision}", env!("CARGO_PKG_VERSION"))
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone)]
pub struct Development {
    pub(super) directory: PathBuf,
    // Reuse one reader for simultaneous starts in a host. Closing SQLite's
    // last connection can interrupt an overlapping open during WAL cleanup.
    // This lock never guards an observation write or a report.
    reader: Arc<Mutex<Option<SqliteConn>>>,
    // Independent jobs in this process finish together. Serialize their
    // completions here so they cannot contend on SQLite's zero-timeout
    // write lock. Session PTY delivery uses its own nonblocking queue.
    writes: Arc<Mutex<()>>,
}

impl Development {
    pub fn local() -> Option<Self> {
        vapor_os::paths::state_dir().map(|state| Self::in_state(&state))
    }

    pub fn in_state(state: &Path) -> Self {
        Self {
            directory: state.join("health"),
            reader: Arc::default(),
            writes: Arc::default(),
        }
    }

    fn path(&self) -> PathBuf {
        self.directory.join(DATABASE)
    }

    fn check_private(&self) -> Result<(), String> {
        let metadata = std::fs::symlink_metadata(&self.directory).map_err(|e| e.to_string())?;
        if !metadata.is_dir() || private_file::is_private(&metadata) != Some(true) {
            return Err("Health needs a private local folder".to_owned());
        }
        let file = private_file::open_regular_below(&self.directory, Path::new(DATABASE))
            .map_err(|e| e.to_string())?;
        if !private_file::owned_private_regular(&file).map_err(|e| e.to_string())? {
            return Err("Health needs a private local database".to_owned());
        }
        Ok(())
    }

    /// Opting out also clears the observation window and invalidates any
    /// writer left open in a daemon, even if someone opts in again.
    pub fn configure(&self, enabled: bool) -> Result<(), String> {
        if enabled {
            private_file::create_dir(&self.directory, true).map_err(|e| e.to_string())?;
            private_file::open(&self.path(), private_file::Create::OpenOrCreate)
                .map_err(|e| e.to_string())?;
        } else if !self.path().try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        self.check_private()?;
        let db = SqliteConn::open_file(&self.path())?;
        db.exec_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;")?;
        db.with_tx(|db| {
            ensure_schema(db)?;
            db.execute(
                "INSERT INTO development VALUES(1,?,randomblob(32))
                 ON CONFLICT(id) DO UPDATE SET enabled=excluded.enabled, generation=excluded.generation
                 WHERE development.enabled <> excluded.enabled", &[enabled.into()])?;
            if !enabled {
                db.exec_batch("DELETE FROM membership; DELETE FROM samples;")?;
            }
            Ok(())
        })
    }

    pub(super) fn writer(&self) -> Result<Option<Writer>, String> {
        if !self.path().try_exists().map_err(|e| e.to_string())? {
            return Ok(None);
        }
        self.check_private()?;
        // macOS supplies temporary roots through /var. Resolve the configured
        // state root only, leaving both private components under NOFOLLOW.
        let root = self
            .directory
            .parent()
            .ok_or("Missing local state")?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let db = SqliteConn::open_observer(&root.join("health").join(DATABASE))?;
        let rows = db.query(
            "SELECT generation, EXISTS(SELECT 1 FROM sqlite_schema
                WHERE type='table' AND name='build_order')
                AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='sample_class')
                AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='recovery_class')
                AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='bound_samples')
                AND (SELECT COUNT(*) FROM pragma_table_info('samples')
                     WHERE name IN ('review_timing','review_end','turn_clock','review_display','review_details','codex_review','recovery','switch_details'))=8
             FROM development WHERE id=1 AND enabled=1",
            &[],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        if row.get_u64(1) == 0 {
            db.with_tx(ensure_schema)?;
        }
        Ok(Some(Writer {
            db,
            generation: row.get_blob(0),
        }))
    }

    /// A permit belongs to one opt-in interval. Delayed completions from
    /// before an opt-out cannot enter the next interval.
    pub fn permit(&self) -> Option<Permit> {
        let mut reader = self.reader.lock().ok()?;
        if let Some(db) = reader.as_ref() {
            // Check consent on every operation, including opt-out and
            // re-enrollment from a different client on this installation.
            if self.check_private().is_ok()
                && let Ok(rows) = db.query_cached(
                    "SELECT generation FROM development WHERE id=1 AND enabled=1",
                    &[],
                )
                && let Some(row) = rows.first()
            {
                return Some(Permit {
                    health: self.clone(),
                    generation: row.get_blob(0),
                });
            }
            *reader = None;
        }
        let writer = self.writer().ok()??;
        let permit = writer.permit(self);
        *reader = Some(writer.db);
        Some(permit)
    }

    pub fn report(&self, scope: Scope<'_>) -> Result<Report, String> {
        self.read(scope, &build(), now())
    }

    pub(super) fn read(
        &self,
        scope: Scope<'_>,
        version: &str,
        time: u64,
    ) -> Result<Report, String> {
        let mut report = Report::empty(version, time);
        let Some(writer) = self.writer()? else {
            return Ok(report);
        };
        report.enabled = true;
        // Reading may be the only activity after a quiet week. Avoid taking
        // a write lock unless data has expired. A busy writer can perform
        // the same cleanup and the read always enforces its own time range.
        let cutoff = time.saturating_sub(WINDOW_SECS);
        if !writer
            .db
            .query(
                "SELECT 1 WHERE EXISTS (SELECT 1 FROM samples WHERE at_secs < ?1)
                         OR EXISTS (SELECT 1 FROM membership WHERE joined < ?1)",
                &[cutoff.into()],
            )?
            .is_empty()
        {
            let _ = writer.db.with_tx(|db| writer.expire(db, time));
        }
        let [session, mission, harness, model, client] = writer.dimensions(scope);
        let rows = writer.db.query(
            // Keep each build's position until its last observation leaves
            // the window. An older daemon can emit after a newer one starts.
            "WITH launches AS (
                 SELECT origin, build, MIN(seq) AS native_seq FROM samples
                 WHERE origin IS NOT NULL AND at_secs BETWEEN ?1 AND ?2
                 GROUP BY origin, build HAVING COUNT(*)=1
             ), measured AS (
                 SELECT s.seq, s.at_secs, s.build, s.data, s.session, s.mission, s.harness, s.submitted,
                        COALESCE(s.model,t.model) AS model, COALESCE(s.client,t.client) AS client,
                        t.data AS timing, s.review_timing, s.review_end, s.turn_clock, s.review_display,
                        s.review_details, s.codex_review, s.recovery, s.switch_details
                 FROM samples s LEFT JOIN launches l
                   ON s.stage=2 AND s.operation=l.origin AND s.build=l.build
                 LEFT JOIN samples t ON t.seq=l.native_seq AND t.session=s.session AND t.harness=s.harness
                   AND (s.model IS NULL OR s.model=t.model)
                   AND (s.client IS NULL OR s.client=t.client)
             )
             SELECT at_secs, build, data, ordinal, harness, model, client,
                    COALESCE((SELECT ordinal FROM build_order WHERE build=?10),9223372036854775807), timing, COALESCE(submitted,0), review_timing, review_end, turn_clock, review_display,
                    review_details, COALESCE(codex_review,0), recovery, switch_details
             FROM measured JOIN build_order USING(build)
             WHERE at_secs BETWEEN ?1 AND ?2 AND (?3 IS NULL OR ?3=session)
             AND (?4 IS NULL OR ?4=mission) AND (?5 IS NULL OR ?5=harness)
             AND (?6 IS NULL OR ?6=model) AND (?7 IS NULL OR ?7=client)
             AND EXISTS (SELECT 1 FROM development WHERE enabled=1 AND generation=?8)
             ORDER BY at_secs DESC, seq DESC LIMIT ?9",
            &[
                cutoff.into(),
                time.into(),
                session,
                mission,
                harness,
                model,
                client,
                writer.generation.into(),
                MAX_ROWS.into(),
                version.into(),
            ],
        )?;
        let prior = rows
            .iter()
            .filter(|row| row.get_u64(3) < row.get_u64(7))
            .max_by_key(|row| row.get_u64(3))
            .map(|row| row.get_string(1));
        let mut current = Vec::new();
        let mut previous = Vec::new();
        let mut comparison = Comparisons::default();
        for row in rows {
            let emitted_by = row.get_string(1);
            let is_current = emitted_by == version;
            if !is_current && prior.as_ref() != Some(&emitted_by) {
                report.other_build_observations += 1;
                continue;
            }
            let mut sample: Sample = row
                .json(2)
                .map_err(|_| "Health could not read an observation".to_owned())?;
            if let Some(data) = row.get_opt_string(16)
                && let Ok(progress) = serde_json::from_str(&data)
            {
                sample = Sample::Recovery(progress);
            }
            if let Sample::Approval { timing, .. } = &mut sample
                && let Some(data) = row.get_opt_string(10)
            {
                let mut measured: super::ReviewTiming = serde_json::from_str(&data)
                    .map_err(|_| "Health could not read review timing".to_owned())?;
                // A newer writer may know more end events than this reader.
                measured.withdrawn_on = row
                    .get_opt_string(11)
                    .and_then(|event| serde_json::from_str(&event).ok());
                measured.unreadable_reason = row
                    .get_opt_string(13)
                    .and_then(|reason| serde_json::from_str(&reason).ok());
                measured.details = row
                    .get_opt_string(14)
                    .and_then(|data| serde_json::from_str(&data).ok())
                    .unwrap_or_default();
                *timing = Some(measured);
            }
            if let Sample::Switch { details, .. } = &mut sample {
                *details = row
                    .get_opt_string(17)
                    .and_then(|data| serde_json::from_str(&data).ok())
                    .unwrap_or_default();
            }
            if let Sample::ClientTurn { codex_review, .. } = &mut sample {
                *codex_review = row.get_u64(15) == 1;
            }
            if let Sample::Generation { clock, .. } = &mut sample {
                *clock = row
                    .get_opt_string(12)
                    .and_then(|data| serde_json::from_str(&data).ok());
            }
            if let Sample::Dispatch {
                received_at_ms: Some(received),
                client_to_host_ms,
                ..
            } = &mut sample
            {
                let submitted = row.get_u64(9);
                *client_to_host_ms = received
                    .checked_sub(submitted)
                    .filter(|delta| submitted > 0 && *delta <= 60_000);
            }
            if let Some(SqlVal::Text(_)) = row.0.get(8) {
                sample = with_native_output(sample, row.json(8).ok());
            }
            if prior.is_some() {
                comparison.observe(
                    is_current,
                    [row.get_blob(4), row.get_blob(5), row.get_blob(6)],
                    sample,
                );
            }
            let entries = if is_current {
                &mut current
            } else {
                &mut previous
            };
            entries.push((row.get_u64(0), sample));
        }
        report.current = Window::at(version, current.into_iter(), time, scope);
        report.comparisons = comparison.finish(scope);
        report.previous = prior.map(|build| Window::at(&build, previous.into_iter(), time, scope));
        Ok(report)
    }
}

/// A dispatch and its first turn can arrive in either order. Join only
/// one fresh client on the same build, session, and harness, and retain
/// the timing uncertainty of its wall clock in the resulting report.
// spec[impl health.sample.evidence]
fn with_native_output(mut event: Sample, timing: Option<Sample>) -> Sample {
    if let Sample::Dispatch {
        outcome,
        received_at_ms: Some(arrival),
        wrapper_ms: Some(_),
        first_model_output_ms,
        ..
    } = &mut event
        && *outcome == DispatchOutcome::Attached
        && let Some(Sample::ClientTurn {
            first_token_ms: Some(native),
            first_token_at_ms: Some(Interval { lower, upper }),
            ..
        }) = timing
        && upper.checked_sub(lower).is_some_and(|width| width < 1000)
        && let Some(latest) = upper.checked_sub(*arrival)
        && (native..=15 * 60 * 1000).contains(&latest)
    {
        // Receipt precedes the start of the turn. The wrapper can report
        // its attachment after the client has started sending output.
        *outcome = DispatchOutcome::Output;
        *first_model_output_ms = Some(Interval {
            lower: native.max(lower.saturating_sub(*arrival)),
            upper: latest,
        });
    }
    event
}

pub(super) struct Writer {
    pub(super) db: SqliteConn,
    generation: Vec<u8>,
}

impl Writer {
    pub(super) fn permit(&self, health: &Development) -> Permit {
        Permit {
            health: health.clone(),
            generation: self.generation.clone(),
        }
    }

    fn digest(&self, domain: &str, text: Option<&str>) -> SqlVal {
        let Some(text) = text else {
            return SqlVal::Null;
        };
        let mut hash = Sha256::new();
        hash.update(&self.generation);
        hash.update(domain);
        hash.update([0]);
        hash.update(text);
        SqlVal::Blob(hash.finalize().to_vec())
    }

    fn dimensions(&self, scope: Scope<'_>) -> [SqlVal; 5] {
        [
            self.digest("session", scope.session),
            self.digest("mission", scope.mission),
            self.digest("harness", scope.harness),
            self.digest("model", scope.model),
            self.digest("client", scope.client),
        ]
    }

    // Expire before resolving membership or testing an operation for replay.
    // A delayed writer cannot change the next opt-in interval, even if its
    // clock is ahead of the current one.
    fn expire(&self, db: &SqliteConn, time: u64) -> Result<(), String> {
        let params = [
            time.saturating_sub(WINDOW_SECS).into(),
            self.generation.clone().into(),
        ];
        db.execute_cached(
            "DELETE FROM samples WHERE at_secs < ?1
             AND EXISTS (SELECT 1 FROM development WHERE enabled=1 AND generation=?2)",
            &params,
        )?;
        db.execute_cached(
            "DELETE FROM membership WHERE joined < ?1
             AND EXISTS (SELECT 1 FROM development WHERE enabled=1 AND generation=?2)",
            &params,
        )?;
        Ok(())
    }

    pub(super) fn join(&self, session: &str, mission: &str, time: u64) -> Result<(), String> {
        self.db.with_tx(|db| {
            self.expire(db, time)?;
            let written = db.execute(
                "INSERT OR IGNORE INTO membership(session,mission,joined)
                SELECT ?,?,? FROM development WHERE enabled=1 AND generation=?",
                &[
                    self.digest("session", Some(session)),
                    self.digest("mission", Some(mission)),
                    time.into(),
                    self.generation.clone().into(),
                ],
            )?;
            if written != 0 {
                db.execute(
                    "DELETE FROM membership WHERE seq <= (SELECT MAX(seq) FROM membership) - ?",
                    &[MAX_ROWS.into()],
                )?;
            }
            Ok(())
        })
    }

    pub(super) fn append(
        &self,
        scope: Scope<'_>,
        sample: &Sample,
        operation: Option<&str>,
        version: &str,
        time: u64,
    ) -> Result<bool, String> {
        self.append_linked(scope, sample, operation, version, time, None)
    }

    fn append_linked(
        &self,
        scope: Scope<'_>,
        sample: &Sample,
        operation: Option<&str>,
        version: &str,
        time: u64,
        origin: Option<&str>,
    ) -> Result<bool, String> {
        let (kind, stage) = sample.stage();
        let [session, mission, harness, model, client] = self.dimensions(scope);
        let key = self.digest(kind, operation);
        // Older readers reject new variants. A zero-duration work sample
        // contributes nothing to any v1 total. Keep the fixed recovery data
        // in its own column so rollback and mixed-version writers still work.
        let (payload, recovery) = match sample {
            Sample::Recovery(progress) => (
                Sample::Work {
                    tool_ms: 0,
                    model_ms: 0,
                    unknown_ms: 0,
                },
                optional_json(Some(progress))?,
            ),
            _ => (*sample, SqlVal::Null),
        };
        let data = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        let clock = match sample {
            Sample::Generation {
                clock: Some(clock), ..
            } => SqlVal::from(serde_json::to_string(clock).map_err(|e| e.to_string())?),
            _ => SqlVal::Null,
        };
        // Preserve the two strict payloads for readers from earlier builds.
        // Only fixed categories can reach these optional columns.
        let (timing, end, display, details) = match sample {
            Sample::Approval {
                timing: Some(t), ..
            } => (
                SqlVal::from(serde_json::to_string(t).map_err(|e| e.to_string())?),
                optional_json(t.withdrawn_on)?,
                optional_json(t.unreadable_reason)?,
                optional_json((t.details != super::ReviewDetails::default()).then_some(t.details))?,
            ),
            _ => (SqlVal::Null, SqlVal::Null, SqlVal::Null, SqlVal::Null),
        };
        let switch_details = match sample {
            Sample::Switch { details, .. } if *details != super::SwitchDetails::default() => {
                optional_json(Some(details))?
            }
            _ => SqlVal::Null,
        };
        let activity = match sample {
            Sample::ClientTurn {
                codex_review: true, ..
            } => SqlVal::from(true),
            _ => SqlVal::Null,
        };
        self.db.with_tx(|db| {
            self.expire(db, time)?;
            // A session reuses this writer. Prepare both statements once to
            // spend less time holding the write lock during a burst.
            let written = db.execute_cached(
                "INSERT INTO samples(at_secs,build,session,mission,harness,model,client,operation,stage,data,origin,review_timing,review_end,turn_clock,review_display,review_details,codex_review,recovery,switch_details)
                 SELECT ?1,?2,?3,COALESCE(?4,(SELECT mission FROM membership WHERE session=?3 AND joined<=?1)),?5,?6,?7,?8,?9,?10,?12,?13,?14,?15,?16,?17,?18,?19,?20
                 FROM development WHERE enabled=1 AND generation=?11
                 ON CONFLICT(build,operation) DO UPDATE SET at_secs=excluded.at_secs, stage=excluded.stage, data=excluded.data, review_timing=excluded.review_timing,
                 review_end=excluded.review_end, turn_clock=excluded.turn_clock, review_display=excluded.review_display,
                 review_details=excluded.review_details, codex_review=excluded.codex_review, recovery=excluded.recovery,
                 switch_details=excluded.switch_details,
                 session=COALESCE(samples.session,excluded.session), mission=COALESCE(samples.mission,excluded.mission),
                 harness=COALESCE(samples.harness,excluded.harness), model=COALESCE(samples.model,excluded.model),
                 client=COALESCE(samples.client,excluded.client)
                 WHERE samples.stage < excluded.stage",
                &[time.into(), version.into(), session,mission,harness,model,client,key,stage.into(),data.into(),self.generation.clone().into(),self.digest("dispatch",origin),timing,end,clock,display,details,activity,recovery,switch_details])?;
            Ok(written != 0)
        })
    }
}

#[derive(Clone)]
pub struct Permit {
    health: Development,
    generation: Vec<u8>,
}

impl Permit {
    /// Check again before reading any additional provider evidence.
    pub fn active(&self) -> bool {
        matches!(self.writer(), Ok(Some(_)))
    }

    fn completion(&self) -> Option<(std::sync::MutexGuard<'_, ()>, Writer)> {
        let serial = self.health.writes.lock().ok()?;
        Some((serial, self.writer().ok()??))
    }

    fn writer(&self) -> Result<Option<Writer>, String> {
        Ok(self
            .health
            .writer()?
            .filter(|writer| writer.generation == self.generation))
    }

    /// Submit native approvals from a background worker. Only those
    /// observations can wait for a busy database.
    pub fn record(&self, scope: Scope<'_>, sample: Sample, operation: Option<&str>) {
        let start = Instant::now();
        self.record_with(
            scope,
            sample,
            operation,
            || start.elapsed(),
            std::thread::sleep,
        );
    }

    pub(super) fn record_with(
        &self,
        scope: Scope<'_>,
        sample: Sample,
        operation: Option<&str>,
        elapsed: impl Fn() -> Duration,
        pause: impl FnMut(Duration),
    ) {
        // Keep the consent interval and timestamp across attempts. Release
        // the host's mutex before sleeping so other measurements can finish.
        // spec[impl health.review.outcomes]
        if matches!(sample, Sample::Approval { .. }) {
            let mut connection = None;
            let version = build();
            let time = now();
            super::observer::write_queued(
                || {
                    let Ok(_serial) = self.health.writes.lock() else {
                        return Ok(false);
                    };
                    if connection.is_none() {
                        connection = self.writer()?;
                    }
                    let Some(writer) = &connection else {
                        return Ok(false);
                    };
                    writer.append(scope, &sample, operation, &version, time)
                },
                elapsed,
                pause,
                super::observer::WriteKind::NativeApproval,
            );
        } else if let Some((_serial, writer)) = self.completion() {
            let _ = writer.append(scope, &sample, operation, &build(), now());
        }
    }

    /// The client learns its task ID from a confirmed response, after
    /// the local host saved the dispatch. Annotate that same observation.
    /// A lookup, a different build, or an inactive permit cannot create one.
    pub fn record_submission(&self, task: &str, submitted: u64) {
        if let Some((_serial, writer)) = self.completion() {
            let _ = writer.db.execute(
                "UPDATE samples SET submitted=?1 WHERE build=?2 AND operation=?3 AND submitted IS NULL
                 AND EXISTS (SELECT 1 FROM development WHERE enabled=1 AND generation=?4)",
                &[submitted.into(), build().into(), writer.digest("dispatch",Some(task)),writer.generation.into()],
            );
        }
    }

    pub fn record_native(
        &self,
        scope: Scope<'_>,
        operation: &str,
        first_token_ms: u64,
        launch: Option<(&str, super::Interval)>,
    ) {
        self.record_codex_turn(scope, operation, Some(first_token_ms), launch, false);
    }

    // spec[impl health.sample.evidence]
    pub fn record_codex_turn(
        &self,
        scope: Scope<'_>,
        operation: &str,
        first_token_ms: Option<u64>,
        launch: Option<(&str, super::Interval)>,
        codex_review: bool,
    ) {
        if first_token_ms.is_none() && !codex_review {
            return;
        }
        let launch = launch.filter(|_| first_token_ms.is_some());
        let sample = Sample::ClientTurn {
            codex_review,
            first_token_at_ms: launch.map(|(_, time)| time),
            first_token_ms,
            api_ms: None,
            output_tokens: None,
        };
        if let Some((_serial, writer)) = self.completion() {
            let _ = writer.append_linked(
                scope,
                &sample,
                Some(operation),
                &build(),
                now(),
                launch.map(|(id, _)| id),
            );
        }
    }

    /// A claimed run ID belongs to one Mission. An ID prefix or a cached
    /// task alone cannot establish that relationship.
    pub fn admitted_run(&self, session: &str, mission: &str) {
        if let Some((_serial, writer)) = self.completion() {
            let _ = writer.join(session, mission, now());
        }
    }
}

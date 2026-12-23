// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Compare a completed turn, its source generation and its immediately preceding
//! digest in one local transaction. Privacy-sensitive text stays in its search copy.

use super::*;
use serde::Serialize;
use vapor_store::sqlite_ffi::SqlRow;

/// Older versions stored a long text in rows of 640 characters. Each one after the first
/// repeats this many characters of the one before it.
const PASSAGE_OVERLAP: usize = 110;

#[derive(Clone, Debug)]
pub struct DigestSource {
    pub session_id: String,
    pub exchange_id: String,
    pub source_revision: String,
    pub turn: u64,
    pub previous_exchange_id: Option<String>,
    pub member_exchange_ids: Vec<String>,
    /// Only an automatic status receipt can exceed the text selection limit.
    pub local_status: Option<&'static str>,
    pub started_at_secs: u64,
    pub project: Option<String>,
}

pub enum DigestState {
    Cached,
    Withheld,
    PendingPredecessor,
    Ready {
        generation: u64,
        expected_previous_revision: u64,
        current_chapter_summary: Option<String>,
        previous_chapter_summary: Option<String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum DigestCommit {
    Applied { revision: u64 },
    Cached,
    Stale,
    Withheld,
}

/// The short and long forms always replace each other in the same transaction.
pub struct ChapterText {
    pub title: String,
    pub summary: String,
}

pub struct DigestText {
    pub short_turn: String,
    pub chapter: ChapterText,
    /// Present only when a later turn opens a new chapter.
    pub finalized: Option<ChapterText>,
}

/// Older versions hid intermediate versions but kept the full text and FTS entries.
/// Run only against the private history index, with secure deletion enabled.
pub(super) fn discard_checkpoints(conn: &SqliteConn) -> Result<(), String> {
    if !conn
        .query_cached("SELECT 1 FROM meta WHERE key='digest_single_version'", &[])?
        .is_empty()
    {
        return Ok(());
    }
    conn.with_tx(|conn| {
        let rows = conn.query_cached(
            "SELECT DISTINCT source_kind FROM docs WHERE kind='chapter_checkpoint'",
            &[],
        )?;
        for row in &rows {
            remove_item(conn, &row.get_string(0))?;
        }
        if !rows.is_empty() {
            bump(conn)?;
        }
        conn.execute_cached(
            "INSERT OR IGNORE INTO meta VALUES('digest_single_version','1')",
            &[],
        )?;
        Ok(())
    })
}

fn next_revision(conn: &SqliteConn) -> Result<u64, String> {
    let n = conn.query_cached(
        "INSERT INTO meta VALUES('digest_clock','1') ON CONFLICT(key)
       DO UPDATE SET value=CAST(value AS INTEGER)+1 RETURNING CAST(value AS INTEGER)",
        &[],
    )?;
    n.first()
        .map(|row| row.get_u64(0))
        .ok_or_else(|| "Digest revision unavailable".into())
}

fn validate_source(s: &DigestSource) -> Result<(), String> {
    // Codex can group follow-up prompts under one native turn. A local
    // receipt needs every ID for withdrawal but never grants a text read.
    let status = s.local_status.is_some();
    let limit = if status && s.session_id.starts_with("codex:") {
        2048
    } else {
        32
    };
    if s.member_exchange_ids.len() > limit
        || s.local_status
            .is_some_and(vapor_proto::chapters::has_original)
    {
        return Err("Invalid digest source".into());
    }
    let unique: std::collections::HashSet<_> = s.member_exchange_ids.iter().collect();
    if !valid_session(&s.session_id)
        || !valid_exchange(&s.exchange_id)
        || s.turn == 0
        || s.turn > 8192
        || s.started_at_secs > 253402300799
        || !s.project.as_deref().is_none_or(valid_project)
        || s.source_revision.len() != 64
        || !s
            .source_revision
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || s.previous_exchange_id.is_none() != (s.turn == 1)
        || s.previous_exchange_id
            .as_deref()
            .is_some_and(|id| !valid_exchange(id))
        || s.member_exchange_ids.is_empty()
        || unique.len() != s.member_exchange_ids.len()
        || s.member_exchange_ids.first() != Some(&s.exchange_id)
        || s.member_exchange_ids.iter().any(|id| !valid_exchange(id))
    {
        Err("Invalid digest source".into())
    } else {
        Ok(())
    }
}

fn member_hash(s: &DigestSource) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&s.member_exchange_ids).expect("strings serialize"))
    )
}

fn initialized(conn: &SqliteConn) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='digest_source'",
            &[],
        )?
        .is_empty())
}

pub(super) fn forget_rows(conn: &SqliteConn, host: &str, session: &str) -> Result<(), String> {
    if initialized(conn)? {
        conn.execute_cached(
            "DELETE FROM digest_source WHERE host=?1 AND session=?2",
            &[host.into(), session.into()],
        )?;
    }
    Ok(())
}

fn withheld(conn: &SqliteConn, host: &str, s: &DigestSource) -> Result<bool, String> {
    let mut keys = vec![format!("forgotten:{}", s.session_id)];
    keys.extend(
        s.member_exchange_ids
            .iter()
            .map(|id| format!("excluded:{host}/{}/{id}", s.session_id)),
    );
    let json = serde_json::to_string(&keys).expect("strings serialize");
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM meta WHERE key IN(SELECT value FROM json_each(?1)) LIMIT 1",
            &[json.into()],
        )?
        .is_empty())
}

fn load_turn(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    turn: u64,
) -> Result<Option<SqlRow>, String> {
    Ok(conn.query_cached("SELECT exchange,source_revision,member_hash,generation,coalesce(digest_revision,0),
       coalesce(predecessor,''),predecessor_revision,coalesce(chapter_first,0),started,coalesce(project,'')
       FROM digest_source WHERE host=?1 AND session=?2 AND turn=?3",&[host.into(),session.into(),turn.into()])?.into_iter().next())
}

fn matches_source(row: &SqlRow, s: &DigestSource) -> bool {
    row.get_string(0) == s.exchange_id
        && row.get_string(1) == s.source_revision
        && row.get_string(2) == member_hash(s)
        && row.get_string(5) == s.previous_exchange_id.as_deref().unwrap_or("")
        && row.get_u64(8) == s.started_at_secs
        && row.get_string(9) == s.project.as_deref().unwrap_or("")
}

fn previous_revision(previous: &Option<SqlRow>, s: &DigestSource) -> Option<u64> {
    if s.turn == 1 {
        return Some(0);
    }
    previous
        .as_ref()
        .filter(|r| {
            r.get_u64(4) > 0 && Some(r.get_string(0)).as_ref() == s.previous_exchange_id.as_ref()
        })
        .map(|r| r.get_u64(4))
}

fn chapter(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    id: &str,
) -> Result<Option<String>, String> {
    read_text(conn, host, session, id, Kind::ChapterSummary)
}

const READ_TEXT: &str = "SELECT text FROM docs WHERE source_kind=?1 ORDER BY id";

fn read_text(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    id: &str,
    kind: Kind,
) -> Result<Option<String>, String> {
    let root = key(kind, session, id, host);
    let rows = conn.query_cached(READ_TEXT, &[root.into()])?;
    let mut text = String::new();
    for (n, row) in rows.iter().enumerate() {
        let passage = row.get_string(0);
        if n == 0 {
            text = passage;
        } else {
            text.extend(passage.chars().skip(PASSAGE_OVERLAP));
        }
    }
    Ok((!text.is_empty()).then_some(text))
}

fn remove_suffix(conn: &SqliteConn, host: &str, session: &str, first: u64) -> Result<(), String> {
    let params = [host.into(), session.into(), first.into()];
    let rows = conn.query_cached(
        "SELECT exchange,turn FROM digest_source WHERE host=?1 AND session=?2 AND
         (turn>=?3 OR (turn=?3-1 AND EXISTS(
           SELECT 1 FROM digest_source WHERE host=?1 AND session=?2 AND turn=?3 AND chapter_first=?3)))",
        &params,
    )?;
    for row in &rows {
        let id = row.get_string(0);
        remove_item(conn, &key(Kind::ChapterSummary, session, &id, host))?;
        // The boundary call wrote the prior chapter's final pair as well.
        // Its last turn summary belongs to the retained prefix.
        if row.get_u64(1) >= first {
            remove_item(conn, &key(Kind::TurnSummary, session, &id, host))?;
        }
    }
    conn.execute_cached(
        "DELETE FROM digest_source WHERE host=?1 AND session=?2 AND turn>=?3",
        &params,
    )
    .map(drop)
}

pub(super) fn withdraw(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    member: &str,
) -> Result<(), String> {
    if !initialized(conn)? {
        return Ok(());
    }
    let turns = conn.query_cached(
        "SELECT turn FROM digest_member WHERE host=?1 AND session=?2 AND exchange=?3",
        &[host.into(), session.into(), member.into()],
    )?;
    match turns.first() {
        Some(row) => remove_suffix(conn, host, session, row.get_u64(0)),
        None => Ok(()),
    }
}

impl SearchIndex {
    pub fn prepare_digest(&self, host: &str, s: &DigestSource) -> Result<DigestState, String> {
        validate_source(s)?;
        self.conn.with_tx(|conn| {
            conn.exec_batch(include_str!("digests.sql"))?;
            let current = load_turn(conn, host, &s.session_id, s.turn)?;
            let prev = load_turn(conn, host, &s.session_id, s.turn - 1)?;
            let expected = previous_revision(&prev, s);
            let reusable = current.as_ref().filter(|row| {
                matches_source(row, s) && Some(row.get_u64(6)) == expected
            });
            let blocked = withheld(conn, host, s)?;
            if current.is_some() && (reusable.is_none() || blocked) {
                remove_suffix(conn, host, &s.session_id, s.turn)?;
                bump(conn)?;
            }
            if blocked {
                return Ok(DigestState::Withheld);
            }
            let Some(expected) = expected else {
                return Ok(DigestState::PendingPredecessor);
            };
            let generation = if let Some(row) = reusable {
                if row.get_u64(4) > 0 {
                    return Ok(DigestState::Cached);
                }
                row.get_u64(3)
            } else {
                let generation = next_revision(conn)?;
                // An older version won't replace these summaries with imported ones.
                conn.execute_cached(
                    "INSERT OR IGNORE INTO meta(key,value) VALUES(?1,'1')",
                    &[format!("digest_managed:{host}/{}", s.session_id).into()])?;
                conn.execute_cached(
                    "INSERT INTO digest_source(host,session,turn,exchange,source_revision,member_hash,
                        generation,predecessor,predecessor_revision,started,project)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    &[host.into(),s.session_id.as_str().into(),s.turn.into(),s.exchange_id.as_str().into(),
                      s.source_revision.as_str().into(),member_hash(s).into(),generation.into(),
                      s.previous_exchange_id.clone().into(),expected.into(),s.started_at_secs.into(),
                      s.project.clone().into()])?;
                for id in &s.member_exchange_ids {
                    conn.execute_cached(
                        "INSERT INTO digest_member(host,session,exchange,turn) VALUES(?1,?2,?3,?4)",
                        &[host.into(),s.session_id.as_str().into(),id.as_str().into(),s.turn.into()])?;
                }
                generation
            };
            let mut current_chapter_summary = None;
            let mut previous_chapter_summary = None;
            if let Some(prev) = prev {
                current_chapter_summary = chapter(conn,host,&s.session_id,&prev.get_string(0))?;
                if current_chapter_summary.is_none() {
                    // A correction can shorten a chapter. Its discarded intermediate
                    // must never reappear. Resume from a verified retained turn.
                    current_chapter_summary = read_text(conn,host,&s.session_id,&prev.get_string(0),Kind::TurnSummary)?;
                }
                let first_turn = prev.get_u64(7);
                if first_turn > 1 && let Some(prior) = load_turn(conn,host,&s.session_id,first_turn - 1)? {
                    previous_chapter_summary = chapter(conn,host,&s.session_id,&prior.get_string(0))?;
                }
            }
            Ok(DigestState::Ready {
                generation,
                expected_previous_revision: expected,
                current_chapter_summary,
                previous_chapter_summary,
            })
        })
    }

    pub fn commit_digest(
        &self,
        host: &str,
        s: &DigestSource,
        generation: u64,
        expected_previous_revision: u64,
        digest: DigestText,
    ) -> Result<DigestCommit, String> {
        validate_source(s)?;
        let admissible = |text: &str, limit: usize| {
            !text.trim().is_empty()
                && text.chars().take(limit + 1).count() <= limit
                && !text.chars().any(|c| {
                    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
        };
        let valid_pair = |chapter: &ChapterText| {
            admissible(&chapter.title, 96)
                && chapter.title.split_whitespace().count() <= 12
                && admissible(&chapter.summary, 2048)
        };
        let distinct = |title: &str, project: &str, turn: &str| {
            !title.trim().eq_ignore_ascii_case(project)
                && title.trim().to_lowercase() != turn.trim().to_lowercase()
        };
        // The published Trail chapter reader accepts these scalar limits.
        if ((s.turn == 1 || s.local_status.is_some()) && digest.finalized.is_some())
            || s.local_status
                .is_some_and(|label| digest.short_turn != label)
            || !admissible(&digest.short_turn, 512)
            || !valid_pair(&digest.chapter)
            || !distinct(
                &digest.chapter.title,
                s.project.as_deref().unwrap_or(""),
                &digest.short_turn,
            )
            || !digest.finalized.as_ref().is_none_or(valid_pair)
        {
            return Err("Invalid chapter digest".into());
        }
        self.conn.with_tx(|conn| {
            if withheld(conn, host, s)? {
                return Ok(DigestCommit::Withheld);
            }
            if !initialized(conn)? {
                return Ok(DigestCommit::Stale);
            }
            let Some(row) = load_turn(conn, host, &s.session_id, s.turn)? else {
                return Ok(DigestCommit::Stale);
            };
            let previous = load_turn(conn, host, &s.session_id, s.turn - 1)?;
            if !matches_source(&row, s) || row.get_u64(3) != generation
                || row.get_u64(6) != expected_previous_revision
                || previous_revision(&previous, s) != Some(expected_previous_revision)
            {
                return Ok(DigestCommit::Stale);
            }
            if row.get_u64(4) > 0 {
                return Ok(DigestCommit::Cached);
            }
            let first = match (previous, digest.finalized) {
                (Some(prev), Some(finalized)) => {
                    // Compare both names with their own chapter's last turn, even
                    // when the new turn moved to a different project.
                    let exchange = prev.get_string(0);
                    let project = prev.get_string(9);
                    let turn = read_text(conn, host, &s.session_id, &exchange, Kind::TurnSummary)?
                        .ok_or("Missing previous turn summary")?;
                    if !distinct(&finalized.title, &project, &turn) {
                        return Err("Invalid final chapter title".into());
                    }
                    put(conn, host, &Document {
                        session: &s.session_id,
                        exchange,
                        kind: Kind::ChapterSummary,
                        project: &project,
                        started_at_secs: prev.get_u64(8),
                        title: &finalized.title,
                        text: &finalized.summary,
                    })?;
                    s.turn
                }
                (Some(prev), None) => {
                    let root = key(Kind::ChapterSummary, &s.session_id, &prev.get_string(0), host);
                    remove_item(conn, &root)?;
                    prev.get_u64(7)
                }
                (None, _) => s.turn,
            };
            for (kind, text, title) in [
                (Kind::TurnSummary, &digest.short_turn, ""),
                (Kind::ChapterSummary, &digest.chapter.summary, digest.chapter.title.as_str())
            ] {
                put(conn, host, &Document {
                    session: &s.session_id,
                    exchange: s.exchange_id.clone(),
                    kind,
                    project: s.project.as_deref().unwrap_or(""),
                    started_at_secs: s.started_at_secs,
                    title,
                    text,
                })?;
            }
            let revision = next_revision(conn)?;
            conn.execute_cached(
                "UPDATE digest_source SET digest_revision=?4,chapter_first=?5 WHERE host=?1 AND session=?2 AND turn=?3",
                &[host.into(),s.session_id.as_str().into(),s.turn.into(),revision.into(),first.into()])?;
            bump(conn)?;
            Ok(DigestCommit::Applied {revision})
        })
    }
}

#[derive(Serialize)]
pub struct DigestTurn {
    pub turn: u64,
    pub exchange_id: String,
    pub source_revision: String,
    pub revision: u64,
    pub previous_revision: u64,
    pub starts_chapter: bool,
    pub started_at_secs: u64,
    pub short_turn: String,
    pub chapter_title: Option<String>,
    pub chapter_so_far: String,
}

// The primary key uses binary order. The byte after '/' is '0', so
// this range selects exactly the keys below one session's trailing slash.
// Both lookups share one snapshot even outside a digest transaction.
const SESSION_EXCLUSIONS: &str = "SELECT 1 FROM meta WHERE key=?1
    UNION ALL SELECT 1 FROM meta WHERE key>=?2||'/' AND key<?2||'0' LIMIT 1";

fn excluded_session(conn: &SqliteConn, host: &str, session: &str) -> Result<bool, String> {
    let forgotten = format!("forgotten:{session}");
    let prefix = format!("excluded:{host}/{session}");
    conn.query_cached(SESSION_EXCLUSIONS, &[forgotten.into(), prefix.into()])
        .map(|rows| !rows.is_empty())
}

impl SearchIndex {
    /// Activity-only fallback must respect withdrawals even when an earlier
    /// retained prefix remains publishable.
    pub fn history_session_has_exclusions(
        &self,
        host: &str,
        session: &str,
    ) -> Result<bool, String> {
        if !valid_session(session) {
            return Err("Invalid history session".into());
        }
        excluded_session(&self.conn, host, session)
    }

    /// Serialize the final admission with forget and native suppression.
    /// Hold this guard only through the local reservation, never through inference.
    pub fn hold_summary_source<'a>(
        &'a self,
        host: &str,
        session: &str,
    ) -> Result<Option<impl Drop + use<'a>>, String> {
        let hold = self.conn.try_immediate()?;
        Ok((!self.history_session_has_exclusions(host, session)?).then_some(hold))
    }

    /// Invalidation key for a verified local chapter. Revisions come from the
    /// index's monotonic digest clock. Don't read any retained prose to decide
    /// whether the host needs another verification.
    pub fn digest_tip(&self, host: &str, session: &str) -> Result<Option<u64>, String> {
        if !initialized(&self.conn)? || self.history_session_has_exclusions(host, session)? {
            return Ok(None);
        }
        let rows = self.conn.query_cached(
            "SELECT digest_revision FROM digest_source
             WHERE host=?1 AND session=?2 AND digest_revision IS NOT NULL
             ORDER BY turn DESC LIMIT 1",
            &[host.into(), session.into()],
        )?;
        Ok(rows.first().map(|row| row.get_u64(0)))
    }

    pub fn digest_lane(
        &self,
        host: &str,
        session: &str,
    ) -> Result<Option<Vec<DigestTurn>>, String> {
        if !valid_session(session) {
            return Err("Invalid history session".into());
        }
        self.conn.exec_batch("BEGIN")?;
        let result = (|| -> Result<Option<Vec<DigestTurn>>, String> {
            let forgotten = format!("forgotten:{session}");
            if !self
                .conn
                .query_cached("SELECT 1 FROM meta WHERE key=?1", &[forgotten.into()])?
                .is_empty()
            {
                return Ok(None);
            }
            let mut turns = Vec::new();
            if initialized(&self.conn)? {
                let rows=self.conn.query_cached("SELECT turn,exchange,source_revision,digest_revision,predecessor_revision,chapter_first,started
                    FROM digest_source WHERE host=?1 AND session=?2 AND digest_revision IS NOT NULL ORDER BY turn",
                    &[host.into(),session.into()])?;
                let mut previous = 0;
                let mut total = 0usize;
                for (i, row) in rows.iter().enumerate() {
                    let turn = row.get_u64(0);
                    let id = row.get_string(1);
                    if turn != (turns.len() + 1) as u64 || row.get_u64(4) != previous {
                        return Err("Incomplete digest lineage".into());
                    }
                    let short_turn = read_text(&self.conn, host, session, &id, Kind::TurnSummary)?
                        .ok_or("Missing retained turn")?;
                    let endpoint = rows
                        .get(i + 1)
                        .is_none_or(|next| next.get_u64(5) != row.get_u64(5));
                    let (chapter_title, chapter_so_far) = if endpoint {
                        let title = self
                            .conn
                            .query_cached(
                                "SELECT title FROM docs WHERE doc=?1",
                                &[key(Kind::ChapterSummary, session, &id, host).into()],
                            )?
                            .first()
                            .map(|row| row.get_string(0))
                            .filter(|s| !s.is_empty());
                        let summary = chapter(&self.conn, host, session, &id)?
                            .unwrap_or_else(|| short_turn.clone());
                        (title, summary)
                    } else {
                        // Trail only keeps each chapter's last summary. Its strict
                        // input requires nonempty text on intermediate turns.
                        (None, short_turn.clone())
                    };
                    total += short_turn.len()
                        + chapter_so_far.len()
                        + chapter_title.as_ref().map_or(0, String::len);
                    if total > 4 * 1024 * 1024 {
                        return Err("Digest lane exceeds 4 MiB".into());
                    }
                    previous = row.get_u64(3);
                    turns.push(DigestTurn {
                        turn,
                        exchange_id: id,
                        source_revision: row.get_string(2),
                        revision: previous,
                        previous_revision: row.get_u64(4),
                        starts_chapter: row.get_u64(5) == turn,
                        started_at_secs: row.get_u64(6),
                        short_turn,
                        chapter_title,
                        chapter_so_far,
                    });
                }
            }
            if turns.is_empty() && excluded_session(&self.conn, host, session)? {
                return Ok(None);
            }
            Ok(Some(turns))
        })();
        self.conn.exec_batch("ROLLBACK")?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "digest-fixture";
    const SESSION: &str = "codex:000000000000000000000011";

    fn id(n: u64) -> String {
        format!("e_{n:024x}")
    }

    fn source(turn: u64) -> DigestSource {
        DigestSource {
            session_id: SESSION.to_string(),
            exchange_id: id(turn),
            source_revision: format!("{turn:064x}"),
            turn,
            previous_exchange_id: turn.checked_sub(1).filter(|n| *n > 0).map(id),
            member_exchange_ids: vec![id(turn)],
            local_status: None,
            started_at_secs: turn,
            project: Some("example".to_string()),
        }
    }

    fn ready(db: &SearchIndex, s: &DigestSource) -> (u64, u64, Option<String>, Option<String>) {
        match db.prepare_digest(HOST, s).unwrap() {
            DigestState::Ready {
                generation,
                expected_previous_revision,
                current_chapter_summary,
                previous_chapter_summary,
            } => (
                generation,
                expected_previous_revision,
                current_chapter_summary,
                previous_chapter_summary,
            ),
            _ => panic!("expected eligible next turn"),
        }
    }

    fn text(turn: &str, chapter: &str) -> DigestText {
        DigestText {
            short_turn: turn.into(),
            chapter: ChapterText {
                title: "Observatory notes".into(),
                summary: chapter.into(),
            },
            finalized: None,
        }
    }

    fn publish(db: &SearchIndex, s: &DigestSource, starts: bool, turn: &str, chapter: &str) -> u64 {
        let (gen_id, prev, _, _) = ready(db, s);
        let mut digest = text(turn, chapter);
        if starts && s.turn > 1 {
            digest.finalized = Some(ChapterText {
                title: "Constellation survey".into(),
                summary: "Two final observations".into(),
            });
        }
        let DigestCommit::Applied { revision } =
            db.commit_digest(HOST, s, gen_id, prev, digest).unwrap()
        else {
            panic!("expected applied digest")
        };
        revision
    }

    fn withhold(db: &SearchIndex, n: u64) {
        db.history_withhold(HOST, SESSION, &id(n)).unwrap();
    }

    /// How many stored texts the word search of older versions finds.
    fn found(db: &SearchIndex, word: &str) -> usize {
        let sql = "SELECT rowid FROM fts WHERE fts MATCH ?1";
        db.conn.query(sql, &[word.into()]).unwrap().len()
    }

    #[test]
    fn a_final_title_belongs_to_the_chapter_it_closes() {
        let db = SearchIndex::open_in_memory().unwrap();
        publish(
            &db,
            &source(1),
            true,
            "Repaired the guide",
            "Restored the missing preset.",
        );
        let mut next = source(2);
        next.project = Some("launch".into());
        let (generation, previous, _, _) = ready(&db, &next);
        let commit = |title: &str| {
            let mut digest = text("Drafted the announcement", "Prepared the release copy.");
            digest.finalized = Some(ChapterText {
                title: title.into(),
                summary: "The guide works with the restored preset.".into(),
            });
            db.commit_digest(HOST, &next, generation, previous, digest)
        };
        for repeated in [" repaired the Guide ", "EXAMPLE"] {
            assert!(commit(repeated).is_err(), "accepted {repeated:?}");
            let turns = db.digest_lane(HOST, SESSION).unwrap().unwrap();
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0].chapter_title.as_deref(), Some("Observatory notes"));
        }
        assert!(matches!(commit("Launch"), Ok(DigestCommit::Applied { .. })));
        let turns = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].chapter_title.as_deref(), Some("Launch"));
        assert_eq!(turns[1].chapter_title.as_deref(), Some("Observatory notes"));
    }

    #[test]
    fn a_boundary_finalizes_the_preceding_pair_and_withdraws_both_changes_together() {
        let db = SearchIndex::open_in_memory().unwrap();
        publish(&db, &source(1), true, "First turn", "Original chapter");
        publish(&db, &source(2), true, "Second turn", "New chapter");
        let turns = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(
            turns[0].chapter_title.as_deref(),
            Some("Constellation survey")
        );
        assert_eq!(turns[0].chapter_so_far, "Two final observations");
        assert_eq!(turns[1].chapter_title.as_deref(), Some("Observatory notes"));
        assert_eq!(turns[1].chapter_so_far, "New chapter");
        withhold(&db, 2);
        let turns = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].short_turn, "First turn");
        assert!(turns[0].chapter_title.is_none());
        assert_eq!(found(&db, "Constellation OR Original OR observations"), 0);
    }

    #[test]
    fn a_private_legacy_history_discards_hidden_chapter_checkpoints() {
        let db = SearchIndex::open_in_memory().unwrap();
        publish(&db, &source(1), true, "First turn", "Hidden checkpoint");
        db.conn
            .execute_cached(
                "UPDATE docs SET kind='chapter_checkpoint' WHERE doc=?1",
                &[key(Kind::ChapterSummary, SESSION, &id(1), HOST).into()],
            )
            .unwrap();
        discard_checkpoints(&db.conn).unwrap();
        discard_checkpoints(&db.conn).unwrap();
        assert!(chapter(&db.conn, HOST, SESSION, &id(1)).unwrap().is_none());
        assert_eq!(
            db.digest_lane(HOST, SESSION).unwrap().unwrap()[0].short_turn,
            "First turn"
        );
    }

    #[test]
    fn a_long_text_of_an_older_version_is_read_and_forgotten_with_all_its_parts() {
        let db = SearchIndex::open_in_memory().unwrap();
        publish(&db, &source(1), true, "First turn", "To be replaced");
        let text: String = ('a'..='z').cycle().take(1500).collect();
        let root = key(Kind::ChapterSummary, SESSION, &id(1), HOST);
        remove_item(&db.conn, &root).unwrap();
        for (part, name) in [
            (&text[..640], root.clone()),
            (&text[530..1170], format!("{root}/1")),
            (&text[1060..], format!("{root}/2")),
        ] {
            let sql = "INSERT INTO docs(doc,kind,parent,host,class,project,at_ms,title,text,ident,basis,source_kind)
                       VALUES(?1,'turn',?2,?3,'derived','',0,'',?4,'','',?5)";
            let row = [name.as_str(), SESSION, HOST, part, root.as_str()].map(Into::into);
            db.conn.execute(sql, &row).unwrap();
        }
        let turns = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(turns[0].chapter_so_far, text);
        assert_eq!(db.history_forget(HOST, SESSION).unwrap(), 2);
        let left = db.conn.query("SELECT 1 FROM docs", &[]).unwrap();
        assert!(left.is_empty());
    }

    #[test]
    fn superseded_chapter_text_is_removed_from_storage_and_its_index() {
        let db = SearchIndex::open_in_memory().unwrap();
        publish(
            &db,
            &source(1),
            true,
            "First turn",
            "Superseded observatory",
        );
        publish(&db, &source(2), false, "Second turn", "Two observations");
        assert!(chapter(&db.conn, HOST, SESSION, &id(1)).unwrap().is_none());
        assert_eq!(found(&db, "Superseded"), 0);
        let turns = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].short_turn, "First turn");
        assert_eq!(turns[1].chapter_so_far, "Two observations");
    }

    #[test]
    fn reopening_an_old_history_seeks_passages_in_order_without_scanning_or_sorting() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(&dir.path().join("vapor.db"));
        let db = SearchIndex::open_history(&file, true).unwrap();
        publish(&db, &source(1), true, "First turn", "Saved chapter");
        db.conn
            .exec_batch("DROP INDEX IF EXISTS docs_source_kind_id")
            .unwrap();
        let before = db.history_revision().unwrap();
        drop(db);

        for _ in 0..2 {
            let db = SearchIndex::open_history(&file, false).unwrap();
            let plan = db
                .conn
                .query(
                    &format!("EXPLAIN QUERY PLAN {READ_TEXT}"),
                    &[key(Kind::ChapterSummary, SESSION, &id(1), HOST).into()],
                )
                .unwrap();
            let steps: Vec<_> = plan.iter().map(|row| row.get_string(3)).collect();
            assert!(
                steps.iter().any(|step| step.contains("SEARCH docs")),
                "{steps:?}"
            );
            assert!(
                !steps.iter().any(|step| step.contains("TEMP B-TREE")),
                "{steps:?}"
            );
            assert_eq!(db.history_revision().unwrap(), before);
            assert_eq!(
                chapter(&db.conn, HOST, SESSION, &id(1)).unwrap().as_deref(),
                Some("Saved chapter")
            );
        }
    }

    #[test]
    fn measure_chapter_load_on_an_old_history() {
        use std::time::Instant;

        // Run the large comparison only on this lane. Its check saves files in logs.
        if std::env::var("GITHUB_REF_NAME").as_deref() != Ok("rex/word-fixes") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = path(&dir.path().join("vapor.db"));
        let db = SearchIndex::open_history(&file, true).unwrap();
        for n in 1..=1500 {
            publish(&db, &source(n), true, "Reviewed the chart", "Chart review");
        }
        // Fill the rest with synthetic legacy prompt passages and their vectors.
        let conn = &db.conn;
        conn.exec_batch("DROP INDEX IF EXISTS docs_source_kind_id; BEGIN")
            .unwrap();
        let page_size = conn.query("PRAGMA page_size", &[]).unwrap()[0].get_u64(0);
        let prompt = "A sample request. ".repeat(35);
        let mut prompts = 0;
        while conn.query("PRAGMA page_count", &[]).unwrap()[0].get_u64(0) * page_size < 200_000_000
        {
            for _ in 0..100 {
                prompts += 1;
                let root = key(Kind::Prompt, SESSION, &id(prompts), HOST);
                conn.execute_cached(
                    "INSERT INTO docs(doc,kind,parent,host,class,project,at_ms,title,text,ident,basis,source_kind)
                     VALUES(?1,'turn',?2,?3,'content','example',0,'',?4,'','',?1)",
                    &[root.into(), SESSION.into(), HOST.into(), prompt.as_str().into()],
                ).unwrap();
                conn.execute_cached(
                    "INSERT INTO vecs VALUES(last_insert_rowid(),'fixture',zeroblob(384),zeroblob(3072))",
                    &[],
                ).unwrap();
            }
        }
        conn.exec_batch("COMMIT").unwrap();
        drop(db);
        let bytes = file.metadata().unwrap().len();

        // Cold means a fresh SQLite connection. The OS may cache the file throughout.
        let read_twice = || {
            let db = SearchIndex {
                conn: SqliteConn::open_file(&file).unwrap(),
            };
            let read = || {
                let start = Instant::now();
                let turns = db.digest_lane(HOST, SESSION).unwrap().unwrap();
                let elapsed = start.elapsed();
                assert_eq!(turns.len(), 1500);
                assert!(turns.iter().all(|turn| turn.starts_chapter));
                (elapsed, serde_json::to_vec(&turns).unwrap())
            };
            let (cold, first) = read();
            let (warm, second) = read();
            assert_eq!(first, second);
            (cold, warm, first)
        };
        let (before_cold, before_warm, before) = read_twice();
        let open = || {
            let start = Instant::now();
            let db = SearchIndex::open_history(&file, false).unwrap();
            let elapsed = start.elapsed();
            drop(db);
            elapsed
        };
        let upgrade = open();
        let reopen = open();
        let (after_cold, after_warm, after) = read_twice();
        assert_eq!(before, after);
        let logs = PathBuf::from(std::env::var_os("RUNNER_TEMP").unwrap()).join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("chapter-load.txt"), format!(
            "1500 chapters, {prompts} prompts, {bytes} bytes\nBefore cold {before_cold:?}, warm {before_warm:?}\nUpgrade {upgrade:?}, reopen {reopen:?}\nAfter cold {after_cold:?}, warm {after_warm:?}\n"
        )).unwrap();
    }

    #[test]
    fn session_exclusions_seek_only_the_matching_history_keys() {
        let db = SearchIndex::open_in_memory().unwrap();
        let plan = db
            .conn
            .query(
                &format!("EXPLAIN QUERY PLAN {SESSION_EXCLUSIONS}"),
                &["forgotten".into(), "excluded".into()],
            )
            .unwrap();
        for row in plan {
            assert!(
                !row.get_string(3).contains("SCAN meta"),
                "full metadata scan"
            );
        }
        let session = "codex:000000000000000000000012";
        let suppressed =
            |host: &str, sid: &str| db.history_session_has_exclusions(host, sid).unwrap();
        let key = format!("excluded:{HOST}/{SESSION}");
        // Both immediate neighbors and wildcard-like host characters are literal.
        for suffix in [".", "0", "0/other"] {
            db.conn
                .execute(
                    "INSERT INTO meta(key,value) VALUES(?1,'1')",
                    &[format!("{key}{suffix}").into()],
                )
                .unwrap();
        }
        assert!(!suppressed(HOST, SESSION));
        withhold(&db, 1);
        assert!(!suppressed("digest-%", SESSION));
        assert!(!suppressed(HOST, session));
        assert!(suppressed(HOST, SESSION));
        assert!(db.digest_lane(HOST, SESSION).unwrap().is_none());
        assert!(db.digest_lane(HOST, session).unwrap().unwrap().is_empty());
        db.history_forget(HOST, session).unwrap();
        assert!(suppressed("other", session));
    }

    #[test]
    fn reservation_cannot_cross_a_forget_or_suppression() {
        for forget in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let file = path(&dir.path().join("vapor.db"));
            let index = SearchIndex::open_history(&file, true).unwrap();
            let writer = SearchIndex::open_history(&file, false).unwrap();
            writer
                .conn
                .set_busy_timeout(std::time::Duration::ZERO)
                .unwrap();
            index
                .conn
                .set_busy_timeout(std::time::Duration::from_millis(123))
                .unwrap();
            let timeout =
                || index.conn.query_cached("PRAGMA busy_timeout", &[]).unwrap()[0].get_u64(0);
            let check = || index.hold_summary_source(HOST, SESSION);
            let held = check().unwrap().unwrap();
            assert_eq!(timeout(), 123);
            assert!(writer.history_forget(HOST, SESSION).is_err());
            drop(held);
            let writing = writer.conn.try_immediate().unwrap();
            assert!(check().is_err());
            assert_eq!(timeout(), 123);
            drop(writing);
            assert!(check().unwrap().is_some());
            if forget {
                writer.history_forget(HOST, SESSION).unwrap();
            } else {
                withhold(&writer, 1);
            }
            assert!(check().unwrap().is_none());
            assert!(index.hold_summary_source(HOST, "invalid").is_err());
            assert!(
                index
                    .hold_summary_source(HOST, "claude:111111111111111111111111")
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn the_title_revision_changes_with_the_lane_and_disappears_on_withdrawal() {
        let db = SearchIndex::open_in_memory().unwrap();
        assert_eq!(db.digest_tip(HOST, SESSION).unwrap(), None);
        let first = publish(&db, &source(1), true, "First topic", "First observation");
        assert_eq!(db.digest_tip(HOST, SESSION).unwrap(), Some(first));
        assert_eq!(db.digest_tip("other", SESSION).unwrap(), None);
        let next = publish(&db, &source(2), false, "Second topic", "Second observation");
        assert_ne!(first, next);
        assert_eq!(db.digest_tip(HOST, SESSION).unwrap(), Some(next));
        withhold(&db, 2);
        assert_eq!(db.digest_tip(HOST, SESSION).unwrap(), None);
        db.history_forget(HOST, SESSION).unwrap();
        assert_eq!(db.digest_tip(HOST, SESSION).unwrap(), None);
    }

    #[test]
    fn digest_lineage_replays_the_dependent_suffix_and_reads_exact_chapter_text() {
        let db = SearchIndex::open_in_memory().unwrap();
        let mut a = source(1);
        let b = source(2);
        let c = source(3);
        let d = source(4);
        let long = "étoile claire ".repeat(100);
        assert!(db.digest_lane(HOST, SESSION).unwrap().unwrap().is_empty());
        assert!(!db.history_session_has_exclusions(HOST, SESSION).unwrap());
        assert!(matches!(
            db.prepare_digest(HOST, &b).unwrap(),
            DigestState::PendingPredecessor
        ));
        let ra = publish(&db, &a, true, "Describe the sky", &long);
        assert!(matches!(
            db.prepare_digest(HOST, &a).unwrap(),
            DigestState::Cached
        ));
        let (gb, pb, cur, prior) = ready(&db, &b);
        assert_eq!((pb, cur, prior), (ra, Some(long.clone()), None));
        let DigestCommit::Applied { revision: rb } = db
            .commit_digest(
                HOST,
                &b,
                gb,
                pb,
                text("Inspect the constellation", "Two observations"),
            )
            .unwrap()
        else {
            panic!("expected next revision")
        };
        assert!(rb > ra);
        let rc = publish(&db, &c, true, "Draw rays", "Solar rays");
        let (gd, pd, cur, prior) = ready(&db, &d);
        assert_eq!(
            (pd, cur, prior),
            (
                rc,
                Some("Solar rays".into()),
                Some("Two final observations".into())
            )
        );
        let lane = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(lane.len(), 3);
        assert_eq!(lane[0].chapter_so_far, "Describe the sky");
        assert!(lane[0].chapter_title.is_none());
        assert_eq!(lane[1].previous_revision, ra);
        assert_eq!(lane[2].previous_revision, rb);
        assert_eq!(found(&db, "étoile"), 0);
        assert_eq!(found(&db, "observations"), 1);

        a.source_revision = format!("{:064x}", 33);
        let (ga, pa, _, _) = ready(&db, &a);
        assert!(db.digest_lane(HOST, SESSION).unwrap().unwrap().is_empty());
        assert_eq!(
            db.commit_digest(HOST, &d, gd, pd, text("Late", "Stale"))
                .unwrap(),
            DigestCommit::Stale
        );
        assert_eq!(
            db.commit_digest(HOST, &b, gb, pb, text("Late", "Stale"))
                .unwrap(),
            DigestCommit::Stale
        );
        let DigestCommit::Applied { revision: ra2 } = db
            .commit_digest(HOST, &a, ga, pa, text("Revised first", "Changed"))
            .unwrap()
        else {
            panic!("expected replay")
        };
        assert!(ra2 > rc);
        publish(&db, &b, false, "Second again", "Rebuilt group");
        publish(&db, &c, true, "Research", "Rebuilt ray");
        let mut b_moved = b.clone();
        b_moved.previous_exchange_id = Some(id(92));
        assert!(matches!(
            db.prepare_digest(HOST, &b_moved).unwrap(),
            DigestState::PendingPredecessor
        ));
        assert_eq!(db.digest_lane(HOST, SESSION).unwrap().unwrap().len(), 1);
        assert_eq!(found(&db, "Changed"), 0);
    }

    #[test]
    fn digest_text_is_admissible_to_the_trail_reader() {
        let db = SearchIndex::open_in_memory().unwrap();
        let a = source(1);
        let (generation, previous, _, _) = ready(&db, &a);
        let turn = "🌘".repeat(512);
        let chapter = "🌘".repeat(2048);
        for (short, rolling) in [
            (format!("{turn}x"), chapter.clone()),
            (turn.clone(), format!("{chapter}x")),
            ("turn".into(), "chapter\nchanged".into()),
        ] {
            assert!(
                db.commit_digest(HOST, &a, generation, previous, text(&short, &rolling))
                    .is_err()
            );
        }
        let result = db
            .commit_digest(HOST, &a, generation, previous, text(&turn, &chapter))
            .unwrap();
        assert!(matches!(result, DigestCommit::Applied { .. }));
        let lane = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(lane[0].short_turn, turn);
        assert_eq!(lane[0].chapter_so_far, chapter);
    }

    #[test]
    fn local_status_members_allow_no_content_and_keep_every_withdrawal() {
        use vapor_proto::chapters::{FAILED_TURN, OVERSIZED_TURN};
        let db = SearchIndex::open_in_memory().unwrap();
        let mut first = source(1);
        // Keep exchange 2 free for the next turn.
        first.member_exchange_ids.extend((3..=33).map(id));
        assert!(validate_source(&first).is_ok());
        first.member_exchange_ids.push(id(34));
        assert!(validate_source(&first).is_err());
        first.local_status = Some("An unverified status");
        assert!(validate_source(&first).is_err());
        first.local_status = Some(OVERSIZED_TURN);
        assert!(validate_source(&first).is_ok());
        first.member_exchange_ids.extend((35..=2049).map(id));
        assert_eq!(first.member_exchange_ids.len(), 2048);
        first.member_exchange_ids.push(id(2050));
        assert!(db.prepare_digest(HOST, &first).is_err());
        first.member_exchange_ids.pop();
        let mut duplicate = first.clone();
        duplicate.member_exchange_ids[2047] = id(1);
        assert!(validate_source(&duplicate).is_err());
        let mut foreign = first.clone();
        foreign.session_id = format!("claude:{:024x}", 11);
        assert!(validate_source(&foreign).is_err());
        let (generation, prev, _, _) = ready(&db, &first);
        for wrong in ["Do not publish", FAILED_TURN] {
            assert!(
                db.commit_digest(
                    HOST,
                    &first,
                    generation,
                    prev,
                    text(wrong, "Summary pending")
                )
                .is_err()
            );
        }
        publish(&db, &first, true, OVERSIZED_TURN, "Summary pending");
        publish(&db, &source(2), false, "Finished", "Result available");
        assert_eq!(db.digest_lane(HOST, SESSION).unwrap().unwrap().len(), 2);
        withhold(&db, 2049);
        assert!(matches!(
            db.prepare_digest(HOST, &first).unwrap(),
            DigestState::Withheld
        ));
        assert!(
            db.digest_lane(HOST, SESSION)
                .unwrap()
                .is_none_or(|rows| rows.is_empty())
        );
    }

    #[test]
    fn grouped_member_withdrawal_and_forget_prevail_over_inflight_inference() {
        let db = SearchIndex::open_in_memory().unwrap();
        let a = source(1);
        let mut b = source(2);
        b.member_exchange_ids.push(id(8));
        let c = source(3);
        publish(&db, &a, true, "Orbit one", "First snapshot");
        publish(&db, &b, false, "Orbit two", "Second snapshot");
        let (gen_id, prev, _, _) = ready(&db, &c);
        let prompt = Document {
            session: SESSION,
            exchange: id(90),
            kind: Kind::Prompt,
            project: "",
            started_at_secs: 2,
            title: "",
            text: "Independent retained human request",
        };
        put(&db.conn, HOST, &prompt).unwrap();
        withhold(&db, 8);
        assert!(db.history_session_has_exclusions(HOST, SESSION).unwrap());
        assert_eq!(
            db.commit_digest(HOST, &c, gen_id, prev, text("Late", "Stale"))
                .unwrap(),
            DigestCommit::Stale
        );
        assert!(matches!(
            db.prepare_digest(HOST, &b).unwrap(),
            DigestState::Withheld
        ));
        let prefix = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(prefix.len(), 1);
        assert_eq!(prefix[0].chapter_so_far, "Orbit one");
        assert_eq!(found(&db, "Independent"), 1);
        let mut replacement = source(2);
        replacement.exchange_id = id(12);
        replacement.member_exchange_ids = vec![id(12)];
        let (gr, pr, _, _) = ready(&db, &replacement);
        db.history_forget(HOST, SESSION).unwrap();
        assert_eq!(
            db.commit_digest(HOST, &replacement, gr, pr, text("Late", "Stale"))
                .unwrap(),
            DigestCommit::Withheld
        );
        assert!(db.digest_lane(HOST, SESSION).unwrap().is_none());

        let fresh = SearchIndex::open_in_memory().unwrap();
        withhold(&fresh, 1);
        assert!(fresh.digest_lane(HOST, SESSION).unwrap().is_none());
        assert!(matches!(
            fresh.prepare_digest(HOST, &a).unwrap(),
            DigestState::Withheld
        ));
    }
}

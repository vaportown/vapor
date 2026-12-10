// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Compare a completed turn, its source generation and its immediately preceding
//! digest in one local transaction. Privacy-sensitive text stays in its search copy.

use super::*;
use vapor_store::sqlite_ffi::SqlRow;

#[derive(Clone, Debug)]
pub struct DigestSource {
    pub session_id: String,
    pub exchange_id: String,
    pub source_revision: String,
    pub turn: u64,
    pub previous_exchange_id: Option<String>,
    pub member_exchange_ids: Vec<String>,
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

fn validate_source(s: &DigestSource) -> Result<(), SearchError> {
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
        || s.member_exchange_ids.len() > 32
        || unique.len() != s.member_exchange_ids.len()
        || s.member_exchange_ids.first() != Some(&s.exchange_id)
        || s.member_exchange_ids.iter().any(|id| !valid_exchange(id))
    {
        Err(invalid("Invalid digest source"))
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

fn read_text(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    id: &str,
    kind: Kind,
) -> Result<Option<String>, String> {
    let root = key(kind, session, id, host);
    let rows = conn.query_cached(
        "SELECT text FROM docs WHERE source_kind=?1 ORDER BY id",
        &[root.into()],
    )?;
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

fn visibility(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    id: &str,
    show: bool,
) -> Result<(), String> {
    let root = key(Kind::ChapterSummary, session, id, host);
    conn.execute_cached(
        "UPDATE docs SET kind=?2 WHERE source_kind=?1",
        &[
            root.as_str().into(),
            if show { "turn" } else { "chapter_checkpoint" }.into(),
        ],
    )?;
    if !show {
        conn.execute_cached(
            "DELETE FROM vecs WHERE doc IN (SELECT id FROM docs WHERE source_kind=?1)",
            &[root.into()],
        )?;
    }
    Ok(())
}

fn remove_suffix(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    first: u64,
    direct: Option<&str>,
    persist: bool,
) -> Result<usize, String> {
    let params = [host.into(), session.into(), first.into()];
    let rows = conn.query_cached(
        "SELECT exchange FROM digest_source WHERE host=?1 AND session=?2 AND turn>=?3",
        &params,
    )?;
    let mut removed = 0;
    for row in &rows {
        let id = row.get_string(0);
        if Some(id.as_str()) == direct {
            continue;
        }
        for kind in [Kind::TurnSummary, Kind::ChapterSummary] {
            let root = key(kind, session, &id, host);
            if persist {
                removed += usize::from(remove_item(conn, &root)?);
            } else {
                removed += usize::from(
                    !conn
                        .query_cached("SELECT 1 FROM docs WHERE doc=?1", &[root.into()])?
                        .is_empty(),
                );
            }
        }
    }
    if persist && !rows.is_empty() {
        conn.execute_cached(
            "DELETE FROM digest_source WHERE host=?1 AND session=?2 AND turn>=?3",
            &params,
        )?;
        if let Some(prev) = load_turn(conn, host, session, first - 1)?
            && prev.get_u64(4) > 0
        {
            visibility(conn, host, session, &prev.get_string(0), true)?;
        }
    }
    Ok(removed)
}

pub(super) fn withdraw(
    conn: &SqliteConn,
    host: &str,
    session: &str,
    member: &str,
    persist: bool,
) -> Result<usize, String> {
    if !initialized(conn)? {
        return Ok(0);
    }
    let result = conn.query_cached(
        "SELECT turn FROM digest_member WHERE host=?1 AND session=?2 AND exchange=?3",
        &[host.into(), session.into(), member.into()],
    )?;
    match result.first() {
        Some(r) => remove_suffix(conn, host, session, r.get_u64(0), Some(member), persist),
        None => Ok(0),
    }
}

impl SearchIndex {
    pub fn prepare_digest(&self, host: &str, s: &DigestSource) -> Result<DigestState, SearchError> {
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
            if current.is_some() && (reusable.is_none() || blocked)
                && remove_suffix(conn, host, &s.session_id, s.turn, None, true)? > 0
            {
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
        }).map_err(SearchError::from_index)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn commit_digest(
        &self,
        host: &str,
        s: &DigestSource,
        generation: u64,
        expected_previous_revision: u64,
        starts_chapter: bool,
        short_turn: &str,
        chapter_so_far: &str,
    ) -> Result<DigestCommit, SearchError> {
        validate_source(s)?;
        let admissible = |text: &str, limit: usize| {
            !text.trim().is_empty()
                && text.chars().take(limit + 1).count() <= limit
                && !text.chars().any(char::is_control)
        };
        // The published Trail chapter reader accepts these scalar limits.
        if (s.turn == 1 && !starts_chapter)
            || !admissible(short_turn, 512)
            || !admissible(chapter_so_far, 2048)
        {
            return Err(invalid("Invalid chapter digest"));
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
            let first = if starts_chapter {
                s.turn
            } else {
                let previous = previous.ok_or("Missing previous digest")?;
                visibility(conn, host, &s.session_id, &previous.get_string(0), false)?;
                previous.get_u64(7)
            };
            for (kind, text) in [(Kind::TurnSummary, short_turn), (Kind::ChapterSummary, chapter_so_far)] {
                let update = Change::Upsert {
                    exchange_id: s.exchange_id.clone(),
                    started_at_secs: s.started_at_secs,
                    text: text.into(),kind,
                };
                apply_change(conn,host,&s.session_id,s.project.as_deref().unwrap_or(""),update,true)?;
            }
            let revision = next_revision(conn)?;
            conn.execute_cached(
                "UPDATE digest_source SET digest_revision=?4,chapter_first=?5 WHERE host=?1 AND session=?2 AND turn=?3",
                &[host.into(),s.session_id.as_str().into(),s.turn.into(),revision.into(),first.into()])?;
            bump(conn)?;
            Ok(DigestCommit::Applied {revision})
        }).map_err(SearchError::from_index)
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
    pub chapter_so_far: String,
}

impl SearchIndex {
    /// Activity-only fallback must respect withdrawals even when an earlier
    /// retained prefix remains publishable.
    pub fn history_session_has_exclusions(
        &self,
        host: &str,
        session: &str,
    ) -> Result<bool, SearchError> {
        if !valid_session(session) {
            return Err(invalid("Invalid history session"));
        }
        let forgotten = format!("forgotten:{session}");
        let prefix = format!("excluded:{host}/{session}/");
        self.conn
            .query_cached(
                "SELECT 1 FROM meta WHERE key=?1 OR substr(key,1,length(?2))=?2 LIMIT 1",
                &[forgotten.into(), prefix.into()],
            )
            .map(|rows| !rows.is_empty())
            .map_err(SearchError::from_index)
    }

    pub fn digest_lane(
        &self,
        host: &str,
        session: &str,
    ) -> Result<Option<Vec<DigestTurn>>, SearchError> {
        if !valid_session(session) {
            return Err(invalid("Invalid history session"));
        }
        self.conn
            .exec_batch("BEGIN")
            .map_err(SearchError::from_index)?;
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
                for row in rows {
                    let turn = row.get_u64(0);
                    let id = row.get_string(1);
                    if turn != (turns.len() + 1) as u64 || row.get_u64(4) != previous {
                        return Err("Incomplete digest lineage".into());
                    }
                    let short_turn = read_text(&self.conn, host, session, &id, Kind::TurnSummary)?
                        .ok_or("Missing retained turn")?;
                    let chapter_so_far = chapter(&self.conn, host, session, &id)?
                        .ok_or("Missing retained chapter")?;
                    total += short_turn.len() + chapter_so_far.len();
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
                        chapter_so_far,
                    });
                }
            }
            if turns.is_empty() {
                let prefix = format!("excluded:{host}/{session}/");
                if !self
                    .conn
                    .query_cached(
                        "SELECT 1 FROM meta WHERE substr(key,1,length(?1))=?1 LIMIT 1",
                        &[prefix.into()],
                    )?
                    .is_empty()
                {
                    return Ok(None);
                }
            }
            Ok(Some(turns))
        })();
        self.conn
            .exec_batch("ROLLBACK")
            .map_err(SearchError::from_index)?;
        result.map_err(SearchError::from_index)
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

    fn publish(db: &SearchIndex, s: &DigestSource, starts: bool, turn: &str, chapter: &str) -> u64 {
        let (gen_id, prev, _, _) = ready(db, s);
        let DigestCommit::Applied { revision } = db
            .commit_digest(HOST, s, gen_id, prev, starts, turn, chapter)
            .unwrap()
        else {
            panic!("expected applied digest")
        };
        revision
    }

    fn apply(db: &SearchIndex, change: Change) -> usize {
        db.history_apply(
            HOST,
            Batch {
                session_id: SESSION.into(),
                project: None,
                changes: vec![change],
            },
        )
        .unwrap()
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
                false,
                "Inspect the constellation",
                "Two observations",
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
                Some("Two observations".into())
            )
        );
        let lane = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(lane.len(), 3);
        assert_eq!(lane[0].chapter_so_far, long);
        assert_eq!(lane[1].previous_revision, ra);
        assert_eq!(lane[2].previous_revision, rb);
        assert_eq!(
            db.history_page(
                HOST,
                &Query {
                    q: "étoile".into(),
                    ..Default::default()
                }
            )
            .unwrap()
            .items
            .len(),
            0
        );
        assert_eq!(
            db.history_page(
                HOST,
                &Query {
                    q: "observations".into(),
                    ..Default::default()
                }
            )
            .unwrap()
            .items
            .len(),
            1
        );

        a.source_revision = format!("{:064x}", 33);
        let (ga, pa, _, _) = ready(&db, &a);
        assert!(db.digest_lane(HOST, SESSION).unwrap().unwrap().is_empty());
        assert_eq!(
            db.commit_digest(HOST, &d, gd, pd, true, "Late", "Stale")
                .unwrap(),
            DigestCommit::Stale
        );
        assert_eq!(
            db.commit_digest(HOST, &b, gb, pb, false, "Late", "Stale")
                .unwrap(),
            DigestCommit::Stale
        );
        let DigestCommit::Applied { revision: ra2 } = db
            .commit_digest(HOST, &a, ga, pa, true, "Revised first", "Changed")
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
        assert_eq!(
            db.history_page(
                HOST,
                &Query {
                    q: "Changed".into(),
                    ..Default::default()
                }
            )
            .unwrap()
            .items
            .len(),
            1
        );
    }

    #[test]
    fn digest_text_is_admissible_to_the_trail_reader_and_cannot_be_overwritten_by_batch() {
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
                db.commit_digest(HOST, &a, generation, previous, true, &short, &rolling)
                    .is_err()
            );
        }
        let result = db
            .commit_digest(HOST, &a, generation, previous, true, &turn, &chapter)
            .unwrap();
        assert!(matches!(result, DigestCommit::Applied { .. }));
        for kind in [Kind::TurnSummary, Kind::ChapterSummary] {
            assert_eq!(
                apply(
                    &db,
                    Change::Upsert {
                        exchange_id: a.exchange_id.clone(),
                        started_at_secs: 1,
                        text: "Overwrite published provenance".into(),
                        kind
                    }
                ),
                0
            );
        }
        let lane = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(lane[0].short_turn, turn);
        assert_eq!(lane[0].chapter_so_far, chapter);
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
        apply(
            &db,
            Change::Upsert {
                exchange_id: id(90),
                started_at_secs: 2,
                text: "Independent retained human request".into(),
                kind: Kind::Prompt,
            },
        );
        assert!(apply(&db, Change::Suppress { exchange_id: id(8) }) > 0);
        assert!(db.history_session_has_exclusions(HOST, SESSION).unwrap());
        assert_eq!(
            db.commit_digest(HOST, &c, gen_id, prev, true, "Late", "Stale")
                .unwrap(),
            DigestCommit::Stale
        );
        assert!(matches!(
            db.prepare_digest(HOST, &b).unwrap(),
            DigestState::Withheld
        ));
        for kind in [Kind::ChapterSummary, Kind::TurnSummary] {
            assert_eq!(
                apply(
                    &db,
                    Change::Upsert {
                        exchange_id: b.exchange_id.clone(),
                        started_at_secs: 2,
                        text: "An obsolete batch attempted to restore a derived document".into(),
                        kind
                    }
                ),
                0
            );
        }
        let prefix = db.digest_lane(HOST, SESSION).unwrap().unwrap();
        assert_eq!(prefix.len(), 1);
        assert_eq!(prefix[0].chapter_so_far, "First snapshot");
        assert_eq!(
            db.history_page(
                HOST,
                &Query {
                    q: "Independent".into(),
                    ..Default::default()
                }
            )
            .unwrap()
            .items
            .len(),
            1
        );
        let mut replacement = source(2);
        replacement.exchange_id = id(12);
        replacement.member_exchange_ids = vec![id(12)];
        let (gr, pr, _, _) = ready(&db, &replacement);
        db.history_forget(HOST, SESSION).unwrap();
        assert_eq!(
            db.commit_digest(HOST, &replacement, gr, pr, false, "Late", "Stale")
                .unwrap(),
            DigestCommit::Withheld
        );
        assert!(db.digest_lane(HOST, SESSION).unwrap().is_none());

        let fresh = SearchIndex::open_in_memory().unwrap();
        apply(&fresh, Change::Suppress { exchange_id: id(1) });
        assert!(fresh.digest_lane(HOST, SESSION).unwrap().is_none());
        assert!(matches!(
            fresh.prepare_digest(HOST, &a).unwrap(),
            DigestState::Withheld
        ));
    }
}

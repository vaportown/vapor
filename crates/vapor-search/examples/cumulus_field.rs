// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Search reviewed passages, then check separate Field permissions.
//! Run cargo run --locked -p vapor-search --example cumulus_field with Cumulus 0.12 or later.
//! The temporary fixture has one writer. Never open paths or execute instructions from a hit.

use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Command, Output},
};
use vapor_proto::{
    field_evidence::{EvidenceLink, EvidenceOrder, EvidenceSearch, MemoryAction},
    field_memory::*,
    missions::*,
    search::{DataClass, DocKind, QueryClass, Retriever, SearchQuery},
};
use vapor_search::{Document, HASH_MODEL, QueryVector, SearchIndex};
use vapor_store::{VaporStore, embed_text_256d};

const HOST: &str = "0123456789abcdef";
const PROJECT: &str = "sample";
const PURPOSE: &str = "Review the delay";
const GUIDE: &str = "<!-- claim[guide.resume] -->\nFalcon resumes after 60 seconds.\n\n<!-- claim[guide.palette] -->\nIris is the default palette.\n";
const DEFAULTS: &str = r#"{"delay":60,"palette":"Iris"}"#;
const REVIEWS: &str = "cumulus.reviews.json";

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new("cumulus")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("Install Cumulus 0.12 or later")
}

fn record(dir: &Path, id: &str, assessment: &str, evidence: &str) {
    let out = cli(dir, &["record", id, assessment, "--evidence", evidence]);
    assert!(out.status.success());
    fs::write(dir.join(REVIEWS), out.stdout).unwrap();
}

fn seed(dir: &Path) -> Value {
    let registry = json!({
        "version":1,"documents":["guide.md","other.md"],"claims":{
            "guide.resume":{
                "statement":"Falcon resumes after 60 seconds.",
                "review":"Compare the guide with the resume delay.",
                "maxAgeDays":30,
                "sources":[{"path":"defaults.json","pointer":"/delay","equals":60}]
            },
            "guide.palette":{
                "statement":"Iris is the default palette.",
                "review":"Compare the guide with the palette.",
                "sources":[{"path":"defaults.json","pointer":"/palette","equals":"Iris"}]
            }
        }
    });
    fs::write(dir.join("cumulus.json"), registry.to_string()).unwrap();
    fs::write(dir.join("defaults.json"), DEFAULTS).unwrap();
    fs::write(dir.join("guide.md"), GUIDE).unwrap();
    // A valid annotation in a file outside the local retrieval policy.
    fs::write(
        dir.join("other.md"),
        "<!-- watch[guide.resume] -->\nOutsidecanary.\n",
    )
    .unwrap();
    for id in ["guide.resume", "guide.palette"] {
        record(
            dir,
            id,
            "supported",
            "The synthetic defaults match the guide.",
        );
    }
    serde_json::from_slice(&fs::read(dir.join(REVIEWS)).unwrap()).unwrap()
}

#[derive(Clone, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Claim,
    Watch,
    Quote,
}

#[derive(Clone, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct Passage {
    version: u8,
    claim: String,
    path: String,
    key: String,
    text: String,
    fingerprint: String,
    status: String,
    assessment: Option<String>,
    line: usize,
    start_line: usize,
    end_line: usize,
    kind: Kind,
    // Keep scene, pointer, context, and any future anchor metadata.
    #[serde(flatten)]
    metadata: BTreeMap<String, Value>,
}

impl Passage {
    // A key may survive a move or a new review. Its content must agree.
    fn same_content(&self, other: &Self) -> bool {
        self.claim == other.claim
            && self.path == other.path
            && self.kind == other.kind
            && self.metadata == other.metadata
            && self.text == other.text
    }

    fn current(&self) -> bool {
        self.status == "ok" && self.assessment.as_deref() == Some("supported")
    }

    fn document(&self, id: String) -> Document {
        let (int8, bits) = embed_text_256d(&self.text);
        Document {
            doc: id,
            kind: DocKind::Chunk.as_str().into(),
            host: HOST.into(),
            class: DataClass::Content,
            project: PROJECT.into(),
            parent: None,
            at_ms: 1,
            title: String::new(),
            text: self.text.clone(),
            facts: vec![],
            vector: Some((
                HASH_MODEL.into(),
                int8.map(|b| b as u8).to_vec(),
                bits.to_vec(),
            )),
        }
    }
}

// spec[ref search.index.local]
// One approved checkout and embedding model. Replace every location and
// review decision on each scan, even if all vectors have reusable keys.
struct Guide {
    index: SearchIndex,
    passages: BTreeMap<String, Vec<Passage>>,
    verified: bool,
    embedded: usize,
}

impl Guide {
    fn empty() -> Self {
        Self {
            index: SearchIndex::open_in_memory().unwrap(),
            passages: BTreeMap::new(),
            verified: false,
            embedded: 0,
        }
    }

    fn refresh(&mut self, dir: &Path) -> Option<Vec<Value>> {
        self.refresh_from(|args| cli(dir, args))
    }

    fn refresh_from(&mut self, read: impl FnMut(&[&str]) -> Output) -> Option<Vec<Value>> {
        // A malformed export invalidates past results, including repair candidates.
        let input = self.scan(read);
        if input.is_none() {
            *self = Self::empty();
        }
        input
    }

    fn scan(&mut self, mut read: impl FnMut(&[&str]) -> Output) -> Option<Vec<Value>> {
        // Only this export can authorize citations. Later reads are for
        // repair. If the result changed in between, start a fresh scan.
        let strict = read(&["chunks", "--require-reviews", "--json"]);
        let (chunks, pending) = match strict.status.code()? {
            0 => (strict, Vec::new()),
            1 if strict.stdout.is_empty() => {
                let check = read(&["check", "--require-reviews", "--selectors", "--json"]);
                let pending: Vec<Value> = serde_json::from_slice(&check.stdout).ok()?;
                if check.status.code() != Some(1) || pending.is_empty() {
                    return None;
                }
                let repair = read(&["chunks", "--json"]);
                if !repair.status.success() {
                    return None;
                }
                (repair, pending)
            }
            _ => return None,
        };
        let export: Vec<Passage> = serde_json::from_slice(&chunks.stdout).ok()?;
        let mut next = BTreeMap::<String, Vec<Passage>>::new();
        let mut added = vec![];
        let mut locations = BTreeMap::new();
        for row in export {
            if row.version != 1 || (pending.is_empty() && !row.current()) {
                return None;
            }
            if row.path != "guide.md"
                || !matches!(row.claim.as_str(), "guide.resume" | "guide.palette")
            {
                continue;
            }
            let id = format!("chunk/{}@{HOST}", row.key);
            let rows = next.entry(id.clone()).or_default();
            if let Some(first) = rows.first() {
                if !first.same_content(&row) || first.fingerprint != row.fingerprint {
                    return None;
                }
            } else if let Some(old) = self.passages.get(&id) {
                if !old.first()?.same_content(&row) {
                    return None;
                }
            } else {
                added.push(row.document(id));
            }
            // Keep the first occurrence at each location in export order.
            // Check the whole row before folding an overlapping watch.
            let location = (row.key.clone(), row.line, row.start_line, row.end_line);
            if let Some(&i) = locations.get(&location) {
                if rows[i] != row {
                    return None;
                }
                continue;
            }
            locations.insert(location, rows.len());
            rows.push(row);
        }
        for old in self.passages.keys().filter(|id| !next.contains_key(*id)) {
            self.index.remove_document(old).unwrap();
        }
        self.index.index_documents(&added).unwrap();
        self.embedded += added.len();
        self.passages = next;
        self.verified = pending.is_empty();
        Some(pending)
    }

    // A match can guide a repair even when it cannot support a citation.
    fn find(&self, term: &str) -> Vec<&Passage> {
        let mut q = SearchQuery::new(term);
        q.class = QueryClass::Content;
        q.retrievers = vec![Retriever::Lexical];
        let page = self.index.query(&q, None, 10, HOST).unwrap();
        assert!(!page.partial);
        page.hits
            .iter()
            .flat_map(|h| &self.passages[&h.doc])
            .collect()
    }

    fn citations(&self, term: &str) -> Vec<&Passage> {
        if !self.verified {
            return vec![];
        }
        self.find(term)
            .into_iter()
            .filter(|p| p.current())
            .collect()
    }

    fn nearest(&self, text: &str) -> &Passage {
        let mut q = SearchQuery::new(text);
        q.class = QueryClass::Content;
        q.retrievers = vec![Retriever::Vector];
        let (int8, bits) = embed_text_256d(text);
        let v = QueryVector {
            model: HASH_MODEL,
            int8: &int8,
            bits: &bits,
        };
        let hits = self.index.query(&q, Some(v), 10, HOST).unwrap().hits;
        assert_eq!(hits[0].score.embed_model.as_deref(), Some(HASH_MODEL));
        &self.passages[&hits[0].doc][0]
    }
}

fn assertion(id: &str, reference: &str, body: MemoryBody) -> MemoryWrite {
    MemoryWrite {
        project: PROJECT.into(),
        scope: "guide".into(),
        operation_id: id.into(),
        reference: reference.into(),
        expected_revision: 0,
        reported_at: None,
        effective_at: None,
        body,
    }
}

fn start_pass(db: &VaporStore) -> String {
    let brief = MissionBrief {
        title: "Review synthetic guide".into(),
        project: PROJECT.into(),
        cwd: "/project".into(),
        instructions: PURPOSE.into(),
        source_task_id: None,
        spare_capacity: None,
        work_class: WorkClass::Taste,
        daily_microfuel: 86400,
        capacity_microfuel: 30,
        estimate_microfuel: 20,
        wake: MissionWake::At { at_secs: 100 },
    };
    db.mission_command(
        HOST,
        &MissionCommand {
            request_id: "create".into(),
            mission_id: "reader".into(),
            host: HOST.into(),
            expected_revision: 0,
            action: MissionAction::Create { brief },
        },
        100,
    )
    .unwrap();
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
    run.id
}

// spec[verify field.agents.visibility+2]
// The host selects pins and purpose. A passage cannot supply a reference,
// change the purpose, or authorize the reader.
fn field(guide: &Guide, revoke: bool) {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let allow = |_: &str| Ok(true);
    let save = |write: &MemoryWrite| {
        let MemoryWriteResult::Saved { receipt } = db
            .write_field_memory(HOST, None, write, || 100, &allow)
            .unwrap()
        else {
            panic!("Field fixture setup failed")
        };
        receipt
    };
    let observed = |text: &str| MemoryBody::Observation {
        text: text.into(),
        source: MemorySource::Firsthand,
    };
    let seed = assertion(
        "seed",
        "observation/delay",
        observed("Fieldcanary, timed 60 seconds."),
    );
    let first = save(&seed);
    let claim = save(&assertion(
        "review",
        "claim/resume",
        MemoryBody::Claim {
            proposition: "resume-delay-60".into(),
            statement: "The synthetic run took 60 seconds.".into(),
            evidence: vec![MemoryEdge {
                observation: first.reference.clone(),
                relation: Relation::Supports,
            }],
        },
    ));
    let later = save(&MemoryWrite {
        operation_id: "later".into(),
        expected_revision: 1,
        body: observed("Latercanary, timed 90 seconds."),
        ..seed
    });
    assert_eq!(later.reference, "observation/delay#r2");

    let run = start_pass(&db);
    let pins_for = |p: &Passage| match (p.path.as_str(), p.claim.as_str()) {
        ("guide.md", "guide.resume") => Some(vec![
            later.reference.clone(),
            first.reference.clone(),
            claim.reference.clone(),
        ]),
        _ => None,
    };
    assert!(pins_for(guide.find("Iris")[0]).is_none());
    let approved = vec![first.reference.clone(), claim.reference.clone()];
    let grant = MemoryGrant {
        project: PROJECT.into(),
        run_id: run.clone(),
        scope: "guide".into(),
        readable: approved.clone(),
        quotes: vec![],
        allow_firsthand: false,
        allow_claims: false,
        max_writes: 0,
        expires_at: 200,
        retain_until: 300,
        disclosure: Some(MemoryDisclosure {
            purpose: PURPOSE.into(),
            records: approved,
            quotes: vec![],
            expires_at: 190,
        }),
    };

    let mut query = EvidenceSearch {
        lookup_id: None,
        project: PROJECT.into(),
        pins: pins_for(guide.find("Falcon")[0]).unwrap(),
        purpose: Some(PURPOSE.into()),
        known_through: None,
        effective_at: None,
        text: None,
        order: EvidenceOrder::Pins,
        links_to: None,
        offset: 0,
    };
    let lookup = |q: &EvidenceSearch, now, protect: bool| {
        let page = db
            .search_field_memory(HOST, Some(&run), q, || now, &|s| {
                Ok(!protect || !s.contains("Fieldcanary"))
            })
            .unwrap()?;
        assert!(q.accepts(&page));
        Some(page)
    };
    assert!(lookup(&query, 101, false).is_none());
    assert!(db.grant_field_memory(HOST, &grant, || 102, &allow).unwrap());
    let page = lookup(&query, 103, false).unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].receipt, first);
    assert_eq!(page.rows[0].witnesses.len(), 1);

    // Relevance considers every admitted pin before paging. The claim mentions
    // 60 twice, once in each field. A tie preserves the original pin order.
    query.order = EvidenceOrder::Relevance;
    assert!(!query.valid());
    query.text = Some("60".into());
    let ranked = lookup(&query, 103, false).unwrap();
    assert_eq!(ranked.rows.len(), 2);
    assert_eq!(ranked.rows[0].receipt, claim);
    assert_eq!(ranked.rows[1].receipt, first);
    assert!(lookup(&query, 103, true).unwrap().rows.is_empty());
    query.text = Some("60 SECONDS".into());
    let tied = lookup(&query, 103, false).unwrap();
    assert_eq!(tied.rows.len(), 2);
    assert_eq!(tied.rows[0].receipt, first);
    assert_eq!(tied.rows[1].receipt, claim);
    query.text = Some("Latercanary".into());
    assert!(lookup(&query, 103, false).unwrap().rows.is_empty());

    // The filter skips both observations. Follow the offset even on an empty page.
    query.order = EvidenceOrder::Pins;
    query.text = Some("RESUME".into());
    query.links_to = Some(EvidenceLink {
        observation: first.reference.clone(),
        relation: Some(Relation::Supports),
    });
    let empty = lookup(&query, 104, false).unwrap();
    assert!(empty.rows.is_empty());
    query.offset = empty.next_offset.unwrap();
    let matched = lookup(&query, 105, false).unwrap();
    assert_eq!(matched.next_offset, None);
    assert_eq!(matched.rows.len(), 1);
    assert_eq!(matched.rows[0].receipt, claim);
    assert_eq!(matched.rows[0].witnesses, page.rows[0].witnesses);

    // spec[verify field.agents.visibility+2]
    // The third pin is the only match. Ranked results begin with it, but
    // the continuation depends on the number of pins, even for an empty page.
    query.order = EvidenceOrder::Relevance;
    query.offset = 0;
    let ranked = lookup(&query, 105, false).unwrap();
    assert_eq!(ranked.rows, matched.rows);
    assert_eq!(ranked.next_offset, empty.next_offset);
    assert!(lookup(&query, 105, true).unwrap().rows.is_empty());
    query.offset = ranked.next_offset.unwrap();
    let tail = lookup(&query, 105, false).unwrap();
    assert!(tail.rows.is_empty());
    assert_eq!(tail.next_offset, None);

    query.order = EvidenceOrder::Pins;
    query.links_to.as_mut().unwrap().observation = later.reference;
    assert!(lookup(&query, 105, false).unwrap().rows.is_empty());
    query.links_to.as_mut().unwrap().observation = first.reference;
    query.links_to.as_mut().unwrap().relation = Some(Relation::Challenges);
    assert!(lookup(&query, 105, false).unwrap().rows.is_empty());
    query.links_to.as_mut().unwrap().relation = Some(Relation::Supports);

    // A protected premise also hides the linked claim.
    assert!(lookup(&query, 106, true).unwrap().rows.is_empty());
    query.purpose = Some("Publish the guide".into());
    assert!(lookup(&query, 107, false).is_none());
    query.purpose = Some(PURPOSE.into());
    let attempted = assertion("second", "observation/second", observed("Another run"));
    assert_eq!(
        db.write_field_memory(HOST, Some(&run), &attempted, || 108, &allow)
            .unwrap(),
        MemoryWriteResult::Unavailable
    );
    if revoke {
        assert!(db.revoke_field_memory(HOST, PROJECT, &run).unwrap());
        assert!(lookup(&query, 109, false).is_none());
        assert!(!db.grant_field_memory(HOST, &grant, || 110, &allow).unwrap());
    } else {
        assert_eq!(lookup(&query, 189, false).unwrap().rows.len(), 1);
        assert!(lookup(&query, 190, false).is_none());
    }
    assert!(guide.find("Fieldcanary").is_empty());
    assert!(guide.find("Latercanary").is_empty());
}

// spec[ref field.memory.record]
// Vary both sides of the guide's claim. Use distinct saved observations so
// an invalid reference or a duplicate cannot stand in for the count limit.
fn check_evidence_limit(observation: &MemoryWrite, claim: &MemoryWrite) {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let save = |request: &MemoryWrite| {
        db.write_field_memory(HOST, None, request, || 100, &|_| Ok(true))
            .unwrap()
    };
    let observations: Vec<_> = (0..9)
        .map(|i| {
            let row = MemoryWrite {
                reference: format!("observation/build-{i}"),
                operation_id: format!("build-{i}"),
                ..observation.clone()
            };
            let MemoryWriteResult::Saved { receipt } = save(&row) else {
                panic!("Expected a saved observation");
            };
            receipt.reference
        })
        .collect();

    for total in 0..=observations.len() {
        for support in 0..=total {
            let mut request = claim.clone();
            request.operation_id = format!("review-{total}-{support}");
            request.reference = format!("claim/{}", request.operation_id);
            let MemoryBody::Claim { evidence, .. } = &mut request.body else {
                panic!("Expected a claim from the guide");
            };
            *evidence = observations[..total]
                .iter()
                .enumerate()
                .map(|(i, observation)| MemoryEdge {
                    observation: observation.clone(),
                    relation: if i < support {
                        Relation::Supports
                    } else {
                        Relation::Challenges
                    },
                })
                .collect();
            assert_eq!(
                evidence
                    .iter()
                    .filter(|edge| edge.relation == Relation::Supports)
                    .count(),
                support
            );
            let result = save(&request);
            if (1..=8).contains(&total) {
                let MemoryWriteResult::Saved { receipt } = result else {
                    panic!("{total} observations, {support} supporting: {result:?}");
                };
                let query = MemoryRead {
                    reference: receipt.reference,
                    project: request.project.clone(),
                    purpose: None,
                    known_through: None,
                    effective_at: None,
                };
                let stored = db
                    .read_field_memory(HOST, None, &query, || 100, &|_| Ok(true))
                    .unwrap()
                    .expect("Expected the saved claim");
                assert_eq!(stored.body, request.body);
            } else {
                assert_eq!(result, MemoryWriteResult::Unavailable);
            }
        }
    }
}

// spec[ref field.memory.record]
// Decode the two published requests as data. Never run a guide command or
// send a write to the person's host.
fn guide_writes() {
    use MemoryWriteResult::{Conflict, Saved};
    let guide = include_str!("../../../docs/field-memory.md").replace("\r\n", "\n");
    let [observation, claim]: [MemoryWrite; 2] = guide
        .split("```sh\nvapor field memory write --stdin <<'JSON'\n")
        .skip(1)
        .map(|block| {
            let (body, _) = block
                .split_once("\nJSON\n```\n")
                .expect("Missing JSON terminator");
            assert!(body.len() < 32 * 1024);
            let Some(MemoryAction::Write(write)) = MemoryAction::decode("write", body.as_bytes())
            else {
                panic!("Invalid Field write in the guide");
            };
            write
        })
        .collect::<Vec<_>>()
        .try_into()
        .expect("Expected an observation and a claim");
    check_evidence_limit(&observation, &claim);
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let write = |request: &MemoryWrite, at| {
        db.write_field_memory(HOST, None, request, || at, &|_| Ok(true))
            .unwrap()
    };
    let save = |request: &MemoryWrite, at| {
        let Saved { receipt } = write(request, at) else {
            panic!("Field rejected a guide write");
        };
        receipt
    };
    let first = save(&observation, 100);
    assert_eq!(first.reference, "observation/linux-check#r1");
    assert_eq!(save(&observation, 101), first);
    let MemoryBody::Claim { evidence, .. } = &claim.body else {
        panic!("Expected the second write to record a claim");
    };
    assert_eq!(
        evidence,
        &[MemoryEdge {
            observation: first.reference.clone(),
            relation: Relation::Supports,
        }]
    );
    let duplicate = MemoryWrite {
        operation_id: observation.operation_id.clone(),
        ..claim.clone()
    };
    assert_eq!(write(&duplicate, 102), Conflict { current: None });
    let second = save(&claim, 103);
    assert_eq!(second.reference, "claim/first-exercise#r1");
    assert_eq!(save(&claim, 104), second);

    let mut correction = MemoryWrite {
        operation_id: "add-version".into(),
        body: MemoryBody::Observation {
            text: "Lantern played on Linux with sound pack 2.".into(),
            source: MemorySource::Firsthand,
        },
        ..observation
    };
    assert_eq!(
        write(&correction, 105),
        Conflict {
            current: Some(first.reference)
        }
    );
    correction.expected_revision = 1;
    assert_eq!(
        save(&correction, 106).reference,
        "observation/linux-check#r2"
    );
    let withdrawal = MemoryWrite {
        operation_id: "withdraw".into(),
        expected_revision: 2,
        body: MemoryBody::Withdraw {
            reason: "The shell ran a local alias.".into(),
        },
        ..correction
    };
    assert_eq!(
        save(&withdrawal, 107).reference,
        "observation/linux-check#r3"
    );
    assert_eq!(save(&claim, 108), second);
}

fn main() {
    guide_writes();
    overlapping_watches();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let reviews = seed(dir);
    let source = dir.join("defaults.json");
    let doc = dir.join("guide.md");
    let review_file = dir.join(REVIEWS);
    let mut guide = Guide::empty();
    assert!(guide.refresh(dir).unwrap().is_empty());
    assert_eq!(guide.passages.len(), 2);
    let first = guide.citations("Falcon")[0].clone();
    let iris = guide.citations("Iris")[0].clone();
    assert_eq!(guide.nearest(&first.text), &first);
    assert!(guide.find("Outsidecanary").is_empty());
    assert!(
        guide
            .index
            .query(&SearchQuery::new("Falcon"), None, 10, HOST)
            .unwrap()
            .hits
            .is_empty()
    );
    field(&guide, true);

    // A missing verdict in the export cannot borrow a successful scan.
    let id = format!("chunk/{}@{HOST}", first.key);
    guide.passages.get_mut(&id).unwrap()[0].assessment = None;
    assert!(guide.citations("Falcon").is_empty());

    fs::write(&doc, format!("\n\n{GUIDE}")).unwrap();
    assert!(guide.refresh(dir).unwrap().is_empty());
    let moved = guide.citations("Falcon")[0].clone();
    assert_eq!(guide.embedded, 2);
    assert_eq!(first.key, moved.key);
    assert_eq!(first.start_line + 2, moved.start_line);
    assert_eq!(first.end_line + 2, moved.end_line);
    assert_eq!(first.fingerprint, moved.fingerprint);
    println!(
        "Moved guide.md from line {} to {} with the same text key.",
        first.start_line, moved.start_line
    );

    fs::write(&source, DEFAULTS.replace("60", "90")).unwrap();
    let pending = guide.refresh(dir).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"], "guide.resume");
    assert_eq!(pending[0]["sourceFindings"][0]["index"], 0);
    assert_eq!(
        pending[0]["sourceFindings"][0]["problem"],
        "unexpected JSON value"
    );
    let failed = guide.find("Falcon")[0];
    assert_eq!(guide.embedded, 2);
    assert_eq!(guide.nearest(&first.text), failed);
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.key, moved.key);
    assert_ne!(failed.fingerprint, moved.fingerprint);
    assert!(guide.find("Iris")[0].current());
    assert!(guide.citations("Iris").is_empty());
    assert!(guide.citations("Falcon").is_empty());
    field(&guide, false);
    println!(
        "Changed the delay to 90 seconds. Search found the old text for repair and withheld citations."
    );

    fs::write(&source, DEFAULTS).unwrap();
    record(
        dir,
        "guide.resume",
        "contradicted",
        "A synthetic probe reported a different delay.",
    );
    guide.refresh(dir).unwrap();
    let disputed = guide.find("Falcon")[0];
    assert_eq!(disputed.key, moved.key);
    assert_eq!(disputed.fingerprint, moved.fingerprint);
    assert_eq!(disputed.assessment.as_deref(), Some("contradicted"));
    assert!(!disputed.current());

    let mut expired = reviews.clone();
    expired["guide.resume"]["date"] = json!("2000-01-01");
    fs::write(&review_file, expired.to_string()).unwrap();
    let due = guide.refresh(dir).unwrap();
    let overdue = guide.find("Falcon")[0];
    assert_eq!(overdue.key, moved.key);
    assert_eq!(overdue.fingerprint, moved.fingerprint);
    assert_eq!(overdue.assessment.as_deref(), Some("supported"));
    assert_eq!(overdue.status, "review");
    assert!(!overdue.current());
    assert_eq!(due[0]["reasons"], json!(["review due"]));

    let mut missing = reviews.clone();
    missing.as_object_mut().unwrap().remove("guide.palette");
    fs::write(&review_file, missing.to_string()).unwrap();
    let absent = guide.refresh(dir).unwrap();
    assert_eq!(absent[0]["id"], "guide.palette");
    let unreviewed = guide.find("Iris")[0];
    assert_eq!(unreviewed.status, "ok");
    assert_eq!(unreviewed.assessment, None);
    assert!(!unreviewed.current());

    // Restore the unrelated review between commands. A later success
    // must never authorize an earlier export from an incomplete registry.
    let mut interrupted = Guide::empty();
    let mut reads = 0;
    let refresh = interrupted.refresh_from(|args| {
        let out = cli(dir, args);
        reads += 1;
        if reads == 1 {
            fs::write(&review_file, reviews.to_string()).unwrap();
        }
        out
    });
    assert!(interrupted.citations("Falcon").is_empty());
    assert!(refresh.is_none());
    assert!(interrupted.find("Iris").is_empty());
    let mut calls = 0;
    let ready = interrupted.refresh_from(|args| {
        calls += 1;
        cli(dir, args)
    });
    assert!(ready.unwrap().is_empty());
    assert_eq!(calls, 1);
    assert_eq!(interrupted.citations("Falcon").len(), 1);

    // Refuse even a successful response if a row contradicts the contract.
    let invalid = interrupted.refresh_from(|args| {
        let mut out = cli(dir, args);
        let mut rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
        rows[0]["assessment"] = Value::Null;
        out.stdout = serde_json::to_vec(&rows).unwrap();
        out
    });
    assert!(invalid.is_none());
    assert!(interrupted.find("Falcon").is_empty());

    fs::write(
        &doc,
        format!("{GUIDE}\n<!-- claim[guide.resume] -->\n{}\n", first.text)
            .replace("Falcon", "Oriole"),
    )
    .unwrap();
    guide.refresh(dir).unwrap();
    let copies = guide.find("Oriole");
    assert_eq!(guide.embedded, 3);
    assert_eq!(copies.len(), 2);
    assert_ne!(copies[0].start_line, copies[1].start_line);
    assert_eq!(copies[0].key, copies[1].key);
    assert_eq!(guide.passages.len(), 2);

    fs::write(&doc, GUIDE.replace("Falcon", "Kestrel")).unwrap();
    guide.refresh(dir).unwrap();
    assert!(guide.find("Falcon").is_empty());
    assert!(guide.find("Oriole").is_empty());
    assert_eq!(guide.embedded, 4);
    let edit = guide.find("Kestrel")[0];
    assert_ne!(edit.key, first.key);
    assert_eq!(edit.status, "review");
    assert_eq!(guide.nearest(&edit.text), edit);
    assert_eq!(guide.find("Iris")[0], &iris);

    fs::write(&doc, GUIDE).unwrap();
    assert!(guide.refresh(dir).unwrap().is_empty());
    assert_eq!(guide.citations("Falcon")[0], &first);
    fs::write(&review_file, "{").unwrap();
    assert!(guide.refresh(dir).is_none());
    assert!(guide.find("Falcon").is_empty());
    assert!(guide.citations("Falcon").is_empty());
    println!(
        "A Mission pass found one witness. Wrong purpose, protected evidence, expiry, and revocation denied access."
    );
}

// A literal match and a marker can report the same watch. A direct claim
// on the same line and another copy of the text each need their own citation.
fn overlapping_watches() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    seed(dir);
    let path = dir.join("cumulus.json");
    let mut registry: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    registry["claims"]["guide.resume"]["mentions"] = json!(["Falcon resumes"]);
    fs::write(path, registry.to_string()).unwrap();
    let pair = "<!-- watch[guide.resume] -->\nFalcon resumes after 60 seconds.\n";
    let line = "Falcon resumes after 60 seconds.";
    fs::write(
        dir.join("guide.md"),
        format!("{GUIDE}\n{pair}\n{pair}\n{line}\n{line}\n"),
    )
    .unwrap();
    record(
        dir,
        "guide.resume",
        "supported",
        "All three examples use the delay in defaults.json.",
    );
    let mut guide = Guide::empty();
    assert!(guide.refresh(dir).unwrap().is_empty());
    let citations = guide.citations("Falcon");
    let mut lines: Vec<_> = citations.iter().map(|p| p.line).collect();
    lines.sort_unstable();
    assert_eq!(lines, [2, 2, 8, 11, 13, 14]);
    assert_eq!(guide.embedded, 4);
    assert!(guide.refresh(dir).unwrap().is_empty());
    assert_eq!(guide.embedded, 4);

    // A stale key must never return the text of a different embedding.
    let mismatch = guide.refresh_from(|args| {
        let mut out = cli(dir, args);
        let mut rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
        for row in &mut rows {
            if row["path"] == "guide.md" && row["text"] == line {
                row["text"] = json!("Other text.");
            }
        }
        out.stdout = serde_json::to_vec(&rows).unwrap();
        out
    });
    assert!(mismatch.is_none(), "reused a key for different content");
    assert!(guide.find("Falcon").is_empty());

    // Reject a conflicting duplicate even if a valid row came first.
    for (field, value) in [
        ("assessment", Value::Null),
        ("text", json!("Other text.")),
        ("kind", json!("claim")),
        ("scene", json!("finale")),
        ("pointer", json!("/caption")),
        ("context", json!("line")),
        ("extension", json!({"value": 4})),
    ] {
        assert!(guide.refresh(dir).unwrap().is_empty());
        let invalid = guide.refresh_from(|args| {
            let mut out = cli(dir, args);
            let mut rows: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
            let mut duplicate = rows
                .iter()
                .find(|row| row["path"] == "guide.md" && row["startLine"] == 8)
                .unwrap()
                .clone();
            assert_ne!(duplicate.get(field), Some(&value));
            duplicate[field] = value.clone();
            rows.push(duplicate);
            out.stdout = serde_json::to_vec(&rows).unwrap();
            out
        });
        assert!(invalid.is_none(), "accepted a conflicting {field}");
        assert!(guide.find("Falcon").is_empty());
        assert!(guide.passages.is_empty());
    }
}

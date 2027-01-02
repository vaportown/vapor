// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Cache account catalogs for the picker. A summary asks the account's own CLI again.
use super::*;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{LazyLock, Mutex};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Program {
    path: PathBuf,
    version: vapor_os::process::ProgramVersion,
}

impl Program {
    pub(super) fn inspect(bin: &Path) -> Result<Self, String> {
        let path = bin
            .canonicalize()
            .map_err(|_| "Cannot find the client program")?;
        let meta = path
            .metadata()
            .map_err(|_| "Cannot inspect the client program")?;
        let version =
            vapor_os::process::program_version(&meta).ok_or("The client is not executable")?;
        Ok(Self { path, version })
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    program: Program,
    profile: String,
    profile_key: String,
    account: AccountId,
    provider: ProviderKind,
}

pub(super) struct Catalog {
    pub(super) offers: Vec<Offer>,
    pub(super) claude_meter: Option<ClaudeMeter>,
    pub(super) program: Program,
    pub(super) profile_key: String,
}

type Read = Result<Catalog, String>;
type Job<'a> = (PathBuf, &'a AccountRecord);
type Answer<'a> = (PathBuf, &'a AccountRecord, Read);
type Cache = BTreeMap<Key, (Instant, Vec<Offer>)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));
const PARALLEL: usize = 4;
const MAX_JOBS: usize = 256;
const TTL: Duration = Duration::from_secs(60);

fn read(
    home: &Path,
    bin: &Path,
    a: &AccountRecord,
    check: SummaryCheck,
    deadline: Instant,
) -> Read {
    let mut key = Key {
        program: Program::inspect(bin)?,
        profile: a.config_dir.clone().unwrap_or_default(),
        profile_key: binding_key(a).ok_or("Cannot identify the harness configuration folder")?,
        account: a.id.clone(),
        provider: a.provider,
    };
    let within = if a.provider == ProviderKind::Grok {
        crate::grok::CHECK_WITHIN
    } else {
        PROBE_TIMEOUT
    };
    let deadline = deadline.min(Instant::now() + within);
    for attempt in 0..2 {
        let stamp = Instant::now();
        if stamp >= deadline {
            break;
        }
        if check == SummaryCheck::Preview
            && attempt == 0
            && let Ok(cache) = CACHE.lock()
            && let Some((time, offers)) = cache.get(&key)
            && stamp.saturating_duration_since(*time) < TTL
            && !offers.is_empty()
        {
            return Ok(Catalog {
                offers: offers.clone(),
                claude_meter: None,
                program: key.program,
                profile_key: key.profile_key,
            });
        }
        let result = probe(bin, home, a, deadline);
        if binding_key(a).as_ref() != Some(&key.profile_key) {
            return Err("The harness configuration folder changed during discovery".into());
        }
        let current = Program::inspect(bin)?;
        if current != key.program {
            // Discard even a successful result. Retry one atomic upgrade inside
            // the original time budget, without invoking a second installer.
            key.program = current;
            continue;
        }
        let profile_key = key.profile_key.clone();
        if let Ok(mut cache) = CACHE.lock() {
            cache.retain(|_, (time, _)| stamp.saturating_duration_since(*time) < TTL);
            if cache.get(&key).is_none_or(|(time, _)| *time <= stamp) {
                cache.remove(&key);
                if cache.len() >= 256 {
                    cache.pop_first();
                }
                // Empty rows are watermarks only. An older, slower preview cannot
                // put an offer back after a newer probe withdrew it or failed.
                cache.insert(
                    key,
                    (
                        stamp,
                        result
                            .as_ref()
                            .map(|(offers, _)| offers.clone())
                            .unwrap_or_default(),
                    ),
                );
            }
        }
        let (offers, claude_meter) = result?;
        return Ok(Catalog {
            offers,
            claude_meter,
            program: current,
            profile_key,
        });
    }
    Err("The client did not stay at one version during model discovery".into())
}

pub(super) fn probe_all<'a>(
    home: &Path,
    jobs: Vec<Job<'a>>,
    check: SummaryCheck,
) -> Result<Vec<Answer<'a>>, String> {
    if jobs.len() > MAX_JOBS {
        return Err(format!(
            "Model discovery supports up to {MAX_JOBS} harnesses"
        ));
    }
    let within = if jobs.iter().any(|(_, a)| a.provider == ProviderKind::Grok) {
        crate::grok::CHECK_WITHIN
    } else {
        Duration::from_secs(20)
    };
    let deadline = Instant::now() + within;
    let total = jobs.len();
    let queue = Mutex::new(jobs.into_iter().enumerate().collect::<VecDeque<_>>());
    let collected = Mutex::new(Vec::with_capacity(total));
    std::thread::scope(|scope| {
        for _ in 0..total.min(PARALLEL) {
            scope.spawn(|| {
                while let Some((index, (bin, acct))) = {
                    let mut q = queue.lock().unwrap();
                    q.pop_front()
                } {
                    let value = if Instant::now() < deadline {
                        read(home, &bin, acct, check, deadline)
                    } else {
                        Err("Model discovery deadline reached".into())
                    };
                    collected.lock().unwrap().push((index, (bin, acct, value)));
                }
            });
        }
    });
    let mut records = collected.into_inner().unwrap();
    records.sort_unstable_by_key(|r| r.0);
    Ok(records.into_iter().map(|(_, r)| r).collect())
}

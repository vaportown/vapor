//! Cache account catalogs for previews. A launch asks the account's own CLI again.
use super::*;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{LazyLock, Mutex};

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    binary: PathBuf,
    modified: SystemTime,
    length: u64,
    cwd: PathBuf,
    profile: String,
    profile_key: String,
    account: AccountId,
}

type Read = Result<Vec<Offer>, String>;
type Job<'a> = (PathBuf, &'a AccountRecord);
type Answer<'a> = (PathBuf, &'a AccountRecord, Read);
type Cache = BTreeMap<Key, (Instant, Read)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));
const PARALLEL: usize = 4;

fn read(
    home: &Path,
    cwd: &Path,
    bin: &Path,
    a: &AccountRecord,
    fresh: bool,
    deadline: Instant,
) -> Read {
    let binary = bin.canonicalize().map_err(|e| e.to_string())?;
    let meta = binary.metadata().map_err(|e| e.to_string())?;
    let key = Key {
        binary,
        modified: meta.modified().map_err(|e| e.to_string())?,
        length: meta.len(),
        cwd: cwd.into(),
        profile: a.config_dir.clone().unwrap_or_default(),
        profile_key: a
            .config_dir
            .as_deref()
            .and_then(|p| trail::profile_key(Path::new(p)))
            .ok_or("Cannot identify account profile")?,
        account: a.id.clone(),
    };
    let stamp = Instant::now();
    if !fresh
        && let Ok(cache) = CACHE.lock()
        && let Some((time, value)) = cache.get(&key)
        && stamp.saturating_duration_since(*time) < ttl(value)
    {
        return value.clone();
    }
    let mut result = probe(
        bin,
        home,
        cwd,
        a,
        deadline.min(Instant::now() + PROBE_TIMEOUT),
    );
    if a.config_dir
        .as_deref()
        .and_then(|p| trail::profile_key(Path::new(p)))
        .as_ref()
        != Some(&key.profile_key)
        || bin.canonicalize().ok().as_ref() != Some(&key.binary)
        || !bin
            .metadata()
            .is_ok_and(|m| m.len() == key.length && m.modified().ok() == Some(key.modified))
    {
        result = Err("Provider installation or account profile changed during discovery".into());
    }
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|_, (time, v)| stamp.saturating_duration_since(*time) < ttl(v));
        if cache.len() >= 256 {
            cache.pop_first();
        }
        cache.insert(key, (stamp, result.clone()));
    }
    result
}

fn ttl(value: &Read) -> Duration {
    if value.is_ok() {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(5)
    }
}

pub(super) fn probe_all<'a>(
    home: &Path,
    cwd: &Path,
    jobs: Vec<Job<'a>>,
    fresh: bool,
) -> Result<Vec<Answer<'a>>, String> {
    if jobs.len() > 256 {
        return Err("Model discovery supports up to 256 enrolled accounts".into());
    }
    let deadline = Instant::now() + Duration::from_secs(20);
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
                        read(home, cwd, &bin, acct, fresh, deadline)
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

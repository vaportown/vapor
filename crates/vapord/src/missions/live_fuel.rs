// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Watch only the host's unsettled passes. A priced crossing signals the
//! existing wrapper. Exit and a final receipt still own settlement.

use super::{DaemonState, Duration, FsPath, MissionRun, Reading, mission_receipts, price};
use futures_util::{StreamExt, stream};
use std::collections::HashMap;
use std::time::{Instant, SystemTime};
use vapor_proto::LeaseToken;

type Sources = Vec<(LeaseToken, mission_receipts::Source)>;

fn sources(home: &FsPath, run: &str) -> Option<Sources> {
    let mut records = mission_receipts::sources(home, run).ok()??;
    records.sort_by_key(|entry| entry.0.0);
    Some(records)
}

#[derive(PartialEq)]
struct SourceVersion {
    lease: LeaseToken,
    bytes: u64,
    modified: Option<SystemTime>,
    changed: Option<(i64, i64)>,
    identity: Option<(u64, u64)>,
}

struct Sample {
    files: Vec<SourceVersion>,
    checked: Instant,
}

impl Sample {
    // File metadata only schedules work. Trail must price every segment.
    // Also recheck quiet roots for worker transcripts and delayed prices.
    fn due(&mut self, records: &Sources, now: Instant) -> bool {
        let files = records
            .iter()
            .map(|(token, source)| {
                let file = source.path.symlink_metadata().ok();
                SourceVersion {
                    lease: *token,
                    bytes: file.as_ref().map_or(0, |m| m.len()),
                    modified: file.as_ref().and_then(|m| m.modified().ok()),
                    changed: file
                        .as_ref()
                        .and_then(vapor_os::private_file::file_change_time),
                    identity: file
                        .as_ref()
                        .and_then(vapor_os::private_file::file_identity),
                }
            })
            .collect::<Vec<_>>();
        if self.files == files && now.duration_since(self.checked) < Duration::from_secs(15) {
            return false;
        }
        self.files = files;
        self.checked = now;
        true
    }
}

// spec[impl mission.fuel.stop]
async fn check(state: &DaemonState, run: MissionRun, records: Sources) -> Result<(), String> {
    let inputs = records
        .iter()
        .map(|(_, source)| source.clone())
        .collect::<Vec<_>>();
    let Some(charge) = price(&run, &inputs, Reading::Live).await else {
        return Ok(());
    };
    // A new lease or ambiguous transcript invalidates an in-flight quote.
    // Recheck the current budget after the asynchronous price lookup.
    let state = state.clone();
    crate::blocking::run(move || {
        let home = state.effective_home_dir();
        let db = state.vapor_store().map_err(|e| e.to_string())?;
        if sources(&home, &run.id).as_ref() == Some(&records)
            && db.mission_request_fuel_stop(
                &state.host_id().0,
                &run.id,
                &charge,
                DaemonState::now_secs(),
            )?
        {
            mission_receipts::request_fuel_stop(&home, &run.id).map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Default)]
struct Scan {
    live: bool,
    seen: HashMap<String, Sample>,
    pending: Vec<(MissionRun, Sources)>,
}

fn scan(state: &DaemonState, mut prior: HashMap<String, Sample>) -> Result<Scan, String> {
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let host = &state.host_id().0;
    let home = state.effective_home_dir();
    let runs = db.mission_live_passes(host)?;
    let mut scan = Scan {
        live: !runs.is_empty(),
        ..Scan::default()
    };
    for (run, stopping) in runs {
        if mission_receipts::finished(&home, &run.id).is_some() {
            continue;
        }
        if stopping {
            // The host may have restarted after recording the crossing and
            // before publishing the stop. A new quote could miss the crossing.
            if let Err(error) = mission_receipts::request_fuel_stop(&home, &run.id) {
                eprintln!("vapord: cannot deliver a Mission fuel stop: {error}");
            }
            continue;
        }
        let Some(records) = sources(&home, &run.id) else {
            continue;
        };
        let now = Instant::now();
        let mut sample = prior.remove(&run.id).unwrap_or_else(|| Sample {
            files: Vec::new(),
            checked: now,
        });
        let due = sample.due(&records, now);
        scan.seen.insert(run.id.clone(), sample);
        if due {
            scan.pending.push((run, records));
        }
    }
    Ok(scan)
}

pub(super) async fn watch(state: &DaemonState) {
    let mut seen = HashMap::new();
    loop {
        let reader = state.clone();
        let prior = std::mem::take(&mut seen);
        let result = crate::blocking::run(move || scan(&reader, prior))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
        let batch = match result {
            Ok(batch) => batch,
            Err(error) => {
                eprintln!("vapord: cannot read active Mission passes: {error}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        if !batch.live {
            state.mission_meter().notified().await;
            continue;
        }
        seen = batch.seen;
        let mut jobs = stream::iter(batch.pending)
            .map(|(run, records)| check(state, run, records))
            .buffer_unordered(2);
        while let Some(result) = jobs.next().await {
            if let Err(error) = result {
                eprintln!("vapord: cannot check a Mission's fuel: {error}");
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_each_complete_source_change_and_recheck_quiet_sources() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let run = "mission-1234567890abcdef1234567890abcdef";
        mission_receipts::prepare(home, run).unwrap();
        let mut source = mission_receipts::Source {
            id: "first".into(),
            path: home.join("turn"),
            harness: "claude".into(),
        };
        let now = Instant::now();
        let mut sample = Sample {
            files: Vec::new(),
            checked: now,
        };
        let records = || sources(home, run);
        assert!(records().is_none());
        mission_receipts::start_segment(home, run, LeaseToken(2)).unwrap();
        assert!(records().is_none());
        mission_receipts::observe(home, run, LeaseToken(2), &source).unwrap();
        let first = records().unwrap();
        assert!(sample.due(&first, now));
        std::fs::write(&source.path, "turn").unwrap();
        assert!(sample.due(&first, now));
        let file = std::fs::File::options()
            .write(true)
            .open(&source.path)
            .unwrap();
        let before = file.metadata().unwrap();
        std::fs::write(&source.path, "more").unwrap();
        file.set_modified(before.modified().unwrap()).unwrap();
        let after = file.metadata().unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        let changed = vapor_os::private_file::file_change_time;
        assert_eq!(sample.due(&first, now), changed(&before) != changed(&after));
        assert!(!sample.due(&first, now));
        assert!(!sample.due(&first, now + Duration::from_secs(14)));
        assert!(sample.due(&first, now + Duration::from_secs(15)));
        mission_receipts::start_segment(home, run, LeaseToken(1)).unwrap();
        assert!(records().is_none());
        source.id = "second".into();
        source.path = home.join("another");
        mission_receipts::observe(home, run, LeaseToken(1), &source).unwrap();
        let both = records().unwrap();
        assert_eq!(both[0].0, LeaseToken(1));
        assert_eq!(&both[1..], &first);
        assert!(sample.due(&both, now + Duration::from_secs(16)));
        mission_receipts::observe(home, run, LeaseToken(2), &source).unwrap();
        assert!(
            records().is_none(),
            "an ambiguous lease invalidates the quote"
        );
    }
}

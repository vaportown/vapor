// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One local machine observation. Callers reuse a snapshot for every session on the host.
//! Rates use differences over a monotonic interval and never generate network traffic.
use serde::Serialize;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[derive(Clone, Default, Debug, Serialize)]
pub struct HostHealth {
    pub version: u8,
    pub observed_at_unix_ms: Option<u64>,
    pub interval_ms: u64,
    pub cpu_busy_basis_points: Option<u16>,
    pub memory_total_bytes: Option<u64>,
    pub memory_free_bytes: Option<u64>,
    /// Some operating systems also estimate how much can be allocated without swapping.
    pub memory_available_bytes: Option<u64>,
    pub root_filesystem: Option<DiskSpace>,
    pub vapor_data_filesystem: Option<DataFilesystem>,
    pub network: Option<InterfaceTraffic>,
    pub power: Power,
    pub cpu_temperature_millicelsius: Option<i64>,
    pub thermal_pressure: Option<ThermalPressure>,
    pub input_idle_seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ThermalPressure {
    Nominal,
    Fair,
    Serious,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataLocation {
    ExistingDirectory,
    ExistingAncestor,
}

#[derive(Clone, Debug, Serialize)]
pub struct DataFilesystem {
    pub location: DataLocation,
    #[serde(flatten)]
    pub space: DiskSpace,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiskSpace {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Power {
    pub external_power: Option<bool>,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    /// Battery-side power while charging, in milliwatts.
    pub charging_milliwatts: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct InterfaceTraffic {
    pub interface_index: u32,
    pub receive_bytes_per_second: u64,
    pub transmit_bytes_per_second: u64,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    cpu: Option<[u64; 8]>, // user, nice, system, idle, I/O wait, IRQ, soft IRQ and stolen ticks
    network: Option<(u32, u64, u64)>, // index, received and transmitted bytes
    network_luid: Option<u64>, // Windows can recycle a numeric interface index.
}

/// A missing rate always carries its cause in a recorded observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RateIssue {
    Unavailable,
    CounterReset,
    InterfaceChanged,
    NoTicks,
    InvalidInterval,
    Overflow,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct RateIssues {
    pub cpu: Option<RateIssue>,
    pub network: Option<RateIssue>,
}

fn cpu_busy(previous: &Counters, current: &Counters) -> Result<u16, RateIssue> {
    let (before, after) = previous
        .cpu
        .zip(current.cpu)
        .ok_or(RateIssue::Unavailable)?;
    let mut total = 0u128;
    let mut busy = 0u128;
    for (index, (first, last)) in before.into_iter().zip(after).enumerate() {
        let delta = u128::from(last.checked_sub(first).ok_or(RateIssue::CounterReset)?);
        total += delta;
        if !matches!(index, 3 | 4) {
            busy += delta;
        }
    }
    u16::try_from(
        (busy * 10_000)
            .checked_div(total)
            .ok_or(RateIssue::NoTicks)?,
    )
    .map_err(|_| RateIssue::Overflow)
}

fn traffic(
    previous: &Counters,
    current: &Counters,
    elapsed: Duration,
) -> Result<InterfaceTraffic, RateIssue> {
    let ((old_index, rx0, tx0), (index, rx1, tx1)) = previous
        .network
        .zip(current.network)
        .ok_or(RateIssue::Unavailable)?;
    if index == 0 || old_index == 0 {
        return Err(RateIssue::Unavailable);
    }
    if index != old_index || previous.network_luid != current.network_luid {
        return Err(RateIssue::InterfaceChanged);
    }
    let rate = |first, last: u64| {
        let delta = last.checked_sub(first).ok_or(RateIssue::CounterReset)?;
        let rate = (u128::from(delta) * 1_000_000_000)
            .checked_div(elapsed.as_nanos())
            .ok_or(RateIssue::InvalidInterval)?;
        u64::try_from(rate).map_err(|_| RateIssue::Overflow)
    };
    Ok(InterfaceTraffic {
        interface_index: index,
        receive_bytes_per_second: rate(rx0, rx1)?,
        transmit_bytes_per_second: rate(tx0, tx1)?,
    })
}

/// Underlying counter values and process clocks are private. Only UTC, measured rates,
/// and explicit continuity failures are presented to consumers.
#[derive(Clone, Debug)]
pub struct Measurement {
    pub started_at_unix_ms: Option<u64>,
    pub sample: HostHealth,
    pub rate_issues: RateIssues,
    started: Instant,
    ended: Instant,
    first: Counters,
    last: Counters,
}

impl Measurement {
    pub fn finished_at(&self) -> Instant {
        self.ended
    }

    pub fn issues_since(&self, previous: &Self) -> RateIssues {
        let elapsed = self.started.saturating_duration_since(previous.ended);
        RateIssues {
            cpu: cpu_busy(&previous.last, &self.first).err(),
            network: traffic(&previous.last, &self.first, elapsed).err(),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn disk(directory: &std::fs::File) -> Option<DiskSpace> {
    use std::os::fd::AsRawFd;
    let mut data = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: fstatvfs initializes this output on success. The directory stays open.
    if unsafe { libc::fstatvfs(directory.as_raw_fd(), data.as_mut_ptr()) } != 0 {
        return None;
    }
    let data = unsafe { data.assume_init() };
    fn bytes(blocks: impl Into<u64>, size: impl Into<u64>) -> Option<u64> {
        blocks.into().checked_mul(size.into())
    }
    let total = bytes(data.f_blocks, data.f_frsize)?;
    let free = bytes(data.f_bfree, data.f_frsize)?;
    let available = bytes(data.f_bavail, data.f_frsize)?;
    (total > 0 && available <= free).then_some(DiskSpace {
        total_bytes: total,
        used_bytes: total.checked_sub(free)?,
        available_bytes: available,
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn open_disk(path: &std::path::Path) -> std::io::Result<Option<DiskSpace>> {
    use std::os::unix::fs::OpenOptionsExt;
    let open = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(path)?;
    Ok(disk(&open))
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn directory_space(path: &std::path::Path) -> Option<DataFilesystem> {
    use std::io::ErrorKind::NotFound;
    if !path.is_absolute() {
        return None;
    }
    // Walk only missing components. A denied, dangling or non-directory target
    // cannot establish which filesystem would actually host Vapor's files.
    for parent in path.ancestors().take(64) {
        match open_disk(parent) {
            Ok(space) => {
                return Some(DataFilesystem {
                    location: if parent == path {
                        DataLocation::ExistingDirectory
                    } else {
                        DataLocation::ExistingAncestor
                    },
                    space: space?,
                });
            }
            Err(e)
                if e.kind() == NotFound
                    && parent
                        .symlink_metadata()
                        .is_err_and(|err| err.kind() == NotFound) => {}
            Err(_) => return None,
        }
    }
    None
}

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows::{self as platform, open_disk};

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    use super::*;
    pub(super) fn counters() -> Counters {
        Counters::default()
    }
    pub(super) fn gauges() -> HostHealth {
        HostHealth::default()
    }
}

const MAX_ACQUISITION: Duration = Duration::from_secs(2);

#[derive(Default)]
struct SampleState {
    last: Option<(Instant, Measurement)>,
    reading: bool,
}

impl SampleState {
    fn finish(&mut self, started: Instant, finished: Instant, value: Option<Measurement>) {
        self.last = value
            .filter(|_| finished.duration_since(started) <= MAX_ACQUISITION)
            .map(|v| (finished, v));
        self.reading = false;
    }
}

#[derive(Default)]
struct Sampler {
    state: Mutex<SampleState>,
    ready: Condvar,
}

impl Sampler {
    fn get(
        self: &Arc<Self>,
        timeout: Duration,
        not_before: Option<Instant>,
        collect: impl FnOnce() -> Measurement + Send + 'static,
    ) -> Option<Measurement> {
        let mut state = self.state.lock().ok()?;
        let fresh = |s: &SampleState| {
            s.last
                .as_ref()
                .filter(|(at, reading)| {
                    at.elapsed() < Duration::from_secs(1)
                        && not_before.is_none_or(|slot| reading.ended >= slot)
                })
                .map(|(_, value)| value.clone())
        };
        if let Some(recent) = fresh(&state) {
            return Some(recent);
        }
        if !state.reading {
            let sampler = Arc::clone(self);
            state.reading = true;
            let started = Instant::now();
            if std::thread::Builder::new()
                .name("host-health".into())
                .spawn(move || {
                    let value =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(collect)).ok();
                    if let Ok(mut state) = sampler.state.lock() {
                        state.finish(started, Instant::now(), value);
                        sampler.ready.notify_all();
                    }
                })
                .is_err()
            {
                state.reading = false;
                return None;
            }
        }
        let (state, _) = self
            .ready
            .wait_timeout_while(state, timeout, |s| s.reading)
            .ok()?;
        fresh(&state)
    }
}

/// Sample the host on demand. Concurrent consumers in this process share one bounded
/// reader and reuse its last second of measurements. No listener or periodic job is created.
pub fn sample() -> Option<HostHealth> {
    read(None).map(|v| v.sample)
}

/// A foreground consumer may require a measurement whose counter window finished
/// on or after its own monotonic slot. All callers use the same process-wide reader.
pub fn read(not_before: Option<Instant>) -> Option<Measurement> {
    static SAMPLER: OnceLock<Arc<Sampler>> = OnceLock::new();
    SAMPLER
        .get_or_init(|| Arc::new(Sampler::default()))
        .get(MAX_ACQUISITION, not_before, collect)
}

pub fn utc_millis() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

fn collect() -> Measurement {
    let first = platform::counters();
    let begin = Instant::now();
    let started_at_unix_ms = utc_millis();
    std::thread::sleep(Duration::from_millis(250));
    let second = platform::counters();
    let ended = Instant::now();
    let observed_at_unix_ms = utc_millis();
    let elapsed = ended.duration_since(begin);
    let cpu = cpu_busy(&first, &second);
    let network = traffic(&first, &second, elapsed);
    let rate_issues = RateIssues {
        cpu: cpu.as_ref().err().copied(),
        network: network.as_ref().err().copied(),
    };
    let mut sample = platform::gauges();
    sample.version = 1;
    sample.observed_at_unix_ms = observed_at_unix_ms;
    sample.interval_ms = elapsed.as_millis().try_into().unwrap_or(u64::MAX);
    sample.cpu_busy_basis_points = cpu.ok();
    sample.network = network.ok();
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let root = Some(std::path::PathBuf::from("/"));
        #[cfg(windows)]
        let root = windows::system_directory();
        sample.root_filesystem = root.as_deref().and_then(directory_space).map(|v| v.space);
        let data = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .filter(|home| home.is_absolute())
            .map(|home| crate::paths::default_vapor_db_path(&home));
        sample.vapor_data_filesystem = data.as_deref().and_then(|db| directory_space(db.parent()?));
    }
    Measurement {
        started_at_unix_ms,
        sample,
        rate_issues,
        started: begin,
        ended,
        first,
        last: second,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reading() -> Measurement {
        let now = Instant::now();
        Measurement {
            started_at_unix_ms: Some(0),
            sample: HostHealth {
                cpu_busy_basis_points: Some(123),
                ..HostHealth::default()
            },
            rate_issues: RateIssues::default(),
            started: now,
            ended: now,
            first: Counters::default(),
            last: Counters::default(),
        }
    }

    #[test]
    fn a_delayed_reader_occupies_one_slot_and_all_waiters_share_one_result() {
        use std::sync::mpsc;
        let sampler = Arc::new(Sampler::default());
        let (started, wait_for_start) = mpsc::channel();
        let (finish, wait_for_finish) = mpsc::channel();
        let worker = Arc::clone(&sampler);
        let first = std::thread::spawn(move || {
            worker.get(Duration::from_secs(5), None, move || {
                started.send(()).unwrap();
                wait_for_finish.recv().unwrap();
                reading()
            })
        });
        wait_for_start.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            sampler
                .get(Duration::ZERO, None, || panic!("unexpected second reader"))
                .is_none()
        );
        finish.send(()).unwrap();
        assert_eq!(
            first.join().unwrap().unwrap().sample.cpu_busy_basis_points,
            Some(123)
        );
        assert_eq!(
            sampler
                .get(Duration::ZERO, None, || panic!("unexpected extra reading"))
                .unwrap()
                .sample
                .cpu_busy_basis_points,
            Some(123)
        );
    }

    #[test]
    fn recordings_do_not_replay_a_previous_slot_or_assume_continuity_between_windows() {
        let sampler = Arc::new(Sampler::default());
        let mut prior = reading();
        prior.last.cpu = Some([5, 0, 0, 10, 0, 0, 0, 0]);
        prior.last.network = Some((1, 50, 50));
        prior.last.network_luid = Some(123);
        let slot = prior.ended + Duration::from_millis(1);
        sampler
            .state
            .lock()
            .unwrap()
            .finish(prior.started, prior.ended, Some(prior.clone()));
        let mut next = reading();
        next.started = slot;
        next.ended = slot + Duration::from_millis(250);
        next.first.cpu = Some([4, 0, 0, 11, 0, 0, 0, 0]);
        next.first.network = Some((1, 100, 100));
        next.first.network_luid = Some(124);
        let next = sampler
            .get(Duration::from_secs(2), Some(slot), move || next)
            .unwrap();
        assert!(next.ended >= slot);
        let issues = next.issues_since(&prior);
        assert_eq!(issues.cpu, Some(RateIssue::CounterReset));
        assert_eq!(issues.network, Some(RateIssue::InterfaceChanged));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn data_filesystem_uses_its_own_mount_and_distinguishes_missing_from_dangling() {
        use std::os::unix::fs::symlink;
        use std::path::Path;
        let other = Path::new("/dev");
        let root = directory_space(Path::new("/")).unwrap();
        let direct = directory_space(other).unwrap();
        assert_eq!(direct.location, DataLocation::ExistingDirectory);
        let missing = other.join(format!(
            "vapor-no-directory-{}/first/open",
            std::process::id()
        ));
        let ancestor = directory_space(&missing).unwrap();
        assert_eq!(ancestor.location, DataLocation::ExistingAncestor);
        assert_eq!(ancestor.space.total_bytes, direct.space.total_bytes);
        if root.space.total_bytes != direct.space.total_bytes {
            assert_ne!(ancestor.space.total_bytes, root.space.total_bytes);
        }
        let dir = std::env::temp_dir().join(format!("vapor-data-fs-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        symlink(dir.join("absent"), dir.join("dangling")).unwrap();
        assert!(directory_space(&dir.join("dangling/new")).is_none());
        std::fs::write(dir.join("file"), []).unwrap();
        assert!(directory_space(&dir.join("file")).is_none());
        assert!(directory_space(Path::new("relative")).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_slow_acquisition_cannot_be_served_as_a_new_measurement() {
        let at = Instant::now();
        let mut state = SampleState::default();
        state.finish(at, at + MAX_ACQUISITION, Some(reading()));
        assert!(state.last.is_some());
        state.reading = true;
        state.finish(
            at,
            at + MAX_ACQUISITION + Duration::from_millis(1),
            Some(reading()),
        );
        assert!(state.last.is_none());
        assert!(!state.reading);
    }

    #[test]
    fn measured_rates_distinguish_idle_missing_changed_and_reset_counters() {
        let before = Counters {
            cpu: Some([5, 0, 0, 10, 0, 0, 0, 0]),
            network: Some((4, 10, 20)),
            network_luid: Some(100),
        };
        let mut after = Counters {
            cpu: Some([6, 0, 0, 13, 0, 0, 0, 0]),
            network: Some((4, 15, 20)),
            network_luid: Some(100),
        };
        let quarter = Duration::from_millis(250);
        after.network_luid = Some(101);
        assert_eq!(
            traffic(&before, &after, quarter),
            Err(RateIssue::InterfaceChanged)
        );
        after.network_luid = before.network_luid;
        assert_eq!(cpu_busy(&before, &after), Ok(2500));
        assert_eq!(
            traffic(&before, &after, quarter),
            Ok(InterfaceTraffic {
                interface_index: 4,
                receive_bytes_per_second: 20,
                transmit_bytes_per_second: 0
            })
        );
        assert_eq!(
            traffic(&before, &after, Duration::ZERO),
            Err(RateIssue::InvalidInterval)
        );
        after.network = Some((5, 15, 20));
        assert_eq!(
            traffic(&before, &after, quarter),
            Err(RateIssue::InterfaceChanged)
        );
        after.network = Some((4, 15, 19));
        assert_eq!(
            traffic(&before, &after, quarter),
            Err(RateIssue::CounterReset)
        );
        after.cpu = Some([4, 0, 3, 13, 0, 0, 0, 0]);
        assert_eq!(cpu_busy(&before, &after), Err(RateIssue::CounterReset));
        assert_eq!(cpu_busy(&before, &before), Err(RateIssue::NoTicks));
        assert_eq!(
            traffic(&Counters::default(), &before, quarter),
            Err(RateIssue::Unavailable)
        );
    }
}

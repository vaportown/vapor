// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[cfg(target_os = "linux")]
use super::Counters;
use super::{HostHealth, Power};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

fn read(path: &Path, max: usize) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > max {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn number(path: &Path) -> Option<u64> {
    read(path, 64)?.trim().parse().ok()
}

// proc/stat can contain one line per CPU. Only the bounded first line is needed.
fn cpu(path: &Path) -> Option<[u64; 8]> {
    let mut line = Vec::new();
    use std::io::{BufRead, BufReader};
    BufReader::new(fs::File::open(path).ok()?.take(513))
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.len() > 512 || !line.ends_with(b"\n") {
        return None;
    }
    let mut fields = std::str::from_utf8(&line).ok()?.split_ascii_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let mut ticks = [0u64; 8];
    for (index, tick) in ticks.iter_mut().enumerate() {
        match fields.next() {
            Some(s) => *tick = s.parse().ok()?,
            None if index >= 4 => break,
            None => return None,
        }
    }
    // guest and guest_nice have already been charged to user and nice.
    Some(ticks)
}

fn default_route(table: &str, ipv6: bool) -> Option<&str> {
    let mut best: Option<(u64, &str)> = None;
    let mut tied = false;
    for line in table.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().take(12).collect();
        let (name, metric, flags) = if ipv6 {
            if fields.len() != 10
                || fields[0] != "00000000000000000000000000000000"
                || fields[1] != "00"
                || fields[2] != "00000000000000000000000000000000"
                || fields[3] != "00"
            {
                continue;
            }
            (
                fields[9],
                u64::from_str_radix(fields[5], 16).ok()?,
                fields[8],
            )
        } else {
            if fields.len() < 8 || fields[1] != "00000000" || fields[7] != "00000000" {
                continue;
            }
            (fields[0], fields[6].parse().ok()?, fields[3])
        };
        let flags = u32::from_str_radix(flags, 16).ok()?;
        if flags & 1 == 0 || flags & 0x200 != 0 || name == "lo" || !valid_interface(name) {
            continue;
        }
        match best {
            None => {
                best = Some((metric, name));
            }
            Some((old, _)) if metric < old => {
                best = Some((metric, name));
                tied = false;
            }
            Some((old, other)) if metric == old && name != other => {
                tied = true;
            }
            _ => {}
        }
    }
    if tied { None } else { best.map(|(_, n)| n) }
}

fn valid_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 16
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

fn network(procfs: &Path, sys: &Path) -> Option<(u32, u64, u64)> {
    let ipv4 = read(&procfs.join("net/route"), 64 * 1024);
    let ipv6 = read(&procfs.join("net/ipv6_route"), 64 * 1024);
    let name = ipv4
        .as_deref()
        .and_then(|s| default_route(s, false))
        .or_else(|| ipv6.as_deref().and_then(|s| default_route(s, true)))?;
    let base = sys.join("class/net").join(name);
    let index = number(&base.join("ifindex"))?.try_into().ok()?;
    let rx = number(&base.join("statistics/rx_bytes"))?;
    let tx = number(&base.join("statistics/tx_bytes"))?;
    (index != 0 && number(&base.join("ifindex"))? == u64::from(index)).then_some((index, rx, tx))
}

fn directories(root: &Path) -> Option<Vec<PathBuf>> {
    let paths: Vec<_> = fs::read_dir(root)
        .ok()?
        .take(33)
        .map(|p| p.map(|e| e.path()))
        .collect::<Result<_, _>>()
        .ok()?;
    (paths.len() <= 32).then_some(paths)
}

fn power(sys: &Path) -> Power {
    let mut result = Power::default();
    let Some(paths) = directories(&sys.join("class/power_supply")) else {
        return result;
    };
    let mut batteries = Vec::new();
    let mut online = Vec::new();
    for path in paths {
        if read(&path.join("scope"), 32).is_some_and(|s| s.trim() == "Device") {
            continue;
        }
        let Some(kind) = read(&path.join("type"), 64) else {
            online.push(None);
            continue;
        };
        match kind.trim() {
            "Battery" => {
                if number(&path.join("present")) != Some(0) {
                    batteries.push(path);
                }
            }
            "Mains" | "USB" | "USB_C" | "USB_PD" | "USB_DCP" | "USB_CDP" | "USB_ACA"
            | "USB_PD_DRP" | "Wireless" => online.push(number(&path.join("online"))),
            _ => online.push(None),
        }
    }
    result.external_power = if online.contains(&Some(1)) {
        Some(true)
    } else if !online.is_empty() && online.iter().all(|v| *v == Some(0)) {
        Some(false)
    } else {
        None
    };
    let [battery] = batteries.as_slice() else {
        return result;
    };
    result.battery_percent = number(&battery.join("capacity"))
        .filter(|n| *n <= 100)
        .map(|n| n as u8);
    let status = read(&battery.join("status"), 32);
    result.charging = match status.as_deref().map(str::trim) {
        Some("Charging") => Some(true),
        Some("Full" | "Not charging" | "Discharging") => Some(false),
        _ => None,
    };
    if result.charging == Some(true) {
        let microwatts = number(&battery.join("power_now")).or_else(|| {
            number(&battery.join("current_now"))?
                .checked_mul(number(&battery.join("voltage_now"))?)
                .map(|n| n / 1_000_000)
        });
        result.charging_milliwatts = microwatts.map(|n| n / 1000);
    }
    result
}

fn temperature(sys: &Path) -> Option<i64> {
    // Cooling devices can outnumber thermal zones by hundreds on a large host.
    // Probe the first 32 kernel zone numbers directly without enumerating unrelated entries.
    let root = sys.join("class/thermal");
    (0..32)
        .map(|id| root.join(format!("thermal_zone{id}")))
        .filter(|p| {
            read(&p.join("type"), 64).is_some_and(|s| {
                matches!(
                    s.trim(),
                    "x86_pkg_temp" | "cpu-thermal" | "cpu_thermal" | "cpu-therm"
                )
            })
        })
        .filter_map(|p| read(&p.join("temp"), 64)?.trim().parse::<i64>().ok())
        .filter(|n| (-40_000..=150_000).contains(n))
        .max()
}

fn gauges_at(procfs: &Path, sys: &Path) -> HostHealth {
    let mem = read(&procfs.join("meminfo"), 32 * 1024).unwrap_or_default();
    let bytes = |name: &str| {
        mem.lines().find_map(|line| {
            let mut f = line.split_ascii_whitespace();
            if f.next()? != name {
                return None;
            }
            let n = f.next()?.parse::<u64>().ok()?;
            (f.next() == Some("kB")).then_some(())?;
            n.checked_mul(1024)
        })
    };
    let total = bytes("MemTotal:").filter(|v| *v > 0);
    HostHealth {
        memory_total_bytes: total,
        memory_free_bytes: bytes("MemFree:").filter(|n| total.is_none_or(|t| *n <= t)),
        memory_available_bytes: bytes("MemAvailable:").filter(|n| total.is_none_or(|t| *n <= t)),
        power: power(sys),
        cpu_temperature_millicelsius: temperature(sys),
        ..HostHealth::default()
    }
}

#[cfg(target_os = "linux")]
pub(super) fn counters() -> Counters {
    Counters {
        network_luid: None,
        cpu: cpu(Path::new("/proc/stat")),
        network: network(Path::new("/proc"), Path::new("/sys")),
    }
}
#[cfg(target_os = "linux")]
pub(super) fn gauges() -> HostHealth {
    gauges_at(Path::new("/proc"), Path::new("/sys"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_files_report_units_and_a_single_default_interface_without_making_traffic() {
        let root = std::env::temp_dir().join(format!("vapor-host-gauges-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let put = |path: &str, data: &str| {
            let p = root.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        };
        put("proc/stat", "cpu  10 2 3 100 5 4 3 1 7 1\ncpu0 4\n");
        put(
            "proc/meminfo",
            "MemTotal: 1000 kB\nMemFree: 20 kB\nMemAvailable: 150 kB\n",
        );
        put(
            "proc/net/route",
            "dev0 00000000 01010101 0003 0 0 2 00000000\n",
        );
        put("sys/class/net/dev0/ifindex", "7");
        put("sys/class/net/dev0/statistics/rx_bytes", "100");
        put("sys/class/net/dev0/statistics/tx_bytes", "0");
        put("sys/class/power_supply/ac/type", "Mains\n");
        put("sys/class/power_supply/ac/online", "1");
        for (field, value) in [
            ("type", "Battery"),
            ("status", "Charging"),
            ("capacity", "60"),
            ("current_now", "1500000"),
            ("voltage_now", "12000000"),
        ] {
            put(&format!("sys/class/power_supply/bat/{field}"), value);
        }
        put("sys/class/thermal/thermal_zone0/type", "cpu-thermal");
        put("sys/class/thermal/thermal_zone0/temp", "51000");
        let procfs = root.join("proc");
        let sys = root.join("sys");
        for id in 0..40 {
            fs::create_dir(sys.join(format!("class/thermal/cooling_device{id}"))).unwrap();
        }
        let got = gauges_at(&procfs, &sys);
        assert_eq!(cpu(&procfs.join("stat")), Some([10, 2, 3, 100, 5, 4, 3, 1]));
        assert_eq!(network(&procfs, &sys), Some((7, 100, 0)));
        assert_eq!(got.memory_available_bytes, Some(153600));
        assert_eq!(got.power.external_power, Some(true));
        assert_eq!(got.power.charging_milliwatts, Some(18000));
        assert_eq!(got.cpu_temperature_millicelsius, Some(51000));
        assert_eq!(
            default_route(
                "dev0 00000000 0 1 0 0 5 00000000\ndev1 00000000 0 1 0 0 5 00000000",
                false
            ),
            None
        );
        put("sys/class/power_supply/ac/online", "0");
        assert_eq!(power(&sys).external_power, Some(false));
        put("sys/class/power_supply/mystery/type", "unknown source");
        assert_eq!(power(&sys).external_power, None);
        put("sys/class/power_supply/ac/online", "1");
        assert_eq!(power(&sys).external_power, Some(true));
        put("sys/class/power_supply/second/type", "Battery");
        assert_eq!(power(&sys).battery_percent, None);
        assert_eq!(power(&sys).charging_milliwatts, None);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(network(&procfs, &sys), None);
        assert!(power(&sys).charging.is_none());
    }
}

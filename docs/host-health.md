# Local host health

Run this command on the machine that ran the session. It takes two readings about 250 milliseconds apart, prints a version 1 JSON object, and exits. It works without a running daemon.

```sh
vapor host health --json
```

Suppose `cpu_busy_basis_points` is `6250` and `interval_ms` is `252`. Across all processors, 62.5% of the measured ticks were busy during that quarter second. Use `observed_at_unix_ms` to line up the end of that window with an event on the same host. The sample covers every process on the machine. To check a particular session’s delays or approval outcomes, use [`vapor health`](health.md).

A zero is a measurement. A JSON `null` means the operating system didn’t supply the value, Vapor couldn’t measure it, or the platform has no adapter for it. A route change during a sample, for instance, can make the network rate unavailable.

## Read one sample

| Measurement | How to read it |
| --- | --- |
| CPU | Divide `cpu_busy_basis_points` by 100 for the percentage over `interval_ms`. Linux excludes idle and I/O-wait ticks. macOS and Windows exclude idle ticks. On Windows with multiple processor groups the system clock covers one group, so Vapor leaves the value unavailable. |
| Memory | Physical total and free bytes. On Linux the kernel also estimates bytes available for allocation without swapping. On Windows available physical memory covers all NUMA nodes and can include reclaimable pages. |
| Disk | Compare `root_filesystem` with `vapor_data_filesystem` to see [which volume is filling up](#which-volume-is-filling-up). |
| Network | Receive and transmit bytes per second on one default-route interface. Counters include local traffic on that interface. Reading them sends no traffic. To interpret a change, check the interface index. |
| Power | External power, system battery percentage, and charging status. On macOS and Linux, charging milliwatts describe instantaneous battery-side power when the operating system supplies power or both current and voltage. Windows reports AC line and battery status without watts. |
| Thermal | Linux reports the hottest recognized CPU or package sensor among the first 32 numbered thermal zones, in thousandths of a degree Celsius. macOS reports `nominal`, `fair`, `serious`, or `critical` thermal pressure. |
| Input idle | On macOS with a GUI session, seconds since the most recent hardware input. Vapor measures inactivity without inspecting the event or identifying a person. |

These are adapter details. For available builds, see the [installation guide](../README.md#quickstart).

Vapor prefers an IPv4 default route and falls back to IPv6. Windows looks up reserved documentation addresses in the local routing table and accepts only a default route. A changed Windows interface LUID invalidates the interval even if the numeric index matches. The measured traffic tells you how many bytes moved. The link’s capacity may be much higher.

## Which volume is filling up?

- `root_filesystem` covers the mount containing `/`, or the volume containing the Windows system directory.
- `vapor_data_filesystem` covers the mount backing the current user’s default Vapor database directory (`~/.local/share/vapor`). Check `existing_directory` or, before setup, `existing_ancestor`. An inaccessible directory or a dangling link can leave the measurement null. A custom state path or another workspace can put your data on a different mount.

Both scopes report total, used, and available bytes. Used means total minus free blocks. On APFS that can include sibling volumes in a shared container. Available excludes space reserved from ordinary writers. Windows reads capacity and quota-limited available space from the local volume.

The command uses local system APIs and skips CLI usage telemetry, including its pairing metadata read. Within one process, concurrent callers share one acquisition and can reuse it for one second. Each caller waits up to two seconds. A stalled reader occupies that slot and Vapor discards a late result. The reader keeps no history or periodic job.

## Record a foreground series

To place a delay in a timeline, sample three times, one second apart.

```sh
vapor host health record --count 3 --every-ms 1000
```

Expect three slots numbered 0, 1, and 2. A sample in slot 0 has `between_windows: null` because it has no predecessor. Slot 1 can compare its start counters with the end of slot 0. A one-second interval includes time outside the two quarter-second windows. A spike in that gap could escape both samples.

The command writes newline-delimited JSON to standard output. Redirect it to a local file to keep it. For a minute of readings, choose `--count 60`. Supply 1 to 3,600 slots. The interval defaults to 1,000 ms and accepts 1,000 to 60,000 ms, with a limit of one hour in total. The foreground process keeps the previous reading in memory. It doesn’t enumerate sessions, create a database, or install a repeating job.

Each line has a zero-based `slot`, the requested `every_ms`, and a `kind`. A `sample` contains the one-shot schema plus `started_at_unix_ms`. Its CPU and network values cover only the window from that instant through `sample.observed_at_unix_ms`, typically about 250 ms. Vapor reads the other gauges after those counters. Compare the timestamps with events from the same host. The last update can precede the end of a session.

The `rate_issues` fields explain an unavailable CPU or network rate, including `counter_reset`, `interface_changed`, `no_ticks`, and `unavailable`. Null means that rate was measured, including a genuine zero. `between_windows` applies the same checks to the previous end and current start counters. It is absent as evidence across a gap (JSON null). Matching endpoints cannot establish what happened between samples.

A `gap` gives its first slot, affected `slots`, UTC detection time when available, and a reason. The recorder coalesces missed slots after a delay, including a blocked output consumer. An unavailable reader, a rate window ending past its slot, unavailable UTC, a backward clock, or UTC elapsed time differing from monotonic elapsed time by more than a second also separates samples. The next reading starts a fresh comparison.

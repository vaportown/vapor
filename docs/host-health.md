# Local host health

To compare host activity with session delays and approval outcomes, run [`vapor health`](health.md).

Run `vapor host health --json` on the machine you want to observe. It returns one version 1 JSON object. `observed_at_unix_ms` timestamps the observation for comparison with session events. The sample describes activity across the whole host. A coincident spike alone cannot attribute work to a session.

| Measurement | How to read it |
| --- | --- |
| CPU | `cpu_busy_basis_points` is the share of aggregate CPU ticks spent busy over `interval_ms`. Divide by 100 for percent. Linux excludes idle and I/O-wait ticks. macOS and Windows exclude idle ticks. Windows with multiple processor groups leaves CPU unavailable because its system clock reads one group. |
| Memory | Physical total and free bytes. Linux also reports the kernel's estimate of bytes available for allocation without swapping. Windows reports available physical memory across all NUMA nodes, which can include reclaimable pages. |
| Disk | `root_filesystem` describes the mount containing `/`, or the volume containing the Windows system directory. `vapor_data_filesystem` separately measures the mount backing the current user's default Vapor database directory (`~/.local/share/vapor`). Its location is `existing_directory` or, before setup, `existing_ancestor`. Missing measurements stay null if a directory is inaccessible or a link is dangling. A daemon with a custom state path or a job in another workspace can use another mount. Both scopes report total, used and available bytes. Windows obtains actual capacity and quota-limited available space from the local volume. Available excludes space reserved from ordinary writers. Used is total minus free blocks. It can include space occupied by sibling volumes in a shared APFS container. |
| Network | Receive and transmit bytes per second on one default-route interface, identified by its local numeric index. Vapor prefers an IPv4 default and falls back to IPv6. Windows asks the local routing table about reserved documentation addresses and accepts only a default route. A changed Windows interface LUID invalidates the interval even if its numeric index was recycled. The counters include traffic already traversing that interface, including local traffic. Measuring them generates no network traffic and does not estimate connection capacity. |
| Power | External power, single system battery percent and charging status. Windows reports AC line and system battery status with charging watts unavailable. On macOS and Linux, charging milliwatts are instantaneous battery-side power when the OS supplies measured power or current and voltage during charging. |
| Thermal | Linux reports the hottest recognized CPU/package sensor among the first 32 numbered thermal zones, in thousandths of a degree Celsius. macOS reports the system's thermal pressure as `nominal`, `fair`, `serious` or `critical`. |
| Input idle | On macOS, seconds since the most recent hardware input event when a GUI session is available. This measures input inactivity without inspecting the event or identifying a person. |

A JSON `null` means the operating system did not supply that measurement or the sample could not establish a valid value. Zero is a measured value. Route changes and counter resets during the interval make the affected rate unavailable. Platforms without an adapter have unavailable measurements.

The command uses local system APIs and bypasses CLI usage telemetry, including its pairing metadata read. It takes two counter readings about 250 milliseconds apart, prints the result and exits. In one process, concurrent callers share one acquisition and can reuse it for one second. A caller waits up to two seconds. A stalled reader occupies that single acquisition slot, and a late result is discarded. The reader stores no history and schedules no periodic samples.

## Record a foreground series

Run `vapor host health record --count 60 --every-ms 1000` to stream one minute of newline-delimited JSON to standard output. Redirect it to a local file to keep it. The count is required (1–3600 slots). The interval defaults to 1000 ms and accepts 1000–60000 ms, with at most one hour of slots. The foreground process holds the previous reading in memory. It does not enumerate sessions, create a database or install a repeating job.

Each line has a zero-based `slot`, the requested `every_ms` and a `kind`. A `sample` contains the one-shot schema plus `started_at_unix_ms`. Its CPU and network values cover only the window from that instant through `sample.observed_at_unix_ms`, typically about 250 ms. Other gauges are read just after those counters. Compare UTC windows with events already known to belong to the same host. A session's last update can occur while it is still running.

The `rate_issues` fields explain an unavailable CPU or network rate, including `counter_reset`, `interface_changed`, `no_ticks` and `unavailable`. Null means that rate was measured, including a genuine zero. `between_windows` applies the same checks to the previous end and current start counters. It is absent as evidence across a gap (JSON null). Matching endpoints cannot establish what happened between samples.

A `gap` gives its first slot, affected `slots`, UTC detection time when available, and a reason. The recorder coalesces missed slots after a delay, including a blocked output consumer. An unavailable reader, a rate window ending past its slot, unavailable UTC, a backward clock, or UTC elapsed time differing from monotonic elapsed time by more than a second also separates samples. The next reading starts a fresh comparison.

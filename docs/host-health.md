# Local host health

Run `vapor host health --json` on the machine you want to observe. It returns one version 1 JSON object. `observed_at_unix_ms` timestamps the observation for comparison with session events. The sample describes activity across the whole host. A coincident spike alone cannot attribute work to a session.

| Measurement | How to read it |
| --- | --- |
| CPU | `cpu_busy_basis_points` is the share of aggregate CPU ticks spent busy over `interval_ms`. Divide by 100 for percent. Linux excludes idle and I/O-wait ticks. macOS excludes idle ticks. |
| Memory | Physical total and free bytes. Linux also reports the kernel's estimate of bytes available for allocation without swapping. |
| Disk | `root_filesystem` describes the mount containing `/`. `vapor_data_filesystem` separately measures the mount backing the current user's default Vapor database directory (`~/.local/share/vapor`). Its location is `existing_directory` or, before setup, `existing_ancestor`. Missing measurements stay null if a directory is inaccessible or a link is dangling. A daemon with a custom state path or a job in another workspace can use another mount. Both scopes report total, used and available bytes. Available excludes space reserved from ordinary writers. Used is total minus free blocks. It can include space occupied by sibling volumes in a shared APFS container. |
| Network | Receive and transmit bytes per second on one default-route interface, identified by its local numeric index. Vapor prefers an IPv4 default and falls back to IPv6. The counters include traffic already traversing that interface, including local traffic. Measuring them generates no network traffic and does not estimate connection capacity. |
| Power | External power, single system battery percent and charging status. Charging milliwatts are instantaneous battery-side power when the OS supplies measured power or current and voltage during charging. |
| Thermal | Linux reports the hottest recognized CPU/package sensor among the first 32 numbered thermal zones, in thousandths of a degree Celsius. macOS reports the system's thermal pressure as `nominal`, `fair`, `serious` or `critical`. |
| Input idle | On macOS, seconds since the most recent hardware input event when a GUI session is available. This measures input inactivity without inspecting the event or identifying a person. |

A JSON `null` means the operating system did not supply that measurement or the sample could not establish a valid value. Zero is a measured value. Route changes and counter resets during the interval make the affected rate unavailable. Platforms without an adapter have unavailable measurements.

The command uses local system APIs and bypasses CLI usage telemetry, including its pairing metadata read. It takes two counter readings about 250 milliseconds apart, prints the result and exits. In one process, concurrent callers share one acquisition and can reuse it for one second. A caller waits up to two seconds. A stalled reader occupies that single acquisition slot, and a late result is discarded. The reader stores no history and schedules no periodic samples.

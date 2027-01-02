// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Facts about the host: the operating system's version, the administrator's managed
//! settings, and the variables that lead to the internet.

/// The variables that tell a program how to reach the internet: through which proxy, for
/// which hosts without it, and which certificates to trust. Some programs read only one case.
pub const NETWORK_ENV: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

/// What this process has of [`NETWORK_ENV`], for a program that otherwise starts with an
/// empty environment.
pub fn network_env() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    NETWORK_ENV
        .iter()
        .filter_map(|&name| Some((name, std::env::var_os(name)?)))
}

/// The operating system's version as the system reports it: the product version on
/// macOS (`15.2`), the kernel release on Linux (`6.8.0-49-generic`). `None` where it
/// cannot be read.
pub fn os_version() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let mut buffer = [0u8; 64];
        let mut len = buffer.len();
        // SAFETY: the name is NUL-terminated, `buffer` is writable for `len` bytes, and
        // sysctlbyname writes at most `len` bytes and stores the length it wrote.
        let status = unsafe {
            libc::sysctlbyname(
                c"kern.osproductversion".as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if status != 0 {
            return None;
        }
        let text = &buffer[..len.min(buffer.len())];
        let text = text.split(|b| *b == 0).next().unwrap_or_default();
        std::str::from_utf8(text)
            .ok()
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: utsname is plain data; zeroes are a valid value for every field.
        let mut name: libc::utsname = unsafe { std::mem::zeroed() };
        // SAFETY: `uname` fills the struct it is given.
        if unsafe { libc::uname(&mut name) } != 0 {
            return None;
        }
        // SAFETY: `release` is NUL-terminated after a successful `uname`.
        let release = unsafe { std::ffi::CStr::from_ptr(name.release.as_ptr()) };
        release
            .to_str()
            .ok()
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Total physical memory on this host in bytes, or `None` where it cannot be read.
pub fn memory_bytes() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut bytes: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        // SAFETY: `hw.memsize` writes an unsigned 64-bit integer into `bytes` of size `len`.
        let status = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&mut bytes as *mut u64).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0 && len == std::mem::size_of::<u64>() && bytes > 0).then_some(bytes)
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: sysconf with standard POSIX constants has no memory preconditions.
        let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
        // SAFETY: sysconf with standard POSIX constants has no memory preconditions.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if pages <= 0 || page_size <= 0 {
            return None;
        }
        (pages as u64).checked_mul(page_size as u64)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Whether the preference `key` in the domain `domain` is set to true, as macOS
/// configuration profiles (and `defaults write`) set it: a boolean, or a number other
/// than zero. `Some(false)` when it is set to anything else or not set; `None` on
/// platforms with no such settings.
pub fn preference_is_true(domain: &str, key: &str) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        Some(cf::app_value_is_true(domain, key))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (domain, key);
        None
    }
}

#[cfg(target_os = "macos")]
mod cf {
    use std::ffi::c_void;

    type CfRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;
    const SINT64: isize = 4;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            alloc: CfRef,
            bytes: *const u8,
            len: isize,
            encoding: u32,
            external: u8,
        ) -> CfRef;
        fn CFPreferencesCopyAppValue(key: CfRef, app: CfRef) -> CfRef;
        fn CFGetTypeID(cf: CfRef) -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(value: CfRef) -> u8;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(value: CfRef, kind: isize, out: *mut c_void) -> u8;
        fn CFRelease(cf: CfRef);
    }

    fn string(text: &str) -> CfRef {
        // SAFETY: the bytes are valid UTF-8 of the length passed; a null allocator
        // means the default one.
        unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                text.as_ptr(),
                text.len() as isize,
                UTF8,
                0,
            )
        }
    }

    pub(super) fn app_value_is_true(domain: &str, key: &str) -> bool {
        let (domain, key) = (string(domain), string(key));
        if domain.is_null() || key.is_null() {
            // SAFETY: each non-null reference was created above and is released once.
            unsafe {
                if !domain.is_null() {
                    CFRelease(domain);
                }
                if !key.is_null() {
                    CFRelease(key);
                }
            }
            return false;
        }
        // SAFETY: both arguments are live CFStrings; the result is owned by us.
        let value = unsafe { CFPreferencesCopyAppValue(key, domain) };
        let truthy = if value.is_null() {
            false
        } else {
            // SAFETY: `value` is a live CF object; each getter is called only for its type.
            unsafe {
                let kind = CFGetTypeID(value);
                let truthy = if kind == CFBooleanGetTypeID() {
                    CFBooleanGetValue(value) != 0
                } else if kind == CFNumberGetTypeID() {
                    let mut out = 0i64;
                    CFNumberGetValue(value, SINT64, (&mut out as *mut i64).cast()) != 0 && out != 0
                } else {
                    false
                };
                CFRelease(value);
                truthy
            }
        };
        // SAFETY: both were created above and are released once.
        unsafe {
            CFRelease(domain);
            CFRelease(key);
        }
        truthy
    }
}

/// [queue.first] Check foreground Rex and the time since keyboard or pointer
/// input. The screen also names its expected local group. Only that check uses
/// Automation, and missing permission means unknown.
pub fn idle_rex(group: Option<&str>, quiet: std::time::Duration) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn vapor_idle_rex(group: *const std::ffi::c_char, seconds: f64) -> i32;
        }
        let group = group.map(std::ffi::CString::new).transpose().ok()?;
        let ptr = group.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        // SAFETY: null asks only for the app, otherwise the string lives
        // through the synchronous call. The helper retains neither.
        let pid = unsafe { vapor_idle_rex(ptr, quiet.as_secs_f64()) };
        (pid > 0).then_some(pid as u32)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (group, quiet);
        None
    }
}

// [missions.reserve] An optional task is one client plus the tools it may
// use. Reserve half a CPU and 1 GiB per task, keeping a tenth of the CPUs
// and 1 GiB free for interactive use. This is admission, not an OS limit.
fn extra_slots(cpus: usize, load: f64, available: u64) -> usize {
    if !load.is_finite() || load < 0.0 {
        return 0;
    }
    let processors = ((cpus as f64 * 0.9 - load) * 2.0).floor() as usize;
    let memory = (available >> 30).saturating_sub(1);
    processors.min(usize::try_from(memory).unwrap_or(usize::MAX))
}

/// Room for optional mission work. Unavailable readings defer these
/// starts, including after a daemon restart.
pub fn extra_worker_slots() -> Option<usize> {
    let cpus = std::thread::available_parallelism().ok()?.get();
    let (load, bytes) = resources()?;
    Some(extra_slots(cpus, load, bytes))
}

#[cfg(target_os = "macos")]
fn resources() -> Option<(f64, u64)> {
    // Hold one send right for the life of the daemon, including when
    // several workers ask about capacity at the same time.
    unsafe extern "C" {
        fn mach_host_self() -> libc::mach_port_t;
    }
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    let mut load = 0.0;
    let mut pressure = 0_u32;
    let mut len = std::mem::size_of_val(&pressure);
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: These calls write into fields of the types and capacities
    // specified by the respective system interfaces. All fields of the
    // Mach structure are integers. Read only after a complete reply.
    unsafe {
        if libc::getloadavg(&mut load, 1) != 1
            || libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&mut pressure as *mut u32).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
            || len != std::mem::size_of_val(&pressure)
        {
            return None;
        }
        if pressure != 1 {
            return Some((load, 0));
        }
        let page = u64::try_from(libc::sysconf(libc::_SC_PAGESIZE)).ok()?;
        let host = *HOST.get_or_init(|| mach_host_self());
        let mut stats: libc::vm_statistics64 = std::mem::zeroed();
        if libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            (&mut stats as *mut libc::vm_statistics64).cast(),
            &mut count,
        ) != 0
            || count != libc::HOST_VM_INFO64_COUNT
        {
            return None;
        }
        let pages = u64::from(stats.free_count) + u64::from(stats.inactive_count);
        Some((load, pages.checked_mul(page)?))
    }
}

#[cfg(any(target_os = "linux", test))]
fn available_memory(info: &str) -> Option<u64> {
    let mut fields = info
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace();
    let kib = fields.next()?.parse::<u64>().ok()?;
    if fields.next()? != "kB" || fields.next().is_some() {
        return None;
    }
    kib.checked_mul(1024)
}

#[cfg(target_os = "linux")]
fn resources() -> Option<(f64, u64)> {
    use std::fs::read_to_string;
    let load = read_to_string("/proc/loadavg")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let free = available_memory(&read_to_string("/proc/meminfo").ok()?)?;
    let groups = read_to_string("/proc/self/cgroup").ok()?;
    let free = container_memory(&groups, free, |file| read_to_string(file))?;
    Some((load, free))
}

/// Every ancestor can constrain a container. A cgroup with no memory
/// controller has no limit file. An unreadable limit is not headroom.
#[cfg(any(target_os = "linux", test))]
fn container_memory(
    groups: &str,
    mut free: u64,
    read: impl Fn(&std::path::Path) -> std::io::Result<String>,
) -> Option<u64> {
    use std::path::{Component, Path};
    for line in groups.lines() {
        let mut parts = line.splitn(3, ':');
        let id = parts.next()?;
        let controllers = parts.next()?;
        let path = Path::new(parts.next()?.strip_prefix('/')?);
        let (root, limits, current) = if id == "0" && controllers.is_empty() {
            (
                "/sys/fs/cgroup",
                &["memory.max", "memory.high"][..],
                "memory.current",
            )
        } else if controllers.split(',').any(|s| s == "memory") {
            (
                "/sys/fs/cgroup/memory",
                &["memory.limit_in_bytes"][..],
                "memory.usage_in_bytes",
            )
        } else {
            continue;
        };
        if path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return None;
        }
        for part in path.ancestors() {
            let dir = Path::new(root).join(part);
            for limit in limits {
                let raw = match read(&dir.join(limit)) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    result => result.ok()?,
                };
                if raw.trim() == "max" {
                    continue;
                }
                let cap = raw.trim().parse::<u64>().ok()?;
                let used = read(&dir.join(current)).ok()?.trim().parse().ok()?;
                free = free.min(cap.saturating_sub(used));
            }
        }
    }
    Some(free)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn resources() -> Option<(f64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_version_is_reported_where_the_host_has_one() {
        let version = os_version();
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let version = version.expect("a version");
            assert!(
                version.chars().next().unwrap().is_ascii_digit(),
                "{version}"
            );
        } else {
            assert!(version.is_none());
        }
    }

    #[test]
    fn memory_bytes_is_reported_where_the_host_has_it() {
        let memory = memory_bytes();
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let bytes = memory.expect("host memory");
            assert!(bytes >= 256 * 1024 * 1024, "unexpected memory {bytes}");
        } else {
            assert!(memory.is_none());
        }
    }

    #[test]
    fn an_invalid_rex_group_never_counts_as_present() {
        assert_eq!(
            idle_rex(Some("session:\0"), std::time::Duration::ZERO),
            None
        );
    }

    #[test]
    fn an_unset_preference_is_not_true() {
        let set = preference_is_true("town.vapor.test-unset-domain", "NoSuchKey");
        if cfg!(target_os = "macos") {
            assert_eq!(set, Some(false));
        } else {
            assert_eq!(set, None);
        }
    }

    // [missions.reserve]
    #[test]
    fn resource_pressure_can_only_reduce_extra_starts() {
        const GIB: u64 = 1 << 30;
        assert_eq!(
            available_memory("Other: 12\nMemAvailable: 3145728 kB\n"),
            Some(3 * GIB)
        );
        for bad in [
            "",
            "MemAvailable: 2500",
            "MemAvailable: 50000000 MB",
            "MemAvailable: 18446744073709551615 kB",
        ] {
            assert_eq!(available_memory(bad), None);
        }
        for load in [f64::INFINITY, f64::NAN, -1.0, 8.0] {
            assert_eq!(extra_slots(8, load, 32 * GIB), 0);
        }
        assert_eq!(extra_slots(8, 0.0, GIB), 0);
        assert_eq!(extra_slots(32, 1.0, 21 * GIB), 20);
        for used in 0..200 {
            for free in 0..30 {
                let load = used as f64 / 10.0;
                let room = extra_slots(16, load, free * GIB);
                assert!(room >= extra_slots(16, load + 0.5, free * GIB));
                assert!(room <= extra_slots(16, load, (free + 1) * GIB));
            }
        }
    }

    // [missions.reserve]
    #[test]
    fn the_tightest_parent_memory_limit_is_binding() {
        let read = |path: &std::path::Path| {
            Ok(match path.to_str().unwrap() {
                "/sys/fs/cgroup/user/memory.max" => "200",
                "/sys/fs/cgroup/user/memory.high" => "120",
                "/sys/fs/cgroup/user/memory.current" => "100",
                "/sys/fs/cgroup/user/job/memory.max" => "max",
                "/sys/fs/cgroup/memory/memory.limit_in_bytes" => "80",
                "/sys/fs/cgroup/memory/memory.usage_in_bytes" => "50",
                _ => return Err(std::io::ErrorKind::NotFound.into()),
            }
            .to_owned())
        };
        assert_eq!(container_memory("0::/user/job", 90, read), Some(20));
        assert_eq!(container_memory("2:memory:/", 90, read), Some(30));
        assert_eq!(container_memory("0::/user/job", 15, read), Some(15));
        assert_eq!(container_memory("0::/../sibling", 90, read), None);
        assert_eq!(
            container_memory("0::/", 90, |_| Err(
                std::io::ErrorKind::PermissionDenied.into()
            )),
            None
        );
        assert_eq!(container_memory("0::/", 90, |_| Ok("oops".into())), None);
    }
}

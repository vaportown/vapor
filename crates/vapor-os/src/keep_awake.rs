// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A request to the system not to sleep only because nobody touches the computer. The display
//! may turn off unless requested separately. Closing a laptop's lid puts it to sleep as always. The system drops the
//! request when the program that made it ends in any way. On a Mac it goes on when another
//! program takes over the same process: see [`IdleInhibitor::end_leftovers`].

use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Power {
    Any,
    External,
}

impl Power {
    /// macOS checks the adapter continuously. On Linux we check before each
    /// look because logind offers only an unconditional idle lock.
    pub fn available(self) -> bool {
        if self == Self::Any {
            return true;
        }
        #[cfg(target_os = "linux")]
        {
            !logind::on_battery(std::path::Path::new("/sys/class/power_supply"))
        }
        #[cfg(not(target_os = "linux"))]
        {
            cfg!(target_os = "macos")
        }
    }
}

#[derive(Debug)]
pub struct IdleInhibitor(platform::Guard);

impl IdleInhibitor {
    pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));
    pub const DISPLAY: bool = cfg!(target_os = "macos");

    /// Prevent idle sleep of the system and display. Never simulate input or
    /// change the person's lock settings.
    pub fn with_display() -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        return platform::Guard::with_display().map(Self);
        #[cfg(not(target_os = "macos"))]
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Ends the requests of the program that ran in this process before, as after an update
    /// that replaces the daemon in place. Call it before the first request.
    pub fn end_leftovers() {
        #[cfg(target_os = "macos")]
        if crate::process::has_children(std::process::id()) {
            platform::end_requests_of(std::process::id());
        }
    }

    /// Returns only after the OS or its broker has accepted this request.
    pub fn acquire() -> io::Result<Self> {
        Self::acquire_on(Power::Any)
    }

    pub fn acquire_on(power: Power) -> io::Result<Self> {
        platform::Guard::acquire(power).map(Self)
    }

    pub fn is_held(&mut self) -> bool {
        self.0.is_held()
    }
}

#[cfg(any(target_os = "linux", all(test, unix)))]
mod logind {
    use std::io::{self, Read, Write};
    use std::net::Shutdown;
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    // Desktops may have no power supplies listed, or only a mouse or keyboard.
    fn on_battery_at(path: &std::path::Path) -> bool {
        let read = |key: &str| std::fs::read_to_string(path.join(key)).unwrap_or_default();
        read("type").trim() == "Battery"
            && read("scope").trim() != "Device"
            && read("status").trim() == "Discharging"
    }

    pub(super) fn on_battery(supplies: &std::path::Path) -> bool {
        std::fs::read_dir(supplies)
            .is_ok_and(|entries| entries.flatten().any(|entry| on_battery_at(&entry.path())))
    }

    #[derive(Debug)]
    pub struct Guard {
        control: UnixStream,
        helper: Child,
    }

    impl Guard {
        pub fn acquire(_power: super::Power) -> io::Result<Self> {
            // Absolute system executables; cat is started by the broker only once its
            // idle lock is held. EOF on Vapor exit releases it even on an abrupt exit.
            let mut helper = Command::new("/usr/bin/systemd-inhibit");
            helper.args([
                "--what=idle",
                "--no-ask-password",
                "--mode=block",
                "--who=Vapor",
                "--why=Keep awake while Vapor is open",
                "--",
                "/bin/cat",
            ]);
            Self::start(helper)
        }

        fn start(mut command: Command) -> io::Result<Self> {
            let (control, peer) = UnixStream::pair()?;
            control.set_read_timeout(Some(Duration::from_secs(2)))?;
            let helper = command
                .stdin(Stdio::from(OwnedFd::from(peer.try_clone()?)))
                .stdout(Stdio::from(OwnedFd::from(peer)))
                .stderr(Stdio::null())
                .spawn()?;
            // Command retains the configured child descriptors. Release its copy so
            // a denied request reports EOF immediately instead of hitting the deadline.
            drop(command);
            let mut guard = Self { control, helper };
            guard.control.write_all(b"v")?;
            let mut reply = [0];
            guard.control.read_exact(&mut reply)?;
            if &reply != b"v" {
                return Err(io::Error::other("idle inhibitor did not acknowledge"));
            }
            Ok(guard)
        }

        pub fn is_held(&mut self) -> bool {
            matches!(self.helper.try_wait(), Ok(None))
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.control.shutdown(Shutdown::Both);
            // Reap our own broker, including when authorization or startup failed.
            let _ = self.helper.kill();
            let _ = self.helper.wait();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn unplugging_a_laptop_ends_a_wait_but_a_wireless_device_does_not() {
            let supplies = tempfile::tempdir().unwrap();
            let battery = supplies.path().join("BAT0");
            std::fs::create_dir(&battery).unwrap();
            std::fs::write(battery.join("type"), "Battery\n").unwrap();
            std::fs::write(battery.join("status"), "Charging\n").unwrap();
            assert!(!on_battery(supplies.path()));
            std::fs::write(battery.join("status"), "Discharging\n").unwrap();
            assert!(on_battery(supplies.path()));
            std::fs::write(battery.join("scope"), "Device\n").unwrap();
            assert!(!on_battery(supplies.path()));
        }

        #[test]
        fn only_acknowledged_brokers_appear_active_and_drop_reaps_them() {
            let _system_acquire: fn(super::super::Power) -> io::Result<Guard> = Guard::acquire;
            assert!(Guard::start(Command::new("/usr/bin/false")).is_err());
            let mut guard = Guard::start(Command::new("/bin/cat")).unwrap();
            assert!(guard.is_held());
            let pid = guard.helper.id();
            drop(guard);
            assert_eq!(crate::process::is_alive(pid), Some(false));
        }
    }
}
#[cfg(target_os = "linux")]
use logind as platform;

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::{
        Power::{
            PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
        },
        Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
    };

    #[derive(Debug)]
    pub struct Guard(OwnedHandle);

    impl Guard {
        pub fn acquire(_power: super::Power) -> io::Result<Self> {
            let mut reason: Vec<u16> = "Keep awake while Vapor is open\0".encode_utf16().collect();
            let context = REASON_CONTEXT {
                Version: 0,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 {
                    SimpleReasonString: reason.as_mut_ptr(),
                },
            };
            // The context and its nul-terminated reason live through PowerCreateRequest.
            let raw = unsafe { PowerCreateRequest(&context) };
            if raw == INVALID_HANDLE_VALUE || raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            if unsafe { PowerSetRequest(raw, PowerRequestSystemRequired) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }

        pub fn is_held(&mut self) -> bool {
            // Windows accepted this open request. System policy can still choose sleep.
            true
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { PowerClearRequest(self.0.as_raw_handle(), PowerRequestSystemRequired) };
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Power;
    use std::io;
    use std::process::{Child, Command, Stdio};

    const DISPLAY: &str = "-di";

    // Only -s is limited to AC power. -w ties either request to the daemon's lifetime.
    fn flag(power: Power) -> &'static str {
        match power {
            Power::Any => "-i",
            Power::External => "-s",
        }
    }

    fn command(flag: &str, pid: u32) -> Command {
        let mut command = Command::new("/usr/bin/caffeinate");
        command.args([flag, "-w", &pid.to_string()]);
        command
    }

    /// Ends the requests of [`command`] from this process and no others. Someone who starts
    /// the daemon with `caffeinate` has a request of their own in it.
    pub fn end_requests_of(pid: u32) {
        let request = format!("/usr/bin/caffeinate -[a-z]+ -w {pid}");
        let _ = Command::new("/usr/bin/pkill")
            .args(["-P", &pid.to_string(), "-f", "-x", &request])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    #[derive(Debug)]
    pub struct Guard(Child);

    impl Guard {
        pub fn acquire(power: Power) -> io::Result<Self> {
            Self::for_process(flag(power), std::process::id())
        }

        pub fn with_display() -> io::Result<Self> {
            Self::for_process(DISPLAY, std::process::id())
        }

        fn for_process(flag: &str, pid: u32) -> io::Result<Self> {
            command(flag, pid)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(Self)
        }

        pub fn is_held(&mut self) -> bool {
            matches!(self.0.try_wait(), Ok(None))
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{Read, Write};
        use std::time::Duration;

        #[test]
        fn only_work_keeps_a_mac_awake_on_battery() {
            for (power, expected) in [(Power::Any, "-i"), (Power::External, "-s")] {
                let command = command(flag(power), 42);
                let args: Vec<_> = command.get_args().collect();
                assert_eq!(args, [expected, "-w", "42"]);
            }
        }

        #[test]
        fn only_a_display_request_inhibits_display_sleep() {
            let display = command(DISPLAY, 42);
            let args: Vec<_> = display.get_args().collect();
            assert_eq!(args, ["-di", "-w", "42"]);
        }

        #[test]
        fn the_request_ends_with_its_guard_and_when_the_program_is_killed() {
            let mut guard = Guard::acquire(Power::Any).unwrap();
            assert!(guard.is_held());
            let pid = guard.0.id();
            drop(guard);
            assert_eq!(crate::process::is_alive(pid), Some(false));

            let mut program = Command::new("/bin/sleep").arg("600").spawn().unwrap();
            let mut guard = Guard::for_process(flag(Power::External), program.id()).unwrap();
            assert!(guard.is_held());
            program.kill().unwrap();
            program.wait().unwrap();
            let (ended, end) = std::sync::mpsc::channel();
            std::thread::spawn(move || ended.send(guard.0.wait().is_ok()));
            assert_eq!(end.recv_timeout(Duration::from_secs(30)), Ok(true));
        }

        #[test]
        fn a_new_program_in_the_same_process_ends_only_the_request_of_the_one_before() {
            // The shell becomes `cat`, as an update can replace the daemon. Someone started it
            // with a `caffeinate` of their own, which stays.
            let script = "/usr/bin/caffeinate -i -w $$ & exec /bin/cat";
            let mut program = Command::new("/usr/bin/caffeinate")
                .args(["-i", "/bin/sh", "-c", script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let pid = program.id();
            program.stdin.as_mut().unwrap().write_all(b"v").unwrap();
            let answer = program.stdout.as_mut().unwrap();
            answer.read_exact(&mut [0]).unwrap();
            let settles_at = |requests| {
                (0..3_000).any(|_| {
                    std::thread::sleep(Duration::from_millis(5));
                    let found = Command::new("/usr/bin/pgrep")
                        .args(["-P", &pid.to_string(), "-x", "caffeinate"])
                        .output()
                        .unwrap();
                    String::from_utf8(found.stdout).unwrap().lines().count() == requests
                })
            };
            assert!(settles_at(2), "both go on in the next program");

            let mut elsewhere = Guard::for_process(flag(Power::Any), pid).unwrap();
            end_requests_of(pid);
            assert!(settles_at(1));
            assert!(elsewhere.is_held(), "another program started it");
            drop(program.stdin.take());
            assert!(program.wait().unwrap().success());
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use std::io;
    #[derive(Debug)]
    pub struct Guard;
    impl Guard {
        pub fn acquire(_power: super::Power) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no terminal idle inhibitor",
            ))
        }
        pub fn is_held(&mut self) -> bool {
            false
        }
    }
}

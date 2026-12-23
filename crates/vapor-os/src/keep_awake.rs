// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A request to the system not to sleep only because nobody touches the computer. The display
//! may turn off, and closing a laptop's lid puts it to sleep as always. The system drops the
//! request when the program that made it ends in any way.

use std::io;

/// The platforms where the old terminal screen has its own switch for this.
pub const TERMINAL_CONTROL: bool = cfg!(any(target_os = "linux", windows));

pub struct IdleInhibitor(platform::Guard);

impl IdleInhibitor {
    /// Returns only after the OS or its broker has accepted this request.
    pub fn acquire() -> io::Result<Self> {
        platform::Guard::acquire().map(Self)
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

    pub struct Guard {
        control: UnixStream,
        helper: Child,
    }

    impl Guard {
        pub fn acquire() -> io::Result<Self> {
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
        fn only_acknowledged_brokers_appear_active_and_drop_reaps_them() {
            let _system_acquire: fn() -> io::Result<Guard> = Guard::acquire;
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

    pub struct Guard(OwnedHandle);

    impl Guard {
        pub fn acquire() -> io::Result<Self> {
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
    use std::io;
    use std::process::{Child, Command, Stdio};

    pub struct Guard(Child);

    impl Guard {
        pub fn acquire() -> io::Result<Self> {
            Self::for_process(std::process::id())
        }

        /// `-i` holds off idle sleep, also on battery. `-w` ends the request together with
        /// that process, so a crash can't keep the Mac awake.
        fn for_process(pid: u32) -> io::Result<Self> {
            Command::new("/usr/bin/caffeinate")
                .args(["-i", "-w", &pid.to_string()])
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
        use std::time::Duration;

        #[test]
        fn the_request_ends_with_its_guard_and_when_the_program_is_killed() {
            let mut guard = Guard::acquire().unwrap();
            assert!(guard.is_held());
            let pid = guard.0.id();
            drop(guard);
            assert_eq!(crate::process::is_alive(pid), Some(false));

            let mut program = Command::new("/bin/sleep").arg("600").spawn().unwrap();
            let mut guard = Guard::for_process(program.id()).unwrap();
            assert!(guard.is_held());
            program.kill().unwrap();
            program.wait().unwrap();
            let (ended, end) = std::sync::mpsc::channel();
            std::thread::spawn(move || ended.send(guard.0.wait().is_ok()));
            assert_eq!(end.recv_timeout(Duration::from_secs(30)), Ok(true));
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use std::io;
    pub struct Guard;
    impl Guard {
        pub fn acquire() -> io::Result<Self> {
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

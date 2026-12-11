// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keeping a process that holds secrets out of core dumps and away from debuggers,
//! where the platform allows it:
//!
//! - Linux: the core-file size limit is set to zero, and the process is marked not
//!   dumpable (`PR_SET_DUMPABLE`), which also refuses `ptrace` attachment and reads of
//!   `/proc/<pid>/mem` by other processes of the same user (root can still read it).
//! - macOS: the core-file size limit is set to zero, and `ptrace` attachment is
//!   refused (`PT_DENY_ATTACH`; skipped in test builds, so tests stay debuggable).
//!   Access to the process through its Mach task port is decided by the system, not
//!   here.
//! - Other platforms: nothing is changed.

/// What [`protect_process`] changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Protection {
    /// No core file will be written for this process.
    pub core_dumps_off: bool,
    /// Other processes of the same user cannot attach to this one as a debugger.
    pub tracing_refused: bool,
}

/// Turns core dumps off and refuses debuggers for this process, as far as the platform
/// allows, and says what it changed. Nothing is undone later.
pub fn protect_process() -> Protection {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut done = Protection::default();
    #[cfg(unix)]
    {
        let zero = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: setrlimit reads a valid rlimit.
        done.core_dumps_off = unsafe { libc::setrlimit(libc::RLIMIT_CORE, &zero) } == 0;
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl with PR_SET_DUMPABLE takes one integer argument.
        done.tracing_refused = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0;
    }
    #[cfg(target_os = "macos")]
    {
        if !super::TEST_BUILD {
            // SAFETY: PT_DENY_ATTACH takes no address or data.
            done.tracing_refused =
                unsafe { libc::ptrace(libc::PT_DENY_ATTACH, 0, std::ptr::null_mut(), 0) } == 0;
        }
    }
    done
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn core_dumps_are_turned_off() {
        let done = protect_process();
        assert!(done.core_dumps_off);
        // SAFETY: getrlimit fills a valid rlimit.
        let mut now = libc::rlimit {
            rlim_cur: 1,
            rlim_max: 1,
        };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut now) }, 0);
        assert_eq!(now.rlim_cur, 0);
        #[cfg(target_os = "linux")]
        {
            assert!(done.tracing_refused);
            // SAFETY: PR_GET_DUMPABLE takes no further arguments.
            assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) }, 0);
        }
    }
}

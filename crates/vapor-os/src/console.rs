// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Interactive console settings used by a wrapped native Windows client.
//! Remember a duplicate of the exact console handle whose mode was changed.

mod text;
pub use text::TextOutput;

#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
    use std::sync::Mutex;
    use windows_sys::Win32::System::Console::*;

    struct Original {
        handle: OwnedHandle,
        mode: CONSOLE_MODE,
    }

    static IN: Mutex<Option<Original>> = Mutex::new(None);
    static OUT: Mutex<Option<Original>> = Mutex::new(None);

    fn saved(fd: i32) -> io::Result<&'static Mutex<Option<Original>>> {
        match fd {
            0 => Ok(&IN),
            1 => Ok(&OUT),
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    fn current(fd: i32) -> io::Result<Original> {
        let handle = match fd {
            0 => io::stdin().as_handle().try_clone_to_owned()?,
            1 => io::stdout().as_handle().try_clone_to_owned()?,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let mut mode = 0;
        // SAFETY: The handle is retained and the mode is a writable DWORD.
        if unsafe { GetConsoleMode(handle.as_raw_handle(), &mut mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Original { handle, mode })
    }

    impl Original {
        fn apply(&self, mode: CONSOLE_MODE) -> io::Result<()> {
            // SAFETY: Apply a console mode to the same retained console buffer.
            if unsafe { SetConsoleMode(self.handle.as_raw_handle(), mode) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    pub fn is_tty(fd: i32) -> bool {
        current(fd).is_ok()
    }

    pub fn size(fd: i32) -> Option<(u16, u16)> {
        if fd != 1 {
            return None;
        }
        let output = current(fd).ok()?;
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        // SAFETY: The handle stays open and the entire record is writable.
        if unsafe { GetConsoleScreenBufferInfo(output.handle.as_raw_handle(), &mut info) } == 0 {
            return None;
        }
        let rect = info.srWindow;
        let rows = i32::from(rect.Bottom) - i32::from(rect.Top) + 1;
        let cols = i32::from(rect.Right) - i32::from(rect.Left) + 1;
        (rows > 0 && cols > 0).then_some((rows.try_into().ok()?, cols.try_into().ok()?))
    }

    fn requested(fd: i32, mode: CONSOLE_MODE) -> CONSOLE_MODE {
        if fd == 0 {
            let line = ENABLE_LINE_INPUT
                | ENABLE_ECHO_INPUT
                | ENABLE_PROCESSED_INPUT
                | ENABLE_QUICK_EDIT_MODE
                | ENABLE_MOUSE_INPUT
                | ENABLE_WINDOW_INPUT;
            (mode & !line) | ENABLE_EXTENDED_FLAGS | ENABLE_VIRTUAL_TERMINAL_INPUT
        } else {
            mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING | ENABLE_PROCESSED_OUTPUT
        }
    }

    pub fn enter(fd: i32) -> io::Result<()> {
        let mut slot = saved(fd)?.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let original = current(fd)?;
        original.apply(requested(fd, original.mode))?;
        *slot = Some(original);
        Ok(())
    }

    pub fn restore(fd: i32) {
        if let Ok(slot) = saved(fd)
            && let Ok(mut guard) = slot.try_lock()
            && let Some(original) = guard.take()
        {
            let _ = original.apply(original.mode);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn console_requests_unbuffered_virtual_keys_and_output_preserving_unrelated_flags() {
            let original = ENABLE_LINE_INPUT
                | ENABLE_ECHO_INPUT
                | ENABLE_MOUSE_INPUT
                | ENABLE_QUICK_EDIT_MODE
                | ENABLE_PROCESSED_INPUT
                | ENABLE_INSERT_MODE;
            let input = ENABLE_EXTENDED_FLAGS | ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_INSERT_MODE;
            assert_eq!(requested(0, original), input);
            assert_eq!(requested(0, input), input);
            assert_eq!(
                requested(1, ENABLE_WRAP_AT_EOL_OUTPUT),
                ENABLE_WRAP_AT_EOL_OUTPUT
                    | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                    | ENABLE_PROCESSED_OUTPUT
            );
        }
    }
}

#[cfg(not(windows))]
pub use unsupported::*;

#[cfg(not(windows))]
mod unsupported {
    pub fn is_tty(_: i32) -> bool {
        false
    }
    pub fn size(_: i32) -> Option<(u16, u16)> {
        None
    }
    pub fn enter(_: i32) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    pub fn restore(_: i32) {}
}

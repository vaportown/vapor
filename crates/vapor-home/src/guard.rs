// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Takes the terminal for the screen, and puts it back as it was, also after a crash.

use crate::pictures;
use crate::run::{Event, Host};
use std::io::{self, Read, Write};
use std::panic::{self, PanicHookInfo};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use vapor_os::private_file;
use vapor_os::process::raise_priority;
use vapor_os::terminal::{Ear, Heard, Size, Stop, Terminal};

/// A second screen, no wrapping, clicks and the wheel, a word when the person goes to another
/// window, pasted text in brackets, a word when the terminal turns light or dark, keys that
/// can be told apart, a thin cursor, and a title.
const ENTER: &str = "\x1b[?1049h\x1b[?7l\x1b[?1000h\x1b[?1006h\x1b[?1004h\x1b[?2004h\
    \x1b[?2031h\x1b[>1u\x1b[5 q\x1b[22;0t\x1b]2;Vapor\x07";
/// The same, backwards, and what the painter turns on.
const LEAVE: &str = "\x1b[23;0t\x1b[0 q\x1b]112\x07\x1b[<u\x1b[?2031l\
    \x1b[?2004l\x1b[?1004l\x1b[?1006l\x1b[?1003l\x1b[?1000l\x1b[?7h\x1b[0m\x1b[?25h\x1b[?1049l";

/// The terminal this program runs in.
pub struct Tty {
    shared: Arc<Shared>,
    /// Hears input while the thread that waits for it doesn't run.
    ear: Option<Ear>,
    stop: Stop,
    listener: Option<JoinHandle<Ear>>,
    into: Option<Sender<Event>>,
}

type Hook = Box<dyn Fn(&PanicHookInfo<'_>) + Send + Sync>;

struct Shared {
    terminal: Terminal,
    /// The screen has the terminal.
    up: AtomicBool,
    /// Something about pictures was sent. A terminal that never was asked about them may
    /// print a command to remove them.
    pictures: AtomicBool,
    /// Crashes on other threads, to print once the screen is gone.
    notes: Mutex<Vec<String>>,
    /// What handled a crash before.
    hook: Mutex<Option<Hook>>,
}

impl Shared {
    fn enter(&self) -> io::Result<()> {
        self.up.store(true, SeqCst);
        self.terminal.raw()?;
        self.terminal.write(ENTER.as_bytes())
    }

    /// Does nothing the second time. Errors have no one left to tell.
    fn leave(&self) {
        if self.up.swap(false, SeqCst) {
            let _ = self.terminal.restore();
            if self.pictures.load(SeqCst) {
                let _ = self.terminal.write_now(pictures::CLEAR.as_bytes());
            }
            let _ = self.terminal.write_now(LEAVE.as_bytes());
        }
    }

    fn crashed(&self, info: &PanicHookInfo<'_>, drawing: bool) {
        if drawing {
            self.leave();
        }
        if self.up.load(SeqCst) {
            let mut notes = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
            notes.push(info.to_string());
        } else if let Ok(hook) = self.hook.lock()
            && let Some(hook) = &*hook
        {
            hook(info);
        }
    }
}

impl Tty {
    /// Takes over the terminal. Dropping this gives it back.
    pub fn open() -> io::Result<Self> {
        Self::on(Terminal::open()?)
    }

    pub fn on(terminal: Terminal) -> io::Result<Self> {
        let (ear, stop) = terminal.listen()?;
        let shared = Arc::new(Shared {
            terminal,
            up: AtomicBool::new(false),
            pictures: AtomicBool::new(false),
            notes: Mutex::default(),
            hook: Mutex::new(Some(panic::take_hook())),
        });
        // The message of a crash must not land on the screen that is about to go.
        let (drawing, at) = (thread::current().id(), shared.clone());
        panic::set_hook(Box::new(move |info| {
            at.crashed(info, thread::current().id() == drawing);
        }));
        let tty = Self {
            shared,
            ear: Some(ear),
            stop,
            listener: None,
            into: None,
        };
        if let Err(error) = tty.shared.enter()
            && tty.signal().is_none()
        {
            return Err(error);
        }
        Ok(tty)
    }

    pub(crate) fn signal(&self) -> Option<i32> {
        self.shared.terminal.signal()
    }

    fn start(&mut self) {
        let (Some(mut ear), Some(into)) = (self.ear.take(), self.into.clone()) else {
            return;
        };
        self.listener = Some(thread::spawn(move || {
            raise_priority();
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let event = match ear.wait(&mut buffer) {
                    Heard::Bytes(n) => Event::Bytes(buffer[..n].to_vec()),
                    Heard::Resized => Event::Resized,
                    Heard::End(signal) => Event::End(Some(signal)),
                    Heard::HungUp => Event::End(None),
                    Heard::Stopped => return ear,
                };
                let last = matches!(event, Event::End(_));
                if into.send(event).is_err() || last {
                    return ear;
                }
            }
        }));
    }

    fn pause(&mut self) {
        if let Some(listener) = self.listener.take() {
            self.stop.stop();
            self.ear = listener.join().ok();
        }
    }
}

impl Host for Tty {
    fn listen(&mut self, into: Sender<Event>) {
        self.into = Some(into);
        self.start();
    }

    fn size(&self) -> io::Result<Size> {
        self.shared.terminal.size()
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.windows(3).any(|w| w == b"\x1b_G") {
            self.shared.pictures.store(true, SeqCst);
        }
        self.shared.terminal.write(bytes)
    }

    fn edit(&mut self, text: &str) -> Result<String, String> {
        self.pause();
        self.shared.leave();
        let edited = edit(text);
        if let Some(ear) = &mut self.ear {
            ear.forget_interrupt();
        }
        let entered = self.shared.enter();
        self.start();
        entered.map_err(|e| e.to_string())?;
        edited.map_err(|e| e.to_string())
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        self.pause();
        self.shared.leave();
        if thread::panicking() {
            return;
        }
        let _ = panic::take_hook();
        if let Ok(mut hook) = self.shared.hook.lock()
            && let Some(hook) = hook.take()
        {
            panic::set_hook(hook);
        }
        let mut notes = self
            .shared
            .notes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for note in notes.drain(..) {
            eprintln!("{note}");
        }
    }
}

/// The daemon takes no longer prompt.
const LONGEST: u64 = 1 << 20;

/// Opens the text in the person's editor, and gives back what it saved.
fn edit(text: &str) -> io::Result<String> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
        .ok_or_else(|| io::Error::other("Set VISUAL or EDITOR to edit the prompt."))?;
    // Some editors save copies beside the file, so each edit has a private folder that goes
    // away with everything in it.
    let folder = tempfile::Builder::new()
        .prefix("vapor-edit-")
        .permissions(private_file::directory_permissions()?)
        .tempdir()?;
    edit_in(folder.path(), &editor, text)
}

fn edit_in(folder: &Path, editor: &str, text: &str) -> io::Result<String> {
    let words = shell_words::split(editor).map_err(io::Error::other)?;
    let Some((program, args)) = words.split_first() else {
        return Err(io::Error::other("The editor's command is empty."));
    };
    let path = folder.join("prompt.md");
    private_file::open(&path, private_file::Create::New)?.write_all(text.as_bytes())?;
    let status = Command::new(program)
        .args(args)
        .arg(&path)
        .status()
        .map_err(|e| io::Error::other(format!("Vapor couldn't start {program}: {e}")))?;
    if !status.success() {
        return Err(io::Error::other(
            "The editor reported an error, so the prompt is as it was.",
        ));
    }
    let mut edited = String::new();
    std::fs::File::open(&path)?
        .take(LONGEST)
        .read_to_string(&mut edited)?;
    // Editors end a file with a new line that nobody typed.
    if edited.ends_with('\n') && !text.ends_with('\n') {
        edited.pop();
    }
    Ok(edited)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_signal_restores_the_terminal_even_when_nobody_reads_the_frame() {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        use std::sync::mpsc::channel;
        use std::time::Duration;

        const CHILD: &str = "VAPOR_TEST_BLOCKED_FRAME";
        if std::env::var_os(CHILD).is_some() {
            let mut tty = Tty::open().unwrap();
            let (into, _events) = channel();
            tty.listen(into);
            let cancelled = tty.write(&vec![b'#'; 1024 * 1024]).is_err() && tty.signal().is_some();
            drop(tty);
            // The test harness would itself print into the full terminal.
            std::process::exit(if cancelled { 42 } else { 1 });
        }

        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let modes = || pair.master.get_termios().unwrap();
        let before = modes();
        let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
        command.args(["--exact", thread::current().name().unwrap(), "--nocapture"]);
        command.env(CHILD, "1");
        let mut child = pair.slave.spawn_command(command).unwrap();
        let pid = child.process_id().unwrap().to_string();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (started, frame) = channel();
        thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(n @ 1..) = reader.read(&mut buffer) {
                if buffer[..n].contains(&b'#') {
                    let _ = started.send(());
                    break;
                }
            }
        });
        if frame.recv_timeout(Duration::from_secs(30)).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the frame never started");
        }
        assert_ne!(modes(), before);
        let (done, ended) = channel();
        thread::spawn(move || drop(done.send(child.wait())));
        let signal = |name: &str| Command::new("kill").args([name, &pid]).status().unwrap();
        assert!(signal("-TERM").success());
        let Ok(status) = ended.recv_timeout(Duration::from_secs(2)) else {
            signal("-KILL");
            panic!("the screen waited for a reader after SIGTERM");
        };
        assert_eq!(status.unwrap().exit_code(), 42);
        assert_eq!(modes(), before);
    }

    #[test]
    fn leaving_undoes_every_mode_that_entering_set() {
        for on in ENTER.split("\x1b[?").skip(1) {
            let Some(mode) = on.split(['h', 'l']).next() else {
                continue;
            };
            let set = on.as_bytes()[mode.len()] == b'h';
            let undo = format!("\x1b[?{mode}{}", if set { 'l' } else { 'h' });
            assert!(LEAVE.contains(&undo), "{undo:?}");
        }
        assert!(
            LEAVE.ends_with("\x1b[?1049l"),
            "the shell's screen comes last"
        );
        assert!(LEAVE.contains("\x1b[?25h"));
        let mouse = LEAVE.find("\x1b[?1003l").zip(LEAVE.find("\x1b[?1000l"));
        assert!(mouse.is_some_and(|(moves, clicks)| moves < clicks));
        assert_eq!(ENTER.contains("\x1b[>1u"), LEAVE.contains("\x1b[<u"));
    }

    #[test]
    fn an_editor_may_replace_the_file() {
        let folder = tempfile::tempdir().unwrap();
        let editor = r#"sh -c '
            set -eu
            test "$(cat "$1")" = original
            printf "edited\n" > "$1.new"
            mv "$1.new" "$1"
        ' editor"#;
        assert_eq!(
            edit_in(folder.path(), editor, "original").unwrap(),
            "edited"
        );
    }

    #[test]
    fn an_editor_that_fails_changes_nothing() {
        for (editor, words) in [
            ("sh -c 'echo x > \"$1\"; exit 1' editor", "as it was"),
            ("/no/such/editor", "/no/such/editor"),
            ("'open quote", ""),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let error = edit_in(folder.path(), editor, "original").unwrap_err();
            assert!(error.to_string().contains(words), "{error}");
        }
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Takes the terminal for the screen, and puts it back as it was, also after a crash.

use crate::paint::END_FRAME;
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
use vapor_os::terminal::{Deaf, Ear, Heard, Size, Stop, Terminal};

/// A second screen, no wrapping, clicks and the wheel, where the pointer is, a word when the
/// person goes to another window, pasted text in brackets, a word when the terminal turns
/// light or dark, keys that can be told apart, a thin cursor, and a title. Some terminals know
/// one of the first two modes for the mouse at a time, so the one that has both comes last.
const ENTER: &str = "\x1b[?1049h\x1b[?7l\x1b[?1000h\x1b[?1003h\x1b[?1006h\x1b[?1004h\
    \x1b[?2004h\x1b[?2031h\x1b[>1u\x1b[5 q\x1b[22;0t\x1b]2;Vapor\x07";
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
                let _ = self.terminal.write_cleanup(pictures::CLEAR.as_bytes());
            }
            let _ = self.terminal.write_cleanup(LEAVE.as_bytes());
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
                    Heard::Bytes(n) => Event::bytes(&buffer[..n]),
                    Heard::Resized => Event::Resized,
                    Heard::ReduceMotion(reduced) => Event::ReduceMotion(reduced),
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
    #[cfg(all(unix, feature = "desktop"))]
    fn desktop(&self) -> Option<(std::fs::File, std::fs::File)> {
        vapor_os::terminal::desktop_channel()
    }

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
        let terminal = &self.shared.terminal;
        let result = terminal.write(bytes);
        if result.is_err() && bytes.ends_with(END_FRAME.as_bytes()) {
            // Release synchronized output before any other cleanup reaches the terminal.
            let _ = terminal.write_cleanup(END_FRAME.as_bytes());
        }
        result
    }

    fn copy_to_window(&mut self, text: &str) -> io::Result<bool> {
        self.shared.terminal.copy_to_desktop(text)
    }

    fn edit(&mut self, text: &str) -> Result<String, String> {
        self.pause();
        // The terminal can send signals from leave until raw mode is back.
        let edited = Deaf::new().and_then(|_deaf| {
            self.shared.leave();
            let edited = edit(text);
            self.shared.enter()?;
            edited
        });
        self.start();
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
    // Some editors save copies beside the file, so each edit has a private folder.
    let folder = tempfile::Builder::new()
        .prefix("vapor-edit-")
        .permissions(private_file::directory_permissions()?)
        .tempdir()?;
    edit_in(folder, &editor, text)
}

fn edit_in(folder: tempfile::TempDir, editor: &str, text: &str) -> io::Result<String> {
    let words = shell_words::split(editor).map_err(io::Error::other)?;
    let Some((program, args)) = words.split_first() else {
        return Err(io::Error::other("The editor's command is empty."));
    };
    let path = folder.path().join("prompt.md");
    private_file::open(&path, private_file::Create::New)?.write_all(text.as_bytes())?;
    let mut command = Command::new(program);
    command.args(args).arg(&path);
    Deaf::lend_to(&mut command);
    let status = command
        .status()
        .map_err(|e| io::Error::other(format!("Vapor couldn't start {program}: {e}")))?;
    let saved = if status.success() {
        read_edit(&path)
    } else {
        Err(io::Error::other(
            "The editor reported an error, so the prompt is as it was.",
        ))
    };
    saved.map_err(|error| {
        // An editor can save and still report an error. The Mac's own vi does so after one
        // mistyped command.
        let as_it_was = || std::fs::read(&path).is_ok_and(|now| now == text.as_bytes());
        if !path.is_file() || as_it_was() {
            return error;
        }
        let _ = folder.keep();
        io::Error::new(error.kind(), format!("{error} Open\n{}", path.display()))
    })
}

fn read_edit(path: &Path) -> io::Result<String> {
    // Check bytes first. The limit can fall in the middle of a letter.
    let mut bytes = Vec::new();
    private_file::open_regular(path)?
        .take(LONGEST + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LONGEST {
        return Err(io::Error::other("The prompt exceeds 1 MiB."));
    }
    let text = String::from_utf8(bytes).map_err(|_| io::Error::other("The edit isn't UTF-8."))?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(io::Error::other(
            "The prompt can't show a control character.",
        ));
    }
    // The prompt removes the editor's final newline.
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{self, Screen};
    use crate::view::Which;

    #[cfg(unix)]
    #[test]
    fn a_signal_halfway_through_a_frame_ends_it_before_clearing_pictures() {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        use std::sync::mpsc::channel;
        use std::time::Duration;

        const CHILD: &str = "VAPOR_TEST_HALF_FRAME";
        const HALF: &str = "\x1b[?2026hhalf";
        if std::env::var_os(CHILD).is_some() {
            let mut tty = Tty::open().unwrap();
            let (into, events) = channel();
            tty.listen(into);
            tty.write(pictures::ASK.as_bytes()).unwrap();
            tty.write(HALF.as_bytes()).unwrap();
            // Wait for the signal between writes so the cut is always in the same place.
            let signal = Command::new("kill")
                .args(["-TERM", &std::process::id().to_string()])
                .status()
                .unwrap();
            assert!(signal.success());
            while !matches!(
                events.recv_timeout(Duration::from_secs(5)).unwrap(),
                Event::End(Some(_))
            ) {}
            assert!(tty.write(b"missing\x1b[?2026l").is_err());
            return;
        }

        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
        command.args(["--exact", thread::current().name().unwrap(), "--nocapture"]);
        command.env(CHILD, "1");
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let mut seen = Vec::new();
        let mut buffer = [0; 1024];
        while let Ok(n @ 1..) = reader.read(&mut buffer) {
            seen.extend_from_slice(&buffer[..n]);
        }
        assert!(child.wait().unwrap().success());
        let seen = String::from_utf8_lossy(&seen);
        let (_, after) = seen.split_once(HALF).unwrap();
        assert!(
            after.starts_with(&format!("\x1b[?2026l{}{LEAVE}", pictures::CLEAR)),
            "{after:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_restores_the_terminal_even_when_nobody_reads_the_frame() {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        use std::sync::mpsc::channel;
        use std::time::Duration;

        const CHILD: &str = "VAPOR_TEST_BLOCKED_FRAME";
        if let Some(progress) = std::env::var_os(CHILD) {
            // The terminal itself can't report which call got stuck.
            let mut progress = std::fs::File::create_new(progress).unwrap();
            let mut tty = Tty::open().unwrap();
            let (into, _events) = channel();
            tty.listen(into);
            writeln!(progress, "writing the frame").unwrap();
            let frame = format!("\x1b[?2026h{}{END_FRAME}", "#".repeat(1024 * 1024));
            let cancelled = tty.write(frame.as_bytes()).is_err() && tty.signal().is_some();
            writeln!(progress, "dropping the terminal").unwrap();
            drop(tty);
            // The test harness would itself print into the full terminal.
            writeln!(progress, "exiting the process").unwrap();
            std::process::exit(if cancelled { 42 } else { 1 });
        }

        let folder = tempfile::tempdir().unwrap();
        let progress = folder.path().join("progress");
        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let modes = || pair.master.get_termios().unwrap();
        let before = modes();
        let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
        command.args(["--exact", thread::current().name().unwrap(), "--nocapture"]);
        command.env(CHILD, &progress);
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
            let progress = std::fs::read_to_string(progress).unwrap_or_default();
            signal("-KILL");
            let stage = progress.lines().last().unwrap_or("starting");
            panic!("the screen waited for a reader after SIGTERM while {stage}");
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

    fn rejected_edit(root: &Path, saved: &[u8]) -> (std::path::PathBuf, String) {
        let folder = tempfile::tempdir_in(root).unwrap();
        let path = folder.path().join("prompt.md");
        std::fs::write(folder.path().join("prompt.md.new"), saved).unwrap();
        let editor = r#"sh -c 'mv "$1.new" "$1"' editor"#;
        let error = edit_in(folder, editor, "draft").unwrap_err().to_string();
        assert!(error.contains(path.to_str().unwrap()));
        assert!(std::fs::read(&path).unwrap() == saved);
        (path, error)
    }

    #[test]
    fn an_oversized_edit_keeps_the_draft_and_shows_where_to_find_every_byte() {
        use crate::keys::Input;
        use crate::paint::Canvas;
        use crate::theme::Theme;

        let root = tempfile::tempdir().unwrap();
        let (path, error) = rejected_edit(root.path(), &vec![b'x'; (1 << 20) + 1]);
        let mut screen = Screen::new(screen::parts(), None, None);
        screen.input(Input::Paste("draft".into()), 0);
        screen.edited(Which::Prompt, Err(error));
        assert_eq!(screen.save(None).parts["prompt"]["field"]["text"], "draft");
        for cols in [40, 60, 80] {
            screen.resize(cols, 24);
            let canvas = Canvas::new(screen.frame(), 24, &Theme::default());
            let shown: String = canvas.grid.text().lines().map(str::trim).collect();
            assert!(shown.contains("1 MiB"));
            assert!(shown.contains(path.to_str().unwrap()));
        }
    }

    #[test]
    fn the_editor_limit_counts_bytes_before_decoding_text() {
        let root = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir_in(root.path()).unwrap();
        let path = folder.path().to_owned();
        let mut text = "x".repeat(1 << 20);
        assert!(edit_in(folder, "true", &text).unwrap() == text);
        assert!(!path.exists());

        text.pop();
        text.push('鍵');
        let (_, error) = rejected_edit(root.path(), text.as_bytes());
        assert!(error.contains("1 MiB"));
    }

    #[test]
    fn unreadable_edits_stay_in_the_file() {
        let root = tempfile::tempdir().unwrap();
        for saved in [b"x\xffy", b"x\0y"] {
            rejected_edit(root.path(), saved);
        }
    }

    #[test]
    fn an_editor_may_replace_the_file() {
        let folder = tempfile::tempdir().unwrap();
        let editor = r#"sh -c '
            set -eu
            test "$(cat "$1")" = original
            printf "edited\n\n" > "$1.new"
            mv "$1.new" "$1"
        ' editor"#;
        let edited = edit_in(folder, editor, "original").unwrap();
        let mut screen = Screen::new(screen::parts(), None, None);
        screen.edited(Which::Prompt, Ok(edited));
        assert_eq!(
            screen.save(None).parts["prompt"]["field"]["text"],
            "edited\n"
        );
    }

    #[test]
    fn what_an_editor_saved_outlives_its_error() {
        let root = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir_in(root.path()).unwrap();
        let path = folder.path().join("prompt.md");
        let editor = r#"sh -c 'echo "a long prompt" > "$1"; exit 1' editor"#;
        let error = edit_in(folder, editor, "original").unwrap_err().to_string();
        assert!(error.contains("as it was"), "{error}");
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "a long prompt\n");
    }

    #[test]
    fn an_editor_that_fails_changes_nothing() {
        for (editor, words) in [
            ("false", "as it was"),
            ("/no/such/editor", "/no/such/editor"),
            ("'open quote", ""),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().to_owned();
            let error = edit_in(folder, editor, "original").unwrap_err();
            assert!(error.to_string().contains(words), "{error}");
            assert!(!path.exists());
        }
    }
}

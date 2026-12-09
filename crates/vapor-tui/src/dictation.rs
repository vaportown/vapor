//! Interactive terminal dictation. The Mac app's helper owns the microphone and recognition;
//! this side starts it, asks it to finish, and reads its words. Nothing here sends a prompt.
use crate::TuiState;
use crate::voice::{self, HostFacts, VoiceOut};
use serde::Deserialize;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, Sender, TryRecvError, channel},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// One line of the native recorder protocol. Each preview replaces the previous partial; a
/// line of a kind this build does not know fails to parse and is skipped.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", content = "text", rename_all = "lowercase")]
pub enum SpeechEvent {
    Recording(String),
    Preview(String),
    Final(String),
    Error(String),
}

/// The terminal guard is dropped before this owner joins. Slow or incompatible helpers
/// therefore cannot strand the shell in raw mode or block interactive redraws.
pub(crate) struct RecorderReaper {
    sender: Option<Sender<Child>>,
    worker: Option<JoinHandle<()>>,
}
impl RecorderReaper {
    pub(crate) fn new() -> Self {
        Self::with_grace(Duration::from_millis(400))
    }
    fn with_grace(grace: Duration) -> Self {
        let (sender, retired) = channel();
        let worker = thread::spawn(move || {
            for child in retired {
                reap(child, grace);
            }
        });
        Self {
            sender: Some(sender),
            worker: Some(worker),
        }
    }
}
impl Drop for RecorderReaper {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn reap(mut child: Child, grace: Duration) {
    fn exited(child: &mut Child, grace: Duration) -> bool {
        let deadline = Instant::now() + grace;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return true,
                Err(_) => return false,
                Ok(None) if Instant::now() >= deadline => return false,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    if exited(&mut child, grace) {
        return;
    }
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        if exited(&mut child, grace) {
            return;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

const CLOSED: &str = "The recorder closed before returning a transcript.";
/// The longest helper line read; a piece's text is capped lower when it is inserted.
const LINE_CAP: u64 = 1024 * 1024;

pub(crate) struct Dictation {
    child: Option<Child>,
    reaper: Sender<Child>,
    input: Option<ChildStdin>,
    events: Receiver<SpeechEvent>,
}

impl Dictation {
    fn spawn(mut command: Command, reaper: &RecorderReaper) -> Result<Self, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => voice::NO_APP.to_owned(),
                _ => format!("The recorder could not start: {e}"),
            })?;
        let mut reader = BufReader::new(child.stdout.take().ok_or("Missing recorder output")?);
        let (send, events) = channel();
        std::thread::spawn(move || {
            let mut line = Vec::new();
            loop {
                line.clear();
                // A line longer than the cap is read to its end and skipped, so the reader
                // never holds more than the cap plus one buffer.
                match (&mut reader).take(LINE_CAP).read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if !line.ends_with(b"\n") && line.len() as u64 == LINE_CAP => {
                        let mut rest = Vec::new();
                        loop {
                            rest.clear();
                            match (&mut reader).take(LINE_CAP).read_until(b'\n', &mut rest) {
                                Ok(0) | Err(_) => return,
                                Ok(_) if rest.ends_with(b"\n") => break,
                                Ok(_) => {}
                            }
                        }
                    }
                    // Lines that are not UTF-8 JSON of a known kind are skipped.
                    Ok(_) => {
                        if let Ok(event) = serde_json::from_slice(&line)
                            && send.send(event).is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self {
            input: child.stdin.take(),
            child: Some(child),
            reaper: reaper.sender.as_ref().ok_or("Recorder shut down")?.clone(),
            events,
        })
    }

    /// Stops the helper at once and waits for it: the way out of the terminal interface.
    /// After SIGKILL the wait is bounded by the kernel, not by the helper.
    fn kill(&mut self) {
        self.input.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub(crate) fn finish(&mut self) {
        if let Some(mut input) = self.input.take() {
            let _ = input.write_all(b"finish\n");
        }
    }

    /// Events received so far, and why the helper went away if it did. Never waits.
    fn poll(&mut self) -> (Vec<SpeechEvent>, Option<String>) {
        let mut events = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => return (events, None),
                Err(TryRecvError::Disconnected) => {
                    let code = self
                        .child
                        .as_mut()
                        .and_then(|c| c.try_wait().ok().flatten())
                        .and_then(|s| s.code())
                        .filter(|c| *c != 0);
                    let why = match code {
                        Some(code) => format!(
                            "The recorder stopped with code {code} before returning a transcript."
                        ),
                        None => CLOSED.to_owned(),
                    };
                    return (events, Some(why));
                }
            }
        }
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        self.finish();
        if let Some(child) = self.child.take() {
            let _ = self.reaper.send(child);
        }
    }
}

type Launcher = Box<dyn Fn() -> Result<Command, String>>;

/// Runs the voice machine's requests against the helper. Tests give it a fake helper.
pub(crate) struct VoiceDriver {
    reaper: RecorderReaper,
    capture: Option<Dictation>,
    launch: Launcher,
}

/// However the terminal interface ends (a quit, an error, a panic unwinding, or a signal
/// the run loop turned into a quit), an open recording's helper is killed and reaped before
/// the reaper is joined, so the microphone closes and the exit cannot wait on the helper.
impl Drop for VoiceDriver {
    fn drop(&mut self) {
        if let Some(mut capture) = self.capture.take() {
            capture.kill();
        }
    }
}

impl VoiceDriver {
    pub(crate) fn new(launch: Launcher) -> Self {
        Self {
            reaper: RecorderReaper::new(),
            capture: None,
            launch,
        }
    }

    /// Whether voice can work here, for `/voice`. Checks without starting anything.
    pub(crate) fn check(&self) -> Result<(), String> {
        (self.launch)().map(drop)
    }

    pub(crate) fn run(
        &mut self,
        state: &mut TuiState,
        outs: Vec<VoiceOut>,
    ) -> Vec<crate::TuiAction> {
        let mut actions = Vec::new();
        for out in outs {
            match out {
                VoiceOut::Start => {
                    self.capture = None;
                    match (self.launch)().and_then(|c| Dictation::spawn(c, &self.reaper)) {
                        Ok(capture) => self.capture = Some(capture),
                        Err(line) => state.voice_start_failed(line),
                    }
                }
                VoiceOut::Finish => {
                    if let Some(capture) = self.capture.as_mut() {
                        capture.finish();
                    }
                }
                VoiceOut::Cancel => self.capture = None,
                VoiceOut::Action(action) => actions.push(*action),
            }
        }
        actions
    }

    /// Reads the helper's lines and advances the clock. Never waits for inference.
    pub(crate) fn poll(&mut self, state: &mut TuiState, now: Instant) -> Vec<crate::TuiAction> {
        let mut actions = Vec::new();
        if let Some(capture) = self.capture.as_mut() {
            let (events, closed) = capture.poll();
            let mut done = false;
            for event in events {
                done |= matches!(event, SpeechEvent::Final(_) | SpeechEvent::Error(_));
                let outs = state.voice_event(event, now);
                actions.extend(self.run(state, outs));
                if done {
                    break;
                }
            }
            if done {
                self.capture = None;
            } else if let Some(why) = closed {
                self.capture = None;
                let outs = state.voice_fail(&why);
                actions.extend(self.run(state, outs));
            }
        }
        let outs = state.voice_tick(now);
        actions.extend(self.run(state, outs));
        actions
    }
}

/// The Mac app's helper, after the checks that say why voice cannot work on this host.
pub(crate) fn app_helper() -> Result<Command, String> {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let binary = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Applications/Vapor.app/Contents/MacOS/Vapor"))
        .into_iter()
        .chain([PathBuf::from(
            "/Applications/Vapor.app/Contents/MacOS/Vapor",
        )])
        .find(|path| path.is_file());
    let ssh = set("SSH_CONNECTION") || set("SSH_TTY");
    let macos = cfg!(target_os = "macos");
    let protocol_ok = || {
        let Some(plist) = binary
            .as_ref()
            .and_then(|b| b.parent())
            .and_then(|macos| macos.parent())
            .map(|contents| contents.join("Info.plist"))
        else {
            return false;
        };
        Command::new("/usr/bin/plutil")
            .args([
                "-extract",
                "VaporTerminalDictationProtocol",
                "raw",
                "-o",
                "-",
            ])
            .arg(plist)
            .output()
            .is_ok_and(|out| {
                out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "1"
            })
    };
    let app = binary.is_some();
    let facts = HostFacts {
        ssh,
        macos,
        app,
        protocol_ok: !ssh && macos && app && protocol_ok(),
    };
    voice::availability(&facts).map_err(str::to_owned)?;
    let mut command = Command::new(binary.ok_or(voice::NO_APP)?);
    command.arg("--dictate-prompt");
    Ok(command)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::GraphicsMode;
    use crate::voice::{FINISH_WAIT, PIECE_CAP, VoiceMode, VoicePhase, VoiceStep};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use vapor_app_core::InputMode;

    #[test]
    fn a_stuck_owned_helper_is_reaped_after_its_input_is_closed() {
        let child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
        let start = Instant::now();
        reap(child, Duration::from_millis(10));
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    fn composer() -> TuiState {
        let mut state = TuiState::new(
            Default::default(),
            GraphicsMode::UnicodeTruecolor,
            String::new(),
            String::new(),
        );
        state.editor = InputMode::Composer;
        state
    }

    /// A driver whose helper is a shell script written for the test, never the app.
    fn fake(script: &'static str) -> VoiceDriver {
        VoiceDriver {
            reaper: RecorderReaper::with_grace(Duration::from_millis(10)),
            capture: None,
            launch: Box::new(move || {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", script]);
                Ok(command)
            }),
        }
    }

    fn press(state: &mut TuiState, driver: &mut VoiceDriver, code: KeyCode, now: Instant) {
        let key = KeyEvent::new(code, KeyModifiers::empty());
        match state.voice_key(key, now, false) {
            VoiceStep::Took(outs) => assert!(driver.run(state, outs).is_empty()),
            VoiceStep::Pass => {
                state.handle_modified_key(code, KeyModifiers::empty());
            }
        }
    }

    /// Polls with a frozen clock until the helper's output has been read.
    fn settle(
        state: &mut TuiState,
        driver: &mut VoiceDriver,
        now: Instant,
        until: impl Fn(&TuiState) -> bool,
    ) -> Vec<crate::TuiAction> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut actions = Vec::new();
        while !until(state) {
            assert!(
                Instant::now() < deadline,
                "helper never answered: {:?}",
                state.voice.phase
            );
            actions.extend(driver.poll(state, now));
            thread::sleep(Duration::from_millis(1));
        }
        actions
    }

    const WORDS: &str = r#"echo '{"kind":"recording","text":""}'
echo '{"kind":"surprise","text":"skipped"}'
echo '{"kind":"preview","text":"the bui"}'
read line
echo '{"kind":"final","text":"the build"}'"#;

    #[test]
    fn a_fake_helper_pauses_into_the_prompt_and_enter_sends_after_the_words() {
        let t0 = Instant::now();
        let mut state = composer();
        let mut driver = fake(WORDS);
        for c in "Check".chars() {
            press(&mut state, &mut driver, KeyCode::Char(c), t0);
        }
        press(&mut state, &mut driver, KeyCode::F(2), t0);
        settle(&mut state, &mut driver, t0, |s| s.voice.live == "the bui");
        assert_eq!(state.voice.phase, VoicePhase::Listening);
        assert_eq!(state.draft, "Check", "live words stay out of the draft");
        let t1 = t0 + Duration::from_secs(3);
        press(&mut state, &mut driver, KeyCode::F(2), t1);
        settle(&mut state, &mut driver, t1, |s| {
            s.voice.phase == VoicePhase::Paused
        });
        assert_eq!(state.draft, "Check the build");
        assert_eq!(state.voice.elapsed(), Duration::from_secs(3));
        // Resume is a new piece; Enter while listening finishes, inserts, and then sends.
        let t2 = t1 + Duration::from_secs(1);
        press(&mut state, &mut driver, KeyCode::F(2), t2);
        settle(&mut state, &mut driver, t2, |s| {
            s.voice.phase == VoicePhase::Listening
        });
        press(&mut state, &mut driver, KeyCode::Enter, t2);
        let sent = settle(&mut state, &mut driver, t2, |s| {
            s.voice.phase == VoicePhase::Idle
        });
        assert_eq!(
            sent,
            vec![crate::TuiAction::Dispatch(
                "Check the build the build".into()
            )]
        );
    }

    #[test]
    fn each_helper_failure_keeps_the_words_and_says_why() {
        let t0 = Instant::now();
        for (script, line) in [
            (
                r#"echo '{"kind":"recording","text":""}'; echo '{"kind":"preview","text":"so far"}'; echo '{"kind":"error","text":"Microphone access is required for dictation."}'; exit 1"#,
                "Turn it on for Ghostty in System Settings",
            ),
            (
                r#"echo '{"kind":"error","text":"Download the speech model in Vapor Settings before dictating."}'; exit 1"#,
                "Download the speech model in Vapor Settings before dictating.",
            ),
            (
                r#"echo '{"kind":"recording","text":""}'; echo '{"kind":"preview","text":"so far"}'; exit 3"#,
                "before returning a transcript.",
            ),
        ] {
            let mut state = composer();
            state.voice.mode = VoiceMode::Hold;
            state.voice.terminal_app = voice::terminal_app("ghostty").map(str::to_owned);
            let mut driver = fake(script);
            press(&mut state, &mut driver, KeyCode::F(2), t0);
            settle(&mut state, &mut driver, t0, |s| {
                matches!(s.voice.phase, VoicePhase::Failed(_))
            });
            let notice = state.voice.notice.clone().unwrap();
            assert!(notice.contains(line), "{notice}");
            assert!(notice.ends_with("Voice is off; F2 tries again."));
            assert_eq!(state.voice.mode, VoiceMode::Off, "Space types spaces again");
            if script.contains("so far") {
                assert_eq!(state.draft, "so far", "words heard before the failure stay");
            }
            press(&mut state, &mut driver, KeyCode::Char(' '), t0);
            assert!(state.draft.ends_with(' '));
        }
    }

    #[test]
    fn an_absent_helper_says_why_and_starts_nothing() {
        let t0 = Instant::now();
        let mut state = composer();
        let mut driver = VoiceDriver {
            reaper: RecorderReaper::with_grace(Duration::from_millis(10)),
            capture: None,
            launch: Box::new(|| Ok(Command::new("/nonexistent/vapor-test-helper"))),
        };
        press(&mut state, &mut driver, KeyCode::F(2), t0);
        assert!(driver.capture.is_none());
        assert_eq!(state.voice.phase, VoicePhase::Idle);
        assert_eq!(state.voice.notice.as_deref(), Some(voice::NO_APP));
        driver.launch = Box::new(|| Err(voice::OVER_SSH.to_owned()));
        assert_eq!(driver.check(), Err(voice::OVER_SSH.to_owned()));
    }

    /// A helper that ignores its input, SIGTERM, and SIGHUP, and never ends by itself.
    const STUBBORN: &str =
        r#"trap '' TERM HUP; echo '{"kind":"recording","text":""}'; while :; do sleep 1; done"#;

    /// Starts listening with [`STUBBORN`] and returns the helper's process id.
    fn recording(driver: &mut VoiceDriver) -> (TuiState, u32) {
        let t0 = Instant::now();
        let mut state = composer();
        press(&mut state, driver, KeyCode::F(2), t0);
        settle(&mut state, driver, t0, |s| {
            s.voice.phase == VoicePhase::Listening
        });
        let pid = driver
            .capture
            .as_ref()
            .unwrap()
            .child
            .as_ref()
            .unwrap()
            .id();
        (state, pid)
    }

    /// Whether a process with this id exists, zombies included.
    fn alive(pid: u32) -> bool {
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    const EXIT_BOUND: Duration = Duration::from_secs(2);

    #[test]
    fn quitting_while_recording_kills_the_helper_and_returns_in_bounded_time() {
        // The production reaper, whose grace once made this exit wait forever.
        let mut driver = fake(STUBBORN);
        driver.reaper = RecorderReaper::new();
        let (_state, pid) = recording(&mut driver);
        assert!(alive(pid));
        let start = Instant::now();
        drop(driver);
        assert!(start.elapsed() < EXIT_BOUND, "{:?}", start.elapsed());
        assert!(!alive(pid), "helper {pid} outlived the terminal interface");
    }

    #[test]
    fn an_error_leaving_the_loop_while_recording_kills_the_helper() {
        let mut driver = fake(STUBBORN);
        let (_state, pid) = recording(&mut driver);
        fn fails(driver: VoiceDriver) -> std::io::Result<()> {
            let _owned = driver;
            Err(std::io::Error::other("terminal gone"))?;
            Ok(())
        }
        let start = Instant::now();
        assert!(fails(driver).is_err());
        assert!(start.elapsed() < EXIT_BOUND);
        assert!(!alive(pid));
    }

    #[test]
    fn a_panic_while_recording_kills_the_helper_as_it_unwinds() {
        let mut driver = fake(STUBBORN);
        let (_state, pid) = recording(&mut driver);
        let start = Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _owned = driver;
            panic!("a bug while recording");
        }));
        assert!(result.is_err());
        assert!(start.elapsed() < EXIT_BOUND);
        assert!(!alive(pid));
    }

    #[test]
    fn sighup_and_sigterm_end_the_loop_and_the_helper_with_it() {
        use signal_hook::consts::{SIGHUP, SIGTERM};
        for signal in [SIGHUP, SIGTERM] {
            let mut driver = fake(STUBBORN);
            let (_state, pid) = recording(&mut driver);
            let signals = crate::ExitSignals::watch().unwrap();
            assert_eq!(signals.received(), None);
            signal_hook::low_level::raise(signal).unwrap();
            let deadline = Instant::now() + EXIT_BOUND;
            while signals.received().is_none() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            // The loop's condition reads this, and leaving the loop drops the driver.
            assert_eq!(signals.received(), Some(signal));
            let start = Instant::now();
            drop(driver);
            assert!(start.elapsed() < EXIT_BOUND);
            assert!(!alive(pid));
        }
    }

    #[test]
    fn a_hung_helper_is_paused_at_the_cap_and_given_up_after_the_wait() {
        let t0 = Instant::now();
        let mut state = composer();
        let mut driver = fake(
            r#"echo '{"kind":"recording","text":""}'; echo '{"kind":"preview","text":"two minutes"}'; read line; exec sleep 5"#,
        );
        press(&mut state, &mut driver, KeyCode::F(2), t0);
        settle(&mut state, &mut driver, t0, |s| {
            s.voice.live == "two minutes"
        });
        let cap = t0 + PIECE_CAP;
        driver.poll(&mut state, cap);
        assert_eq!(state.voice.phase, VoicePhase::Finishing);
        assert_eq!(state.voice.elapsed(), PIECE_CAP);
        driver.poll(&mut state, cap + FINISH_WAIT);
        assert!(
            driver.capture.is_none(),
            "the hung helper is handed to the reaper"
        );
        assert!(matches!(state.voice.phase, VoicePhase::Failed(_)));
        assert_eq!(state.draft, "two minutes");
    }
}

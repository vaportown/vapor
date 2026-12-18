// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Interactive terminal dictation. The Mac app's helper owns the microphone and recognition;
//! this side starts it, asks it to finish, and reads its words. Nothing here sends a prompt.
mod meeting;

use crate::TuiState;
use crate::voice::{self, HostFacts, VoiceOut};
use serde::Deserialize;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, Sender, TryRecvError, channel, sync_channel},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// One line of the native recorder protocol. Each preview replaces the previous partial; a
/// line of a kind this build does not know fails to parse and is skipped.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", content = "text", rename_all = "lowercase")]
pub enum SpeechEvent {
    Final(String),
    Error(String),
    Preview(String),
    Recording(String),
    // Only the separate meeting decoder can deliver these messages.
    #[serde(skip)]
    Confirmed {
        sequence: u32,
        words: String,
    },
    #[serde(skip)]
    Finished(u32),
}

/// How long a helper whose input was closed may take to finish before it is killed. Closing
/// its input is its stop signal: it prints what it heard and removes its own temporary
/// recording. A helper killed without that notice leaves the recording in the app's cache
/// folder, which nothing removes today.
pub(crate) const POLITE_WAIT: Duration = Duration::from_millis(1_500);

/// The terminal guard is dropped before this owner joins. Slow or incompatible helpers
/// therefore cannot strand the shell in raw mode or block interactive redraws. Each retired
/// helper is waited for on its own thread, so joining takes one polite wait at most.
pub(crate) struct RecorderReaper {
    sender: Option<Sender<Child>>,
    worker: Option<JoinHandle<()>>,
}
impl RecorderReaper {
    pub(crate) fn new() -> Self {
        Self::with_grace(POLITE_WAIT)
    }
    fn with_grace(grace: Duration) -> Self {
        let (sender, retired) = channel::<Child>();
        let worker = thread::spawn(move || {
            let mut waits = Vec::new();
            for child in retired {
                waits.push(thread::spawn(move || reap(child, grace)));
            }
            for wait in waits {
                let _ = wait.join();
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

/// Waits up to `grace` for a helper whose input is closed, then kills and reaps it.
fn reap(mut child: Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
        }
    }
}

const CLOSED: &str = "The recorder closed before returning a transcript.";
/// The longest helper line read; a piece's text is capped lower when it is inserted.
const LINE_CAP: u64 = 1024 * 1024;

pub(crate) struct Dictation {
    events: Receiver<SpeechEvent>,
    child: Option<Child>,
    input: Option<ChildStdin>,
    reaper: Sender<Child>,
}

impl Dictation {
    fn spawn(mut command: Command, reaper: &RecorderReaper, long: bool) -> Result<Self, String> {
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
        let (send, events) = sync_channel(16);
        std::thread::spawn(move || {
            let mut line = Vec::new();
            loop {
                line.clear();
                if long {
                    let event = match (&mut reader)
                        .take(meeting::LINE_CAP)
                        .read_until(b'\n', &mut line)
                    {
                        Ok(0) | Err(_) => break,
                        Ok(_) => meeting::decode(&line),
                    };
                    let Some(event) = event else {
                        let _ = send.send(SpeechEvent::Error("Incomplete meeting line".into()));
                        break;
                    };
                    let done = matches!(&event, SpeechEvent::Finished(_) | SpeechEvent::Error(_));
                    if send.send(event).is_err() || done {
                        break;
                    }
                    continue;
                }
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
        let mut capture = Self {
            input: child.stdin.take(),
            child: Some(child),
            reaper: reaper.sender.as_ref().ok_or("Recorder shut down")?.clone(),
            events,
        };
        if long {
            capture
                .input
                .as_mut()
                .ok_or("Missing recorder input")?
                .write_all(meeting::START)
                .map_err(|_| "Meeting recorder unavailable")?;
        }
        Ok(capture)
    }

    /// The way out of the terminal interface: closes the helper's input, waits up to `wait`
    /// for it to finish, and only then kills and reaps it. Returns what it printed. After
    /// SIGKILL the wait is bounded by the kernel, not by the helper.
    fn stop(&mut self, wait: Duration) -> Vec<SpeechEvent> {
        self.finish();
        let mut events = Vec::new();
        let Some(mut child) = self.child.take() else {
            return events;
        };
        let deadline = Instant::now() + wait;
        let exited = loop {
            events.extend(self.events.try_iter());
            match child.try_wait() {
                Ok(Some(_)) => break true,
                Err(_) => break false,
                Ok(None) if Instant::now() >= deadline => break false,
                Ok(None) => thread::sleep(Duration::from_millis(5)),
            }
        };
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
            return events;
        }
        let _ = child.wait();
        // The reader may still hold the finished helper's last lines; it ends when the pipe
        // closes, or the wait is given up after a moment.
        let drain = Instant::now() + Duration::from_millis(100);
        while let Some(left) = drain.checked_duration_since(Instant::now()) {
            match self.events.recv_timeout(left) {
                Ok(event) => events.push(event),
                Err(_) => break,
            }
        }
        events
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
            // The recorder may keep writing. Give keys and redraws a turn.
            if events.len() == 16 {
                return (events, None);
            }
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

type Launcher = Box<dyn Fn(bool) -> Result<Command, String>>;

/// Runs the voice machine's requests against the helper. Tests give it a fake helper.
pub(crate) struct VoiceDriver {
    reaper: RecorderReaper,
    launch: Launcher,
    capture: Option<Dictation>,
    note: Option<String>,
    polite: Duration,
}

/// However the terminal interface ends (a quit, an error, a panic unwinding, or a signal
/// the run loop turned into a quit), an open recording's helper is stopped politely, then
/// killed and reaped, before the reaper is joined. The microphone closes and the exit waits
/// at most one polite wait on the helper.
impl Drop for VoiceDriver {
    fn drop(&mut self) {
        if let Some(mut capture) = self.capture.take() {
            capture.stop(self.polite);
        }
    }
}

impl VoiceDriver {
    pub(crate) fn new(launch: Launcher) -> Self {
        Self {
            reaper: RecorderReaper::new(),
            capture: None,
            note: None,
            launch,
            polite: POLITE_WAIT,
        }
    }

    /// The interface is ending normally: the helper gets its polite stop, and the words it
    /// prints meanwhile go into the draft. Nothing is sent.
    pub(crate) fn close(&mut self, state: &mut TuiState, now: Instant) {
        let Some(mut capture) = self.capture.take() else {
            return;
        };
        state.voice.unarm_send();
        for event in capture.stop(self.polite) {
            if let Some(id) = self.note.as_deref() {
                state.note_speech(id, event, now)
            } else {
                state.voice_event(event, now);
            }
        }
    }

    /// Whether voice can work here, for `/voice`. Checks without starting anything.
    pub(crate) fn check(&self) -> Result<(), String> {
        (self.launch)(false).map(drop)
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
                    self.note = None;
                    self.capture = None;
                    match (self.launch)(false)
                        .and_then(|c| Dictation::spawn(c, &self.reaper, false))
                    {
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

    fn poll_note(&mut self, state: &mut TuiState, now: Instant) {
        let request = state.note_capture(now);
        if self.note.is_some() && self.note.as_ref() != request.as_ref().map(|r| &r.0) {
            self.capture = None;
            self.note = None;
        }
        let Some((id, stop)) = request else { return };
        if self.note.is_none() {
            if self.capture.is_some() || stop {
                state.note_speech(&id, SpeechEvent::Error(String::new()), now);
                return;
            }
            let long = state.long_meeting();
            match (self.launch)(long).and_then(|c| Dictation::spawn(c, &self.reaper, long)) {
                Ok(capture) => {
                    self.note = Some(id.clone());
                    self.capture = Some(capture)
                }
                Err(why) => {
                    state.note_speech(&id, SpeechEvent::Error(why), now);
                    return;
                }
            }
        }
        if let Some(capture) = self.capture.as_mut() {
            if stop {
                capture.finish()
            }
            let (events, closed) = capture.poll();
            for event in events {
                state.note_speech(&id, event, now);
                if !state.recording_note() {
                    break;
                }
            }
            if let Some(why) = closed {
                state.note_speech(&id, SpeechEvent::Error(why), now)
            }
            if !state.recording_note() {
                self.capture = None;
                self.note = None;
            }
        }
    }

    /// Reads the helper's lines and advances the clock. Never waits for inference.
    pub(crate) fn poll(&mut self, state: &mut TuiState, now: Instant) -> Vec<crate::TuiAction> {
        if self.note.is_some() || state.note_mic_requested() {
            self.poll_note(state, now);
            return Vec::new();
        }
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
pub(crate) fn app_helper(long: bool) -> Result<Command, String> {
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
                if long {
                    "VaporTerminalMeetingProtocol"
                } else {
                    "VaporTerminalDictationProtocol"
                },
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
    command.arg(if long {
        "--transcribe-meeting"
    } else {
        "--dictate-prompt"
    });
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
    /// The polite wait is scaled down here so the timed test run stays short; the bound
    /// itself is checked against [`POLITE_WAIT`] in `the_exit_bound_stays_under_two_and_a_half_seconds`.
    fn fake(script: &'static str) -> VoiceDriver {
        VoiceDriver {
            reaper: RecorderReaper::with_grace(Duration::from_millis(10)),
            capture: None,
            note: None,
            launch: Box::new(move |_| {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", script]);
                Ok(command)
            }),
            polite: Duration::from_millis(30),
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

    fn meeting_editor() -> (TuiState, Instant) {
        use crate::app::panel::{Answer, Request};
        use serde_json::json;
        use vapor_proto::panel::{App, Panel, Tab};

        let mut snapshot = vapor_proto::PoolSnapshot::default();
        snapshot.metadata.insert("rex-panel".into(), "1".into());
        let mut state = TuiState::new(snapshot, GraphicsMode::UnicodeTruecolor, "Rex", "Local");
        state.set_terminal_width(54);
        state.handle_key(KeyCode::Char('1'));
        state.update_tasks(vec![
            serde_json::from_value(json!({
                "id":"meeting","host_id":"local","session_id":"wrapper","title":"Design",
                "state":"working","provider":"codex","project":"Terminal","cwd":"/demo",
                "prompt":"Ask later","rex_session":"fixture","headline":"Review notes","created_at_secs":5,"updated_at_secs":10
            }))
            .unwrap(),
        ]);
        state.handle_key(KeyCode::Enter);
        let now = Instant::now();
        let request = state.panel_request(now, true).unwrap();
        let Request::Read(subject) = &*request else {
            panic!()
        };
        let mut panel = Panel::initial(subject.clone());
        panel.tabs = vec![Tab {
            id: "minutes".into(),
            title: "Notes".into(),
            target: None,
            pinned: true,
            app: App::Notes,
        }];
        state.finish_panel(&request, Some(Answer::Panel(panel)));
        let list = state.panel_request(now, true).unwrap();
        let Request::Reader(q) = &*list else { panic!() };
        state.finish_panel(&list, q.answer(br#"{"notes":[]}"#).map(Answer::Reader));
        state.draft = "Separate question".into();
        state.handle_key(KeyCode::Char('v'));
        state.handle_key(KeyCode::Char('n'));
        state.paste_reading("Discussion");
        (state, now)
    }

    fn meeting_screen(state: &TuiState) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(54, 22)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw_frame(frame, state))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn the_helper_returns_a_meeting_segment_to_notes_and_leaves_the_draft_alone() {
        use crate::app::panel::Request;
        let (mut state, now) = meeting_editor();
        let mut driver = fake(
            r#"printf '%s\n' '{"kind":"recording","text":""}'
            read -r stop
            printf '%s\n' '{"kind":"final","text":"First discussion."}'"#,
        );
        state.handle_key(KeyCode::F(2));
        assert!(driver.poll(&mut state, now).is_empty());
        assert!(state.recording_note());
        state.handle_key(KeyCode::F(2));
        assert!(settle(&mut state, &mut driver, now, |s| !s.recording_note()).is_empty());
        assert_eq!(state.draft, "Separate question");
        assert!(state.panel_request(now, true).is_none());
        state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
        let submit = state.panel_request(now, true).unwrap();
        let Request::Reader(q) = &*submit else {
            panic!()
        };
        let (path, bytes) = q.post().unwrap();
        assert_eq!(path, "/v1/notes/save");
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["transcript"], "First discussion.");
    }

    // spec[verify app.notes.transcribe]
    #[test]
    fn the_meeting_helper_receives_start_and_finish_and_sends_only_confirmed_words() {
        use crate::app::panel::Request;
        let (mut state, now) = meeting_editor();
        let mut driver = fake(
            r#"read -r start
            test "$start" = meeting-v1 || exit 10
            echo '{"kind":"recording","text":""}'
            echo '{"kind":"confirmed","text":"First.","sequence":1}'
            echo '{"kind":"preview","text":"Guess"}'
            read -r stop
            test "$stop" = finish || exit 11
            echo '{"kind":"confirmed","text":" Last.","sequence":2}'
            echo '{"kind":"finished","text":"","sequence":2}'"#,
        );
        state.handle_key(KeyCode::F(3));
        assert!(driver.poll(&mut state, now).is_empty());
        assert!(driver.capture.is_none());
        assert!(meeting_screen(&state).contains("Enter start"));
        state.handle_key(KeyCode::Enter);
        assert!(state.long_meeting());
        assert!(
            settle(&mut state, &mut driver, now, |s| meeting_screen(s)
                .contains("Guess"))
            .is_empty()
        );
        state.handle_key(KeyCode::F(3));
        assert!(settle(&mut state, &mut driver, now, |s| !s.recording_note()).is_empty());
        assert!(driver.capture.is_none());
        assert!(meeting_screen(&state).contains("Finished"));
        assert_eq!(state.draft, "Separate question");
        assert!(state.panel_request(now, true).is_none());
        state.handle_modified_key(KeyCode::Char('s'), KeyModifiers::CONTROL);
        let submit = state.panel_request(now, true).unwrap();
        let Request::Reader(q) = &*submit else {
            panic!()
        };
        let (path, bytes) = q.post().unwrap();
        assert_eq!(path, "/v1/notes/save");
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["transcript"], "First. Last.");
    }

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
            assert!(
                notice.ends_with("Voice is off. F2 tries again."),
                "{notice}"
            );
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
            note: None,
            launch: Box::new(|_| Ok(Command::new("/nonexistent/vapor-test-helper"))),
            polite: Duration::from_millis(30),
        };
        press(&mut state, &mut driver, KeyCode::F(2), t0);
        assert!(driver.capture.is_none());
        assert_eq!(state.voice.phase, VoicePhase::Idle);
        assert_eq!(state.voice.notice.as_deref(), Some(voice::NO_APP));
        driver.launch = Box::new(|_| Err(voice::OVER_SSH.to_owned()));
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
    fn the_exit_bound_stays_under_two_and_a_half_seconds() {
        // The polite wait, the kill, and the last read of the helper's output.
        assert!(POLITE_WAIT + Duration::from_millis(100) < Duration::from_millis(2_500));
        assert_eq!(
            VoiceDriver::new(Box::new(|_| Err(String::new()))).polite,
            POLITE_WAIT
        );
    }

    /// A helper that stops when its input closes, after `delay`, and prints its words.
    fn finishing(delay: &'static str) -> VoiceDriver {
        let script: &'static str = Box::leak(
            format!(
                r#"echo '{{"kind":"recording","text":""}}'; echo '{{"kind":"preview","text":"last"}}'; read line; sleep {delay}; echo '{{"kind":"final","text":"last words"}}'"#
            )
            .into_boxed_str(),
        );
        fake(script)
    }

    /// Helpers that finish at once, after a moment, and never. Each runs as its own test so
    /// they overlap.
    #[test]
    fn a_quit_lets_a_helper_that_finishes_at_once_keep_its_words_unsent() {
        quit_with("0", true);
    }

    #[test]
    fn a_quit_waits_for_a_helper_that_finishes_after_a_moment() {
        quit_with("0.2", true);
    }

    #[test]
    fn a_quit_kills_a_helper_that_never_finishes_after_the_polite_wait() {
        quit_with("", false);
    }

    /// A helper that finishes is waited for only as long as it takes, so those cases use the
    /// real polite wait; the helper that never finishes uses a scaled one.
    fn quit_with(delay: &'static str, words: bool) {
        let wait = if words {
            POLITE_WAIT
        } else {
            Duration::from_millis(120)
        };
        let mut driver = if delay.is_empty() {
            fake(STUBBORN)
        } else {
            finishing(delay)
        };
        driver.polite = wait;
        let (mut state, pid) = recording(&mut driver);
        settle(&mut state, &mut driver, Instant::now(), |s| {
            !s.voice.live.is_empty() || !words
        });
        state.draft = "Fix".into();
        state.voice_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
            Instant::now(),
            false,
        );
        let start = Instant::now();
        driver.close(&mut state, Instant::now());
        let took = start.elapsed();
        assert!(
            took < wait + Duration::from_millis(400),
            "{delay}: {took:?}"
        );
        assert!(!alive(pid), "{delay}");
        if words {
            // A killed helper prints nothing more, so its words show it finished.
            assert_eq!(
                state.draft, "Fix last words",
                "{delay}: words kept, not sent"
            );
        } else {
            assert!(took >= wait);
            assert_eq!(state.draft, "Fix");
        }
        assert_eq!(state.editor, InputMode::Composer);
    }

    #[test]
    fn quitting_while_recording_kills_the_helper_and_returns_in_bounded_time() {
        // The production reaper, whose grace once made this exit wait forever.
        let mut driver = fake(STUBBORN);
        driver.reaper = RecorderReaper::with_grace(Duration::from_millis(30));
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
            assert!(
                !crate::ExitSignals::default_restored(),
                "caught, not fatal, while watching"
            );
            drop(signals);
            // The default action is back, so later shutdown code can still be ended by it.
            assert!(crate::ExitSignals::default_restored());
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

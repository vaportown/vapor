// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The same screen as a block of Rex, without a terminal of its own.
//!
//! An experiment with Rex 1.1.0-preview.2. Rex starts this program once for all of our blocks,
//! and both write one JSON object per line into a pipe. For each block that needs its screen,
//! Rex hands out a stream: a socket that takes what a terminal takes, and that brings input and
//! sizes in frames. [`Stream`] makes a [`Host`] of it, and [`drive`] does the rest.
//!
//! Nobody has described this protocol yet. What is here comes from watching the preview.

use crate::guard::ENTER;
use crate::link::Link;
use crate::run::{Ended, Event, Exit, Host, Options, drive};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::mem::ManuallyDrop;
use std::net::Shutdown;
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use vapor_os::process::raise_priority;
use vapor_os::terminal::Size;

/// The revision of Rex's interface that this was written against.
const REVISION: u32 = 64;
const CREATOR: &str = "town.vapor.home";
/// A longer frame than this means that the two sides no longer understand each other.
const LONGEST: u32 = 1 << 20;

/// Shows the screen in every block that Rex asks for, until Rex ends it. `Restart` means that
/// Vapor was updated, and that Rex should start the new program.
pub fn run(link: Arc<dyn Link>, options: Options) -> io::Result<Exit> {
    let (from, to) = pipes(&std::env::var("REX_PLUGIN_PIPES").unwrap_or_default())?;
    serve(from, to, link, options)
}

/// The two pipes that Rex names. The programs that this one starts don't get them, or Rex
/// would wait for those too.
fn pipes(named: &str) -> io::Result<(File, File)> {
    let none = || {
        let words = "Rex starts this command itself, as a plugin.";
        io::Error::new(io::ErrorKind::NotConnected, words)
    };
    let mut numbers = named.split(',').map(str::parse::<u16>);
    let (Some(Ok(from)), Some(Ok(to)), None) = (numbers.next(), numbers.next(), numbers.next())
    else {
        return Err(none());
    };
    let own = |number: u16| {
        // SAFETY: Rex opened both for this program, and nothing else here uses their numbers.
        // One that isn't open has no copy, and then nothing closes it either.
        let pipe = ManuallyDrop::new(unsafe { File::from_raw_fd(number.into()) });
        let copy = pipe.try_clone().map_err(|_| none())?;
        drop(ManuallyDrop::into_inner(pipe));
        Ok::<_, io::Error>(copy)
    };
    Ok((own(from)?, own(to)?))
}

/// What Rex says. Most messages have only a few of these.
#[derive(Deserialize)]
struct Said {
    #[serde(rename = "type")]
    kind: String,
    /// Only a question has a number, and Rex waits for its reply.
    id: Option<u64>,
    #[serde(default)]
    block_id: String,
    seq: Option<u64>,
    /// Where the streams are.
    data_endpoint: Option<PathBuf>,
    /// A folder that Rex keeps for this program.
    state_dir: Option<PathBuf>,
    token: Option<String>,
    size: Option<Cells>,
}

#[derive(Deserialize)]
struct Cells {
    columns: u32,
    rows: u32,
    cell_width: u32,
    cell_height: u32,
}

impl From<Cells> for Size {
    fn from(cells: Cells) -> Self {
        let fit = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
        Self {
            cols: fit(cells.columns),
            rows: fit(cells.rows),
            width: fit(cells.columns.saturating_mul(cells.cell_width)),
            height: fit(cells.rows.saturating_mul(cells.cell_height)),
        }
    }
}

enum News {
    Rex(String),
    /// Rex closed its pipe.
    Gone,
    /// This block's screen ended by itself.
    Ended(String, Exit),
}

fn serve(
    from: impl Read + Send + 'static,
    mut to: impl Write,
    link: Arc<dyn Link>,
    options: Options,
) -> io::Result<Exit> {
    let (tell, news) = channel();
    let lines = tell.clone();
    thread::spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            if lines.send(News::Rex(line)).is_err() {
                return;
            }
        }
        let _ = lines.send(News::Gone);
    });
    let mut blocks = Blocks {
        streams: PathBuf::new(),
        folder: PathBuf::new(),
        screens: HashMap::new(),
        link,
        options,
        tell,
    };
    let (mut exit, mut bye) = (Exit::Quit, false);
    for news in news {
        let answer = match news {
            News::Rex(line) => {
                let said: Said = serde_json::from_str(&line)?;
                bye = said.kind == "shutdown";
                if bye {
                    break;
                }
                blocks.answer(said)
            }
            News::Gone => break,
            News::Ended(block, Exit::Quit) => Some(json!({
                "type": "block.action", "block_id": block, "seq": 1, "action": { "type": "close" },
            })),
            News::Ended(_, Exit::Restart) => {
                exit = Exit::Restart;
                break;
            }
        };
        if let Some(answer) = answer {
            writeln!(to, "{answer}")?;
        }
    }
    for block in blocks.screens.keys().cloned().collect::<Vec<_>>() {
        blocks.end(&block);
    }
    if bye {
        writeln!(to, "{}", json!({ "type": "bye" }))?;
    }
    Ok(exit)
}

struct Blocks {
    streams: PathBuf,
    folder: PathBuf,
    screens: HashMap<String, Showing>,
    link: Arc<dyn Link>,
    options: Options,
    tell: Sender<News>,
}

struct Showing {
    socket: UnixStream,
    thread: JoinHandle<()>,
}

impl Blocks {
    fn answer(&mut self, said: Said) -> Option<Value> {
        let (kind, id) = (said.kind.clone(), said.id);
        let done = match kind.as_str() {
            "hello" => {
                self.streams = said.data_endpoint.unwrap_or_default();
                self.folder = said.state_dir.unwrap_or_default();
                return Some(json!({
                    "type": "welcome", "api_revision": REVISION, "version": env!("CARGO_PKG_VERSION"),
                    "creators": [{
                        "name": CREATOR, "title": "Vapor", "description": "Your coding agents.",
                        "flavors": [{
                            "name": "screen", "flavor": format!("{CREATOR}.screen"),
                            "title": "Vapor", "description": "Your coding agents.", "ui": ["terminal"],
                        }],
                        "api": { "methods": {}, "events": {} },
                    }],
                }));
            }
            // Rex gives up on a block that doesn't confirm its events.
            "block.event" => {
                return Some(json!({ "type": "ack", "block_id": said.block_id, "seq": said.seq }));
            }
            "terminal.open" => self.open(said),
            "block.close" => {
                self.end(&said.block_id);
                let _ = std::fs::remove_file(self.file(&said.block_id));
                Ok(())
            }
            // A screen starts with its stream, and it keeps its own file.
            "block.create" | "block.restore" | "block.snapshot" | "ping" => Ok(()),
            _ => Err(io::Error::other(format!("Vapor doesn't know {kind}."))),
        };
        let id = id?;
        Some(match done {
            Ok(()) => json!({ "type": "reply", "id": id, "result": {} }),
            Err(why) => json!({
                "type": "reply", "id": id, "error": { "code": "internal", "message": why.to_string() },
            }),
        })
    }

    /// Shows the screen on a new stream. Rex also asks for one when an earlier one broke.
    fn open(&mut self, said: Said) -> io::Result<()> {
        let token = said
            .token
            .and_then(|token| URL_SAFE_NO_PAD.decode(token).ok());
        let (Some(token), Some(size)) = (token, said.size) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let block = said.block_id;
        self.end(&block);
        let mut socket = UnixStream::connect(&self.streams)?;
        socket.write_all(&[&[1], &token[..]].concat())?;
        let mut stream = Stream {
            socket: socket.try_clone()?,
            size: Arc::new(Mutex::new(size.into())),
        };
        let options = Options {
            saved: Some(self.file(&block)),
            block: Some(block.clone()),
            ..self.options.clone()
        };
        let (link, tell, ended) = (self.link.clone(), self.tell.clone(), block.clone());
        let thread = thread::spawn(move || {
            let shown = stream
                .write(ENTER.as_bytes())
                .and_then(|()| drive(&mut stream, &*link, &options));
            match shown {
                Ok(Ended::Exit(exit)) => drop(tell.send(News::Ended(ended, exit))),
                Ok(_) => {}
                // Rex writes this into its log.
                Err(why) => eprintln!("{ended}: {why}"),
            }
        });
        self.screens.insert(block, Showing { socket, thread });
        Ok(())
    }

    /// Ends a block's screen, which first writes down the unsent prompt.
    fn end(&mut self, block: &str) {
        if let Some(showing) = self.screens.remove(block) {
            let _ = showing.socket.shutdown(Shutdown::Both);
            let _ = showing.thread.join();
        }
    }

    /// What a block keeps while Rex or this program starts again.
    fn file(&self, block: &str) -> PathBuf {
        self.folder
            .join(format!("{}.json", block.replace([':', '/'], "-")))
    }
}

/// A block's stream, which shows the screen as a terminal does.
struct Stream {
    socket: UnixStream,
    size: Arc<Mutex<Size>>,
}

impl Host for Stream {
    fn listen(&mut self, into: Sender<Event>) {
        let (socket, size) = (self.socket.try_clone(), self.size.clone());
        thread::spawn(move || {
            raise_priority();
            if let Ok(socket) = socket {
                let mut from = BufReader::new(socket);
                while let Ok(event) = frame(&mut from, &size) {
                    if into.send(event).is_err() {
                        return;
                    }
                }
            }
            let _ = into.send(Event::End(None));
        });
    }

    fn size(&self) -> io::Result<Size> {
        Ok(*self.size.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.socket.write_all(bytes)
    }

    fn edit(&mut self, _: &str) -> Result<String, String> {
        Err("A Rex block can't open your editor yet.".into())
    }
}

impl Drop for Stream {
    /// Also after a crash. Rex then opens another stream when the person presses a key.
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// The next frame from Rex: a byte for what it is, four for its length, and its content.
fn frame(from: &mut impl Read, size: &Mutex<Size>) -> io::Result<Event> {
    loop {
        let mut head = [0; 5];
        from.read_exact(&mut head)?;
        let [kind, long @ ..] = head;
        let long = u32::from_be_bytes(long);
        if long > LONGEST {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut content = vec![0; long as usize];
        from.read_exact(&mut content)?;
        match (kind, content.as_chunks::<4>().0) {
            (1, _) => return Ok(Event::Bytes(content)),
            (2, &[columns, rows, cell_width, cell_height, ..]) => {
                let cells = Cells {
                    columns: u32::from_be_bytes(columns),
                    rows: u32::from_be_bytes(rows),
                    cell_width: u32::from_be_bytes(cell_width),
                    cell_height: u32::from_be_bytes(cell_height),
                };
                *size.lock().unwrap_or_else(PoisonError::into_inner) = cells.into();
                return Ok(Event::Resized);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::FromDaemon;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;
    use vapor_proto::home::HomeRequest;
    use vapor_vt::VtScreen;

    const BLOCK: &str = "block:01a2a16d-9849-7672-b812-ef2980ae8ceb";

    /// Hands every feed that a screen opens to the test.
    struct Feeds(Mutex<Sender<Sender<FromDaemon>>>);

    impl Link for Feeds {
        fn listen(&self, into: Sender<FromDaemon>) {
            let _ = self.0.lock().unwrap().send(into);
        }

        fn ask(&self, _: u64, _: HomeRequest, _: Sender<FromDaemon>) {}
    }

    /// Plays Rex.
    struct Rex {
        to: UnixStream,
        from: BufReader<UnixStream>,
        streams: UnixListener,
        feeds: Receiver<Sender<FromDaemon>>,
        ended: JoinHandle<io::Result<Exit>>,
    }

    /// Nothing here takes this long, except something that would never come.
    fn patient(socket: UnixStream) -> UnixStream {
        let limit = Some(Duration::from_secs(60));
        socket.set_read_timeout(limit).unwrap();
        socket
    }

    impl Rex {
        fn start(folder: &Path) -> Self {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let socket = folder.join("rex.sock");
            let _ = std::fs::remove_file(&socket);
            let streams = UnixListener::bind(&socket).unwrap();
            let (feed, feeds) = channel();
            let ended = thread::spawn(move || {
                let link = Arc::new(Feeds(Mutex::new(feed)));
                serve(theirs.try_clone()?, theirs, link, Options::default())
            });
            let mut rex = Self {
                to: ours.try_clone().unwrap(),
                from: BufReader::new(patient(ours)),
                streams,
                feeds,
                ended,
            };
            rex.say(&json!({
                "type": "hello", "api_revision": 64, "data_endpoint": socket, "state_dir": folder,
            }));
            let welcome = rex.hears();
            assert_eq!(welcome["type"], "welcome");
            let flavor = &welcome["creators"][0]["flavors"][0]["flavor"];
            assert_eq!(flavor, "town.vapor.home.screen");
            rex
        }

        fn say(&mut self, message: &Value) {
            writeln!(self.to, "{message}").unwrap();
        }

        fn hears(&mut self) -> Value {
            let mut line = String::new();
            self.from.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        }

        fn asks(&mut self, mut question: Value) {
            question["id"] = 7.into();
            self.say(&question);
            let done = json!({ "type": "reply", "id": 7, "result": {} });
            assert_eq!(self.hears(), done, "{question}");
        }

        /// Shows a block, and returns its terminal.
        fn shows(&mut self, how: &str, block: &str) -> Pane {
            self.asks(json!({ "type": how, "block_id": block }));
            self.asks(json!({
                "type": "terminal.open", "block_id": block, "token": "AAECAwQFBgcICQoLDA0ODw",
                "size": { "columns": 80, "rows": 24, "cell_width": 10, "cell_height": 20 },
            }));
            let mut socket = patient(self.streams.accept().unwrap().0);
            let mut hello = [0; 17];
            socket.read_exact(&mut hello).unwrap();
            let token: Vec<u8> = (0..16).collect();
            assert_eq!((hello[0], &hello[1..]), (1, &token[..]));
            Pane {
                socket,
                screen: VtScreen::new(24, 80, 0),
                feed: self.feeds.recv().unwrap(),
            }
        }
    }

    /// A block's terminal in Rex.
    struct Pane {
        socket: UnixStream,
        screen: VtScreen,
        feed: Sender<FromDaemon>,
    }

    impl Pane {
        fn types(&mut self, keys: &str) {
            let long = u32::try_from(keys.len()).unwrap().to_be_bytes();
            let frame = [&[1], &long[..], keys.as_bytes()].concat();
            self.socket.write_all(&frame).unwrap();
        }

        fn text(&self) -> String {
            self.screen.visible_lines().join("\n")
        }

        /// Reads until the screen shows these words.
        fn shows(&mut self, words: &str) {
            while !self.text().contains(words) {
                assert!(
                    self.reads() > 0,
                    "it ended without {words}: {}",
                    self.text()
                );
            }
        }

        fn reads(&mut self) -> usize {
            let mut bytes = [0; 4096];
            let n = self.socket.read(&mut bytes).unwrap();
            self.screen.feed(&bytes[..n]);
            n
        }

        fn ends(&mut self) {
            while self.reads() > 0 {}
        }
    }

    #[test]
    fn two_blocks_are_two_screens_and_closing_one_leaves_the_other() {
        let folder = tempfile::tempdir().unwrap();
        let mut rex = Rex::start(folder.path());
        let mut one = rex.shows("block.create", BLOCK);
        let mut two = rex.shows("block.create", "block:two");
        one.types("Fix the login");
        two.types("Write the docs");
        one.shows("Fix the login");
        two.shows("Write the docs");
        assert!(!two.text().contains("Fix"), "{}", two.text());

        rex.asks(json!({ "type": "block.close", "block_id": BLOCK }));
        one.ends();
        two.types(" for it");
        two.shows("Write the docs for it");
        rex.say(&json!({ "type": "block.event", "block_id": "block:two", "seq": 3 }));
        let ack = json!({ "type": "ack", "block_id": "block:two", "seq": 3 });
        assert_eq!(rex.hears(), ack);
    }

    #[test]
    fn a_restored_block_has_its_unsent_prompt_and_a_closed_one_leaves_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let mut rex = Rex::start(folder.path());
        let mut pane = rex.shows("block.create", BLOCK);
        pane.types("Fix the login");
        pane.shows("Fix the login");
        rex.asks(json!({ "type": "block.snapshot", "block_id": BLOCK }));
        rex.say(&json!({ "type": "shutdown", "grace_ms": 5_000 }));
        assert_eq!(rex.hears(), json!({ "type": "bye" }));
        pane.ends();
        assert_eq!(rex.ended.join().unwrap().unwrap(), Exit::Quit);

        let mut rex = Rex::start(folder.path());
        rex.shows("block.restore", BLOCK).shows("Fix the login");
        rex.asks(json!({ "type": "block.close", "block_id": BLOCK }));
        let left = std::fs::read_dir(folder.path()).unwrap();
        let left: Vec<_> = left.map(|file| file.unwrap().file_name()).collect();
        assert_eq!(left, ["rex.sock"]);
    }

    #[test]
    fn a_stream_that_broke_is_opened_again() {
        let folder = tempfile::tempdir().unwrap();
        let mut rex = Rex::start(folder.path());
        let mut pane = rex.shows("block.create", BLOCK);
        pane.types("Fix the login");
        pane.shows("Fix the login");
        drop(pane);
        rex.shows("block.restore", BLOCK).shows("Fix the login");
    }

    #[test]
    fn quitting_closes_the_block() {
        let folder = tempfile::tempdir().unwrap();
        let mut rex = Rex::start(folder.path());
        let mut pane = rex.shows("block.create", BLOCK);
        pane.types("\x03\x03");
        let action = json!({
            "type": "block.action", "block_id": BLOCK, "seq": 1, "action": { "type": "close" },
        });
        assert_eq!(rex.hears(), action);
    }

    #[test]
    fn it_ends_with_the_pipe_and_with_an_update() {
        let folder = tempfile::tempdir().unwrap();
        for (update, exit) in [(false, Exit::Quit), (true, Exit::Restart)] {
            let mut rex = Rex::start(folder.path());
            let mut one = rex.shows("block.create", BLOCK);
            let mut two = rex.shows("block.create", "block:two");
            if update {
                one.feed.send(FromDaemon::Restart).unwrap();
            } else {
                rex.to.shutdown(Shutdown::Both).unwrap();
            }
            one.ends();
            two.ends();
            assert_eq!(rex.ended.join().unwrap().unwrap(), exit);
        }
    }

    #[test]
    fn without_rexs_pipes_it_says_so() {
        for named in ["", "3", "3,x", "-1,-1", "3,4,5", "65535,65535"] {
            let error = pipes(named).unwrap_err().to_string();
            assert!(
                error.starts_with("Rex starts this command"),
                "{named}: {error}"
            );
        }
    }

    #[test]
    fn a_frame_is_input_or_a_size_and_others_are_skipped() {
        let frames = [
            &b"\x01\0\0\0\x02ab"[..],
            b"\x09\0\0\0\x01?",
            b"\x02\0\0\0\x10\0\0\0\x64\0\0\0\x1e\0\0\0\x0a\0\0\0\x14",
            b"\x01\0\0\0\x05cut",
        ];
        let (frames, size) = (frames.concat(), Mutex::default());
        let mut from = &frames[..];
        let input = frame(&mut from, &size).unwrap();
        assert!(matches!(input, Event::Bytes(bytes) if bytes == b"ab"));
        assert!(matches!(frame(&mut from, &size).unwrap(), Event::Resized));
        let new = Size {
            cols: 100,
            rows: 30,
            width: 1_000,
            height: 600,
        };
        assert_eq!(*size.lock().unwrap(), new);
        assert!(frame(&mut from, &size).is_err());
        assert!(frame(&mut &b"\x01\xff\xff\xff\xff"[..], &size).is_err());
    }
}

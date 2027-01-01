// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! An empty home folder with stand-ins for the clients, Rex, the browser, and the daemon, for
//! tests that sign in. `tests/first_session.rs` uses it too.

use crate::client::LocalPoolStore;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{env, fs, thread};
use vapor_proto::AccountRecord;
use vapor_proto::home::{self as wire, HomeReply, Refusal};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Like Claude Code on a Mac, this keeps the login of a named folder apart from the login
/// of its own folder. Each sign-in takes the next account from the file `next`.
const CLAUDE: &str = r#"
login="$HOME/.claude/own-login"
[ -z "$CLAUDE_CONFIG_DIR" ] || login="$CLAUDE_CONFIG_DIR/named-login"
echo "claude $* in ${CLAUDE_CONFIG_DIR:-its own folder}" >> "$HOME/calls"
case "$1 $2" in
"auth status")
    [ -f "$login" ] || { echo '{"loggedIn":false}'; exit 1; }
    who=$(cat "$login")
    echo "{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"${who%/*}\",\"orgId\":\"${who#*/}\"}" ;;
"auth login") . "$HOME/sign-in" ;;
"auth logout") rm -f "$login" ;;
*) exit 9 ;;
esac
"#;

const CODEX: &str = r#"
login="$CODEX_HOME/auth.json"
case "$*" in
login)
    echo "codex login in $CODEX_HOME" >> "$HOME/calls"
    . "$HOME/sign-in" ;;
app-server*)
    account=null
    [ ! -f "$login" ] || account="{\"type\":\"chatgpt\",\"email\":\"$(cat "$login")\",\"accountId\":\"$(cat "$login")\"}"
    while IFS= read -r line; do
        case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
        id=${line#'{"id":'}
        case "$line" in
        *'"method":"account/read"'*) out="{\"account\":$account}" ;;
        *'"method":"account/rateLimits/read"'*) out="{\"accountId\":\"$(cat "$login")\"}" ;;
        *) out='{}' ;;
        esac
        echo "{\"id\":${id%%,*},\"result\":$out}"
    done ;;
*) exit 9 ;;
esac
"#;

const AGY: &str = r#"
login="$HOME/.gemini/antigravity-cli/login"
echo "agy $*" >> "$HOME/calls"
case "$*" in
"login --status")
    [ -f "$login" ] || { echo "Not signed in."; exit 1; }
    echo "Signed in as $(cat "$login") (Google OAuth)." ;;
login) . "$HOME/sign-in" ;;
logout) rm "$login" ;;
*) exit 9 ;;
esac
"#;

/// What the person does in the browser: pick the next account, or give up. When there is a pipe
/// with the name `browser`, this waits for an explicit answer.
const SIGN_IN: &str = r#"
if [ -p "$HOME/browser" ]; then
    echo "Choosing an account"
    read -r answer < "$HOME/browser" && [ "$answer" = continue ] || exit 1
fi
who=$(head -n 1 "$HOME/next")
tail -n +2 "$HOME/next" > "$HOME/rest"
mv "$HOME/rest" "$HOME/next"
[ -n "$who" ] && [ "$who" != "give up" ] || exit 1
mkdir -p "${login%/*}"
echo "$who" > "$login"
"#;

/// It runs, and it is new enough.
const REX: &str = r#"
case "$*" in
*" server.status") echo '{"api_revision":26}' ;;
*" config check") echo "path: $HOME/.config/rex/init.lua" ;;
*" config reload") ;;
*" keymap --json")
    bind='^rex.bind("cmd+j", "vapor")'
    ! grep -q "$bind" "$HOME/.config/rex/init.lua" 2> /dev/null || key='{"keys":["cmd+j"],"action":"vapor"}'
    echo "{\"bindings\":[$key]}" ;;
*" do -e "*)
    if [ -f "$HOME/silent-remote-control" ]; then exit 1
    elif [ -f "$HOME/no-remote-control" ]; then echo '{"remote_control":false}'
    else echo '{"remote_control":true}'; fi ;;
*) exit 9 ;;
esac
"#;

const BROWSER: &str = r#"
echo "opened $1" >> "$HOME/calls"
[ ! -f "$HOME/no-browser" ]
"#;

/// `launchctl` and `systemctl`. The service is the process in `service-pid`, if there is one. A
/// restart puts the new daemon in the place of an `old` one, and so does the daemon itself when
/// it is asked. launchd counts the programs in its process.
const SERVICE: &str = r#"
echo "service: $*" >> "$HOME/calls"
pid=$(cat "$HOME/service-pid" 2> /dev/null)
case "$*" in
"print "*)
    [ -n "$pid" ] || { echo 'Could not find service "town.vapor.vapord"' >&2; exit 113; }
    if [ -f "$HOME/old" ]; then execs=1; else execs=2; fi
    printf 'service = {\n\tstate = running\n\tpid = %s\n\texecs = %s\n}\n' "$pid" "$execs" ;;
"--user show "*)
    if [ -n "$pid" ]; then printf 'LoadState=loaded\nActiveState=active\nMainPID=%s\n' "$pid"
    else printf 'LoadState=not-found\nActiveState=inactive\nMainPID=0\n'; fi ;;
"kickstart -k "* | "--user restart "* | "kill SIGUSR2 "*) rm "$HOME/old" ;;
*) exit 9 ;;
esac
"#;

/// A home folder where only the stand-ins are.
#[derive(Clone)]
pub(crate) struct Home(pub(crate) PathBuf);

impl Home {
    /// Puts the stand-ins there, and returns the whole environment of a program that uses them
    /// and the daemon at this address.
    pub(crate) fn furnish(&self, daemon: SocketAddr) -> Vec<(&'static str, OsString)> {
        let programs = self.0.join("bin");
        fs::create_dir(&programs).unwrap();
        fs::write(self.0.join("sign-in"), SIGN_IN).unwrap();
        // One launch prepares every command before setup starts its timed checks.
        // Replacing a command by rename leaves the other links intact.
        let mut script = String::from("#!/bin/sh\ncase \"${0##*/}\" in\n");
        let commands = [
            ("claude", CLAUDE),
            ("codex", CODEX),
            ("agy", AGY),
            ("rex", REX),
            ("open", BROWSER),
            ("xdg-open", BROWSER),
            ("launchctl", SERVICE),
            ("systemctl", SERVICE),
        ];
        for (name, body) in commands {
            script.push_str(&format!("{name})\n{body}\n;;\n"));
        }
        script.push_str("*) exit 9 ;;\nesac\n");
        let client = self.0.join("client");
        vapor_test_support::write_ready_script(&client, &script, 0o755);
        for (name, _) in commands {
            fs::hard_link(&client, programs.join(name)).unwrap();
        }
        let path = env::join_paths([&programs, Path::new("/usr/bin"), Path::new("/bin")]);
        let program = |name| programs.join(name).into_os_string();
        vec![
            ("HOME", self.0.clone().into_os_string()),
            ("PATH", path.unwrap()),
            ("DO_NOT_TRACK", "1".into()),
            ("VAPOR_DAEMON_URL", format!("http://{daemon}").into()),
            ("VAPOR_CLAUDE_BIN", program("claude")),
            ("VAPOR_CODEX_BIN", program("codex")),
            ("VAPOR_AGY_BIN", program("agy")),
        ]
    }

    /// The accounts that the person picks in the browser, one for each sign-in.
    pub(crate) fn person_picks(&self, accounts: &[&str]) {
        fs::write(self.0.join("next"), accounts.join("\n") + "\n").unwrap();
    }

    /// Somebody signed in to Claude Code before Vapor came.
    pub(crate) fn uses_claude(&self, account: &str) {
        fs::create_dir_all(self.0.join(".claude")).unwrap();
        fs::write(self.0.join(".claude/own-login"), account).unwrap();
    }

    /// The daemon runs from here on. It writes its token for the person first, as always.
    pub(crate) fn daemon_runs(&self) {
        let folder = self.0.join(".local/share/vapor");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("local-token"), "token").unwrap();
        fs::write(self.0.join("running"), "").unwrap();
    }

    pub(crate) fn store(&self) -> LocalPoolStore {
        LocalPoolStore::open(self.0.join(".config/vapor/pool.json")).unwrap()
    }

    /// The pool file from an earlier release that could pause a login.
    pub(crate) fn paused(&self, id: &vapor_proto::AccountId, reason: &str) -> AccountRecord {
        let path = self.0.join(".config/vapor/pool.json");
        let mut pool: vapor_proto::PoolSnapshot =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let row = pool.accounts.iter_mut().find(|acc| acc.id == *id).unwrap();
        row.readiness = vapor_proto::AccountReadiness::Held {
            reason: reason.into(),
        };
        let old = row.clone();
        fs::write(path, serde_json::to_vec(&pool).unwrap()).unwrap();
        old
    }

    /// Each login's ID, name, and folder below the home folder.
    pub(crate) fn logins(&self) -> Vec<(String, String, Option<String>)> {
        let rows = self.store().snapshot().unwrap().accounts;
        rows.into_iter()
            .map(|row| {
                let folder = row.config_dir.map(|dir| {
                    let below = Path::new(&dir).strip_prefix(&self.0).unwrap();
                    below.to_str().unwrap().to_owned()
                });
                (row.id.0, row.label, folder)
            })
            .collect()
    }

    pub(crate) fn row(&self, id: &str) -> AccountRecord {
        let rows = self.store().snapshot().unwrap().accounts;
        rows.into_iter().find(|row| row.id.0 == id).unwrap()
    }

    /// Adds a line to the file where every stand-in says what it was asked.
    pub(crate) fn note(&self, line: &str) {
        let file = self.0.join("calls");
        let calls = fs::OpenOptions::new().append(true).create(true).open(file);
        let line = format!("{line}\n");
        calls.unwrap().write_all(line.as_bytes()).unwrap();
    }

    pub(crate) fn calls(&self, containing: &str) -> usize {
        let calls = fs::read_to_string(self.0.join("calls")).unwrap_or_default();
        calls
            .lines()
            .filter(|call| call.contains(containing))
            .count()
    }

    /// What the daemon answers, if it runs. It keeps the logins where the program itself keeps
    /// them without a daemon.
    pub(crate) fn answer(&self, asked: Asked) {
        if !self.0.join("running").is_file() {
            return;
        }
        let act = format!("POST {}", wire::ACT);
        let (status, reply) = match asked.what.as_str() {
            "GET /v1/health" => (200, format!(r#"{{"status":"ok","version":"{VERSION}"}}"#)),
            "GET /v2/meta" => (200, format!(r#"{{"version":"{VERSION}","runningJobs":0}}"#)),
            "GET /v1/snapshot" => {
                let pool = self.store().snapshot().unwrap();
                (200, serde_json::to_string(&pool).unwrap())
            }
            "POST /v1/accounts/new" | "POST /v1/accounts" => {
                let row = serde_json::from_slice(&asked.body).unwrap();
                let saved = self.store().upsert_account(row).unwrap();
                (200, serde_json::to_string(&saved).unwrap())
            }
            what if what == act => {
                self.note(&String::from_utf8_lossy(&asked.body));
                let reply = match fs::read_to_string(self.0.join("refuse")) {
                    Ok(say) => HomeReply::Refused {
                        why: Refusal::Failed,
                        say,
                    },
                    Err(_) => HomeReply::Done,
                };
                (200, serde_json::to_string(&reply).unwrap())
            }
            _ => (404, String::new()),
        };
        asked.answer(status, &reply);
    }
}

/// A request to a stand-in daemon.
pub(crate) struct Asked {
    /// The method and the path, such as `GET /v1/health`.
    pub(crate) what: String,
    #[allow(dead_code)]
    pub(crate) auth: Option<String>,
    pub(crate) body: Vec<u8>,
    socket: TcpStream,
}

impl Asked {
    fn read(socket: TcpStream) -> std::io::Result<Self> {
        let mut reader = BufReader::new(socket);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if reader.read_line(&mut head)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
        }
        let length = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "));
        let auth = head.lines().find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.trim().to_owned())
        });
        let mut body = vec![0; length.map_or(0, |n| n.parse().unwrap())];
        reader.read_exact(&mut body)?;
        let what: Vec<_> = head.split(' ').take(2).collect();
        Ok(Self {
            what: what.join(" "),
            auth,
            body,
            socket: reader.into_inner(),
        })
    }

    /// Answers. The connection ends when the caller drops it.
    pub(crate) fn answer(mut self, status: u16, body: &str) -> TcpStream {
        let head = format!("HTTP/1.1 {status} Status\r\nConnection: close\r\n\r\n");
        // Whoever asked may be gone.
        let _ = self.socket.write_all((head + body).as_bytes());
        self.socket
    }
}

/// Serves requests at a free port of this computer, each on a thread of its own.
pub(crate) fn serve(handle: impl Fn(Asked) + Send + Sync + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let handle = Arc::new(handle);
    thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let handle = handle.clone();
            thread::spawn(move || Asked::read(socket).map(|asked| handle(asked)));
        }
    });
    at
}

/// Runs the test that calls this in a process of its own, where the home folder is empty and
/// everything else is a stand-in.
pub(crate) fn alone<F: Future<Output = ()>>(test: impl FnOnce(Home) -> F) {
    alone_in_shell(&[], test);
}

/// Like [`alone`], in a pane of Rex.
pub(crate) fn alone_in_rex<F: Future<Output = ()>>(test: impl FnOnce(Home) -> F) {
    let pane = [("TERM_PROGRAM", "rex"), ("REX_BLOCK", "pane")];
    alone_with(|_| pane.map(|(name, value)| (name, value.into())), test);
}

/// Like [`alone`], in a shell that names folders below the home folder.
pub(crate) fn alone_in_shell<F: Future<Output = ()>>(
    folders: &[(&str, &str)],
    test: impl FnOnce(Home) -> F,
) {
    let below = |home: PathBuf| {
        let folders = folders.iter();
        folders.map(move |(name, folder)| (*name, home.join(folder)))
    };
    alone_with(below, test);
}

fn alone_with<'a, V, F>(variables: impl FnOnce(PathBuf) -> V, test: impl FnOnce(Home) -> F)
where
    V: IntoIterator<Item = (&'a str, PathBuf)>,
    F: Future<Output = ()>,
{
    const HOME: &str = "VAPOR_SIGN_IN_TEST_HOME";
    if let Some(home) = env::var_os(HOME) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        return runtime.block_on(test(Home(home.into())));
    }
    let folder = tempfile::tempdir().unwrap();
    let home = Home(folder.path().canonicalize().unwrap());
    let daemon = home.clone();
    let at = serve(move |asked| daemon.answer(asked));
    let ended = std::process::Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            test_of(&test),
            "--include-ignored",
            "--nocapture",
        ])
        .env_clear()
        .envs(home.furnish(at))
        .env(HOME, &home.0)
        .envs(variables(home.0.clone()))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ended.stdout);
    let failed = String::from_utf8_lossy(&ended.stderr);
    assert!(
        ended.status.success() && said.contains("1 passed"),
        "{said}\n{failed}"
    );
}

/// The name of the test that made this closure, as the test program knows it.
fn test_of<T>(_: &T) -> &'static str {
    let closure = std::any::type_name::<T>();
    let (_, test) = closure.split_once("::").unwrap();
    test.strip_suffix("::{{closure}}").unwrap()
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the setup on the screen learns from this computer and does there: which clients are
//! installed, who is signed in to them, and a service that keeps the daemon running.
//!
//! The screen calls this on threads of its own, so everything here may wait.

use super::logins::{self, Account, Place, Reading, Shell};
use crate::client::VaporClient;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use vapor_home::first_run::{Computer, Found, Here, LocalState, Program, PullProgress, Startup};
use vapor_os::paths::Platform;
use vapor_proto::ProviderKind;
use vapor_proto::home::{self as wire, Client, HomeReply, HomeRequest, Rex};

/// The clients that can have a login in Vapor, in the order of the list.
const CLIENTS: [(Client, ProviderKind); 3] = [
    (Client::Claude, ProviderKind::Claude),
    (Client::Codex, ProviderKind::Codex),
    (Client::Antigravity, ProviderKind::Antigravity),
];
const REX_PAGE: &str = "https://www.superlogical.com/rex";
pub(crate) const SILENT: &str =
    "The service started, but Vapor's daemon doesn't answer. Run `vapor doctor` to see why.";
const FOREGROUND: &str =
    r#"Run `vapord --state "$HOME/.config/vapor/pool.json"` in another pane and leave it running."#;
/// The daemon answers when Rex has opened the pane.
const OPENS_WITHIN: Duration = Duration::from_secs(30);

/// The computer that this program runs on. `managed` says that its daemon is the one that
/// the system's service starts, and not another one that the person started.
pub(crate) fn this_computer(managed: bool) -> Option<Arc<dyn Computer>> {
    Some(Arc::new(local(
        vapor_os::paths::local_client_home()?,
        managed,
    )))
}

/// Run the same service setup as the first-run screen, after a person
/// chooses setup in an app. A readiness check never comes through here.
pub(crate) async fn setup_service(home: PathBuf) -> Result<(), String> {
    local(home, true).daemon().await.map(|_| ())
}

fn local(home: PathBuf, managed: bool) -> ThisComputer {
    // A container has no services. systemd itself looks for this folder to tell.
    let has_services = !crate::systemd::applies() || Path::new("/run/systemd/system").is_dir();
    let service = (managed && has_services).then(|| Service {
        file: crate::doctor::service_file(&home),
        install: crate::daemon::install_for_setup,
        start: crate::daemon::start_for_setup,
        // It answers within a second, unless the computer is very busy.
        starts_within: Duration::from_secs(15),
    });
    ThisComputer {
        home,
        service,
        found: Mutex::default(),
        pause: Duration::from_secs(5),
    }
}

#[derive(Debug)]
struct ThisComputer {
    home: PathBuf,
    /// Absent when the person runs the daemon another way.
    service: Option<Service>,
    /// The sign-ins that the last look found, for the button that adds them.
    found: Mutex<Vec<(Client, Place, Account)>>,
    /// The time between two looks.
    pause: Duration,
}

#[derive(Debug)]
struct Service {
    file: PathBuf,
    install: fn() -> Result<(), String>,
    start: fn() -> Result<(), String>,
    starts_within: Duration,
}

impl Service {
    /// The system starts the daemon at each login. An install that stopped halfway doesn't
    /// count.
    fn is_installed(&self) -> bool {
        let halfway =
            || crate::systemd::applies() && crate::systemd::pending_install(&self.file).is_some();
        self.file.is_file() && !halfway()
    }
}

/// Waits for this on the current thread.
fn wait<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Vapor couldn't start this: {error}"))?
        .block_on(work)
}

impl ThisComputer {
    /// Whether Vapor has a login. One that can't be read counts too: nobody new has any.
    async fn has_login(&self) -> bool {
        let Ok(client) = VaporClient::from_env() else {
            return true;
        };
        let Ok(pool) = client.snapshot().await else {
            return true;
        };
        CLIENTS
            .iter()
            .any(|(_, client)| !logins::rows(pool.clone(), *client, &self.home).is_empty())
    }

    /// Asks each client that is installed who is signed in, all at once.
    fn ask(&self, programs: &[(Client, Place, Option<PathBuf>)]) -> Vec<(Client, Place, Reading)> {
        std::thread::scope(|scope| {
            let asked: Vec<_> = programs
                .iter()
                .filter_map(|(client, place, program)| {
                    let program = program.as_ref()?;
                    let asking = scope.spawn(move || place.read(program, &self.home, false));
                    Some((*client, place.clone(), asking))
                })
                .collect();
            asked
                .into_iter()
                .map(|(client, place, asking)| {
                    (client, place, asking.join().unwrap_or(Reading::Unknown))
                })
                .collect()
        })
    }

    /// An installation that failed halfway can leave its unit file on disk. The person
    /// may have followed the advice to run the daemon in another pane instead.
    async fn startup(&self) -> Startup {
        let Some(service) = &self.service else {
            return Startup::Manual;
        };
        if service.is_installed() {
            return Startup::Automatic;
        }
        if let Ok(client) = VaporClient::local_from_env()
            && client.health().await.unwrap_or(false)
        {
            return Startup::Manual;
        }
        Startup::Install
    }

    /// Use a running local daemon whoever started it. Starting a second one can also
    /// make it compete with the first for the same socket.
    async fn daemon(&self) -> Result<VaporClient, String> {
        // The person's token goes to it.
        crate::client::local_endpoint()?;
        let client = VaporClient::from_env()?;
        if client.health().await? {
            return Ok(client);
        }
        let Some(service) = &self.service else {
            return Err(format!("Vapor's daemon isn't running. {FOREGROUND}"));
        };
        if !service.is_installed() {
            (service.install)().map_err(|why| {
                let why = why.trim_end_matches('.');
                format!("Vapor couldn't install its service. {why}. {FOREGROUND}")
            })?;
        } else {
            (service.start)()?;
        }
        let until = Instant::now() + service.starts_within;
        loop {
            if Instant::now() > until {
                return Err(SILENT.into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            if client.health().await? {
                return Ok(client);
            }
        }
    }

    /// Looks at everything once, and returns what `report` said last.
    fn look_once(&self, report: &mut dyn FnMut(Here) -> bool) -> bool {
        // A managed device or unreadable configuration must never trigger
        // subscription discovery or import a login named by the shell.
        let catalog = vapor_providers::connections::read(&self.home);
        let may_sign_in = catalog.as_ref().is_ok_and(|c| !c.policy.connections_only);
        let programs = CLIENTS.map(|(client, kind)| {
            let program = logins::program(kind, &self.home);
            (client, Place::own(kind, &self.home), program)
        });
        let known = wait(async {
            let rex = crate::doctor::ask_rex(crate::rex::find_rex_binary());
            let has_login = async { may_sign_in && self.has_login().await };
            Ok(tokio::join!(rex, has_login, self.startup()))
        });
        let (rex, subscription, startup) = known.unwrap_or((None, true, Startup::Install));
        let configured = !may_sign_in || catalog.is_ok_and(|c| !c.connections.is_empty());
        let login = subscription || configured;
        let mut here = Here {
            // A Rex that gives no answer may still start. The daemon says how that ends.
            rex: rex.unwrap_or(Rex::Connecting),
            startup,
            login,
            clients: programs
                .iter()
                .map(|(client, _, program)| match program {
                    Some(_) => (*client, Found::Asking),
                    None => (*client, Found::NotInstalled),
                })
                .collect(),
        };
        let goes_on = report(here.clone());
        if subscription && may_sign_in {
            // Only this program sees the folder that the person's shell names.
            let _ = wait(async {
                let client = VaporClient::from_env()?;
                if let Some(Shell::Known(row)) = logins::shell_login(&client, &self.home).await? {
                    client.upsert_account(&row).await?;
                }
                Ok(())
            });
        }
        if login || !goes_on {
            return goes_on;
        }
        let mut signed_in = Vec::new();
        for (client, place, reading) in self.ask(&programs) {
            let found = match reading {
                Reading::SignedIn(account) => {
                    signed_in.push((client, place, account));
                    Found::SignedIn
                }
                Reading::SignedOut | Reading::Unknown => Found::SignedOut,
            };
            if let Some(row) = here.clients.iter_mut().find(|(row, _)| *row == client) {
                row.1 = found;
            }
        }
        *self.found.lock().unwrap_or_else(PoisonError::into_inner) = signed_in;
        report(here)
    }
}

fn open_page(page: &str) -> Result<(), String> {
    // Rex opens it where the person is, also when this computer is far away.
    let rex = crate::rex::find_rex_binary().filter(|_| crate::rex::is_inside_rex());
    let (program, first) = match rex {
        Some(rex) => (rex, Some("open")),
        None if Platform::current() == Platform::MacOs => ("open".into(), None),
        None => ("xdg-open".into(), None),
    };
    let opened = wait(async {
        let mut opening = tokio::process::Command::new(program)
            .args(first)
            .arg(page)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| error.to_string())?;
        // `xdg-open` can stay for as long as the browser does.
        match tokio::time::timeout(Duration::from_secs(3), opening.wait()).await {
            Ok(ended) => Ok(ended.is_ok_and(|ended| ended.success())),
            Err(_) => Ok(true),
        }
    });
    match opened {
        Ok(true) => Ok(()),
        _ => Err(format!("Open {page} in your browser.")),
    }
}

impl Computer for ThisComputer {
    fn look(&self, report: &mut dyn FnMut(Here) -> bool) {
        let mut looks = 0;
        while self.look_once(report) {
            looks += 1;
            // Whoever signs in elsewhere is back within minutes, and asking costs some work.
            std::thread::sleep(self.pause * if looks < 60 { 1 } else { 6 });
        }
    }

    fn add(&self, clients: &[Client]) -> Result<(), String> {
        vapor_providers::connections::allow_subscriptions()?;
        let found = self
            .found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        wait(async {
            let daemon = self.daemon().await?;
            for (client, place, account) in &found {
                if clients.contains(client) {
                    logins::add(&daemon, &logins::record(place, account), &self.home).await?;
                }
            }
            Ok(())
        })
    }

    fn sign_in(&self, client: Client) -> Result<(), String> {
        vapor_providers::connections::allow_subscriptions()?;
        wait(async {
            let daemon = self.daemon().await?;
            let request = serde_json::to_vec(&HomeRequest::AddLogin { client })
                .map_err(|error| error.to_string())?;
            let token = crate::client::local_actor_token(None)?;
            let (status, reply) = daemon
                .v2_send(
                    "POST",
                    wire::ACT,
                    Some(&request),
                    Some(&token),
                    OPENS_WITHIN,
                )
                .await?;
            match serde_json::from_slice(&reply) {
                Ok(HomeReply::Refused { say, .. }) => Err(say),
                Ok(_) => Ok(()),
                Err(_) => Err(format!("The daemon refused this with error {status}.")),
            }
        })
    }

    fn show_page(&self, program: Program) -> Result<(), String> {
        let issue;
        let page = match program {
            Program::BugReport => {
                issue = crate::bug::draft();
                issue.issue_url.as_str()
            }
            Program::Rex => REX_PAGE,
            Program::Ollama => vapor_providers::opencode::local::OLLAMA_DOWNLOAD_URL,
            Program::Client(client) => CLIENTS
                .iter()
                .find(|(known, _)| *known == client)
                .map(|(_, kind)| logins::install_page(*kind))
                .ok_or_else(|| format!("Vapor knows no page for {}.", client.name()))?,
        };
        open_page(page)
    }

    fn show_link(&self, link: &vapor_home::markdown::WebLink) -> Result<(), String> {
        open_page(link.as_str())
    }

    fn lacks_key(&self) -> bool {
        crate::rex::is_inside_rex() && !crate::rex::settings::has_key()
    }

    fn add_key(&self) -> Result<(), String> {
        crate::rex::settings::add_key()
    }

    fn remote_control(&self) -> Option<bool> {
        crate::rex::is_inside_rex()
            .then(crate::rex::settings::check_remote_control)
            .flatten()
    }

    fn can_guide(&self) -> bool {
        vapor_home::guide::available()
    }

    fn open_guide(
        &self,
        topic: vapor_home::guide::Topic,
    ) -> Result<Option<vapor_home::guide::Handle>, String> {
        vapor_home::guide::show(topic).map(Some)
    }

    fn probe_local(&self) -> LocalState {
        super::ollama::probe_local_at(&self.home, super::ollama::PORT)
    }

    fn install_ollama(&self) -> Result<(), String> {
        super::ollama::install_with_brew()
    }

    fn start_ollama(&self) -> Result<(), String> {
        super::ollama::start_ollama_at(super::ollama::PORT)
    }

    fn pull_ollama(
        &self,
        model: &str,
        cancel: &std::sync::atomic::AtomicBool,
        on_progress: &mut dyn FnMut(PullProgress) -> bool,
    ) -> Result<(), String> {
        super::ollama::pull_model_at(&self.home, super::ollama::PORT, model, cancel, on_progress)
    }

    fn warm_ollama(&self, model: &str) -> Result<(), String> {
        super::ollama::warm_model_at(super::ollama::PORT, model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onboarding::stand_in::{Home, alone, alone_in_rex, alone_in_shell};
    use std::{env, fs, thread};

    /// The daemon needs the service, which these stand-ins install and start.
    fn computer(home: &Home) -> ThisComputer {
        fn home_folder() -> Home {
            Home(env::var_os("HOME").unwrap().into())
        }
        ThisComputer {
            home: home.0.clone(),
            service: Some(Service {
                file: home.0.join("service"),
                install: || {
                    let home = home_folder();
                    home.note("install the service");
                    if home.0.join("no-services").exists() {
                        return Err("There are no services here.".into());
                    }
                    fs::write(home.0.join("service"), "").unwrap();
                    home.daemon_runs();
                    Ok(())
                },
                start: || {
                    let home = home_folder();
                    home.note("start the service");
                    home.daemon_runs();
                    Ok(())
                },
                starts_within: Duration::from_secs(20),
            }),
            found: Mutex::default(),
            pause: Duration::ZERO,
        }
    }

    /// The screen's own threads have no runtime either.
    fn apart<T: Send>(work: impl FnOnce() -> T + Send) -> T {
        thread::scope(|scope| scope.spawn(work).join().unwrap())
    }

    fn looks(computer: &ThisComputer) -> Vec<Here> {
        apart(|| {
            let mut looks = Vec::new();
            computer.look_once(&mut |here| {
                looks.push(here);
                true
            });
            looks
        })
    }

    // [usage.actions]
    #[test]
    fn an_api_only_computer_skips_subscription_probes() {
        alone(|home| async move {
            let dir = home.0.join(".config/vapor");
            fs::create_dir_all(&dir).unwrap();
            let config = serde_json::json!({
                "version": 1,
                "connections": [{"id":"work", "source":"codex-api", "model":"sample",
                                 "payer":"Work", "credential_env":"WORK_API_KEY"}],
            });
            fs::write(dir.join("connections.json"), config.to_string()).unwrap();
            let here = looks(&computer(&home));
            assert_eq!(here.len(), 1);
            assert!(here[0].login);
            assert!(home.logins().is_empty());
            assert_eq!(home.calls("claude auth status"), 0);
            assert_eq!(home.calls("codex app-server"), 0);
        });
    }

    // [settings.first-run] [usage.actions]
    #[test]
    fn unreadable_connection_settings_do_not_start_a_subscription_probe() {
        alone(|home| async move {
            let dir = home.0.join(".config/vapor");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("connections.json"), "{").unwrap();
            let here = looks(&computer(&home));
            assert_eq!(here.len(), 1);
            assert!(here[0].login);
            assert!(home.logins().is_empty());
            assert_eq!(home.calls("claude auth status"), 0);
            assert_eq!(home.calls("codex app-server"), 0);
        });
    }

    #[test]
    fn a_look_says_what_is_installed_first_and_then_who_is_signed_in() {
        alone(|home| async move {
            fs::remove_file(home.0.join("bin/agy")).unwrap();
            home.uses_claude("ann@example.com/1");
            let here = |claude, codex| Here {
                rex: Rex::Connected,
                startup: Startup::Install,
                login: false,
                clients: vec![
                    (Client::Claude, claude),
                    (Client::Codex, codex),
                    (Client::Antigravity, Found::NotInstalled),
                ],
            };
            let found = [
                here(Found::Asking, Found::Asking),
                here(Found::SignedIn, Found::SignedOut),
            ];
            assert_eq!(looks(&computer(&home)), found);

            // With a login there is nothing to ask the clients, which takes a while.
            let asked = home.calls("claude auth status");
            assert!(asked > 0);
            let place = Place::own(ProviderKind::Codex, &home.0);
            let bob = Account {
                email: "bob@example.com".into(),
                subject: None,
            };
            let row = logins::record(&place, &bob);
            home.store().upsert_account(row).unwrap();
            let known = Here {
                login: true,
                ..here(Found::Asking, Found::Asking)
            };
            assert_eq!(looks(&computer(&home)), [known]);
            assert_eq!(home.calls("claude auth status"), asked);
        });
    }

    #[test]
    fn it_looks_again_until_nobody_wants_to_know() {
        use Found::{Asking, SignedIn, SignedOut};
        alone(|home| async move {
            let computer = computer(&home);
            let mut seen = Vec::new();
            apart(|| {
                computer.look(&mut |here| {
                    let (_, claude) = here.clients[0];
                    seen.push(claude);
                    if claude == SignedOut {
                        // In another pane.
                        home.uses_claude("ann@example.com/1");
                    }
                    claude != SignedIn
                });
            });
            assert_eq!(seen, [Asking, SignedOut, Asking, SignedIn]);
        });
    }

    #[test]
    fn adding_installs_the_service_once_and_saves_who_is_signed_in() {
        alone(|home| async move {
            home.uses_claude("ann@example.com/1");
            fs::create_dir_all(home.0.join(".gemini/antigravity-cli")).unwrap();
            fs::write(
                home.0.join(".gemini/antigravity-cli/login"),
                "bob@example.com",
            )
            .unwrap();
            let computer = computer(&home);
            looks(&computer);
            let login = |id: &str, name: &str, folder: Option<&str>| {
                (id.to_owned(), name.to_owned(), folder.map(str::to_owned))
            };
            let ann = login("claude:ann-example", "ann@example.com", Some(".claude"));
            assert_eq!(apart(|| computer.add(&[Client::Claude])), Ok(()));
            assert_eq!(
                home.logins(),
                std::slice::from_ref(&ann),
                "only the client that was named"
            );
            assert_eq!(apart(|| computer.add(&[Client::Antigravity])), Ok(()));
            let bob = login("agy:bob-example", "bob@example.com", None);
            assert_eq!(home.logins(), [bob, ann]);
            let active = vapor_proto::ExclusiveSlotMeta::from_record(&home.row("agy:bob-example"));
            assert_eq!(
                active.unwrap().state,
                vapor_proto::ExclusiveSlotState::Active
            );
            assert_eq!(home.calls("install the service"), 1);
            assert_eq!(home.calls("start the service"), 0);
            assert!(
                looks(&computer)
                    .iter()
                    .all(|here| here.startup == Startup::Automatic && here.login)
            );

            // It is there, and somebody stopped it.
            fs::remove_file(home.0.join("running")).unwrap();
            assert_eq!(apart(|| computer.add(&[])), Ok(()));
            assert_eq!(home.calls("install the service"), 1);
            assert_eq!(home.calls("start the service"), 1);
        });
    }

    #[test]
    fn a_foreground_daemon_lets_setup_continue_after_service_installation_failed() {
        alone(|home| async move {
            home.uses_claude("ann@example.com/1");
            fs::write(home.0.join("no-services"), "").unwrap();
            let setup = computer(&home);
            looks(&setup);
            let add = || apart(|| setup.add(&[Client::Claude]));
            assert!(add().unwrap_err().contains(FOREGROUND));
            assert!(home.logins().is_empty());

            // Follow the instructions in another pane, then retry without waiting for a look.
            home.daemon_runs();
            assert_eq!(add(), Ok(()));
            assert_eq!(home.logins().len(), 1);
            assert_eq!(apart(|| setup.sign_in(Client::Codex)), Ok(()));
            assert_eq!(home.calls(r#"{"do":"add_login","client":"codex"}"#), 1);
            let here = looks(&computer(&home));
            assert_eq!(here.len(), 1);
            assert!(here[0].login);
            assert_eq!(here[0].startup, Startup::Manual);
            assert_eq!(home.calls("install the service"), 1);
            assert_eq!(home.calls("start the service"), 0);
        });
    }

    #[test]
    fn a_daemon_that_does_not_start_says_what_to_do() {
        alone(|home| async move {
            let mut computer = computer(&home);
            let why = |computer: &ThisComputer| apart(|| computer.add(&[])).unwrap_err();
            fs::write(home.0.join("no-services"), "").unwrap();
            let failed = why(&computer);
            assert!(failed.contains("There are no services here."), "{failed}");
            // The system starts it, and it ends at once.
            let service = computer.service.as_mut().unwrap();
            fs::write(&service.file, "").unwrap();
            service.start = || Ok(());
            service.starts_within = Duration::ZERO;
            let silent = why(&computer);
            assert!(
                silent.contains("doesn't answer. Run `vapor doctor`"),
                "{silent}"
            );
            // Nobody's service: whoever started that daemon starts it again.
            computer.service = None;
            let stopped = why(&computer);
            let pool = crate::daemon::default_state_path(Path::new("$HOME"));
            let command = format!(r#"`vapord --state "{}"`"#, pool.display());
            for message in [failed, stopped] {
                assert!(message.contains(&command), "{message}");
            }
            assert!(
                looks(&computer)
                    .iter()
                    .all(|here| here.startup == Startup::Manual)
            );
            home.daemon_runs();
            assert_eq!(apart(|| computer.add(&[])), Ok(()));
        });
    }

    #[test]
    fn a_service_that_cannot_start_names_the_command_that_installs_it() {
        alone(|home| async move {
            let why = || crate::daemon::start_for_setup().unwrap_err();
            let install = "Run `vapor daemon install`.";
            assert_eq!(why(), format!("Vapor's service isn't installed. {install}"));
            // Somebody removed the package that this service came with.
            let file = crate::doctor::service_file(&home.0);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, "ExecStart=/gone/vapord\n").unwrap();
            assert_eq!(
                why(),
                format!("Vapor's service starts /gone/vapord, which is gone. {install}")
            );
        });
    }

    #[test]
    fn a_sign_in_opens_in_a_pane_as_soon_as_the_daemon_runs() {
        alone(|home| async move {
            let computer = computer(&home);
            assert_eq!(apart(|| computer.sign_in(Client::Codex)), Ok(()));
            assert_eq!(home.calls("install the service"), 1);
            assert_eq!(home.calls(r#"{"do":"add_login","client":"codex"}"#), 1);
            fs::write(home.0.join("refuse"), "Rex isn't running.").unwrap();
            let refused = Err("Rex isn't running.".to_owned());
            assert_eq!(apart(|| computer.sign_in(Client::Codex)), refused);
        });
    }

    #[test]
    fn a_page_opens_in_the_browser_or_is_named() {
        alone(|home| async move {
            let computer = computer(&home);
            let codex = Program::Client(Client::Codex);
            let issue = crate::bug::draft().issue_url;
            assert_eq!(apart(|| computer.show_page(Program::BugReport)), Ok(()));
            assert_eq!(home.calls(&format!("opened {issue}")), 1);
            assert_eq!(apart(|| computer.show_page(Program::Rex)), Ok(()));
            assert_eq!(apart(|| computer.show_page(Program::Ollama)), Ok(()));
            assert_eq!(apart(|| computer.show_page(codex)), Ok(()));
            assert_eq!(home.calls(&format!("opened {REX_PAGE}")), 1);
            assert_eq!(
                home.calls(&format!(
                    "opened {}",
                    vapor_providers::opencode::local::OLLAMA_DOWNLOAD_URL
                )),
                1
            );
            let page = logins::install_page(ProviderKind::Codex);
            assert_eq!(home.calls(&format!("opened {page}")), 1);
            let url = "https://example.org/report?rev=1&mode=diff#part";
            let link = vapor_home::markdown::WebLink::parse(url).unwrap();
            assert_eq!(apart(|| computer.show_link(&link)), Ok(()));
            assert_eq!(home.calls(&format!("opened {url}")), 1);
            fs::write(home.0.join("no-browser"), "").unwrap();
            assert!(apart(|| computer.show_link(&link)).is_err());
            let named = Err(format!("Open {page} in your browser."));
            assert_eq!(apart(|| computer.show_page(codex)), named);
        });
    }

    #[test]
    fn outside_rex_no_key_can_go_to_the_screen() {
        alone(|home| async move { assert!(!computer(&home).lacks_key()) });
    }

    #[test]
    fn outside_rex_remote_control_is_not_checked() {
        alone(|home| async move {
            fs::write(home.0.join("no-remote-control"), "").unwrap();
            assert_eq!(computer(&home).remote_control(), None);
        });
    }

    #[test]
    fn a_screen_in_rex_detects_remote_control_states() {
        alone_in_rex(|home| async move {
            let computer = computer(&home);
            assert_eq!(computer.remote_control(), Some(true));
            fs::write(home.0.join("no-remote-control"), "").unwrap();
            assert_eq!(computer.remote_control(), Some(false));
            fs::remove_file(home.0.join("no-remote-control")).unwrap();
            fs::write(home.0.join("silent-remote-control"), "").unwrap();
            assert_eq!(computer.remote_control(), None);
        });
    }

    #[test]
    fn a_screen_in_rex_can_have_a_key_that_goes_to_it() {
        alone_in_rex(|home| async move {
            let computer = computer(&home);
            assert!(computer.lacks_key());
            assert_eq!(computer.add_key(), Ok(()));
            assert!(!computer.lacks_key());
        });
    }

    #[test]
    fn a_key_in_a_file_that_rex_doesnt_read_is_no_key() {
        alone_in_rex(|home| async move {
            // The shell in this pane has another `XDG_CONFIG_HOME` than Rex's server.
            let rex = home.0.join("bin/rex");
            let server = fs::read_to_string(&rex).unwrap();
            let pane = server.replace("path: $HOME/.config/", "path: $HOME/panes/");
            assert_ne!(pane, server);
            vapor_test_support::write_ready_script(rex, &pane, 0o755);
            let computer = computer(&home);
            let why = computer.add_key().unwrap_err();
            let file = home.0.join("panes/rex/init.lua");
            let says = format!("Rex didn't take the key from {}.", file.display());
            assert!(why.starts_with(&says), "{why}");
            assert!(computer.lacks_key());
            assert!(!file.exists());
        });
    }

    #[test]
    fn a_key_rex_refused_stays_missing_after_vapor_restarts_until_rex_loads_it() {
        alone_in_rex(|home| async move {
            // Rex finds an error, and at the same time an editor saves the file.
            let rex = r#"#!/bin/sh
case "$*" in
*" config check") echo "path: $HOME/.config/rex/init.lua" ;;
*" keymap --json")
    [ ! -f "$HOME/loaded" ] || key='{"keys":["cmd+j"],"action":"vapor"}'
    echo "{\"bindings\":[$key]}" ;;
*" config reload")
    if [ -f "$HOME/fixed" ]; then
        : > "$HOME/loaded"
        exit 0
    fi
    echo "-- newer" >> "$HOME/.config/rex/init.lua"
    echo "line 1" >&2
    exit 1 ;;
*) exit 9 ;;
esac
"#;
            vapor_test_support::write_ready_script(home.0.join("bin/rex"), rex, 0o755);
            let computer = this_computer(false).unwrap();
            let why = computer.add_key().unwrap_err();
            assert!(why.contains("remove only Vapor's lines"), "{why}");
            // The key doesn't work. So the question and its answer have to stay on the screen.
            assert!(
                computer.lacks_key(),
                "Vapor takes the refused lines for a key."
            );
            assert!(computer.add_key().is_err());
            assert!(computer.lacks_key());
            drop(computer);

            // The editor kept the binding, but the running Rex still has no key.
            let settings = home.0.join(".config/rex/init.lua");
            let before = fs::read_to_string(&settings).unwrap();
            assert_eq!(before.matches(r#"rex.bind("cmd+j", "vapor")"#).count(), 1);
            let restarted = this_computer(false).unwrap();
            assert!(restarted.lacks_key());
            fs::write(home.0.join("fixed"), "").unwrap();
            assert!(restarted.lacks_key());
            restarted.add_key().unwrap();
            assert!(!restarted.lacks_key());
            assert!(!this_computer(false).unwrap().lacks_key());
            assert_eq!(fs::read_to_string(settings).unwrap(), before);
        });
    }

    #[test]
    fn an_old_login_learns_the_folder_that_only_the_persons_shell_names() {
        alone_in_shell(&[("CLAUDE_CONFIG_DIR", "mine")], |home| async move {
            home.daemon_runs();
            fs::create_dir(home.0.join("mine")).unwrap();
            fs::write(home.0.join("mine/named-login"), "ann@example.com/1").unwrap();
            let folder = |home: &Home| home.logins().remove(0).2;
            let old = |name: &str| {
                let place = Place {
                    client: ProviderKind::Claude,
                    folder: None,
                };
                let account = Account {
                    email: name.into(),
                    subject: None,
                };
                let mut row = logins::record(&place, &account);
                row.id.0 = "claude:old".into();
                home.store().upsert_account(row).unwrap();
            };
            // Another account's login, so the one in the shell's folder is new. A look adds none.
            old("bob@example.com");
            looks(&computer(&home));
            assert_eq!((home.logins().len(), folder(&home)), (1, None));
            old("ann@example.com");
            looks(&computer(&home));
            assert_eq!(folder(&home).as_deref(), Some("mine"));
        });
    }
}

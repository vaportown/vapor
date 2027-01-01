// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Open the same screen or add a Linux launcher from a personal terminal.
//! Neither operation asks a shell to interpret a project folder.

use std::path::Path;
use std::process::Command;
use vapor_os::paths::Platform;

const HELP: &str = "\
Open the Vapor screen in a desktop window.

  vapor desktop
  vapor desktop --protocol
  vapor desktop --install-launcher       Add Vapor to Applications on Linux

Use --protocol to print the native view protocol version without opening a
window. A terminal-only build prints 0.

On Linux, --install-launcher adds an icon and a menu entry for this user.
Running it again leaves existing files alone. It does not open a window.

On macOS, install Vapor.app in /Applications. On Linux, use a graphical
session with Python 3, PyGObject, GTK 4, and VTE for GTK 4.
Over SSH, run vapor --here.";

fn launcher(platform: Platform, binary: &Path, install: Option<&Path>) -> Result<Command, String> {
    if install.is_some() && platform != Platform::Linux {
        return Err("The Applications launcher is for Linux. On Mac, open Vapor.app.".into());
    }
    match platform {
        Platform::MacOs => {
            let mut cmd = Command::new("/usr/bin/open");
            cmd.args(["-a", "/Applications/Vapor.app", "vapor://window"]);
            Ok(cmd)
        }
        Platform::Linux => {
            let mut cmd = Command::new("/usr/bin/python3");
            // Isolated mode excludes both the project and the user's Python path.
            cmd.args(["-I", "-c"]);
            if let Some(store) = install {
                cmd.arg(crate::embedded_text::desktop_entry()?)
                    .arg(binary)
                    .arg(store);
            } else {
                cmd.arg(crate::embedded_text::desktop()?).arg(binary);
            }
            Ok(cmd)
        }
        _ => Err("Vapor desktop runs on macOS and Linux.".into()),
    }
}

pub(super) fn run(args: &[String]) -> Result<i32, String> {
    if super::asks_for_help(args) {
        println!("{HELP}");
        return Ok(0);
    }
    if args == ["--protocol"] {
        println!("{}", vapor_home::run::DESKTOP_PROTOCOL);
        return Ok(0);
    }
    let install = args == ["--install-launcher"];
    if !args.is_empty() && !install {
        return Err("Run `vapor desktop --help` for desktop options.".into());
    }
    if crate::client::in_a_session() {
        return Err("Ask the person to run the desktop command in their own terminal.".into());
    }
    let platform = Platform::current();
    let binary = std::env::current_exe().map_err(|e| format!("Couldn’t locate Vapor. {e}"))?;
    let store = if install {
        Some(vapor_os::paths::data_dir().ok_or("Couldn’t locate the Vapor data folder.")?)
    } else {
        None
    };
    let mut cmd = launcher(platform, &binary, store.as_deref())?;
    if platform == Platform::Linux {
        // The graphical host stays alive as long as the screen. Leave no extra
        // Rust runtime or waiting parent behind it.
        let error = vapor_os::update::exec(&mut cmd);
        return Err(format!(
            "Couldn’t start the desktop command. {error}. Run `vapor desktop --help` to check the requirements."
        ));
    }
    let status = cmd.status().map_err(|e| {
        format!("Couldn’t open Vapor. {e}. Run `vapor desktop --help` to check the requirements.")
    })?;
    if !status.success() {
        return Err(
            "Couldn’t open /Applications/Vapor.app. Install Vapor.app or run `vapor --here`."
                .into(),
        );
    }
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_desktop_opens_only_a_window() {
        let file = Path::new("/an unusual $HOME/path to/vapor");
        let mac = launcher(Platform::MacOs, file, None).unwrap();
        assert_eq!(mac.get_program(), "/usr/bin/open");
        assert_eq!(
            mac.get_args().collect::<Vec<_>>(),
            ["-a", "/Applications/Vapor.app", "vapor://window"]
        );
        let linux = launcher(Platform::Linux, file, None).unwrap();
        assert_eq!(linux.get_program(), "/usr/bin/python3");
        let args = linux.get_args().collect::<Vec<_>>();
        assert_eq!(&args[..2], ["-I", "-c"]);
        assert_eq!(args.len(), 4);
        assert_eq!(args[2], include_str!("desktop.py"));
        assert_eq!(args[3], file.as_os_str());
        assert!(launcher(Platform::Other, file, None).is_err());
        assert_eq!(run(&["--protocol".into()]), Ok(0));
        assert!(run(&["--protocol".into(), "write".into()]).is_err());
        assert!(run(&["--apply".into()]).is_err());
    }

    #[test]
    fn installing_a_launcher_is_a_separate_linux_action() {
        let binary = Path::new("/path with spaces/vapor");
        let store = Path::new("/data/vapor");
        let cmd = launcher(Platform::Linux, binary, Some(store)).unwrap();
        let args = cmd.get_args().collect::<Vec<_>>();
        assert_eq!(cmd.get_program(), "/usr/bin/python3");
        assert_eq!(args[..2], ["-I", "-c"]);
        assert_eq!(args.len(), 5);
        assert_eq!(args[2], include_str!("desktop_entry.py"));
        assert_eq!(args[3], binary.as_os_str());
        assert_eq!(args[4], store.as_os_str());
        assert!(launcher(Platform::MacOs, binary, Some(store)).is_err());
        assert!(run(&["--install-launcher".into(), "file".into()]).is_err());
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Open the same screen from a personal terminal without forwarding arbitrary
//! arguments or asking the shell to interpret a project folder.

use std::path::Path;
use std::process::Command;
use vapor_os::paths::Platform;

const HELP: &str = "\
Open the Vapor screen in a desktop window.

  vapor desktop
  vapor desktop --protocol

Use --protocol to print the native view protocol version without opening a
window. A terminal-only build prints 0.

On macOS, install Vapor.app in /Applications. On Linux, use a graphical
session with Python 3, PyGObject, GTK 4, and VTE for GTK 4.
Over SSH, run vapor --here.";

fn launcher(platform: Platform, binary: &Path) -> Result<Command, String> {
    match platform {
        Platform::MacOs => {
            let mut cmd = Command::new("/usr/bin/open");
            cmd.args(["-a", "/Applications/Vapor.app", "vapor://window"]);
            Ok(cmd)
        }
        Platform::Linux => {
            let mut cmd = Command::new("/usr/bin/python3");
            // Isolated mode excludes both the project and the user's Python path.
            cmd.args(["-I", "-c"])
                .arg(crate::embedded_text::desktop()?)
                .arg(binary);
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
    if !args.is_empty() {
        return Err("Use `vapor desktop` or `vapor desktop --protocol`.".into());
    }
    if crate::client::in_a_session() {
        return Err("Ask the person to open `vapor desktop` in their own terminal.".into());
    }
    let platform = Platform::current();
    let binary = std::env::current_exe().map_err(|e| format!("Couldn’t locate Vapor. {e}"))?;
    let mut cmd = launcher(platform, &binary)?;
    if platform == Platform::Linux {
        // The graphical host stays alive as long as the screen. Leave no extra
        // Rust runtime or waiting parent behind it.
        let error = vapor_os::update::exec(&mut cmd);
        return Err(format!(
            "Couldn’t start the desktop window. {error}. Run `vapor desktop --help` to check the requirements."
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
        let mac = launcher(Platform::MacOs, file).unwrap();
        assert_eq!(mac.get_program(), "/usr/bin/open");
        assert_eq!(
            mac.get_args().collect::<Vec<_>>(),
            ["-a", "/Applications/Vapor.app", "vapor://window"]
        );
        let linux = launcher(Platform::Linux, file).unwrap();
        assert_eq!(linux.get_program(), "/usr/bin/python3");
        let args = linux.get_args().collect::<Vec<_>>();
        assert_eq!(&args[..2], ["-I", "-c"]);
        assert_eq!(args.len(), 4);
        assert_eq!(args[2], include_str!("desktop.py"));
        assert_eq!(args[3], file.as_os_str());
        assert!(launcher(Platform::Other, file).is_err());
        assert_eq!(run(&["--protocol".into()]), Ok(0));
        assert!(run(&["--protocol".into(), "write".into()]).is_err());
        assert!(run(&["--apply".into()]).is_err());
    }
}

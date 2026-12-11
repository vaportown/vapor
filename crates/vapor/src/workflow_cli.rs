// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::io::{self, IsTerminal};
use vapor_tui::workflow_view::{WorkflowPanel, catalog};

const HELP: &str = "vapor workflow list\nvapor workflow open LINK\nvapor workflow show LINK";

pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    match args {
        [] => println!("{HELP}"),
        [arg] if arg == "--help" || arg == "-h" => println!("{HELP}"),
        [arg] if arg == "list" => {
            for work in catalog() {
                if let Some(link) = work.link(0) {
                    println!("{}\n{link}", work.title);
                }
            }
        }
        [mode, link] if mode == "open" || mode == "show" => {
            let panel = WorkflowPanel::from_link(link)
                .ok_or("This workflow revision or step is unavailable.")?;
            if mode == "open" && io::stdin().is_terminal() && io::stdout().is_terminal() {
                vapor_tui::workflow_view::run(panel).map_err(|error| error.to_string())?;
            } else {
                println!("{}", panel.lines().join("\n"));
            }
        }
        _ => return Err(HELP.to_owned()),
    }
    Ok(0)
}

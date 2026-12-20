// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Display the same bundled results in the picker and in agent output.

use serde_json::json;
use std::fmt::Write as _;
use vapor_providers::opencode::{benchmarks, routing::DEFAULTS};

const COMPARE_MODELS: &str = "https://vapor.town/models?model=gpt-6-2-sol&vs=claude-opus-5-5";
const HOSTED_DATA: &str = "https://vapor.town/models/terminal-bench.json";

pub(super) fn summary(run: Option<&benchmarks::Run>) -> String {
    match run {
        Some(run) => format!(
            "Terminal-Bench {} · {}% · {}",
            run.version, run.accuracy, run.agent
        ),
        None => "No Terminal-Bench result in this snapshot".into(),
    }
}

fn write_run(out: &mut String, run: &benchmarks::Run) {
    write!(
        out,
        "    {}% ± {} points · {}",
        run.accuracy, run.ci95, run.agent
    )
    .unwrap();
    if let Some(version) = &run.agent_version {
        write!(out, " {version}").unwrap();
    }
    writeln!(out, " · {}\n    Submitted {}", run.effort, run.submitted_on).unwrap();
}

pub(super) fn text() -> String {
    let snapshot = benchmarks::snapshot();
    let mut out = format!(
        "{} {} · snapshot {}\nPublic runs in the clients listed below.\n\nOpenRouter defaults\n",
        snapshot.name, snapshot.version, snapshot.snapshot_date
    );
    for model in DEFAULTS {
        writeln!(out, "  {}", model.name).unwrap();
        if let Some(run) = model.terminal_bench() {
            write_run(&mut out, run);
        } else {
            writeln!(out, "    {}", summary(None)).unwrap();
        }
    }
    out.push_str("\nHosted reference runs\n");
    for reference in &snapshot.hosted_references {
        writeln!(out, "  {}", reference.name).unwrap();
        write_run(&mut out, &reference.run);
    }
    writeln!(out, "\nTerminal-Bench leaderboard\n{}", snapshot.source_url).unwrap();
    writeln!(out, "Compare hosted models · {COMPARE_MODELS}").unwrap();
    out
}

pub(super) fn show(json: bool) -> i32 {
    if json {
        let snapshot = benchmarks::snapshot();
        println!(
            "{}",
            json!({
                "version": 1,
                "benchmark": {
                    "name": snapshot.name,
                    "version": snapshot.version,
                    "snapshot_date": snapshot.snapshot_date,
                    "source": snapshot.source_url,
                    "source_revision": snapshot.source_revision,
                    "source_license": snapshot.license,
                    "license_url": snapshot.license_url,
                    "attribution": snapshot.attribution,
                },
                "defaults": DEFAULTS.map(|model| json!({
                    "id": model.id,
                    "revision": model.canonical,
                    "name": model.name,
                    "run": model.terminal_bench(),
                    "more_benchmarks": format!("https://openrouter.ai/{}", model.id),
                })),
                "hosted_references": snapshot.hosted_references,
                "compare_hosted": COMPARE_MODELS,
                "hosted_data": HOSTED_DATA,
            })
        );
    } else {
        print!("{}", text());
    }
    0
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.start-once] Expand short source names into the same plan used by a file.
use super::*;
use vapor_proto::missions::{Act, Disposition};
use vapor_proto::watches::{Kind, Rule, Source, Test, Watches, valid_name};

const MAX_BYTES: usize = 64 * 1024;

fn load(path: &str, read: &impl Fn() -> Result<String, String>) -> Result<Watches, String> {
    let text = if path == "-" {
        read()?
    } else {
        let mut text = String::new();
        let mut file = std::fs::File::open(path)
            .map_err(|e| format!("Could not open the watches file. {e}."))?
            .take(MAX_BYTES as u64 + 1);
        file.read_to_string(&mut text)
            .map_err(|e| format!("Could not read the watches file. {e}."))?;
        text
    };
    if text.len() > MAX_BYTES {
        return Err("Keep the watches file within 64 KiB.".into());
    }
    serde_json::from_str(&text).map_err(|e| {
        format!(
            "Check the watches JSON at line {}, column {}.",
            e.line(),
            e.column()
        )
    })
}

pub(super) fn settings(
    args: &Args<'_>,
    read: &impl Fn() -> Result<String, String>,
) -> Result<Option<Box<Watches>>, String> {
    if args.named.is_empty() && !args.has("--watches") && !args.has("--maintain") {
        return Ok(None);
    }
    let mut watches = if let Some(path) = args.get("--watches") {
        if path == "-" && (args.has("--brief-stdin") || args.words == ["-"]) {
            return Err("Read the brief or the watches from standard input, one at a time.".into());
        }
        load(path, read)?
    } else {
        Watches::default()
    };
    watches.maintain |= args.has("--maintain");
    for &(flag, spec) in &args.named {
        let (name, source) = spec
            .split_once('=')
            .ok_or("Write NAME=KIND:TARGET, such as build=github_run:sample/api#42@2.")?;
        let (kind, target) = source.split_once(':').unwrap_or((source, ""));
        let kind: Kind = serde_json::from_value(serde_json::Value::String(kind.into()))
            .map_err(|_| "Unknown source. See vapor mission --help.")?;
        let test = if flag == "--watch"
            && matches!(
                kind,
                Kind::File
                    | Kind::Directory
                    | Kind::Git
                    | Kind::Release
                    | Kind::Field
                    | Kind::Work
                    | Kind::Landing
                    | Kind::Session
                    | Kind::Mission
                    | Kind::PullRequest
            ) {
            Test::Changed
        } else {
            Test::Ready
        };
        let source = Source {
            kind,
            target: target.into(),
            test,
            pointer: String::new(),
            sha256: String::new(),
            value: String::new(),
        };
        if watches.sources.insert(name.into(), source).is_some() {
            return Err("Use a different name for each source.".into());
        }
        if flag == "--source" {
            continue;
        }
        let rules = if flag == "--wait" {
            &mut watches.wait
        } else {
            &mut watches.watch
        };
        rules.push(Rule {
            key: name.into(),
            any: vec![name.into()],
            ..Rule::default()
        });
    }
    vapor_core::missions::watches::check_inputs(&watches)?;
    Ok(Some(Box::new(watches)))
}

pub(super) fn arrange(verb: &str, rest: &[String]) -> Result<(Request, bool), String> {
    let options: &[&str] = match verb {
        "cancel" => &["--mission"],
        "signal" => &["--mission", "--key"],
        "track" => &["--mission", "--state", "--evidence", "--next"],
        "repair" => &["--mission", "--stage", "--detail", "--pr"],
        "finding" => &["--mission", "--state", "--title", "--priority", "--detail"],
        _ => &[
            "--mission",
            "--any",
            "--all",
            "--after",
            "--every",
            "--for",
            "--absent",
            "--debounce",
            "--cooldown",
            "--until",
            "--reason",
        ],
    };
    let args = Args::read(rest, &["--json"], options)?;
    let [name] = args.words.as_slice() else {
        return Err("Write one watch, objective, or finding key.".into());
    };
    if !valid_name(name) {
        return Err("Choose a short name starting with a letter or digit.".into());
    }
    let key = (*name).to_owned();
    let action = match verb {
        "repair" => Act::Repair {
            key,
            stage: serde_json::from_value(serde_json::json!(args.get("--stage")))
                .map_err(|_| "Choose --stage investigating, reproduced, fixing, review, merged, or verifying.")?,
            detail: args.get("--detail").filter(|s| !s.trim().is_empty())
                .ok_or("Give evidence and the next step with --detail.")?.into(),
            pr: args.get("--pr").map(Into::into),
        },
        "finding" => Act::Finding {
            key,
            state: match args.get("--state") {
                Some("reported") => Disposition::Reported,
                Some("open") => Disposition::Open,
                Some("verified") => Disposition::Verified,
                Some("deferred") => Disposition::Deferred,
                _ => return Err("Choose --state reported, open, verified, or deferred.".into()),
            },
            priority: serde_json::from_value(serde_json::json!(args.get("--priority")))
                .map_err(|_| "Choose --priority P0, P1, P2, or P3.")?,
            title: args.get("--title").map(Into::into),
            detail: args
                .get("--detail")
                .filter(|s| !s.trim().is_empty())
                .ok_or(
                    "Give a next step, verification evidence, or deferral reason with --detail.",
                )?
                .into(),
        },
        "cancel" => Act::Cancel { key },
        "signal" => {
            let receipt = args
                .get("--key")
                .ok_or("Use --key with a unique ID for this signal. Reuse it on a retry.")?;
            check_start_key(receipt)?;
            Act::Signal {
                name: key,
                key: receipt.into(),
            }
        }
        "track" => Act::Track {
            key,
            state: args
                .get("--state")
                .ok_or("Give the objective a --state.")?
                .into(),
            evidence: args.get("--evidence").unwrap_or_default().into(),
            next: args.get("--next").unwrap_or_default().into(),
        },
        _ => {
            let duration = |key: &str| {
                args.get(key).map_or(Ok(0), |v| {
                    interval(v)
                        .filter(|n| (60..=31_622_400).contains(n))
                        .ok_or_else(|| format!("Choose {key} from 1m to 366d."))
                })
            };
            let list = |key: &str| {
                args.get(key)
                    .map(|v| v.split(',').map(str::to_owned).collect())
                    .unwrap_or_default()
            };
            let rule = Box::new(Rule {
                key,
                any: list("--any"),
                all: list("--all"),
                after_secs: duration("--after")?,
                every_secs: duration("--every")?,
                for_secs: duration("--for")?,
                absent_secs: duration("--absent")?,
                debounce_secs: duration("--debounce")?,
                cooldown_secs: duration("--cooldown")?,
                until: args
                    .get("--until")
                    .map(|t| {
                        parse_rfc3339_to_unix_secs(t)
                            .filter(|n| *n > 0)
                            .ok_or("Use a date and time with an offset for --until.")
                    })
                    .transpose()?
                    .unwrap_or_default(),
                reason: args.get("--reason").unwrap_or_default().into(),
            });
            if verb == "wait" {
                Act::Wait { rule }
            } else {
                Act::Watch { rule }
            }
        }
    };
    Ok((
        Request::Arrange {
            mission: args.get("--mission").map(Into::into),
            action,
        },
        args.has("--json"),
    ))
}

/// Check the bytes without invoking the shell, including on a preview.
/// The service checks them again on each sample.
pub(super) fn verify_scripts(root: &std::path::Path, plan: &Watches) -> Result<(), String> {
    for (name, source) in plan.sources.iter().filter(|(_, s)| s.kind == Kind::Command) {
        vapor_os::private_file::verified_script(root, std::path::Path::new(&source.target), &source.sha256)
            .map_err(|_|format!("Check the script for {name} and its SHA-256 digest. Choose a text script up to 64 KiB."))?;
    }
    Ok(())
}

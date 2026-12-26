// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::{VaporClient, shared};
use std::{
    io::{self, Read},
    time::Duration,
};
use vapor_proto::views::{Document, MAX_BYTES, ROUTE, Request, Status, Subject, Submission};

const HELP: &str = r#"Make a view for one session or mission. Review it with Ctrl+T in Vapor.

  vapor view inspect
  vapor view sample [compare|choices] | vapor view preview [--conversation] [--size COLSxROWS] [--json]
  vapor view status [--mission]
  vapor view propose [--mission] [--revision N] < view.json
  vapor view publish [--mission] --revision N < view.json

Sample and preview work offline. Preview shows the board unless you pass
--conversation for the session reader. Repeat --size for other panes. A busy pane can
leave room only for the link. The reader has every row, including its note.

A session writes its own view. Its mission chat can add --mission. From your
own terminal, give --session ID or --mission ID. Start at revision 0. Read
status for later edits. Propose a new layout for review. Publish new results
with the accepted title and layout. Preserve each item's ID between results.
Keep secrets out of labels and notes. Use the sample fields and one line per
string. A missing reading is null. Limits are 128 rows, 32 KiB, and nine
digits per measurement."#;

const COMPARE: &str = include_str!("../../../vapor-proto/fixtures/view-compare-v1.json");
const CHOICES: &str = include_str!("../../../vapor-proto/fixtures/view-choices-v1.json");

pub(super) fn offline(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("status" | "propose") => false,
        Some("publish") => !args.iter().any(|a| a == "--revision"),
        _ => true,
    }
}

fn document(input: impl Read) -> Result<Document, String> {
    let mut bytes = Vec::new();
    input
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("Keep the input within 32 KiB.".into());
    }
    let doc: Document = serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "Check the JSON at line {}, column {}. Compare it with vapor view sample.",
            e.line(),
            e.column()
        )
    })?;
    doc.check()?;
    Ok(doc)
}

fn preview(args: &[String]) -> Result<(), String> {
    let mut sizes = Vec::new();
    let mut json = false;
    let mut conversation = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--conversation" => conversation = true,
            "--size" if sizes.len() < 24 => {
                let Some((w, h)) = it.next().and_then(|s| s.split_once('x')) else {
                    return Err(HELP.to_owned());
                };
                let (Ok(w @ 1..=512), Ok(h @ 1..=256)) = (w.parse::<u16>(), h.parse::<u16>())
                else {
                    return Err("Use a size from 1x1 to 512x256.".into());
                };
                sizes.push((w, h));
            }
            _ => return Err(HELP.into()),
        }
    }
    if sizes.is_empty() {
        sizes.extend([(27, 12), (40, 24), (58, 30), (92, 30), (144, 40)])
    }
    let doc = document(io::stdin().lock())?;
    let pages = sizes
        .into_iter()
        .map(|(w, h)| {
            if conversation {
                vapor_home::views::conversation_preview(&doc, w, h)
            } else {
                vapor_home::views::preview(&doc, w, h)
            }
        })
        .collect::<Vec<_>>();
    if json {
        println!(
            "{}",
            serde_json::to_string(&pages).map_err(|e| e.to_string())?
        );
    } else {
        for p in pages {
            println!(
                "{}x{} · up to {}×{} inline · {} rows in reader\n{}",
                p.columns, p.rows, p.panel_width, p.panel_rows, p.rows_in_reader, p.text
            );
        }
    }
    Ok(())
}

fn target(args: &[String]) -> Result<(Request, Option<u64>), String> {
    let mut request = Request {
        subject: None,
        mission: false,
        submit: None,
    };
    let mut revision = None;
    let mut it = args.iter().peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--mission" | "--session" if request.subject.is_none() && !request.mission => {
                if arg == "--mission" && it.peek().is_none_or(|a| a.starts_with("--")) {
                    request.mission = true;
                } else {
                    let id = it
                        .next()
                        .filter(|id| {
                            !id.starts_with('-') && vapor_proto::views::valid_text(id, 256)
                        })
                        .ok_or(HELP)?
                        .clone();
                    request.subject = Some(if arg == "--mission" {
                        Subject::Mission(id)
                    } else {
                        Subject::Session(id)
                    });
                }
            }
            "--revision" if revision.is_none() => {
                revision = Some(
                    it.next()
                        .and_then(|s| s.parse().ok())
                        .ok_or("Give the revision from vapor view status.")?,
                );
            }
            _ => return Err(HELP.into()),
        }
    }
    Ok((request, revision))
}

pub async fn run(args: &[String]) -> Result<i32, String> {
    let verb = args.first().map_or("--help", String::as_str);
    match verb {
        "-h" | "--help" => println!("{HELP}"),
        "inspect" if args.len() == 1 || args == ["inspect", "--json"] => {
            let compare: serde_json::Value =
                serde_json::from_str(COMPARE).expect("comparison sample");
            let choices: serde_json::Value = serde_json::from_str(CHOICES).expect("choices sample");
            println!(
                "{}",
                serde_json::json!({
                    "version":1,
                    "sources":["session","mission_chat"],
                    "examples":[compare,choices],
                    "limits":{"bytes":MAX_BYTES,"rows":vapor_proto::views::MAX_ROWS,"measurement":vapor_proto::views::MAX_VALUE,
                    "utf8_bytes":{"title":96,"result":64,"id":64,"label":192,"note":512,"unit":12}},
                    "inline_rows":[0,2,6],
                    "preview":{"board":[],"session_reader":["--conversation"]},
                    "required":["stable_ids","text"],
                    "optional":["bars"],
                    "person":["review","edit","pin","undo","remove"],
                    "publish":{"invariant":["author","subject","layout","title"],"match":"revision"}
                })
            );
        }
        "sample" if args.len() <= 2 => println!(
            "{}",
            match args.get(1).map(String::as_str) {
                None | Some("compare") => COMPARE,
                Some("choices") => CHOICES,
                _ => return Err(HELP.into()),
            }
        ),
        "preview" => preview(&args[1..])?,
        "status" | "propose" | "publish" => {
            let (mut request, revision) = target(&args[1..])?;
            if verb == "status" {
                if revision.is_some() {
                    return Err(HELP.into());
                }
            } else {
                let publish = verb == "publish";
                if publish && revision.is_none() {
                    return Err("Read vapor view status and pass --revision N.".into());
                }
                request.submit = Some(Submission {
                    base: revision.unwrap_or_default(),
                    publish,
                    document: document(io::stdin().lock())?,
                });
            }
            let client = VaporClient::from_env()?;
            let body = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
            let (status, bytes) =
                shared::send(&client, "POST", ROUTE, Some(&body), Duration::from_secs(20)).await?;
            if status == 404 {
                return Err("The running daemon does not support views.".into());
            }
            let response = shared::answer(status, &bytes)?;
            let status: Status = serde_json::from_str(&response)
                .map_err(|_| "Vapor could not read the view status.")?;
            println!(
                "{}",
                serde_json::to_string(&status).map_err(|e| e.to_string())?
            );
        }
        _ => return Err(HELP.into()),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_documents_round_trip_and_reject_bad_input() {
        for text in [COMPARE, CHOICES] {
            let doc = document(text.as_bytes()).unwrap();
            assert_eq!(
                doc,
                document(&serde_json::to_vec(&doc).unwrap()[..]).unwrap()
            );
        }
        for bad in [
            COMPARE.replace("home", "docs"),
            COMPARE.replace("Guide", r"Gu\u001bide"),
            CHOICES.replace("tour", "a b"),
            COMPARE.replace("232", "-1"),
            COMPARE.replace("190", "1000000000"),
            CHOICES.replace("Draft 2", r"\u202e"),
            format!("{}{}", COMPARE, " ".repeat(MAX_BYTES)),
            COMPARE.replace("version", "script"),
        ] {
            assert!(document(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}

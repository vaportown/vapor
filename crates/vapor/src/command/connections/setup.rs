// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local form for the same declaration accepted by the flag-based command.

use std::io::{BufRead, Write};
use vapor_proto::connection::{Connection, Source};

const INTERRUPTED: &str = "Setup stopped before saving. Run `vapor connections add` to try again.";
const INTRO: &str = "\
Add a connection without starting a session. Leave a line blank to cancel.
Keep keys in your credential manager. Enter only names and settings here.";
const SOURCES: &[(Source, &str)] = &[
    (Source::CodexApi, "Codex with an OpenAI API key"),
    (Source::ClaudeApi, "Claude Code with an Anthropic API key"),
    (Source::AgyGemini, "Antigravity with a Gemini API key"),
    (Source::CodexProvider, "Codex with a Responses gateway"),
    (Source::ClaudeGateway, "Claude Code with a Messages gateway"),
    (Source::Bedrock, "Claude Code with Amazon Bedrock"),
    (Source::Vertex, "Claude Code with Vertex AI"),
    (Source::Foundry, "Claude Code with Microsoft Foundry"),
    (Source::AgyAdc, "Antigravity with Google Cloud credentials"),
];

pub(super) fn ask(
    mut input: impl BufRead,
    mut out: impl Write,
) -> Result<Option<Connection>, String> {
    use Source::*;
    macro_rules! field {
        ($question:expr) => {{
            write!(out, "{} > ", $question)
                .and_then(|_| out.flush())
                .map_err(|_| INTERRUPTED)?;
            let mut line = String::new();
            input.read_line(&mut line).map_err(|_| INTERRUPTED)?;
            if !line.ends_with('\n') || line.trim().is_empty() {
                return Ok(None);
            }
            line.trim().to_owned()
        }};
    }
    writeln!(out, "{INTRO}\n").map_err(|_| INTERRUPTED)?;
    for (i, (_, label)) in SOURCES.iter().enumerate() {
        writeln!(out, "  {}  {label}", i + 1).map_err(|_| INTERRUPTED)?;
    }
    let &(source, description) = field!("\nChoose a number")
        .parse::<usize>()
        .ok()
        .and_then(|i| i.checked_sub(1))
        .and_then(|index| SOURCES.get(index))
        .ok_or("Choose a number from 1 to 9. Run 'vapor connections add' to try again.")?;
    let mut c = Connection {
        source,
        id: field!("Connection name (e.g. work)"),
        model: field!("Model or deployment ID from your provider"),
        payer: field!("Payer label for your reference (e.g. Work)"),
        profile: None,
        endpoint: None,
        provider: None,
        cloud_profile: None,
        project: None,
        location: None,
        credential_env: None,
    };
    if matches!(source, CodexProvider | ClaudeGateway) {
        c.endpoint = Some(field!("Gateway base URL without credentials"));
        if source == CodexProvider {
            c.provider = Some(field!("Custom Codex provider ID (e.g. team)"));
        }
    }
    match source {
        Bedrock => {
            c.cloud_profile = Some(field!("AWS profile name"));
            c.location = Some(field!("AWS region (e.g. us-east-1)"));
        }
        Vertex | AgyAdc => {
            c.project = Some(field!("Google Cloud project ID"));
            c.location = Some(field!(if source == AgyAdc {
                "Location (global, us, or eu)"
            } else {
                "Vertex AI region (e.g. us-east5)"
            }));
            let name = field!("Variable naming an ADC file, or - for default credentials");
            c.credential_env = (name != "-").then_some(name);
        }
        CodexApi | CodexProvider | ClaudeApi | ClaudeGateway | AgyGemini | Foundry => {
            if source == Foundry {
                c.project = Some(field!("Foundry resource name"));
            }
            c.credential_env = Some(field!("Environment variable name only (e.g. WORK_API_KEY)"));
        }
    }
    vapor_providers::connection_launch::validate(&c)
        .map_err(|why| format!("{why} Nothing saved. Run 'vapor connections add' to try again."))?;
    writeln!(out, "\n{} · {description}\nModel {} · Payer label {}\nSaving leaves subscriptions and folder settings unchanged.",
        c.id, c.model, c.payer).map_err(|_| INTERRUPTED)?;
    if source == AgyAdc {
        writeln!(
            out,
            "A quota project in the credentials file takes precedence."
        )
        .map_err(|_| INTERRUPTED)?;
    }
    let confirm = field!("Save this connection? [y/N]");
    Ok(matches!(confirm.to_ascii_lowercase().as_str(), "y" | "yes").then_some(c))
}

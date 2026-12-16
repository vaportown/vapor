// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A caller explicitly supplies PDF bytes to a local CLI command. Only the
//! extracted text and citation reach Links. No URL is opened, no filename
//! crosses the boundary, and no helper is started by the server or reader.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vapor_proto::panel::Subject;

const PDF_LIMIT: usize = 8 * 1024 * 1024;
const TEXT_LIMIT: usize = 1024 * 1024;
pub(super) const INPUT_LIMIT: u64 = (PDF_LIMIT * 4 / 3 + 16384) as u64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    subject: Subject,
    url: String,
    title: String,
    pdf_base64: String,
    summary: Option<String>,
}

fn pages(mut text: Vec<u8>) -> Result<String, &'static str> {
    if text.len() > TEXT_LIMIT {
        return Err("The PDF has more than 1 MiB of text. Choose fewer pages.");
    }
    // Poppler ends every page, including the final one, with a form feed.
    // Preserve empty pages in the middle so search opens at the right page.
    if text.last() == Some(&12) {
        text.pop();
    }
    if text.iter().filter(|&&b| b == 12).count() >= 1024 {
        return Err("Choose a PDF with at most 1,024 pages.");
    }
    let text = String::from_utf8(text).map_err(|_| "Cannot read this PDF as UTF-8.")?;
    if text.trim().is_empty() {
        return Err("No selectable text. Use OCR first or save only the address.");
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x0c'))
    {
        return Err("Unexpected characters in PDF text.");
    }
    Ok(text)
}

async fn extract(pdf: &[u8]) -> Result<String, &'static str> {
    // Resolve the installed helper before clearing the child environment.
    // The helper receives neither session variables nor a relative search path.
    let program = format!("pdftotext{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let installed = std::env::split_paths(&path)
        .filter(|entry| entry.is_absolute())
        .map(|entry| entry.join(&program))
        .find(|entry| entry.is_file())
        .ok_or("Install Poppler’s pdftotext on this host to import a PDF.")?;
    let mut child = tokio::process::Command::new(installed)
        .args(["-enc", "UTF-8", "-eol", "unix", "-", "-"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Cannot start pdftotext. Check the local Poppler installation.")?;
    let mut input = child.stdin.take().ok_or("Cannot open PDF input.")?;
    let output = child.stdout.take().ok_or("Cannot read PDF output.")?;
    let mut text = Vec::new();
    let send = async move {
        input
            .write_all(pdf)
            .await
            .map_err(|_| "Failed to send PDF to pdftotext.")?;
        drop(input);
        Ok(())
    };
    let read = async {
        output
            .take(TEXT_LIMIT as u64 + 1)
            .read_to_end(&mut text)
            .await
            .map_err(|_| "Failed to read PDF text.")?;
        if text.len() > TEXT_LIMIT {
            return Err("The PDF has more than 1 MiB of text. Choose fewer pages.");
        }
        Ok(())
    };
    let wait = async {
        if child.wait().await.is_ok_and(|status| status.success()) {
            Ok(())
        } else {
            Err("Cannot read this PDF. Check whether it is damaged or locked.")
        }
    };
    tokio::try_join!(send, read, wait)?;
    pages(text)
}

pub(super) async fn prepare(body: &[u8]) -> Result<Vec<u8>, &'static str> {
    let request: Import =
        serde_json::from_slice(body).map_err(|_| "Provide subject, url, title and pdf_base64.")?;
    if !request.subject.valid()
        || request.title.trim().is_empty()
        || request.title.len() > 512
        || request.url.len() > 2048
    {
        return Err("Check the session, source and title.");
    }
    let data = STANDARD
        .decode(request.pdf_base64)
        .map_err(|_| "Invalid base64 PDF.")?;
    if data.len() > PDF_LIMIT || !data.starts_with(b"%PDF-") {
        return Err("Choose a PDF up to 8 MiB.");
    }
    let markdown = tokio::time::timeout(Duration::from_secs(15), extract(&data))
        .await
        .map_err(|_| "PDF extraction timed out.")??;
    let mut body = json!({"subject":request.subject,"url":request.url,"title":request.title,"format":"pdf","markdown":markdown});
    if let Some(summary) = request.summary {
        body["summary"] = json!(summary);
    }
    let encoded = serde_json::to_vec(&body).map_err(|_| "Cannot encode PDF text.")?;
    if encoded.len() > 2 * TEXT_LIMIT {
        return Err("The extracted reading is too large.");
    }
    Ok(encoded)
}

#[test]
fn pages_keep_numbering_and_do_not_silently_drop_failures() {
    assert_eq!(
        pages(b"First\x0c\x0cThird\x0c".to_vec()).unwrap(),
        "First\x0c\x0cThird"
    );
    assert_eq!(pages(b"First\x0c\x0c".to_vec()).unwrap(), "First\x0c");
    for invalid in [
        vec![0xff],
        b" \x0c\x0c".to_vec(),
        b"unsafe\0".to_vec(),
        vec![b'a'; TEXT_LIMIT + 1],
        [vec![b'a'], vec![12; 1025]].concat(),
    ] {
        assert!(pages(invalid).is_err());
    }
}

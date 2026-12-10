// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Turns a panic into a scrubbed `$exception` event (C2). Frames name module and
//! function where the build kept symbols, and the panic's source location always; no
//! frame carries an absolute path.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::fsutil;
use crate::scrub::{relative_path, scrub};

const MAX_FRAMES: usize = 40;

/// What a panic message becomes when it was composed at run time.
pub const WITHHELD: &str = "panic (message withheld)";

/// The message a panic carried when it is a constant written in the source
/// (`panic!("literal")`, `expect("literal")`); a message composed at run time may hold
/// anything, so it is never sent and [`WITHHELD`] stands in for it.
pub fn payload_message(payload: &(dyn std::any::Any + Send)) -> &'static str {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .unwrap_or(WITHHELD)
}

/// One stack frame as PostHog's raw stack trace reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub module: String,
    pub in_app: bool,
    pub filename: Option<String>,
    pub lineno: Option<u32>,
    pub function: String,
}

impl Frame {
    fn to_json(&self) -> Value {
        let mut frame = json!({
            "platform": "custom",
            "lang": "rust",
            "module": self.module,
            "function": self.function,
            "in_app": self.in_app,
        });
        if let Some(file) = &self.filename {
            frame["filename"] = file.clone().into();
        }
        if let Some(line) = self.lineno {
            frame["lineno"] = line.into();
        }
        frame
    }
}

fn is_runtime_frame(name: &str) -> bool {
    name.starts_with("std::")
        || name.starts_with("core::")
        || name.starts_with("alloc::")
        || name.starts_with("<alloc::")
        || name.starts_with("<core::")
        || name.starts_with("<std::")
        || name.starts_with("backtrace")
        || name.starts_with("__rust")
        || name.starts_with("rust_begin_unwind")
        || name.starts_with("vapor_telemetry::")
        || name == "<unknown>"
        || name.starts_with("__")
        || name.starts_with('_') && !name.contains("::")
}

fn strip_hash(name: &str) -> &str {
    match name.rfind("::h") {
        Some(at)
            if name.len() - at == 19 && name[at + 3..].bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            &name[..at]
        }
        _ => name,
    }
}

/// The frames of a `std::backtrace::Backtrace` printout, outermost first, without the
/// runtime's own frames.
pub fn parse_backtrace(text: &str) -> Vec<Frame> {
    let mut frames: Vec<Frame> = Vec::new();
    let mut keep_last = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(at) = line.strip_prefix("at ") {
            if keep_last && let Some(frame) = frames.last_mut() {
                let (file, line_no) = split_location(at);
                frame.filename = Some(relative_path(file));
                frame.lineno = line_no;
            }
            continue;
        }
        let Some((index, name)) = line.split_once(": ") else {
            continue;
        };
        if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let name = strip_hash(name.trim());
        keep_last = !is_runtime_frame(name) && frames.len() < MAX_FRAMES;
        if !keep_last {
            continue;
        }
        let (module, function) = match name.rsplit_once("::") {
            Some((m, f)) => (m.to_owned(), f.to_owned()),
            None => (String::new(), name.to_owned()),
        };
        frames.push(Frame {
            in_app: name.starts_with("vapor") || name.starts_with("<vapor"),
            module,
            function,
            filename: None,
            lineno: None,
        });
    }
    // The printout lists the innermost frame first; PostHog wants it last.
    frames.reverse();
    frames
}

fn split_location(at: &str) -> (&str, Option<u32>) {
    // `path:line:column`
    let mut parts = at.rsplitn(3, ':');
    let _column = parts.next();
    let line = parts.next().and_then(|l| l.parse().ok());
    match parts.next() {
        Some(file) if line.is_some() => (file, line),
        _ => (at, None),
    }
}

/// The module a workspace source file belongs to: `crates/vapor/src/swap.rs` gives
/// `vapor::swap`.
fn module_of(file: &str) -> String {
    let Some(rest) = file.strip_prefix("crates/") else {
        return String::new();
    };
    let mut parts = rest.split('/');
    let krate = parts.next().unwrap_or_default().replace('-', "_");
    let path: Vec<&str> = parts
        .skip_while(|p| *p == "src")
        .map(|p| p.trim_end_matches(".rs"))
        .filter(|p| !matches!(*p, "lib" | "main" | "mod"))
        .collect();
    std::iter::once(krate.as_str())
        .chain(path)
        .collect::<Vec<_>>()
        .join("::")
}

/// The `$exception` properties for a panic with `message` at `location`
/// (`file`, `line`), with `backtrace` as `std::backtrace::Backtrace` prints it.
pub fn exception(
    message: &str,
    location: Option<(&str, u32)>,
    backtrace: &str,
    handled: bool,
) -> Map<String, Value> {
    let mut frames = parse_backtrace(backtrace);
    let site = location.map(|(file, line)| {
        let file = relative_path(file);
        Frame {
            module: module_of(&file),
            function: "panic site".to_owned(),
            in_app: file.starts_with("crates/"),
            filename: Some(file),
            lineno: Some(line),
        }
    });
    if let Some(site) = &site {
        frames.push(site.clone());
    }
    let value = scrub(message);
    let first_app = frames
        .iter()
        .rev()
        .find(|f| f.in_app && f.function != "panic site")
        .map(|f| format!("{}::{}", f.module, f.function))
        .unwrap_or_default();
    let place = site
        .as_ref()
        .map(|s| {
            format!(
                "{}:{}",
                s.filename.as_deref().unwrap_or(""),
                s.lineno.unwrap_or(0)
            )
        })
        .unwrap_or_default();
    let fingerprint = fsutil::hex(
        &Sha256::new()
            .chain_update(b"panic\0")
            .chain_update(place.as_bytes())
            .chain_update(b"\0")
            .chain_update(first_app.as_bytes())
            .finalize(),
    );
    let frames: Vec<Value> = frames.iter().map(Frame::to_json).collect();
    let props = json!({
        "$exception_list": [{
            "type": "panic",
            "value": value,
            "mechanism": {"type": "panic", "handled": handled, "synthetic": false},
            "stacktrace": {"type": "raw", "frames": frames},
        }],
        "$exception_fingerprint": fingerprint,
        "crash_app_version": crate::build::VERSION,
        "handled": handled,
    });
    match props {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACE: &str = "   0: std::backtrace_rs::backtrace::libunwind::trace
             at /rustc/abc/library/std/src/../../backtrace/src/backtrace/libunwind.rs:116:5
   1: vapor_telemetry::install_panic_hook::{{closure}}
   2: std::panicking::rust_panic_with_hook
   3: vapor::swap::PtySessionRunner::run::h0123456789abcdef
             at /Users/alice/src/vapor/crates/vapor/src/swap.rs:120:9
   4: vapor::command::run_command
             at ./crates/vapor/src/command.rs:1100:5
   5: main
   6: <unknown>";

    #[test]
    fn frames_keep_module_and_function_without_absolute_paths() {
        let frames = parse_backtrace(TRACE);
        let names: Vec<_> = frames
            .iter()
            .map(|f| format!("{}::{}", f.module, f.function))
            .collect();
        assert_eq!(
            names,
            [
                "::main",
                "vapor::command::run_command",
                "vapor::swap::PtySessionRunner::run"
            ]
        );
        assert_eq!(
            frames[2].filename.as_deref(),
            Some("crates/vapor/src/swap.rs")
        );
        assert_eq!(frames[2].lineno, Some(120));
        assert!(frames[2].in_app && !frames[0].in_app);
    }

    #[test]
    fn exceptions_are_scrubbed_and_fingerprinted_by_place() {
        let props = exception(
            "failed to open /Users/alice/.config/vapor/cloud.json for alice@example.com",
            Some(("crates/vapor/src/cloud.rs", 64)),
            TRACE,
            false,
        );
        let text = serde_json::to_string(&props).unwrap();
        assert!(!text.contains("alice"), "{text}");
        assert!(!text.contains("/Users/"), "{text}");
        let item = &props["$exception_list"][0];
        assert_eq!(item["type"], "panic");
        let frames = item["stacktrace"]["frames"].as_array().unwrap();
        assert_eq!(frames.last().unwrap()["module"], "vapor::cloud");
        assert_eq!(props["handled"], false);
        let again = exception(
            "other text",
            Some(("crates/vapor/src/cloud.rs", 64)),
            TRACE,
            false,
        );
        assert_eq!(
            props["$exception_fingerprint"],
            again["$exception_fingerprint"]
        );
        assert_eq!(props["$exception_fingerprint"].as_str().unwrap().len(), 64);
        assert!(
            props["$exception_fingerprint"]
                .as_str()
                .unwrap()
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }

    #[test]
    fn only_constant_panic_messages_are_kept() {
        let constant: Box<dyn std::any::Any + Send> = Box::new("index out of range");
        assert_eq!(payload_message(constant.as_ref()), "index out of range");
        let composed: Box<dyn std::any::Any + Send> = Box::new(format!("bad {}", "alice"));
        assert_eq!(payload_message(composed.as_ref()), WITHHELD);
    }

    #[test]
    fn module_names_come_from_workspace_paths() {
        assert_eq!(module_of("crates/vapor-os/src/paths.rs"), "vapor_os::paths");
        assert_eq!(
            module_of("crates/vapord/src/http/listener.rs"),
            "vapord::http::listener"
        );
        assert_eq!(module_of("crates/vapor/src/lib.rs"), "vapor");
        assert_eq!(module_of("lib.rs"), "");
    }
}

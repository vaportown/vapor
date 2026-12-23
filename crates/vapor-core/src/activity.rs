// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A message shortened to one line that is safe to show.
//!
//! [`shorten_message`] takes the first paragraph without its Markdown, and reduces it before
//! it is cut to length: a command shows its program, with a subcommand only for programs
//! known to take one, a URL shows its host, a path shows its file name, and an email address
//! or anything shaped like a secret shows as `•••`. It reads at most 4 KiB, cut at a word.

use crate::approval::{KEY_PREFIXES, redact_secrets};

/// The longest line, in characters (Unicode scalar values), after redaction.
const HEADLINE_LIMIT: usize = 140;
/// The longest display of one command, in characters.
const COMMAND_LIMIT: usize = 32;
/// What a redacted span shows as.
const REDACTED: &str = "•••";

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// Programs whose first argument is a subcommand ("git push", "cargo test"). Every other
/// program shows its name alone, because its first argument can be a host, a database,
/// a file, or text.
const SUBCOMMAND_PROGRAMS: &[&str] = &[
    "brew",
    "bun",
    "bundle",
    "cargo",
    "deno",
    "docker",
    "dotnet",
    "flutter",
    "gh",
    "git",
    "go",
    "helm",
    "kubectl",
    "mix",
    "npm",
    "pip",
    "pip3",
    "pnpm",
    "podman",
    "poetry",
    "rustup",
    "swift",
    "terraform",
    "uv",
    "vapor",
    "xcodebuild",
    "yarn",
];

/// Shell keywords and builtins that start a stage without running the work.
const SHELL_KEYWORDS: &[&str] = &["!", "do", "elif", "else", "if", "then", "until", "while"];

/// Stages that set up or close a shell construct; the line skips them when it can.
const SHELL_SETUP: &[&str] = &[
    ":", "[", "case", "cd", "declare", "done", "esac", "export", "false", "fi", "for", "local",
    "popd", "pushd", "readonly", "select", "set", "shopt", "test", "trap", "true", "unset",
];

/// Names whose value is a credential, matched anywhere in a name with `-` and `_`
/// removed ("X-Api-Key", "GITHUB_TOKEN").
const SECRET_NAMES: &[&str] = &[
    "apikey",
    "authorization",
    "bearer",
    "cookie",
    "credential",
    "passphrase",
    "passwd",
    "password",
    "privatekey",
    "secret",
    "session",
    "signature",
    "token",
];

/// Short names that mark a credential only as a whole part between `-` and `_`, so
/// "monkey" and "keyboard" are not names.
const SECRET_PARTS: &[&str] = &["auth", "key", "otp", "pass", "pin", "pw", "pwd", "sid"];

/// Key prefixes beyond the approval module's.
const MORE_KEY_PREFIXES: &[&str] = &[
    "eyJ", "sk_test_", "rk_test_", "whsec_", "ASIA", "ya29.", "hf_", "xoxa-", "xapp-", "ghu_",
    "ghr_", "pypi-",
];

// ---------------------------------------------------------------------------
// Headline
// ---------------------------------------------------------------------------

/// A message shortened for the line: the text of its first paragraph, reduced and
/// redacted, then cut at the last sentence end within [`HEADLINE_LIMIT`] characters, else
/// at a word with an ellipsis.
#[must_use]
pub fn shorten_message(text: &str) -> String {
    let Some(first) = paragraphs(cap_head(text)).into_iter().next() else {
        return String::new();
    };
    let text = clean(&plain_markdown(&first));
    if chars(&text) <= HEADLINE_LIMIT {
        return text;
    }
    let head: String = text.chars().take(HEADLINE_LIMIT).collect();
    let mut end = None;
    for (i, c) in head.char_indices() {
        if matches!(c, '.' | '!' | '?') {
            let after = &head[i + c.len_utf8()..];
            if after.is_empty() || after.starts_with(' ') {
                end = Some(i + c.len_utf8());
            }
        }
    }
    match end {
        Some(end) if end > 0 => head[..end].to_string(),
        _ => cut_words(&text, HEADLINE_LIMIT),
    }
}

/// Paragraphs: runs of non-blank lines, without code fence lines.
fn paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("```") || t.starts_with("~~~") {
            continue;
        }
        if t.is_empty() {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        } else {
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(line);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Inline code spans replaced by their command display: a command quoted in prose shows
/// no more than a command a tool runs. A span that does not read as a command goes.
fn inline_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        out.push_str(&rest[..open]);
        let ticks = rest[open..].chars().take_while(|&c| c == '`').count();
        let fence = &rest[open..open + ticks];
        let body_start = open + ticks;
        match rest[body_start..].find(fence) {
            Some(close) => {
                let body = &rest[body_start..body_start + close];
                if let Some(shown) = command_display(body) {
                    out.push_str(&shown);
                }
                rest = &rest[body_start + close + ticks..];
            }
            None => {
                // An unclosed span, as in a message cut mid-stream, reads as code too.
                if let Some(shown) = command_display(&rest[body_start..]) {
                    out.push_str(&shown);
                }
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Markdown markers removed: headings, quotes, list bullets, emphasis, code spans, and
/// link targets (a link keeps its text).
fn plain_markdown(text: &str) -> String {
    let text = inline_code(text);
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut t = line.trim();
        t = t.trim_start_matches('#').trim_start();
        while let Some(rest) = t.strip_prefix('>') {
            t = rest.trim_start();
        }
        for bullet in ["- ", "* ", "+ "] {
            if let Some(rest) = t.strip_prefix(bullet) {
                t = rest;
            }
        }
        let digits = t.chars().take_while(char::is_ascii_digit).count();
        if digits > 0
            && let Some(rest) = t[digits..].strip_prefix(". ")
        {
            t = rest;
        }
        lines.push(t);
    }
    let joined = lines.join(" ");
    let mut out = String::with_capacity(joined.len());
    let mut rest = joined.as_str();
    // Once a `[` finds no `](…)` after it, no later `[` can, so the search stops.
    let mut links = true;
    while let Some(c) = rest.chars().next() {
        if c == '!' && rest[1..].starts_with('[') {
            rest = &rest[1..];
            continue;
        }
        if c == '[' && links {
            match rest
                .find("](")
                .and_then(|close| rest[close..].find(')').map(|end| (close, end)))
            {
                Some((close, end)) => {
                    out.push_str(&rest[1..close]);
                    rest = &rest[close + end + 1..];
                    continue;
                }
                None => links = false,
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    for marker in ["**", "__", "~~", "`"] {
        out = out.replace(marker, "");
    }
    out
}

// ---------------------------------------------------------------------------
// Command display
// ---------------------------------------------------------------------------

/// What a command shows as: the program's base name, and its first argument when the
/// program is known to take a subcommand and the argument reads as one, with "+{n}" for
/// further pipeline stages. Never an argument value, a flag, a path, or an environment
/// assignment. At most [`COMMAND_LIMIT`] characters.
fn command_display(command: &str) -> Option<String> {
    let line = command.lines().find(|l| !l.trim().is_empty())?;
    let (program, sub, extra) = parse_command(&redact(cap_head(line)), 0)?;
    let mut shown = program;
    if let Some(sub) = sub {
        shown.push(' ');
        shown.push_str(&sub);
    }
    if extra > 0 {
        shown.push_str(&format!(" +{extra}"));
    }
    let shown = cut_end(&redact(&shown), COMMAND_LIMIT);
    (!shown.is_empty()).then_some(shown)
}

fn parse_command(line: &str, depth: u8) -> Option<(String, Option<String>, usize)> {
    // An unquoted Windows path as the program would read as escapes.
    let line = sanitize(line);
    let line = match line.split_once(' ') {
        Some((first, rest)) if windows_path(first) => {
            format!("{} {rest}", first.replace('\\', "/"))
        }
        None if windows_path(&line) => line.replace('\\', "/"),
        _ => line,
    };
    let all = tokenize(&line);
    let mut stages: Vec<Vec<String>> = all
        .iter()
        .map(|words| {
            let skip = words
                .iter()
                .take_while(|w| SHELL_KEYWORDS.contains(&w.as_str()))
                .count();
            words[skip..].to_vec()
        })
        .filter(|words| {
            words
                .first()
                .is_some_and(|w| !SHELL_SETUP.contains(&w.as_str()))
        })
        .collect();
    if stages.is_empty() {
        stages = all.into_iter().take(1).collect();
    }
    let extra = stages.len().checked_sub(1)?;
    let words = match strip_wrappers(&stages[0]) {
        Ok(words) => words,
        // Flags this module cannot read with certainty: the wrapper's name alone.
        Err(wrapper) => return Some((wrapper.to_string(), None, extra)),
    };
    let first = words.first()?;
    // A program given by path shows its file name, and a home folder shows nothing.
    let program = if first.contains(['/', '\\']) {
        file_name(first)?
    } else {
        first.clone()
    };
    let program = program.as_str();
    if matches!(program, "bash" | "sh" | "zsh" | "dash" | "fish")
        && depth < 3
        && let Some(inner) = shell_script(&words[1..])
    {
        let inner_line = inner.lines().find(|l| !l.trim().is_empty())?;
        let (p, s, e) = parse_command(inner_line, depth + 1)?;
        return Some((p, s, e + extra));
    }
    let program_ok = !program.is_empty()
        && chars(program) <= COMMAND_LIMIT
        && !program.starts_with('-')
        && program.chars().any(|c| c.is_ascii_alphanumeric())
        && program
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'));
    if !program_ok {
        return None;
    }
    let sub = words
        .get(1)
        .filter(|w| SUBCOMMAND_PROGRAMS.contains(&program) && is_subcommand_word(w))
        .cloned();
    Some((program.to_string(), sub, extra))
}

fn windows_path(word: &str) -> bool {
    let b = word.as_bytes();
    word.contains('\\')
        && (b.first() == Some(&b'\\')
            || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'))
}

/// The script of `bash -c SCRIPT`, with `-c` anywhere among the shell's leading flags.
fn shell_script(args: &[String]) -> Option<&String> {
    let mut i = 0;
    while let Some(flag) = args.get(i) {
        if flag == "-o" || flag == "+o" || flag == "-O" || flag == "+O" {
            i += 2;
            continue;
        }
        if flag.starts_with("--") {
            i += 1;
            continue;
        }
        if let Some(letters) = flag.strip_prefix('-')
            && !letters.is_empty()
            && letters.chars().all(|c| c.is_ascii_alphabetic())
        {
            if letters.contains('c') {
                return args.get(i + 1);
            }
            i += 1;
            continue;
        }
        return None;
    }
    None
}

/// A first argument that reads as a subcommand: lowercase letters, digits, and `-`, not
/// a flag, at most 24 characters and three digits.
fn is_subcommand_word(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word.len() <= 24
        && word.chars().filter(char::is_ascii_digit).count() <= 3
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn base_name(word: &str) -> &str {
    word.rsplit(['/', '\\']).next().unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut cs = name.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// How a wrapper reads its options.
struct WrapperFlags {
    /// Short options that take a value, written as one letter each.
    short_value: &'static str,
    /// Short options that take none.
    short_bare: &'static str,
    long_value: &'static [&'static str],
    long_bare: &'static [&'static str],
}

const SUDO: WrapperFlags = WrapperFlags {
    short_value: "CDghprtTUu",
    short_bare: "AbEeHiKklnPSsVv",
    long_value: &[
        "--chdir",
        "--close-from",
        "--group",
        "--host",
        "--other-user",
        "--prompt",
        "--role",
        "--type",
        "--user",
        "--command-timeout",
    ],
    long_bare: &[
        "--askpass",
        "--background",
        "--edit",
        "--login",
        "--non-interactive",
        "--preserve-env",
        "--preserve-groups",
        "--remove-timestamp",
        "--reset-timestamp",
        "--set-home",
        "--shell",
        "--stdin",
        "--validate",
    ],
};

const ENV: WrapperFlags = WrapperFlags {
    short_value: "uCP",
    short_bare: "i0v",
    long_value: &["--unset", "--chdir"],
    long_bare: &["--ignore-environment", "--null", "--debug"],
};

const TIME: WrapperFlags = WrapperFlags {
    short_value: "fo",
    short_bare: "aplv",
    long_value: &["--format", "--output"],
    long_bare: &["--append", "--portability", "--verbose"],
};

const TIMEOUT: WrapperFlags = WrapperFlags {
    short_value: "ks",
    short_bare: "v",
    long_value: &["--kill-after", "--signal"],
    long_bare: &["--foreground", "--preserve-status", "--verbose"],
};

/// The index after a wrapper's options, starting at `i`, or `None` when an option is not
/// one the wrapper is known to take.
fn skip_flags(words: &[String], mut i: usize, flags: &WrapperFlags, env: bool) -> Option<usize> {
    while let Some(w) = words.get(i) {
        if w == "--" {
            return Some(i + 1);
        }
        if env && (w == "-" || is_assignment(w)) {
            i += 1;
            continue;
        }
        if let Some(long) = w.strip_prefix("--") {
            let name = format!("--{}", long.split('=').next().unwrap_or(long));
            if flags.long_value.contains(&name.as_str()) {
                i += if long.contains('=') { 1 } else { 2 };
            } else if flags.long_bare.contains(&name.as_str()) {
                i += 1;
            } else {
                return None;
            }
            continue;
        }
        let Some(letters) = w.strip_prefix('-') else {
            return Some(i);
        };
        let mut step = 1;
        for (at, c) in letters.char_indices() {
            if flags.short_value.contains(c) {
                // The value is the rest of the word, or the next word.
                if at + c.len_utf8() == letters.len() {
                    step = 2;
                }
                break;
            }
            if !flags.short_bare.contains(c) {
                return None;
            }
        }
        i += step;
    }
    Some(i)
}

/// The words after leading environment assignments and `sudo`, `env`, `time`, and
/// `timeout N` wrappers. `Err` names a wrapper whose options are not certain.
fn strip_wrappers(words: &[String]) -> Result<&[String], &'static str> {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if is_assignment(w) {
            i += 1;
            continue;
        }
        let (name, flags, env): (&'static str, &WrapperFlags, bool) = match base_name(w) {
            "sudo" => ("sudo", &SUDO, false),
            "env" => ("env", &ENV, true),
            "time" => ("time", &TIME, false),
            "timeout" => ("timeout", &TIMEOUT, false),
            _ => break,
        };
        i = skip_flags(words, i + 1, flags, env).ok_or(name)?;
        if name == "timeout" {
            // The duration: a number with an optional unit.
            let duration = words.get(i).ok_or(name)?;
            let digits = duration.trim_end_matches(['s', 'm', 'h', 'd']);
            if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit() || c == '.') {
                return Err(name);
            }
            i += 1;
        }
    }
    Ok(&words[i.min(words.len())..])
}

/// Shell words, split into pipeline and list stages. Quotes are removed, redirection
/// targets and comments dropped.
fn tokenize(line: &str) -> Vec<Vec<String>> {
    let mut segments: Vec<Vec<String>> = vec![Vec::new()];
    let mut cur = String::new();
    let mut in_word = false;
    let mut skip_word = false;
    let mut cs = line.chars().peekable();
    let end_word = |segments: &mut Vec<Vec<String>>,
                    cur: &mut String,
                    in_word: &mut bool,
                    skip_word: &mut bool| {
        if *in_word {
            if *skip_word {
                *skip_word = false;
            } else if let Some(seg) = segments.last_mut() {
                seg.push(std::mem::take(cur));
            }
            cur.clear();
            *in_word = false;
        }
    };
    while let Some(c) = cs.next() {
        match c {
            ' ' => end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word),
            '\'' => {
                in_word = true;
                for d in cs.by_ref() {
                    if d == '\'' {
                        break;
                    }
                    cur.push(d);
                }
            }
            '"' => {
                in_word = true;
                while let Some(d) = cs.next() {
                    match d {
                        '"' => break,
                        '\\' => {
                            if let Some(e) = cs.next() {
                                cur.push(e);
                            }
                        }
                        _ => cur.push(d),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(e) = cs.next() {
                    cur.push(e);
                }
            }
            '|' | ';' | '&' => {
                end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word);
                skip_word = false;
                while cs.peek().is_some_and(|d| matches!(d, '|' | '&' | ';')) {
                    cs.next();
                }
                if segments.last().is_some_and(|s| !s.is_empty()) {
                    segments.push(Vec::new());
                }
            }
            '>' | '<' => {
                end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word);
                while cs.peek().is_some_and(|d| matches!(d, '>' | '<' | '-')) {
                    cs.next();
                }
                if cs.peek() == Some(&'&') {
                    cs.next();
                    while cs.peek().is_some_and(|d| d.is_ascii_digit() || *d == '-') {
                        cs.next();
                    }
                } else {
                    skip_word = true;
                }
            }
            '(' | ')' | '`' | '{' | '}' => {
                end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word)
            }
            '#' if !in_word => break,
            _ => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    end_word(&mut segments, &mut cur, &mut in_word, &mut skip_word);
    segments.retain(|s| !s.is_empty());
    segments
}

// ---------------------------------------------------------------------------
// Reducing and redacting text
// ---------------------------------------------------------------------------

/// Characters that change how text around them shows without showing themselves:
/// bidirectional controls, zero-width characters, and other format characters.
fn is_hidden(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{0600}'..='\u{0605}' | '\u{061C}' | '\u{06DD}' | '\u{070F}'
        | '\u{08E2}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
        | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
        | '\u{2800}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{FFF0}'..='\u{FFFB}' | '\u{FFFE}' | '\u{FFFF}' | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0000}'..='\u{E0FFF}')
}

/// Pictographs that emoji sequences join with U+200D and style with U+FE0F.
fn is_pictograph(c: char) -> bool {
    matches!(c,
        '\u{00A9}' | '\u{00AE}' | '\u{2000}'..='\u{2BFF}' | '\u{3030}' | '\u{303D}'
        | '\u{3297}' | '\u{3299}' | '\u{1F000}'..='\u{1FAFF}')
}

/// One line of visible text: controls, whitespace, and direction controls become single
/// spaces, and other hidden characters go. U+200D between two pictographs and U+FE0F after one stay, so emoji
/// sequences such as a family keep their shape.
fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = true;
    let mut prev: Option<char> = None;
    let mut cs = text.chars().peekable();
    while let Some(c) = cs.next() {
        // A direction control can make two words read as one; it breaks the word.
        let bidi = matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        if c.is_control() || c.is_whitespace() || bidi {
            if !space {
                out.push(' ');
                space = true;
            }
            prev = None;
            continue;
        }
        let after_pictograph = prev.is_some_and(|p| is_pictograph(p) || p == '\u{FE0F}');
        let keep = match c {
            '\u{200D}' => after_pictograph && cs.peek().is_some_and(|&n| is_pictograph(n)),
            '\u{FE0F}' => prev.is_some_and(is_pictograph),
            _ => !is_hidden(c),
        };
        if keep {
            out.push(c);
            prev = Some(c);
            space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Free text made safe to show: one line, URLs reduced to their host, paths to their
/// file name, and secrets redacted. Credentials written in prose with no `=` or `:`
/// ("the password is hunter2") are beyond these rules; they are caught only when they
/// look random or carry a known key prefix.
fn clean(text: &str) -> String {
    // URLs first, so a credential name in a URL's user part cannot swallow its `@`; then
    // named values, while their quotes mark where they end; then paths and hosts written
    // without a scheme; then everything shaped like a secret.
    let urls: Vec<String> = sanitize(&inline_code(text))
        .split(' ')
        .map(|w| {
            if w.contains("://") {
                let mut reduced = reduce_word(w).0;
                // A credential name glued to the end of a URL keeps its place, so the
                // value after it is found.
                let trimmed = w.trim_end_matches(['=', ':']).trim_end_matches(['"', '\'']);
                let name_at = trimmed
                    .char_indices()
                    .rev()
                    .find(|&(_, c)| !is_name_char(c))
                    .map_or(0, |(i, c)| i + c.len_utf8());
                let run = &trimmed[name_at..];
                // A flag keeps its dashes, so `--password` is read as a flag.
                let start = match run.rfind("--") {
                    Some(at) if is_secret_name(&run[at + 2..]) => Some(at),
                    _ if run == "-p" => Some(0),
                    _ => secret_name_start(run),
                };
                if let Some(from) = start {
                    reduced.push(' ');
                    reduced.push_str(&w[name_at + from..]);
                }
                reduced
            } else {
                // A whole address goes before a `user:pass@host` reading can keep its host.
                redact_emails(w)
            }
        })
        .collect();
    let named = redact_named(&urls.join(" "));
    let raw: Vec<&str> = named.split(' ').collect();
    let mut words: Vec<String> = Vec::with_capacity(raw.len());
    for (i, w) in raw.iter().enumerate() {
        let (reduced, was_path) = reduce_word(w);
        // A path with a space in it: this word is a folder when the next word goes on
        // with more of the path.
        let continued = raw.get(i + 1).is_some_and(|next| {
            next.contains(['/', '\\'])
                && !next.starts_with(['/', '\\', '~'])
                && !next.contains("://")
        });
        if !(was_path && continued) {
            words.push(reduced);
        }
    }
    words.retain(|w| !w.is_empty());
    sanitize(&redact(&words.join(" ")))
}

const LEADING: &[char] = &['(', '[', '{', '<', '"', '\'', '`'];
const TRAILING: &[char] = &[
    ')', ']', '}', '>', '"', '\'', '`', ',', '.', ';', ':', '!', '?',
];

/// A word reduced for the line, and whether it was reduced as a path.
fn reduce_word(word: &str) -> (String, bool) {
    let dropped = drop_home_users(word);
    let word = dropped.as_str();
    let core_start = word.len() - word.trim_start_matches(LEADING).len();
    let (lead, rest) = word.split_at(core_start);
    let core_len = rest.trim_end_matches(TRAILING).len();
    let (core, trail) = rest.split_at(core_len);
    if core.is_empty() {
        return (word.to_string(), false);
    }
    let lower = core.to_ascii_lowercase();
    let mut was_path = false;
    let replaced = if is_payload(&lower) {
        // A payload or a script: the whole word goes, with its punctuation.
        return (String::new(), false);
    } else if let Some(i) = core.find("://") {
        if lower[..i].ends_with("file") {
            was_path = true;
            file_name(&core[i + 3..]).map(|n| redact(&n))
        } else {
            host_of(core)
        }
    } else if is_home_word(core) || is_prompt(core) {
        None
    } else if let Some(host) = bare_host(core) {
        Some(host)
    } else if redact(core) != core {
        // A secret with a `/` in it must not be reduced to its last part before redaction
        // sees it; `file_name` redacts the whole word first.
        was_path = core.contains(['/', '\\']);
        file_name(core)
    } else if is_path(core) {
        was_path = true;
        let from = ["/Users/", "/home/", "\\Users\\"]
            .iter()
            .filter_map(|m| core.find(m))
            .min()
            .unwrap_or(0);
        file_name(&core[from..]).map(|n| redact(&n))
    } else {
        return (word.to_string(), false);
    };
    let out = match replaced {
        Some(r) => format!("{lead}{r}{trail}"),
        None => format!("{lead}{trail}").trim().to_string(),
    };
    (out, was_path)
}

/// The word with each `~user` in it removed, wherever it starts.
fn drop_home_users(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut prev: Option<char> = None;
    let mut cs = word.chars().peekable();
    while let Some(c) = cs.next() {
        let starts_user = c == '~'
            && !prev.is_some_and(is_name_char)
            && cs
                .peek()
                .is_some_and(|&n| n.is_ascii_alphabetic() || n == '_');
        if starts_user {
            while cs
                .peek()
                .is_some_and(|&n| n.is_ascii_alphanumeric() || matches!(n, '_' | '.' | '-'))
            {
                cs.next();
            }
            prev = Some('~');
            continue;
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// A `data:` payload or a script URL, given in lowercase.
fn is_payload(lower: &str) -> bool {
    ["data:", "javascript:", "vbscript:"]
        .iter()
        .any(|scheme| lower.contains(scheme))
}

/// `~user`: a home folder named by its user.
fn is_home_word(word: &str) -> bool {
    word.strip_prefix('~').is_some_and(|user| {
        user.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && user
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    })
}

/// `user@host` with no dot in the host: a shell prompt or a user on a machine, not an
/// address.
fn is_prompt(word: &str) -> bool {
    !word.contains('/')
        && word.match_indices('@').any(|(at, _)| {
            let user_ends_here = word[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            let host: String = word[at + 1..]
                .chars()
                .take_while(|&c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
                .collect();
            // A user at an IPv4 address names a machine as a prompt does.
            let ipv4 = host.split('.').count() == 4
                && host
                    .split('.')
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
            user_ends_here && (ipv4 || !host.trim_matches('.').contains('.'))
        })
}

/// A word that names a path: it has a separator and either starts at a root or home, or
/// has a part longer than three characters ("and/or" and "1/2" are words, not paths).
fn is_path(word: &str) -> bool {
    word.contains(['/', '\\'])
        && (word.starts_with(['/', '\\', '~'])
            || word.split(['/', '\\']).any(|part| part.chars().count() > 3))
        || word == "~"
        || word.contains("~/")
}

/// A host written without a scheme: `example.com/path`, `example.com?q=…`,
/// `example.com#…`, or `user:pass@example.com`, wherever it starts in the word.
fn bare_host(s: &str) -> Option<String> {
    let has_userinfo = s.find('@').is_some_and(|at| s[..at].contains(':'));
    let last_at = s.rfind('@');
    let bytes = s.as_bytes();
    let host_byte = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-');
    for (cut, _) in s.match_indices(['/', '?', '#']).chain([(s.len(), "")]) {
        if cut == s.len() && !has_userinfo {
            break;
        }
        // Back over a port, then over the host's characters: each scan stops at the
        // cut before, so the whole loop is linear.
        let mut end = cut;
        while end > 0 && bytes[end - 1].is_ascii_digit() {
            end -= 1;
        }
        if !(end > 0 && bytes[end - 1] == b':') {
            end = cut;
        } else {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && host_byte(bytes[start - 1]) {
            start -= 1;
        }
        let host = &s[start..end];
        if !is_hostlike(host) {
            continue;
        }
        if last_at.is_some_and(|at| at > cut) {
            // The cut fell inside a user part: nothing here is certain to be the host.
            return Some(String::new());
        }
        // Redact before lowercasing, which hides a key's randomness.
        return (redact(host) == host).then(|| host.to_ascii_lowercase());
    }
    has_userinfo.then(String::new)
}

/// A name with a dot and a top-level part of letters, such as `docs.example.com`.
fn is_hostlike(host: &str) -> bool {
    let tld = host.rsplit('.').next().unwrap_or("");
    host.contains('.')
        && !host.starts_with('.')
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
}

/// A URL's host, without scheme, user, password, port, path, query, or fragment. `None`
/// when the host is not certain: an `@` after the first `/`, `?`, or `#` means a user part
/// holds one of them, and a name with no dot is more likely a user than a host.
fn host_of(url: &str) -> Option<String> {
    let url = sanitize(url);
    let rest = match url.find("://") {
        Some(i) => &url[i + 3..],
        None => url.trim_start_matches("//"),
    };
    let end = rest.find(['/', '?', '#', '\\', ' ']).unwrap_or(rest.len());
    if rest[end..].contains('@') {
        return None;
    }
    let authority = &rest[..end];
    if !url.contains("://") && authority.contains('@') {
        // `user@host` with no scheme reads as an email address, which never shows.
        return None;
    }
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        &host_port[..=host_port.find(']')?]
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.');
    // Redact before lowercasing, which hides a key's randomness.
    if redact(host) != host {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let ok = !host.is_empty()
        && host.len() <= 253
        && if host.starts_with('[') {
            host.chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '[' | ']'))
        } else {
            host.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
                && host.chars().any(|c| c.is_ascii_alphanumeric())
                && (host.contains('.') || host == "localhost")
        };
    ok.then_some(host)
}

/// A path's file name, or `None` for a home folder or a path with no name.
fn file_name(path: &str) -> Option<String> {
    if is_payload(&path.to_ascii_lowercase()) {
        return None;
    }
    // Redact first: a secret with a `/` in it must not lose all but its last part.
    let path = redact(path);
    let path = path.strip_prefix("file://").unwrap_or(&path);
    if path.contains("://") {
        return None;
    }
    let path = path[..path.find(['?', '#']).unwrap_or(path.len())].trim_end_matches(['/', '\\']);
    let rooted = path.starts_with(['/', '\\']);
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let last = *parts.last()?;
    // A home folder: `~user`, or the part after `Users` or `home` (wherever it is, so a
    // word that glues two paths together hides the user name too).
    let n = parts.len();
    let home = (n == 1
        && (last.starts_with('~') || (rooted && matches!(last, "root" | "Users" | "home"))))
        || (n >= 2 && (parts[n - 2].eq_ignore_ascii_case("users") || parts[n - 2] == "home"));
    if home || last == ".." || last == "~" || is_prompt(last) {
        return None;
    }
    // A name can hold spaces, and so a `~user` after one.
    let last = drop_home_users(last);
    let last = last.trim();
    (!last.is_empty()).then(|| last.to_string())
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=' | '.')
}

/// Each email address, its local part, `@`, and domain, replaced by [`REDACTED`].
fn redact_emails(text: &str) -> String {
    let is_local = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-');
    let is_domain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in text.match_indices('@') {
        if at < done {
            continue;
        }
        let start = text[..at]
            .char_indices()
            .rev()
            .find(|&(_, c)| !is_local(c))
            .map_or(0, |(i, c)| i + c.len_utf8())
            .max(done);
        let end = text[at + 1..]
            .find(|c: char| !is_domain(c))
            .map_or(text.len(), |i| at + 1 + i);
        let domain = text[at + 1..end].trim_end_matches(['.', '-']);
        if start < at && is_hostlike(domain) {
            out.push_str(&text[done..start]);
            out.push_str(REDACTED);
            done = at + 1 + domain.len();
        }
    }
    out.push_str(&text[done..]);
    out
}

/// Spans shaped like secrets replaced by [`REDACTED`]: email addresses, values after credential names,
/// well-known key prefixes, the word after `Bearer`, random-looking runs, and long blobs,
/// then the approval module's own redaction.
fn redact(text: &str) -> String {
    let named = redact_named(&redact_emails(text));
    let runs = redact_runs(&named);
    sanitize(&redact_secrets(&runs).replace("[redacted]", REDACTED))
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn is_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let squashed: String = lower.chars().filter(|&c| c != '-' && c != '_').collect();
    SECRET_NAMES.iter().any(|n| squashed.contains(n))
        || lower
            .split(['-', '_'])
            .any(|part| SECRET_PARTS.contains(&part))
}

/// Where the value after a credential name at `end` starts and ends: after `=` or `:`
/// with spaces on either side, or after a space for a `--name` flag. A value in quotes
/// runs to its closing quote; an `Authorization` scheme word takes the word after it;
/// a cookie list goes on while its parts end in `;`.
fn value_after(text: &str, end: usize, flag: bool) -> Option<(usize, usize)> {
    // A quoted name (`"password": …`, `'token': …`) closes its quote before the separator.
    let end = match text[end..].strip_prefix(['"', '\'']) {
        Some(after) if after.trim_start_matches(' ').starts_with([':', '=']) => end + 1,
        _ => end,
    };
    let rest = &text[end..];
    let after_space = rest.trim_start_matches(' ');
    let mut at = end + (rest.len() - after_space.len());
    if after_space.starts_with("=>") {
        at += 2;
    } else if after_space.starts_with(['=', ':']) {
        at += 1;
    } else if !(flag && at > end) {
        return None;
    }
    let value = &text[at..];
    let trimmed = value.trim_start_matches(' ');
    at += value.len() - trimmed.len();
    if trimmed.is_empty() || trimmed.starts_with("//") || (flag && trimmed.starts_with('-')) {
        return None;
    }
    let first = trimmed.chars().next()?;
    let word_end = |from: usize| text[from..].find(' ').map_or(text.len(), |i| from + i);
    let mut stop = if matches!(first, '"' | '\'' | '`') {
        text[at + 1..]
            .find(first)
            .map_or(text.len(), |i| at + 1 + i + 1)
    } else {
        // Brackets that close around the value ("{…: x}") stay.
        let end = word_end(at);
        let kept = text[at..end].trim_end_matches(['}', ']', ')']).len();
        if kept == 0 { end } else { at + kept }
    };
    let word = &text[at..stop];
    if ["bearer", "basic", "digest", "token"]
        .iter()
        .any(|s| word.eq_ignore_ascii_case(s))
        && stop < text.len()
    {
        stop = word_end(stop + 1);
    }
    while text[at..stop].ends_with(';') && stop < text.len() {
        let next_end = word_end(stop + 1);
        if !text[stop + 1..next_end].contains('=') {
            break;
        }
        stop = next_end;
    }
    Some((at, stop))
}

/// Where a credential name starts in a name run that may have other text glued before
/// it ("fragAuthorization"), if the run holds one.
fn secret_name_start(run: &str) -> Option<usize> {
    let lower = run.to_ascii_lowercase();
    let whole = SECRET_NAMES.iter().filter_map(|n| lower.find(n)).min();
    let part = || {
        let mut at = 0;
        for part in lower.split(['-', '_']) {
            if SECRET_PARTS.contains(&part) {
                return Some(at);
            }
            at += part.len() + 1;
        }
        None
    };
    whole.or_else(part)
}

/// The end of a credential name that closes `value` ("x=password", "x=--token", "pw:"), if
/// any, and whether it is a `--` flag.
fn glued_name_end(value: &str) -> Option<(usize, bool)> {
    let trimmed = value
        .trim_end_matches(['=', ':', ' ', '>'])
        .trim_end_matches(['"', '\'']);
    let at = trimmed
        .char_indices()
        .rev()
        .find(|&(_, c)| !is_name_char(c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let name = &trimmed[at..];
    let flag = name.contains("--");
    let bare = name
        .rsplit("--")
        .next()
        .unwrap_or(name)
        .trim_start_matches('-');
    is_secret_name(bare).then_some((trimmed.len(), flag))
}

/// The end of a redacted value from `start` to `stop`, carried on while the value ends
/// in another credential name (whose value follows) or in a `-p` flag.
fn hand_on(text: &str, start: usize, mut stop: usize) -> usize {
    loop {
        if let Some((next, flag)) = glued_name_end(&text[start..stop])
            && let Some((_, after)) = value_after(text, start + next, flag)
            && after > stop
        {
            stop = after;
            continue;
        }
        let value = &text[start..stop];
        if value.ends_with("-p")
            && !value[..value.len() - 2]
                .chars()
                .next_back()
                .is_some_and(is_name_char)
            && let Some(next) = text[stop..].strip_prefix(' ')
        {
            let word = &next[..next.find(' ').unwrap_or(next.len())];
            if !word.is_empty() && !word.chars().all(|c| c.is_ascii_digit()) {
                stop += 1 + word.len();
                continue;
            }
        }
        return stop;
    }
}

fn redact_named(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut prev_name = false;
    while let Some(c) = text[i..].chars().next() {
        if !is_name_char(c) || prev_name {
            out.push(c);
            prev_name = is_name_char(c);
            i += c.len_utf8();
            continue;
        }
        let end = text[i..]
            .find(|c: char| !is_name_char(c))
            .map_or(text.len(), |n| i + n);
        let run = &text[i..end];
        // A `--flag` is a flag even with something glued before it.
        let (bare, dashes) = match run.rfind("--") {
            Some(at) if at + 2 < run.len() => (&run[at + 2..], 2),
            _ => {
                let bare = run.trim_start_matches('-');
                (bare, run.len() - bare.len())
            }
        };
        // `-pSECRET`, as mysql takes a password.
        if dashes == 1 && bare.len() >= 5 && bare.starts_with('p') {
            out.push_str("-p");
            out.push_str(REDACTED);
            i = end;
            prev_name = false;
            continue;
        }
        // `-p SECRET`: a word that is not a number (a port) or a flag.
        if run == "-p"
            && let Some(next) = text[end..].strip_prefix(' ')
        {
            let word_len = next.find(' ').unwrap_or(next.len());
            let word = &next[..word_len];
            if !word.is_empty()
                && !word.starts_with('-')
                && !word.chars().all(|c| c.is_ascii_digit())
            {
                out.push_str("-p ");
                out.push_str(REDACTED);
                i = hand_on(text, end + 1, end + 1 + word_len);
                prev_name = false;
                continue;
            }
        }
        out.push_str(run);
        i = end;
        prev_name = false;
        if is_secret_name(bare)
            && let Some((start, stop)) = value_after(text, end, dashes == 2)
        {
            out.push_str(&text[end..start]);
            out.push_str(REDACTED);
            i = hand_on(text, start, stop);
        }
    }
    out
}

fn class_of_char(c: char) -> u8 {
    if c.is_ascii_digit() {
        0
    } else if c.is_ascii_uppercase() {
        1
    } else {
        2
    }
}

fn secret_run(run: &str) -> bool {
    // Random-looking: letters, capitals, and digits change places often. Count changes
    // over the whole run and over every stretch of 24 characters, so a key glued to a
    // path or a word shows its randomness.
    let alnum: Vec<u8> = run
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(class_of_char)
        .collect();
    let n = alnum.len();
    if n >= 16 {
        let changes: Vec<usize> = alnum
            .windows(2)
            .map(|w| usize::from(w[0] != w[1]))
            .collect();
        let total: usize = changes.iter().sum();
        let span = 23.min(changes.len());
        let mut in_span: usize = changes[..span].iter().sum();
        let mut busiest = in_span;
        for i in span..changes.len() {
            in_span = in_span + changes[i] - changes[i - span];
            busiest = busiest.max(in_span);
        }
        if total * 3 >= n || busiest * 5 >= span * 2 {
            return true;
        }
    }
    run.split(['/', '.', '\\', '=', '+']).any(|part| {
        let part = part.trim_start_matches(['=', '+', '-', '_']);
        part.chars().filter(char::is_ascii_alphanumeric).count() >= 48
            || KEY_PREFIXES
                .iter()
                .chain(MORE_KEY_PREFIXES)
                .any(|p| part.starts_with(p) && part.len() > p.len() + 8)
    }) || KEY_PREFIXES
        .iter()
        .chain(MORE_KEY_PREFIXES)
        .any(|p| run.starts_with(p) && run.len() > p.len() + 8)
}

fn redact_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut after_bearer = false;
    let mut rest = text;
    while !rest.is_empty() {
        let start = rest.find(is_key_char).unwrap_or(rest.len());
        let gap = &rest[..start];
        if !gap.chars().all(char::is_whitespace) {
            after_bearer = false;
        }
        out.push_str(gap);
        rest = &rest[start..];
        if rest.is_empty() {
            break;
        }
        let end = rest.find(|c: char| !is_key_char(c)).unwrap_or(rest.len());
        let run = &rest[..end];
        let bearer = run.eq_ignore_ascii_case("bearer");
        if (after_bearer && !bearer) || secret_run(run) {
            out.push_str(REDACTED);
        } else {
            out.push_str(run);
        }
        after_bearer = bearer;
        rest = &rest[end..];
    }
    out
}

// ---------------------------------------------------------------------------
// Cutting
// ---------------------------------------------------------------------------

/// The most bytes of a message that are read. The line shows at most 140 characters, so
/// 4 KiB is ample, and it bounds the work on any message.
const INPUT_CAP: usize = 4 * 1024;

/// The front of `text` within [`INPUT_CAP`], without a word cut in half, so a secret cut
/// short cannot slip past redaction as a fragment.
fn cap_head(text: &str) -> &str {
    if text.len() <= INPUT_CAP {
        return text;
    }
    let mut end = INPUT_CAP;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = &text[..end];
    head.rfind(char::is_whitespace).map_or("", |i| &head[..i])
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// Characters that belong to the character before them: combining marks, joiners,
/// variation selectors, skin tones, and tags.
fn is_extender(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}'
        | '\u{200D}' | '\u{20D0}'..='\u{20FF}' | '\u{FE00}'..='\u{FE0F}' | '\u{FE20}'..='\u{FE2F}'
        | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}')
}

fn is_regional(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

/// How many of `all` to keep at the front, at most `n`, without splitting a character
/// from its marks, an emoji sequence, or a flag's pair of letters.
fn head_len(all: &[char], n: usize) -> usize {
    let mut k = n.min(all.len());
    while k > 0 && k < all.len() && (is_extender(all[k]) || all[k - 1] == '\u{200D}') {
        k -= 1;
    }
    let flags = all[..k]
        .iter()
        .rev()
        .take_while(|&&c| is_regional(c))
        .count();
    if flags % 2 == 1 && k < all.len() && is_regional(all[k]) {
        k -= 1;
    }
    k
}

/// `s` cut at the end to `limit` characters, with an ellipsis when cut. Cuts count
/// Unicode scalar values and never split a character from its marks.
fn cut_end(s: &str, limit: usize) -> String {
    if chars(s) <= limit {
        return s.to_string();
    }
    if limit == 0 {
        return String::new();
    }
    let all: Vec<char> = s.chars().collect();
    let head: String = all[..head_len(&all, limit - 1)].iter().collect();
    format!("{}…", head.trim_end())
}

/// `s` cut at a word to `limit` characters, with an ellipsis when cut.
fn cut_words(s: &str, limit: usize) -> String {
    if chars(s) <= limit {
        return s.to_string();
    }
    if limit == 0 {
        return String::new();
    }
    let all: Vec<char> = s.chars().collect();
    let head: String = all[..head_len(&all, limit - 1)].iter().collect();
    let at_word = head
        .rfind(' ')
        .filter(|&i| chars(&head[..i]) > limit / 2)
        .map_or(head.as_str(), |i| &head[..i]);
    let at_word = at_word.trim_end_matches([' ', ',', ';', ':', '-']);
    format!("{at_word}…")
}

#[cfg(test)]
#[path = "activity_tests.rs"]
mod tests;

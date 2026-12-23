// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The one filter for every text that goes to a model.
//!
//! [`redact_secrets`] puts `[redacted]` in place of passwords, keys, and tokens. It keeps
//! what a judge decides on: programs, flags, hosts, paths, branches, commit IDs, and the
//! names of variables. What it replaces never holds a line break, so a text keeps its lines.
//!
//! The functions that build a prompt call it on each text before they cut the text to a
//! length, because half a secret is harder to recognize than a whole one. A text can be as
//! long as the last answer of a session, so each step reads a character only a few times.

use std::ops::Range;

use crate::approval::KEY_PREFIXES;

/// What stands in place of a secret.
const MARK: &str = "[redacted]";

const QUOTES: [char; 3] = ['"', '\'', '`'];

/// Words that name a secret anywhere in a name, with `-` and `_` left out of the name.
const NAMES: [&str; 11] = [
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
    "token",
];

/// Short words that name a secret only as the last part of a name: `DB_PASS`, not `compass`.
const LAST_PARTS: [&str; 8] = ["auth", "otp", "pass", "pat", "pin", "pw", "pwd", "sid"];

/// Last parts of names whose value tells something about a secret, such as `TOKEN_URL`. The
/// value of a `PASSWORD_COMMAND` runs, so it has to stay readable.
const OTHER_PARTS: [&str; 12] = [
    "cmd", "command", "dir", "file", "helper", "host", "name", "path", "process", "type", "uri",
    "url",
];

/// Values that say nothing: constants, the types in a declaration, and the answer to
/// `Tests pass:`.
const NO_VALUES: [&str; 13] = [
    "bool",
    "boolean",
    "false",
    "nil",
    "no",
    "none",
    "null",
    "number",
    "str",
    "string",
    "true",
    "undefined",
    "yes",
];

/// Last parts of a file name behind names such as `--tls-key`.
const FILES: [&str; 4] = ["json", "key", "pem", "txt"];

/// Key prefixes of well-known services beyond those that the floor knows.
pub(crate) const MORE_KEY_PREFIXES: [&str; 18] = [
    "eyJ", "sk_test_", "rk_test_", "whsec_", "ASIA", "ya29.", "hf_", "xoxa-", "xapp-", "ghu_",
    "ghr_", "pypi-", "xoxr-", "xoxs-", "vpt_", "cfut_", "cfat_", "cfk_",
];

/// `text` with `[redacted]` in place of everything that looks like a secret.
#[must_use]
pub fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for span in hidden(text) {
        out.push_str(&text[done..span.start]);
        out.push_str(MARK);
        done = span.end;
    }
    out.push_str(&text[done..]);
    out
}

/// The parts of `text` that [`redact_secrets`] replaces, in order.
pub(crate) fn hidden(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    private_keys(text, &mut found);
    named_values(text, &mut found);
    for (at, word) in runs(text, |c| !c.is_whitespace()) {
        word_secrets(at, word, &mut found);
    }
    found.retain(|span| !span.is_empty());
    found.sort_unstable_by_key(|span| span.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(found.len());
    for span in found {
        match out.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => out.push(span),
        }
    }
    out
}

/// Every longest run of characters that `keep` accepts, and where it starts.
fn runs(text: &str, keep: impl Fn(char) -> bool) -> impl Iterator<Item = (usize, &str)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at + text[at..].find(&keep)?;
        let end = text[start..]
            .find(|c: char| !keep(c))
            .map_or(text.len(), |n| start + n);
        at = end;
        Some((start, &text[start..end]))
    })
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

// ---------------------------------------------------------------------------
// Private keys
// ---------------------------------------------------------------------------

/// The rows of private keys. A key counts with one of its two marks, because the other can
/// be cut off.
fn private_keys(text: &str, out: &mut Vec<Range<usize>>) {
    for (at, _) in text.match_indices("-----BEGIN ") {
        let Some(mark) = key_mark(&text[at..]) else {
            continue;
        };
        let mut from = at + mark;
        // `grep '-----BEGIN PRIVATE KEY-----' src` looks for a key.
        if text[from..].starts_with(QUOTES) {
            continue;
        }
        let to = text[from..].find("-----").map_or(text.len(), |n| from + n);
        for row in text[from..to].split_inclusive('\n') {
            let Some(key) = key_row(row) else {
                break;
            };
            out.push(from + key.start..from + key.end);
            from += row.len();
        }
    }
    for (at, _) in text.match_indices("-----END ") {
        if key_mark(&text[at..]).is_none() || text[..at].ends_with(QUOTES) {
            continue;
        }
        let from = text[..at].rfind("-----").map_or(0, |n| n + 5);
        let mut to = at;
        for row in text[from..at].split_inclusive('\n').rev() {
            let Some(key) = key_row(row) else {
                break;
            };
            to -= row.len();
            out.push(to + key.start..to + key.end);
        }
    }
}

/// How long the mark of a private key at the start of `text` is, such as
/// `-----END RSA PRIVATE KEY-----`.
fn key_mark(text: &str) -> Option<usize> {
    let label = &text[5..text.floor_char_boundary(64)];
    let end = label.find("-----")?;
    label[..end].contains("PRIVATE KEY").then_some(end + 10)
}

/// Where the key is in one row between the marks, empty in a row without one, or `None` when
/// the row holds something else. A line number or a frame before the key stays outside. A row
/// from a JSON string holds the whole key, with `\n` written out.
fn key_row(row: &str) -> Option<Range<usize>> {
    let mut key = 0..0;
    if row.contains(MARK) {
        return Some(key);
    }
    let mut pieces = runs(row, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '\\')
    })
    .peekable();
    while let Some((at, piece)) = pieces.next() {
        if pieces.peek().is_some() {
            if key.is_empty() && piece.chars().all(|c| c.is_ascii_digit() || c == '+') {
                continue;
            }
            // Blanks can stand for the line breaks of a key, but no word is that long.
            if piece.len() < 40 {
                return None;
            }
        }
        if key.is_empty() {
            key.start = at;
        }
        key.end = at + piece.len();
    }
    Some(key)
}

// ---------------------------------------------------------------------------
// Values with a name
// ---------------------------------------------------------------------------

/// Values that a name announces: `password=x`, `"token": "x"`, `--api-key x`, `Bearer x`, and
/// the password in `-u me:x`.
fn named_values(text: &str, out: &mut Vec<Range<usize>>) {
    let mut done = 0;
    for (at, run) in runs(text, is_name_char) {
        if at < done {
            continue;
        }
        let name = run.trim_start_matches('-');
        // What `go test -v` prints before the name of a test.
        if name == "PASS" && text[..at].ends_with("--- ") {
            continue;
        }
        let flag = name.len() < run.len();
        let bearer = name.eq_ignore_ascii_case("bearer");
        let rest = &text[at + run.len()..];
        let joined = value_start(rest);
        let blanks = rest.len() - rest.trim_start_matches(' ').len();
        let skip = match joined {
            Some(skip) => skip,
            // Behind a blank, only a flag and `Bearer` have a value, and that is no flag.
            None if (flag || bearer) && !rest[blanks..].starts_with('-') => blanks,
            None => 0,
        };
        if skip == 0 {
            continue;
        }
        let mut from = at + run.len() + skip;
        let login = flag && matches!(name, "u" | "U" | "user" | "proxy-user");
        let ends = if login {
            let Some(user) = user(&text[from..]) else {
                continue;
            };
            from += user;
            true
        } else {
            match secret_name(name) {
                Some(ends) if ends || joined.is_some() => ends,
                _ => continue,
            }
        };
        let cookie = name.to_ascii_lowercase().contains("cookie");
        let Some(found) = value(&text[from..], cookie) else {
            continue;
        };
        let span = from + found.start..from + found.end;
        // What is not hidden below holds no secret, so nothing in it needs a look.
        done = span.end;
        let value = &text[span.clone()];
        // `a bearer token`, `auth: add a retry`, and `npm run auth:login`.
        let word = (bearer || name.eq_ignore_ascii_case("auth"))
            && value.len() < 16
            && value.bytes().all(|b| b.is_ascii_lowercase());
        // `rsync -u host:src/x` names a place, and `docker run -u node:node` a group.
        let other = login
            && (is_path("", value) && !value.contains(char::is_whitespace)
                || text[..from - 1].ends_with(value));
        if !word && !other && holds_secret(value, ends) {
            out.push(span);
        }
    }
}

/// How long the user at the start of `me:x` is, with its colon and a quote before it. A user
/// and a group can be numbers, as in `1000:1000`.
fn user(text: &str) -> Option<usize> {
    let name = text.trim_start_matches(QUOTES);
    let end = name.find(|c: char| !is_name_char(c) && !"$@.{}".contains(c))?;
    let login = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '$')
        && name[end..].starts_with(':')
        && !name[end..].starts_with("://");
    login.then_some(text.len() - name.len() + end + 1)
}

/// Whether `name` names a secret: `Some(true)` when it ends with the word that says so, as
/// `--api-token` does and `--token-count` does not.
fn secret_name(name: &str) -> Option<bool> {
    let bytes = name.as_bytes();
    let last = (1..bytes.len())
        .rev()
        .find(|&i| {
            matches!(bytes[i - 1], b'-' | b'_')
                || bytes[i - 1].is_ascii_lowercase() && bytes[i].is_ascii_uppercase()
        })
        .unwrap_or(0);
    let last = name[last..].to_ascii_lowercase();
    let last = last.as_str();
    let whole = name.to_ascii_lowercase().replace(['-', '_'], "");
    let ends = LAST_PARTS.contains(&last)
        || last == "key" && whole != "key"
        || NAMES.iter().any(|word| whole.ends_with(word));
    let holds = NAMES.iter().any(|word| whole.contains(word)) && !OTHER_PARTS.contains(&last);
    (ends || holds).then_some(ends)
}

/// Where the value starts in `rest`, the text behind a name: after `=`, `:`, `:=`, or `=>`,
/// and after a type, as in `token: &str = "x"`.
fn value_start(rest: &str) -> Option<usize> {
    let closed = rest.trim_start_matches(['\\', '"', '\'', '`', '*', ']']);
    let sign = closed.trim_start_matches([' ', '\t']);
    let after = ["=>", ":=", "=", ":"]
        .iter()
        .find_map(|s| sign.strip_prefix(*s))?;
    // `==`, `=~`, and `::` compare, match, and join names. `://` starts an address.
    if after.starts_with(['=', ':']) || after.starts_with("~ ") || after.starts_with("//") {
        return None;
    }
    // For a shell, `NAME= program` is an empty value and then the program.
    if rest.starts_with('=') && after.starts_with([' ', '\t']) {
        return None;
    }
    let mut value = after
        .trim_start_matches("**")
        .trim_start_matches([' ', '\t']);
    let head = &value[..value.floor_char_boundary(40)];
    if sign.starts_with(':')
        && let Some(n) = head.find(" = ")
        && head[..n]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "&'_:<>[];,?| ".contains(c))
    {
        value = &value[n + 3..];
    }
    Some(rest.len() - value.len())
}

/// Where the value at the start of `text` is, without its quotes. `None` when there is
/// nothing, code, a pattern, or an address, whose parts are looked at one by one. A value
/// ends with its line at the latest.
fn value(text: &str, cookie: bool) -> Option<Range<usize>> {
    let mut at = scheme(text);
    // `Some("x")` and `String::from("x")` hold the value.
    let mut called = false;
    while let Some((open, bracket)) = opened(&text[at..]) {
        if bracket != '(' {
            return None;
        }
        at += open;
        called = true;
    }
    // The letters of `b"x"`, `f"x"`, and `r"x"`.
    let letters = text[at..].len() - text[at..].trim_start_matches(['b', 'f', 'r', 'u']).len();
    if letters <= 2 && text[at + letters..].starts_with(['"', '\'']) {
        at += letters;
    }
    let rest = &text[at..];
    let slashes = rest.len() - rest.trim_start_matches('\\').len();
    if let Some(quote) = rest[slashes..]
        .chars()
        .next()
        .filter(|c| QUOTES.contains(c))
    {
        let from = at + slashes + 1;
        let body = &text[from..];
        // In `rg "TOKEN=" src`, this quote closes the one before the name.
        let outside = |c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']');
        if body.is_empty() || body.starts_with(outside) {
            return None;
        }
        // A quote written with backslashes ends at one written with as many.
        let mut before = 0_usize;
        let mut end = text.len();
        let mut closed = false;
        for (i, c) in body.char_indices() {
            if c == '\n' {
                end = from + i;
                break;
            }
            if c == quote && (before == slashes || slashes == 0 && before.is_multiple_of(2)) {
                end = from + i - slashes;
                closed = true;
                break;
            }
            before = if c == '\\' { before + 1 } else { 0 };
        }
        let inner = &text[from..end];
        let names = called && inner.chars().all(is_name_char) && secret_name(inner) == Some(true);
        if names || is_prompt(inner) || is_address(inner) {
            return None;
        }
        // The shell runs what stands between backquotes, so they belong to the value.
        return Some(if quote == '`' {
            from - 1..end + usize::from(closed)
        } else {
            from + scheme(inner)..end
        });
    }
    let command = usize::from(rest.starts_with("$(") || rest.starts_with("<("));
    let list =
        rest.starts_with(['(', '[']) && rest[1..].trim_start_matches(' ').starts_with(QUOTES);
    if command == 1 || list {
        return Some(at..at + command + closing(&rest[command..]));
    }
    let outside = |c: char| c.is_whitespace() || "|&;,()[]{}<>".contains(c);
    let pattern = rest.starts_with(".*")
        || rest.starts_with(".+")
        || rest.starts_with('\\') && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic());
    if called || pattern || rest.is_empty() || rest.starts_with(outside) || is_address(rest) {
        return None;
    }
    let mut end = rest
        .char_indices()
        .find(|&(i, c)| {
            let after = &rest[i + c.len_utf8()..];
            match c {
                '"' | '\'' | '`' => !after.starts_with(|c: char| c.is_ascii_alphanumeric()),
                '\\' => after.starts_with(['n', 'r', 't', '"']),
                '&' => starts_field(after),
                _ => c.is_whitespace(),
            }
        })
        .map_or(rest.len(), |(i, _)| i);
    // A list of cookies goes on while a part ends in `;` and the next one has a `=`.
    while cookie && rest[..end].ends_with(';') {
        let next = rest[end..].trim_start_matches(' ');
        let from = rest.len() - next.len();
        let next = &next[..next
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
            .unwrap_or(next.len())];
        if !next.contains('=') {
            break;
        }
        end = from + next.len();
    }
    // What closes something that opened before the value is not a part of it.
    let opens = ['(', '[', '{'].map(|c| rest[..end].contains(c));
    let found = rest[..end].trim_end_matches(|c: char| match c {
        ')' => !opens[0],
        ']' => !opens[1],
        '}' => !opens[2],
        _ => matches!(c, ';' | ',' | '.' | '>' | '\\'),
    });
    (!found.is_empty() && !is_prompt(found)).then_some(at..at + found.len())
}

/// Whether `value` is a prompt or the name of the next value, such as `Password: `.
fn is_prompt(value: &str) -> bool {
    value
        .trim_end()
        .strip_suffix(':')
        .is_some_and(|name| name.len() < 64 && secret_name(name) == Some(true))
}

/// How long the scheme before a credential is, with its blank: `Bearer ` or `Basic `.
fn scheme(text: &str) -> usize {
    ["bearer ", "basic ", "digest ", "token ", "apikey "]
        .iter()
        .find(|s| {
            text.get(..s.len())
                .is_some_and(|word| word.eq_ignore_ascii_case(s))
        })
        .map_or(0, |s| {
            text.len() - text[s.len()..].trim_start_matches(' ').len()
        })
}

/// The bracket behind a name at the start of `text`, as in `Some(`, `data[`, or `Option<`:
/// where it ends, and which one it is. A password can hold a bracket too, so it counts only
/// when the line closes it or ends with it.
fn opened(text: &str) -> Option<(usize, char)> {
    let head = &text[..text.floor_char_boundary(128)];
    let at = head.find(|c: char| !is_name_char(c) && !matches!(c, '.' | ':' | '!'))?;
    let word = text.as_bytes()[..at]
        .windows(2)
        .any(|pair| pair.iter().all(u8::is_ascii_lowercase));
    let open = text[at..].chars().next()?;
    let close = match open {
        '(' => ')',
        '[' => ']',
        '<' => '>',
        _ => return None,
    };
    let after = &text[at + 1..];
    let line = after[..after.floor_char_boundary(200)].lines().next();
    let line = line.unwrap_or_default();
    (word && (line.trim().is_empty() || line.contains(close))).then_some((at + 1, open))
}

/// Where the bracket at the start of `text` closes, or where its line ends.
fn closing(text: &str) -> usize {
    let mut depth = 0_usize;
    for (i, c) in text.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' if depth == 1 => return i + 1,
            ')' | ']' => depth -= 1,
            '\n' => return i,
            _ => {}
        }
    }
    text.len()
}

/// Whether `text`, behind a `&`, is the next field of a form or a URL: `name=`.
fn starts_field(text: &str) -> bool {
    let rest = text.trim_start_matches(|c: char| is_name_char(c) || "[].%".contains(c));
    rest.len() < text.len() && rest.starts_with('=')
}

/// Whether `value` is a secret, and not a count, a variable, a file, or the name of a secret.
fn holds_secret(value: &str, ends: bool) -> bool {
    let digits = value.bytes().filter(u8::is_ascii_digit).count();
    let count = digits > 0
        && (!ends || digits < 4)
        && value
            .trim_end_matches(['k', 'K', 'm', 'M', 's'])
            .bytes()
            .all(|b| b.is_ascii_digit() || b"+~,./_-".contains(&b));
    // `API_KEY`, `config.token`, and `server.key`.
    let last = value.rsplit('.').next().unwrap_or(value);
    let dotted = last.len() < value.len();
    let name = value.chars().all(|c| is_name_char(c) || c == '.')
        && (dotted || !value.bytes().any(|b| b.is_ascii_lowercase()))
        && (secret_name(last) == Some(true) || dotted && FILES.contains(&last));
    let nothing = NO_VALUES
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word));
    !(count || name || nothing || value == MARK || only_variables(value))
}

/// Whether `value` holds nothing but variables: `$NAME`, `${NAME}`, `{name}`, or `$A:$B`.
fn only_variables(value: &str) -> bool {
    runs(value, |c| c.is_alphanumeric() || matches!(c, '_' | '.')).all(|(at, run)| {
        let before = &value[..at];
        let after = &value[at + run.len()..];
        !run.contains(char::is_alphanumeric)
            || before.ends_with('$')
            || before.trim_end_matches(' ').ends_with('{')
                && after
                    .trim_start_matches([' ', ':', '-', '?', '+'])
                    .starts_with('}')
    })
}

// ---------------------------------------------------------------------------
// Secrets that show by their shape
// ---------------------------------------------------------------------------

/// Secrets in one word that no name announces: the login of a URL, and what [`shapes`] finds.
fn word_secrets(at: usize, word: &str, out: &mut Vec<Range<usize>>) {
    let mut from = 0;
    while let Some(n) = word[from..].find("://") {
        shapes(at + from, &word[from..from + n], from > 0, out);
        let host = from + n + 3;
        from = word[host..]
            .find(['/', '?', '#', '"', '\'', '`', '<', '>', '\\'])
            .map_or(word.len(), |n| host + n);
        if let Some(n) = word[host..from].rfind('@') {
            let login = &word[host..host + n];
            let secret = match login.split_once(':') {
                Some((_, password)) => !password.is_empty() && !only_variables(password),
                // A token alone can stand in place of the user.
                None => login.len() >= 20,
            };
            if secret {
                out.push(at + host..at + host + n);
            }
        }
    }
    shapes(at + from, &word[from..], from > 0, out);
}

/// Keys with a known prefix and texts that look generated, in a word or a part of one.
/// `below` says that `text` starts right behind the host of a URL.
fn shapes(at: usize, text: &str, below: bool, out: &mut Vec<Range<usize>>) {
    for (n, quoted) in runs(text, |c| !QUOTES.contains(&c)) {
        let (at, below) = (at + n, below && n == 0);
        let from = quoted.find('=').map_or(0, |n| n + 1);
        let value = quoted[from..].trim_end_matches([',', ';']);
        if !below && is_password(value) {
            out.push(at + from..at + from + value.len());
            continue;
        }
        for (n, chunk) in runs(quoted, |c| is_name_char(c) || "+/.~".contains(c)) {
            chunk_secrets(at, quoted, n, chunk, below && n == 0, out);
        }
    }
}

/// The secrets in one `chunk` of letters, digits, and the signs of a path or a key. It stands
/// at `n` in `text`, and `text` at `at`.
fn chunk_secrets(
    at: usize,
    text: &str,
    n: usize,
    chunk: &str,
    below: bool,
    out: &mut Vec<Range<usize>>,
) {
    let chunk = chunk.trim_end_matches('.');
    let path = !below && is_path(&text[..n], chunk);
    let base64 = chunk.contains(['+', '/']) && !chunk.contains(['-', '_', '.', '~']);
    if base64 && !below && !path && is_random(chunk) {
        out.push(at + n..at + n + chunk.len());
        return;
    }
    let mut done = 0;
    for (m, piece) in runs(chunk, is_name_char) {
        if m < done {
            continue;
        }
        if has_key_prefix(&chunk[m..]) {
            done = m + chunk[m..].find('/').unwrap_or(chunk.len() - m);
            out.push(at + n + m..at + n + done);
            continue;
        }
        // The random parts of a path or a branch are names.
        if path {
            continue;
        }
        // A key can hold `-` and `_` itself. Next to a word, or when capitals or small
        // letters are missing, they join parts.
        let lower = |c: char| c.is_ascii_lowercase();
        let apart = !piece.contains(lower)
            || !piece.contains(|c: char| c.is_ascii_uppercase())
            || piece
                .split(['-', '_'])
                .any(|part| part.len() >= 4 && part[1..].chars().all(lower));
        let mut from = n + m;
        for part in piece.split(|c: char| apart && matches!(c, '-' | '_')) {
            if is_random(part) && !is_public(&text[..from], part) {
                out.push(at + from..at + from + part.len());
            }
            from += part.len() + 1;
        }
    }
}

/// Whether a key of a well-known service starts `text`. A name such as `sk-learn` or
/// `ASIA_PACIFIC` has no digit, and its letters are all small or all capitals.
fn has_key_prefix(text: &str) -> bool {
    KEY_PREFIXES
        .iter()
        .chain(&MORE_KEY_PREFIXES)
        .filter_map(|prefix| text.strip_prefix(*prefix))
        .any(|body| {
            let body = &body.as_bytes()[..body.len().min(64)];
            let body = body.split(|b| *b == b'/').next().unwrap_or(body);
            body.len() > 8
                && (body.iter().any(u8::is_ascii_digit)
                    || body.iter().any(u8::is_ascii_uppercase)
                        && body.iter().any(u8::is_ascii_lowercase))
        })
}

/// Whether `text` is a generated password with signs in it.
fn is_password(text: &str) -> bool {
    let classes = classes(text);
    let changes = classes.windows(2).filter(|pair| pair[0] != pair[1]);
    text.len() >= 16
        && classes.len() >= 12
        && changes.count() * 2 >= classes.len()
        && (0..3).all(|class| classes.contains(&class))
        && text.contains(|c: char| !is_name_char(c) && c != '.')
        // `%H%x09%an` is a format.
        && text.matches('%').count() < 3
        && !is_path("", text)
}

/// Whether `text` looks generated, and is no name such as `ActivityLineBuilder`.
fn is_random(text: &str) -> bool {
    if text.len() < 16 {
        return false;
    }
    let words: usize = text
        .split(|c: char| !c.is_ascii_lowercase())
        .map(str::len)
        .filter(|&n| n >= 4)
        .sum();
    if words * 2 >= text.len() && text.contains(|c: char| c.is_ascii_uppercase()) {
        return false;
    }
    let digits = text.bytes().filter(u8::is_ascii_digit).count();
    let letters = text.bytes().filter(u8::is_ascii_alphabetic).count();
    looks_random(text) || digits > 0 && letters > 0 && digits + letters >= 32
}

/// Whether `part` is a commit ID, a part of a UUID, or, behind `sha256`, an image digest.
fn is_public(before: &str, part: &str) -> bool {
    let hex = part.bytes().all(|b| b.is_ascii_hexdigit());
    let small = !part.bytes().any(|b| b.is_ascii_uppercase());
    let one_case = small || !part.bytes().any(|b| b.is_ascii_lowercase());
    let digest = || before.trim_end_matches([':', '=', '-']).ends_with("sha256");
    hex && one_case && (part.len() < 32 || part.len() == 40 || part.len() == 64 && digest())
}

/// Whether a URL or a path starts `text`.
fn is_address(text: &str) -> bool {
    let rest = text
        .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    rest.len() < text.len() && rest.starts_with("://") || is_rooted(text)
}

/// Whether `chunk` is a path or a branch. `before` is the text in front of it.
fn is_path(before: &str, chunk: &str) -> bool {
    let first = chunk.split_once('/').map(|(first, _)| first);
    is_rooted(chunk)
        || first.is_some_and(|first| before.ends_with(['$', '}']) || is_word(first))
            && !chunk.contains('+')
}

/// Whether `text` starts like a path from a folder: `/work/x`, `./x`, `~/x`, or `$HOME/x`.
fn is_rooted(text: &str) -> bool {
    let rest = match text.strip_prefix('$') {
        Some(name) => name.trim_start_matches(|c: char| is_name_char(c) || "{}".contains(c)),
        None => text.trim_start_matches(['~', '.']),
    };
    rest.strip_prefix('/').is_some_and(|path| {
        let end = path
            .find(|c: char| !is_name_char(c) && c != '.')
            .unwrap_or(path.len());
        rest.len() < text.len() || is_word(&path[..end]) && !path[end..].starts_with(['+', '='])
    })
}

/// Whether `text` reads as a word or a name, such as `src`, `feature`, or `my-app`. Base64
/// can hold a `/` too, but what stands before it seldom reads like that.
fn is_word(text: &str) -> bool {
    text.len() >= 3
        && text
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b"-_.".contains(&b))
        && !text
            .as_bytes()
            .windows(2)
            .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
}

/// The class of each letter and digit of `text`: 0 for digits, 1 for capitals, 2 for others.
fn classes(text: &str) -> Vec<u8> {
    text.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| {
            if b.is_ascii_digit() {
                0
            } else if b.is_ascii_uppercase() {
                1
            } else {
                2
            }
        })
        .collect()
}

/// Whether letters, capitals, and digits change places as often as in a generated key. The
/// changes count over the whole text and over every stretch of 24 characters, so a key
/// glued to a word shows its randomness.
pub(crate) fn looks_random(text: &str) -> bool {
    let classes = classes(text);
    if classes.len() < 16 {
        return false;
    }
    let changes: Vec<usize> = classes
        .windows(2)
        .map(|pair| usize::from(pair[0] != pair[1]))
        .collect();
    let total: usize = changes.iter().sum();
    let span = 23.min(changes.len());
    let mut in_span: usize = changes[..span].iter().sum();
    let mut busiest = in_span;
    for i in span..changes.len() {
        in_span = in_span + changes[i] - changes[i - span];
        busiest = busiest.max(in_span);
    }
    total * 3 >= classes.len() || busiest * 5 >= span * 2
}

#[cfg(test)]
#[path = "secrets_tests.rs"]
mod tests;

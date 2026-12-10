// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Removes personal details and secrets from crash text before it is stored (C2).
//!
//! Rules, in order: the input is cut to [`MAX_INPUT_BYTES`]; every `scheme://...` URL
//! becomes `[url]`; `/Users/<name>` and `/home/<name>` become `~`; the word after
//! `Bearer`, the value of a `token`, `password`, or `secret` key, `sk-` keys, JWTs, and
//! AWS access key ids are redacted; every absolute or `~` path becomes `[path]`; emails
//! become `<email>`; the result is cut to [`MAX_MESSAGE_BYTES`].

/// The most bytes a scrubbed message keeps.
pub const MAX_MESSAGE_BYTES: usize = 1024;
/// The most bytes of input the scrubber reads.
pub const MAX_INPUT_BYTES: usize = 8 * 1024;

const REDACTED: &str = "<redacted>";

/// `input` with personal details and secrets removed, at most [`MAX_MESSAGE_BYTES`].
pub fn scrub(input: &str) -> String {
    let input = truncate(input.to_owned(), MAX_INPUT_BYTES);
    let text = urls(&input);
    let text = home_paths(&text);
    let text = words(&text);
    truncate(text, MAX_MESSAGE_BYTES)
}

/// Scrub a bounded, explicitly retained local search document using the same
/// rules as crash text, without shortening it to a crash-message excerpt.
pub fn scrub_search_text(input: &str) -> String {
    let input = truncate(input.to_owned(), 64 * 1024);
    words(&home_paths(&urls(&input)))
}

/// A source path with no home folder or other absolute prefix: `crates/...` for
/// workspace files, the part after `src/` of a registry crate, else the file name.
pub fn relative_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    if let Some(at) = path.find("crates/") {
        return scrub(&path[at..]);
    }
    if !path.starts_with('/') && !path.contains(":/") {
        return scrub(&path);
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    scrub(name)
}

fn truncate(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn ends_url(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | ')' | ']' | '}' | '|')
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')
}

/// Every `scheme://...` up to the next space or bracket becomes `[url]`.
fn urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find("://") {
        let start = after_last(&rest[..at], |c| !is_scheme_char(c));
        out.push_str(&rest[..start]);
        let tail = &rest[at + 3..];
        let end = tail.find(ends_url).unwrap_or(tail.len());
        out.push_str("[url]");
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn ends_user_name(c: char) -> bool {
    c == '/'
        || c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '`' | ':' | ')' | ']' | '}' | '>' | ',' | ';'
        )
}

fn home_paths(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let rest = &input[i..];
        let prefix = ["/Users/", "/home/"]
            .into_iter()
            .find(|p| rest.starts_with(p));
        if let Some(prefix) = prefix {
            let name = &rest[prefix.len()..];
            let end = name.find(ends_user_name).unwrap_or(name.len());
            out.push('~');
            i += prefix.len() + end;
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn is_delimiter(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '|'
        )
}

/// The byte index just past the last character of `text` that `stop` accepts, or 0.
fn after_last(text: &str, stop: impl Fn(char) -> bool) -> usize {
    text.char_indices()
        .rev()
        .find(|(_, c)| stop(*c))
        .map_or(0, |(i, c)| i + c.len_utf8())
}

fn is_secret_key(key: &str) -> bool {
    let start = after_last(key, |c| {
        !(c.is_ascii_alphanumeric() || c == '_' || c == '-')
    });
    let key = key[start..].to_ascii_lowercase();
    [
        "token",
        "password",
        "passwd",
        "pwd",
        "secret",
        "apikey",
        "api_key",
        "api-key",
        "access_key",
        "authorization",
        "credential",
        "credentials",
    ]
    .iter()
    .any(|name| key.ends_with(name))
}

/// A whole word that names a secret (`token`, `api_key`), not a word that only ends
/// like one (`me@host.pwd`). A key name that holds an AWS access key id (`AKIA...PWD`)
/// is still a key name, so its value is redacted, and is written with the id redacted.
fn is_key_name(word: &str) -> bool {
    word.len() >= 3
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && is_secret_key(word)
}

fn is_auth_scheme(word: &str) -> bool {
    word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic")
}

/// Splits `input` into words and the delimiters between them, redacting words by the
/// rules above, and keeps every delimiter as it was.
fn words(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    // The next word is a secret value (after `Bearer`, `token:`, or `password =`).
    let mut redact_next = false;
    // The last word was a secret key name; a following `:` or `=` makes the next a value.
    let mut key_pending = false;
    let mut start = None;
    let flush = |word: &str, out: &mut String, redact_next: &mut bool, key_pending: &mut bool| {
        if *redact_next {
            if is_auth_scheme(word) {
                out.push_str(word);
                return;
            }
            if word == ":" || word == "=" {
                out.push_str(word);
                return;
            }
            out.push_str(REDACTED);
            *redact_next = false;
            *key_pending = false;
            return;
        }
        if *key_pending && (word == ":" || word == "=") {
            out.push_str(word);
            *redact_next = true;
            *key_pending = false;
            return;
        }
        *key_pending = false;
        if is_auth_scheme(word) {
            out.push_str(word);
            *redact_next = true;
            return;
        }
        if let Some(key) = word.strip_suffix(':').or_else(|| word.strip_suffix('='))
            && is_key_name(key)
        {
            out.push_str(&redact_word(key));
            out.push_str(&word[key.len()..]);
            *redact_next = true;
            return;
        }
        *key_pending = is_key_name(word);
        out.push_str(&redact_word(word));
    };
    for (i, c) in input.char_indices() {
        if is_delimiter(c) {
            if let Some(s) = start.take() {
                flush(&input[s..i], &mut out, &mut redact_next, &mut key_pending);
            }
            out.push(c);
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        flush(&input[s..], &mut out, &mut redact_next, &mut key_pending);
    }
    out
}

/// One word with its secrets replaced: `key=value` pairs, emails, `sk-` keys, JWTs, and
/// AWS access key ids.
fn redact_word(word: &str) -> String {
    let word = key_values(word);
    let word = paths(&word);
    let word = emails(&word);
    let word = sk_keys(&word);
    let word = jwts(&word);
    aws_keys(&word)
}

fn key_values(word: &str) -> String {
    if !word.contains(['=', ':']) {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len());
    let mut i = 0;
    while i < word.len() {
        let rest = &word[i..];
        let Some(rel) = rest.find(['=', ':']) else {
            out.push_str(rest);
            break;
        };
        let key = &rest[..rel];
        // A key that is itself an AWS access key id is still redacted.
        out.push_str(&aws_keys(key));
        out.push_str(&rest[rel..rel + 1]);
        i += rel + 1;
        // `scheme://` is not a key.
        if word[i..].starts_with("//") {
            continue;
        }
        if is_secret_key(key) {
            let value = &word[i..];
            let end = value.find('&').unwrap_or(value.len());
            if end > 0 {
                out.push_str(REDACTED);
            }
            i += end;
        }
    }
    out
}

/// Each absolute or `~` path that starts the word, or follows `=` or `:`, becomes
/// `[path]`, up to the next `:` (so `file.rs:12` keeps its line).
fn paths(word: &str) -> String {
    if !word.contains(['/', '~']) {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len());
    let mut i = 0;
    while i < word.len() {
        let rest = &word[i..];
        let starts = word[..i]
            .chars()
            .next_back()
            .is_none_or(|c| c == '=' || c == ':');
        let path =
            (rest.starts_with('/') && rest.len() > 1) || rest.starts_with("~/") || rest == "~";
        if starts && path {
            out.push_str("[path]");
            i += rest.find(':').unwrap_or(rest.len());
            if i < word.len() {
                out.push(':');
                i += 1;
            }
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn is_email_local(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}

fn is_email_domain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-')
}

fn emails(word: &str) -> String {
    if !word.contains('@') {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len());
    let mut copied = 0;
    let bytes = word.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'@' {
            i += 1;
            continue;
        }
        let local_start = after_last(&word[..i], |c| !is_email_local(c)).max(copied);
        let domain_end = word[i + 1..]
            .find(|c| !is_email_domain(c))
            .map_or(word.len(), |p| i + 1 + p);
        let domain = word[i + 1..domain_end].trim_end_matches('.');
        if local_start < i
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.starts_with('-')
        {
            out.push_str(&word[copied..local_start]);
            out.push_str("<email>");
            copied = i + 1 + domain.len();
            i = copied;
        } else {
            i += 1;
        }
    }
    out.push_str(&word[copied..]);
    out
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Replaces each run that starts at a word boundary with `prefix` and continues with at
/// least `min_tail` characters accepted by `tail`.
fn replace_runs(
    word: &str,
    prefix: &str,
    min_tail: usize,
    max_tail: Option<usize>,
    tail: fn(char) -> bool,
    with: &str,
) -> String {
    if !word.contains(prefix) {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len());
    let mut i = 0;
    while i < word.len() {
        let rest = &word[i..];
        let boundary = word[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if boundary && rest.starts_with(prefix) {
            let after = &rest[prefix.len()..];
            let len = after.find(|c| !tail(c)).unwrap_or(after.len());
            let ok = len >= min_tail && max_tail.is_none_or(|max| len == max);
            if ok {
                out.push_str(with);
                i += prefix.len() + len;
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn sk_keys(word: &str) -> String {
    replace_runs(word, "sk-", 8, None, is_key_char, REDACTED)
}

fn is_aws_char(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

fn aws_keys(word: &str) -> String {
    let mut out = word.to_owned();
    for prefix in ["AKIA", "ASIA", "AGPA", "AIDA", "AROA", "ANPA", "ANVA"] {
        out = replace_runs(&out, prefix, 16, Some(16), is_aws_char, "<aws-key>");
    }
    out
}

fn is_jwt_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '=')
}

fn jwts(word: &str) -> String {
    if !word.contains("eyJ") {
        return word.to_owned();
    }
    let mut out = String::with_capacity(word.len());
    let mut i = 0;
    while i < word.len() {
        let rest = &word[i..];
        if rest.starts_with("eyJ") {
            let len = rest.find(|c| !is_jwt_char(c)).unwrap_or(rest.len());
            let run = &rest[..len];
            if run.split('.').filter(|part| !part.is_empty()).count() >= 2
                && run.matches('.').count() >= 2
            {
                out.push_str("<jwt>");
                i += len;
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn known_messages() {
        let cases = [
            (
                "could not open /Users/alice/src/app/x.rs: denied",
                "could not open [path]: denied",
            ),
            ("in /home/bob", "in [path]"),
            ("at /etc/vapor/x.toml:3", "at [path]:3"),
            ("see https://vapor.town/x?a=b now", "see [url] now"),
            ("q?token=abc123&page=2", "q?token=<redacted>&page=2"),
            ("mail bob.smith+x@example.co.uk now", "mail <email> now"),
            (
                "Authorization: Bearer abc.def",
                "Authorization: Bearer <redacted>",
            ),
            ("key sk-ant-api03-abcdefgh used", "key <redacted> used"),
            ("sk-aA00aAAaAPwD", "<redacted>"),
            ("sk-aA00aAAaAPwD: example", "<redacted>: <redacted>"),
            ("sk-aA00aAAaAPwD = example", "<redacted> = <redacted>"),
            ("sk-aA00aAAaAPwD=example", "<redacted>=<redacted>"),
            ("GET /x?token=abc123&page=2", "GET [path]"),
            ("password=hunter2", "password=<redacted>"),
            (
                "CloudConfig { token: \"abc\" }",
                "CloudConfig { token: \"<redacted>\" }",
            ),
            ("{\"token\":\"abc\"}", "{\"token\":\"<redacted>\"}"),
            ("id AKIAIOSFODNN7EXAMPLE x", "id <aws-key> x"),
            ("id AKIA000AA0A00AAA0PWD x", "id <aws-key> x"),
            ("ASIA000AA0A00AAA0PWD: x", "<aws-key>: <redacted>"),
            ("AKIA000AA0A00AAA0PWD = hunter2", "<aws-key> = <redacted>"),
            (
                "x AKIAIOSFODNN7EXAMPLE_TOKEN: hunter2",
                "x <aws-key>_TOKEN: <redacted>",
            ),
            ("AKIA000AA0A00AAA0PWD=v", "<aws-key>=<redacted>"),
            ("https://user:pw@example.com/path", "[url]"),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl end",
                "jwt <jwt> end",
            ),
            (
                "no secrets: index out of bounds",
                "no secrets: index out of bounds",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(scrub(input), want, "{input}");
        }
    }

    #[test]
    fn messages_are_capped_on_a_character_boundary() {
        let long = "é".repeat(2000);
        let out = scrub(&long);
        assert!(out.len() <= MAX_MESSAGE_BYTES);
        assert!(out.chars().all(|c| c == 'é'));
    }

    #[test]
    fn source_paths_lose_their_absolute_prefix() {
        assert_eq!(
            relative_path("/Users/alice/src/vapor/crates/vapor/src/swap.rs"),
            "crates/vapor/src/swap.rs"
        );
        assert_eq!(
            relative_path("/home/bob/.cargo/registry/src/index/tokio-1.0/src/lib.rs"),
            "lib.rs"
        );
        assert_eq!(
            scrub(&"a".repeat(MAX_INPUT_BYTES * 2)).len(),
            MAX_MESSAGE_BYTES
        );
        assert_eq!(
            relative_path("crates/vapord/src/http.rs"),
            "crates/vapord/src/http.rs"
        );
    }

    fn filler() -> impl Strategy<Value = String> {
        "[ -~]{0,40}"
    }

    fn secret() -> impl Strategy<Value = String> {
        "[A-Za-z0-9]{12,24}"
    }

    proptest! {
        #[test]
        fn never_panics_and_respects_the_cap(input in any::<String>()) {
            let out = scrub(&input);
            prop_assert!(out.len() <= MAX_MESSAGE_BYTES);
        }

        #[test]
        fn removes_home_folders(before in filler(), after in filler(),
                                user in "[A-Za-z0-9._-]{3,16}",
                                home in prop::sample::select(vec!["/Users/", "/home/"]),
                                rest in "(/[a-z0-9_.]{1,10}){0,4}") {
            let path = format!("{home}{user}{rest}");
            let out = scrub(&format!("{before} {path} {after}"));
            let leaked = format!("{home}{user}");
            prop_assert!(!out.contains(&leaked), "{out}");
        }

        #[test]
        fn removes_absolute_paths_and_urls(before in filler(), after in filler(),
                                           name in "[a-z0-9_.-]{6,16}",
                                           form in 0usize..4) {
            let embedded = match form {
                0 => format!("/var/{name}/x"),
                1 => format!("~/{name}"),
                2 => format!("file=/opt/{name}"),
                _ => format!("https://host.example/{name}?q=1"),
            };
            let out = scrub(&format!("{before} {embedded} {after}"));
            prop_assert!(!out.contains(&name), "{embedded} -> {out}");
        }

        #[test]
        fn removes_emails(before in filler(), after in filler(),
                          local in "[a-z0-9][a-z0-9._+-]{2,12}",
                          domain in "[a-z0-9]{3,10}\\.[a-z]{2,4}") {
            let email = format!("{local}@{domain}");
            let out = scrub(&format!("{before} <{email}> {after}"));
            prop_assert!(!out.contains(&email), "{out}");
        }

        #[test]
        fn removes_tokens(before in filler(), after in filler(), value in secret(),
                          form in 0usize..9) {
            let embedded = match form {
                0 => format!("Bearer {value}"),
                1 => format!("sk-{value}"),
                2 => format!("eyJ{value}.eyJ{value}.{value}"),
                3 => format!("token={value}"),
                4 => format!("password={value}"),
                5 => format!("https://me:{value}@host.example/x"),
                6 => format!("api_key: \"{value}\""),
                7 => format!("https://host.example/cb?code=1&token={value}&x=y"),
                _ => format!("{{\"secret\":\"{value}\"}}"),
            };
            let out = scrub(&format!("{before} {embedded} {after}"));
            prop_assert!(!out.contains(&value), "{embedded} -> {out}");
        }

        #[test]
        fn removes_aws_access_key_ids(before in filler(), after in filler(),
                                      id in "[A-Z0-9]{16}") {
            let key = format!("AKIA{id}");
            let out = scrub(&format!("{before} {key} {after}"));
            prop_assert!(!out.contains(&key), "{out}");
        }
    }
}

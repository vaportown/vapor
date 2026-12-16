// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Link selection after the host has established the writer and submission.
//! These keys are for storage and never authorize a network request.
use crate::SavedAddress;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    SentByPerson,
    NoteByPerson,
    Draft,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Ignore,
    Save,
    Choose,
}

#[derive(Clone)]
pub struct Selection {
    pub decision: Decision,
    pub items: Vec<SavedAddress>,
}

// spec[impl library.capture.not-private] spec[impl library.capture.no-side-effects]
// Check the submitted spelling before removing tracking fields or credentials.
// This is a conservative storage filter. A future fetch still needs its own
// destination and redirect checks, including the resolved network address.
pub fn eligible(text: &str) -> Option<SavedAddress> {
    use url::Url;
    if text.len() > 2048 || text.contains('\\') || text.chars().any(char::is_control) {
        return None;
    }
    let parsed = Url::parse(text).ok()?;
    let host = parsed.domain()?.trim_end_matches('.');
    if !host.contains('.')
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || host.split('.').any(|s| s.is_empty())
        // Mail stays in the inbox, including shared mailbox hosts and
        // custom domains running webmail. Never create a saved reading.
        || ["protonmail.com", "mail.proton.me", "gmail.com", "mail.google.com",
            "outlook.office.com", "outlook.office365.com", "outlook.live.com",
            "fastmail.com", "mail.yahoo.com", "mail.aol.com", "mailbox.org",
            "tuta.com", "tutanota.com", "hey.com", "mail.zoho.com"]
        .iter().any(|domain| host == *domain || host.strip_suffix(domain).is_some_and(|prefix| prefix.ends_with('.')))
        || [
            "localhost",
            "local",
            "internal",
            "test",
            "invalid",
            "intranet",
            "lan",
            "home",
            "onion",
            "arpa",
        ]
        .iter()
        .any(|s| host.ends_with(&format!(".{s}")))
        || [
            "localhost.",
            "auth.",
            "login.",
            "signin.",
            "accounts.",
            "sso.",
        ]
        .iter()
        .any(|prefix| host.starts_with(prefix))
    {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(text)
        .decode_utf8()
        .ok()?
        .to_ascii_lowercase();
    if decoded.contains('%')
        || decoded.contains('@')
        || decoded.chars().any(char::is_control)
        || decoded.match_indices("://").count() != 1
    {
        return None;
    }
    let sensitive = [
        "access",
        "accesskey",
        "account",
        "accounts",
        "activate",
        "admin",
        "api_key",
        "apikey",
        "auth",
        "authorize",
        "callback",
        "code",
        "confirm",
        "confirmation",
        "credential",
        "delete",
        "edit",
        "grant",
        "mail",
        "webmail",
        "mailbox",
        "inbox",
        "owa",
        "roundcube",
        "squirrelmail",
        "zimbra",
        "invite",
        "invitation",
        "join",
        "key",
        "login",
        "logout",
        "manage",
        "oauth",
        "oauth2",
        "optout",
        "pass",
        "password",
        "pay",
        "private",
        "recover",
        "register",
        "reset",
        "secret",
        "session",
        "sharekey",
        "sig",
        "signature",
        "signin",
        "signout",
        "sso",
        "subscribe",
        "ticket",
        "token",
        "unsubscribe",
        "verify",
    ];
    let rest = decoded.split_once("://")?.1;
    for word in rest.split(|c: char| !c.is_ascii_alphanumeric()) {
        if sensitive.contains(&word)
            || word.ends_with("token")
            || word.ends_with("signature")
            || (word.len() >= 24 && (word.bytes().any(|c| c.is_ascii_digit()) || word.len() >= 32))
        {
            return None;
        }
    }
    if rest.contains("sign-in") || rest.contains("log-in") || rest.contains("opt-out") {
        return None;
    }
    // spec[impl library.capture.not-forge-objects]
    if parsed.path().split('/').any(|part| {
        matches!(
            part.to_ascii_lowercase().as_str(),
            "pull"
                | "pulls"
                | "issues"
                | "commit"
                | "commits"
                | "compare"
                | "merge_requests"
                | "actions"
                | "pipelines"
                | "blame"
        )
    }) {
        return None;
    }
    SavedAddress::from_url(parsed)
}

fn looks_like_log(line: &str) -> bool {
    let prefix = line.split_whitespace().next().unwrap_or_default();
    let token = prefix.trim_matches(|c| matches!(c, '[' | ']' | ':'));
    matches!(
        token.to_ascii_uppercase().as_str(),
        "DEBUG"
            | "TRACE"
            | "INFO"
            | "WARN"
            | "WARNING"
            | "ERROR"
            | "FATAL"
            | "GET"
            | "POST"
            | "PUT"
            | "HEAD"
            | "DELETE"
            | "PATCH"
            | "CURL"
            | "WGET"
            | "$"
            | ">"
    ) || (token.starts_with(|c: char| c.is_ascii_digit())
        && (token.contains(':') || token.contains('-')))
}

// spec[impl library.capture.persons-writing-only] spec[impl library.capture.prompt-links+2]
// spec[impl library.capture.not-code-or-logs] spec[impl library.capture.per-writing-limit]
pub fn select(text: &str, source: Source, enabled: bool) -> Selection {
    use std::collections::HashSet;
    let mut result = Selection {
        decision: Decision::Ignore,
        items: Vec::new(),
    };
    if !enabled
        || !matches!(source, Source::SentByPerson | Source::NoteByPerson)
        || text.len() > 256 * 1024
    {
        return result;
    }
    let mut fence = None;
    let mut ticks = 0;
    let mut seen = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some((c, n)) = fence {
            if trimmed.starts_with(c)
                && trimmed.trim_end().len() >= n
                && trimmed.trim_end().chars().all(|v| v == c)
            {
                fence = None;
            }
            continue;
        }
        if let Some(c @ ('`' | '~')) = trimmed.chars().next() {
            let n = trimmed.chars().take_while(|v| *v == c).count();
            if n >= 3 {
                fence = Some((c, n));
                ticks = 0;
                continue;
            }
        }
        if line.starts_with("    ") || line.starts_with('\t') || looks_like_log(trimmed) {
            continue;
        }
        let mut tail = trimmed;
        while !tail.is_empty() {
            if tail.starts_with('`') {
                let n = tail.bytes().take_while(|b| *b == b'`').count();
                if ticks == 0 {
                    ticks = n
                } else if ticks == n {
                    ticks = 0
                }
                tail = &tail[n..];
                continue;
            }
            let end = tail
                .find(|c: char| c.is_whitespace() || c == '`')
                .unwrap_or(tail.len());
            let token = &tail[..end];
            tail = tail[end..].trim_start();
            if ticks > 0 {
                continue;
            }
            let address = token
                .split_once("](")
                .map_or(token, |(_, url)| url)
                .trim_start_matches(['<', '(', '"', '\''])
                .trim_end_matches(['>', ')', '"', '\'', ',', ';', '.', '!', '?']);
            if !address.starts_with("http://") && !address.starts_with("https://") {
                continue;
            }
            if let Some(item) = eligible(address)
                && seen.insert(item.key().to_string())
            {
                result.items.push(item)
            }
        }
    }
    result.decision = match result.items.len() {
        0 => Decision::Ignore,
        1..=5 => Decision::Save,
        _ => Decision::Choose,
    };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    // spec[verify library.capture.persons-writing-only] spec[verify library.capture.prompt-links+2]
    #[test]
    fn only_committed_writing_can_contribute() {
        let text = "Read <https://www.example.com/start?utm_source=app> and [the same](https://example.com/start#section).";
        for source in [Source::Draft, Source::Other] {
            assert!(select(text, source, true).items.is_empty());
        }
        for source in [Source::NoteByPerson, Source::SentByPerson] {
            assert!(select(text, source, false).items.is_empty());
            let found = select(text, source, true);
            assert_eq!(found.decision, Decision::Save);
            assert_eq!(found.items.len(), 1);
            assert_eq!(found.items[0].key(), "https://example.com/start");
        }
    }
    #[test]
    // spec[verify library.capture.not-code-or-logs]
    fn code_and_logs_stay_out() {
        let text = "Read https://example.net/intro.\n`https://example.net/code`\n~~~sh\nhttps://example.net/code\n~~~\n    https://example.net/block\n[ERROR] https://example.net/log\n2026-12-16T01:01:10Z GET https://example.net/data\nsee https://example.net/final.pdf";
        let s = select(text, Source::SentByPerson, true);
        assert_eq!(
            s.items.iter().map(|i| i.key()).collect::<Vec<_>>(),
            ["https://example.net/intro", "https://example.net/final.pdf"]
        );
    }
    #[test]
    // spec[verify library.capture.not-private] spec[verify library.capture.no-side-effects]
    fn check_input_before_normalization() {
        for address in [
            "http://127.1/x",
            "http://169.254.169.254/test",
            "http://[::1]/test",
            "http://intranet/",
            "https://cluster.local/",
            "https://user:pass@example.com/doc",
            "https://example.com/access?token=test",
            "https://mail.proton.me/u/0/letters",
            "https://calendar.fastmail.com/u/2",
            "https://outlook.live.com/0",
            "https://example.com/%69nbox/3",
            "https://example.net/roundcube/",
            "https://example.com/#token=test",
            "https://example.com/%6cogin",
            "https://example.com/invite/join",
            "https://example.com/join?utm_campaign=ABC1234ABC1234ABC1234ABC1234ABC1234",
            "https://example.com/profile/unsubscribe",
            "https://github.com/example/app/pull/1",
            "https://example.org/path?next=https://example.net/doc",
        ] {
            assert!(
                select(address, Source::SentByPerson, true).items.is_empty(),
                "{address}"
            );
        }
    }
    #[test]
    // spec[verify library.capture.per-writing-limit]
    fn review_the_entire_batch_above_five() {
        let mut writing = (0..5)
            .map(|i| format!("https://example.org/{i} "))
            .collect::<String>();
        writing.push_str("https://example.org/1#fragment");
        assert_eq!(
            select(&writing, Source::NoteByPerson, true).decision,
            Decision::Save
        );
        writing.push_str(" https://example.org/6");
        let s = select(&writing, Source::NoteByPerson, true);
        assert_eq!((s.decision, s.items.len()), (Decision::Choose, 6));
    }
}

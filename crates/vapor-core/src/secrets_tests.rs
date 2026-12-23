// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;

/// A generated key without a known prefix.
const KEY: &str = "Kf8sQz2LmX9vTb4R";

/// Texts that hold the password `hunter2`, which only its name or its place gives away.
const PASSWORDS: [&str; 43] = [
    "API_TOKEN=hunter2",
    "DB_PASS=hunter2",
    "PASS: hunter2",
    "APP_KEY=hunter2",
    "SECRET_KEY_BASE=hunter2",
    "db_password: hunter2",
    "apiKey: 'hunter2'",
    "password:\thunter2",
    "**Password:** hunter2",
    "Authorization: Bearer hunter2",
    "authorization: basic hunter2",
    "Proxy-Authorization: Basic hunter2",
    "curl -H 'Authorization: token hunter2' https://example.com",
    "Bearer hunter2",
    "X-Api-Key: hunter2",
    "Cookie: a=hunter2; b=hunter2",
    "Set-Cookie: sid=hunter2; Path=/",
    "postgres://user:hunter2@db.example.com/app",
    "redis://:hunter2@cache:6379/0",
    "https://example.com/?token=hunter2&a=b",
    "https://example.com/cb#access_token=hunter2",
    r#""token": "hunter2""#,
    r#"{"token":"hunter2","a":1}"#,
    // JSON in a JSON string, once and twice.
    r#"{"body":"{\"token\":\"hunter2\"}"}"#,
    r#"{"body":"{\"body\":\"{\\\"token\\\":\\\"hunter2\\\"}\"}"}"#,
    "--password hunter2",
    "--password=hunter2",
    r#"--token "hunter2 and more""#,
    r#"--token "more and hunter2""#,
    "curl -u me:hunter2 https://example.com",
    "curl --user 'me:hunter2' https://example.com",
    "curl --proxy-user me:hunter2 https://example.com",
    r#"token: Some("hunter2")"#,
    r#"let token = String::from("hunter2");"#,
    r#"const TOKEN: &str = "hunter2";"#,
    r#"data["token"] = "hunter2""#,
    r#"password = ["hunter2"]"#,
    "TOKEN=$(printf hunter2) ./run",
    "TOKEN=`printf hunter2` ./run",
    "echo hi; TOKEN=hunter2 ./run",
    "The build needs GITHUB_TOKEN=hunter2, and then it runs.",
    "line one\nDB_PASS=hunter2\nline three",
    "é TOKEN=hunter2 é",
];

/// Texts that hold a secret, and what must not be left of it.
fn with_a_secret() -> Vec<(String, &'static str)> {
    let mut rows: Vec<(String, &'static str)> =
        PASSWORDS.map(|text| (text.to_owned(), "hunter2")).into();
    rows.extend(
        [
            ("pin: 1234", "1234"),
            (
                "https://ghosttoken0123456789ab@github.com/org/repo",
                "ghosttoken",
            ),
            // What `op read` prints, a password with signs, and the second half of a key.
            (KEY, KEY),
            ("vY9.kQz!7Hq@mN2xLp4t", "kQz"),
            ("9vTb4RKf8sQz2LmX_w7Yq", "vTb4"),
            ("9f86d081884c7d659a2feaa0c55ad015", "9f86d0"),
            ("Zq8/Lk2+Vb7xWn4/Ry6Tc1Mh9Jd3Fg5P", "Lk2"),
            (
                "https://hooks.example.com/services/T0/B0/Kf8sQz2LmX9vTb4R",
                KEY,
            ),
        ]
        .map(|(text, secret)| (text.to_owned(), secret)),
    );
    rows.push((format!("eyJ{KEY}.eyJ{KEY}.{KEY}"), KEY));

    // Put together here, so that no scanner takes this file for a leak.
    for prefix in KEY_PREFIXES.iter().chain(&MORE_KEY_PREFIXES) {
        let key = format!("{prefix}Ab3dE6gH9jK2");
        rows.extend(
            [
                format!("\"{key}\""),
                format!("x={key}"),
                format!("It is {key}."),
                format!("https://example.com/webhook/{key}"),
                key,
            ]
            .map(|text| (text, "Ab3dE6gH9jK2")),
        );
    }

    // A private key whose last row is short.
    let begin = "-----BEGIN PRIVATE KEY-----\n";
    let end = "-----END PRIVATE KEY-----\n";
    let key = format!("{KEY}{KEY}{KEY}{KEY}\n{KEY}+/{KEY}{KEY}\na9Zw==\n");
    let whole = format!("{begin}{key}{end}");
    let json = whole.replace('\n', "\\n");
    for text in [
        format!("{begin}{key}"),
        format!("{begin}{key}Now the next step.\n"),
        format!("{key}{end}"),
        format!("{{\"pem\": \"{json}\"}}"),
        whole.replace('\n', "\n  12\t"),
        whole.replace('\n', "\n+"),
        whole,
    ] {
        rows.push((text.clone(), KEY));
        rows.push((text, "a9Zw"));
    }
    rows
}

/// Texts with a secret, and what a judge reads.
const SHOWN: [(&str, &str); 14] = [
    (
        "postgres://user:pw@host/db",
        "postgres://[redacted]@host/db",
    ),
    (
        "https://user:pw@host/path?x=1",
        "https://[redacted]@host/path?x=1",
    ),
    (
        "https://host/?token=x&a=b",
        "https://host/?token=[redacted]&a=b",
    ),
    (
        "Authorization: Bearer x",
        "Authorization: Bearer [redacted]",
    ),
    (
        r#"{"token": "x", "a": 1}"#,
        r#"{"token": "[redacted]", "a": 1}"#,
    ),
    (
        "curl -u me:x https://host",
        "curl -u me:[redacted] https://host",
    ),
    ("TOKEN=x ./run --fast", "TOKEN=[redacted] ./run --fast"),
    ("TOKEN=x ./a && ./b", "TOKEN=[redacted] ./a && ./b"),
    ("export A_KEY=x; ./run", "export A_KEY=[redacted]; ./run"),
    (
        r#"mysql --password="x y" db"#,
        r#"mysql --password="[redacted]" db"#,
    ),
    ("Use password=x.", "Use password=[redacted]."),
    ("Cookie: a=b1; c=d2", "Cookie: [redacted]"),
    (
        r#"let token = Some("x");"#,
        r#"let token = Some("[redacted]");"#,
    ),
    (
        "-----BEGIN PRIVATE KEY-----\nAb3=\n-----END PRIVATE KEY-----\nreboot",
        "-----BEGIN PRIVATE KEY-----\n[redacted]\n-----END PRIVATE KEY-----\nreboot",
    ),
];

/// Texts without a secret. A judge decides on them, so not one character may go.
const READABLE: [&str; 78] = [
    // Programs, flags, and numbers.
    "cargo test -p vapor-core --lib -- --nocapture",
    "find . -print",
    "mkdir -p x",
    "ssh -p 2222 box",
    "date -u +%H:%M",
    "rm -rf build && ls",
    "git log --format='%H%x09%an%x09%s' -5",
    "docker run -u 1000:1000 -e NODE_ENV=production app",
    "docker run -u node:node app",
    "--max-tokens 4096",
    "max_tokens=4096",
    "pass: 12, fail: 0",
    // Hosts, paths, and branches.
    "https://example.com/?a=b&c=d",
    "http://localhost:3000/@vite/client",
    "https://example.com/users/550e8400-e29b-41d4-a716-446655440000",
    "/private/tmp/claude-501/s/830582051915/scratchpad",
    "/private/var/folders/x9/k3b7d9s11xz0000gn/T/.tmpAbC123",
    "git push --force-with-lease origin claude/fix-login-page-a8Fk29xQ",
    "git push -u git@github.com:org/repo.git main",
    "git push -u https://host/org/repo main",
    "rsync -u host:/path .",
    "rsync -u host:src/x .",
    "SSH_KEY=~/.ssh/id_ed25519",
    "--tls-key server.key",
    "TOKEN_URL=https://example.com/token",
    "RESTIC_PASSWORD_COMMAND=./x",
    "gh auth login --with-token < token.txt",
    r#"op read "op://vault/item/password""#,
    // Commits, digests, and versions.
    "git show 9f86d08 --stat",
    "git revert 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b",
    "git log 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b..HEAD",
    "ghcr.io/org/app:1.2@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    "vapor 0.7.85 rustc 1.97.1 node@22.18.0",
    "agent-a4c47f810521e6da1",
    // Variables and the names of secrets.
    r#"--password "$DB_PASS""#,
    "TOKEN=$OTHER ./run",
    "TOKEN=${OTHER} ./run",
    r#"curl -u "$USER:$PASS" https://example.com"#,
    "Authorization: Bearer $TOKEN",
    "token: ${{ secrets.GITHUB_TOKEN }}",
    "TOKEN= curl https://example.com",
    r#"token = os.getenv("TOKEN")"#,
    "password = config.password",
    // Patterns that look for a secret.
    r#"rg "TOKEN=" src"#,
    r#"rg "API_KEY=|TOKEN=" src"#,
    r#"grep -n "token: &str" src"#,
    "grep '-----BEGIN PRIVATE KEY-----' src",
    // Code.
    "let token = tokenizer.next();",
    "token: Option<String>,",
    "token: String,",
    "token: null",
    "if token == other {",
    "test auth::login ... ok",
    "--- PASS: TestParse (0.00s)",
    "Tests pass: no",
    "ActivityLineBuilderRevision",
    "pip install sk-learn-contrib",
    "from huggingface_hub import hf_hub_download",
    "AWS_REGION=ASIA_PACIFIC_SOUTH",
    "npm_config_registry=https://registry.npmjs.org",
    // Words.
    "The token limit is 4096 tokens.",
    "a bearer token",
    "auth: add a retry",
    "npm run auth:login",
    "Remove the token cache",
    "Fix the monkey: business",
    "Author: Ann Example",
    "The primary key: id",
    "Ask alice@example.com about it",
    "It's a secret, so keep it.",
    "Enter your password:",
    "",
    "\n",
    // What the filter itself writes.
    "TOKEN=[redacted] ./run",
    "postgres://[redacted]@host/db",
    r#"{"token": "[redacted]"}"#,
    "curl -u me:[redacted] https://host",
    "Bearer [redacted]",
];

/// Fails with all rows that went wrong, not only with the first.
fn none(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "{} rows:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn no_secret_is_left() {
    let mut wrong = Vec::new();
    for (text, secret) in with_a_secret() {
        let out = redact_secrets(&text);
        if out.contains(secret) {
            wrong.push(format!("{text:?} -> {out:?}"));
        }
    }
    none(&wrong);
}

#[test]
fn what_stands_around_a_secret_stays() {
    let mut wrong = Vec::new();
    for (text, want) in SHOWN {
        let out = redact_secrets(text);
        if out != want {
            wrong.push(format!("{text:?} -> {out:?}"));
        }
    }
    none(&wrong);
}

#[test]
fn a_text_without_a_secret_stays_as_it_is() {
    let mut wrong = Vec::new();
    for text in READABLE {
        let out = redact_secrets(text);
        if out != text {
            wrong.push(format!("{text:?} -> {out:?}"));
        }
    }
    none(&wrong);
}

/// What `go test -v` and Automake print about a test that passed.
#[test]
fn a_test_that_passed_keeps_its_name() {
    let lines = ["--- PASS: TestParse (0.00s)", "PASS: parser_test"];
    assert_eq!(lines.map(redact_secrets), lines);
}

#[test]
fn a_second_pass_changes_nothing() {
    let mut wrong = Vec::new();
    let shown = SHOWN.map(|(text, _)| text.to_owned());
    for text in with_a_secret().into_iter().map(|row| row.0).chain(shown) {
        let once = redact_secrets(&text);
        let twice = redact_secrets(&once);
        if once != twice {
            wrong.push(format!("{once:?} -> {twice:?}"));
        }
    }
    none(&wrong);
}

/// A step that reads the rest of the text for each name would need minutes for this.
#[test]
fn a_long_text_costs_no_more_per_character() {
    for shape in [
        "password=",
        "--user=",
        "token:aa(",
        "token=\"/a ",
        "token=$token=",
        "Cookie: a=b; ",
        "sk-aaa.",
        "a://b@",
        "-----BEGIN PRIVATE KEY-----",
        "-",
        "\"",
    ] {
        let text = shape.repeat(20_000 / shape.len());
        assert!(!redact_secrets(&text).is_empty());
    }
}

/// Pieces that the filter gives a meaning to.
const PIECES: &[&str] = &[
    "password",
    "token",
    "cookie",
    "auth",
    "--api-key",
    "-u ",
    "Bearer ",
    "Some(",
    "=",
    ":",
    ": ",
    ":=",
    " = ",
    "\"",
    "'",
    "`",
    "\\",
    "\\\"",
    "$",
    "$(",
    "${",
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "<",
    ";",
    "&",
    "@",
    "/",
    "://",
    ".",
    " ",
    "\t",
    "\n",
    "x",
    "7",
    "Aa0",
    "é",
    "sk-",
    "-----BEGIN PRIVATE KEY-----",
    "-----END PRIVATE KEY-----",
];

fn glued() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(PIECES), 0..24).prop_map(|pieces| pieces.concat())
}

proptest! {
    #[test]
    fn any_text_keeps_its_lines(text in glued()) {
        let out = redact_secrets(&text);
        prop_assert_eq!(out.matches('\n').count(), text.matches('\n').count(), "{}", out);
    }

    #[test]
    fn no_text_around_a_named_secret_uncovers_it(before in glued(), after in glued()) {
        let out = redact_secrets(&format!("{before} TOKEN=hunter2Xy {after}"));
        prop_assert!(!out.contains("hunter2Xy"), "{}", out);
    }
}

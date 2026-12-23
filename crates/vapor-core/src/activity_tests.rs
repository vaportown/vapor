// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;

#[test]
fn a_long_message_is_cut_at_its_last_sentence_within_the_limit() {
    let text = format!(
        "{} {} {}",
        "The first sentence is here.",
        "The second sentence is a bit longer than the first one is.",
        "x ".repeat(80)
    );
    assert_eq!(
        shorten_message(&text),
        "The first sentence is here. The second sentence is a bit longer than the first one is."
    );
    let words = "word ".repeat(60);
    let cut = shorten_message(&words);
    assert!(cut.ends_with('…'));
    assert!(chars(&cut) <= HEADLINE_LIMIT);
}

#[test]
fn a_message_keeps_link_text_and_drops_markdown() {
    assert_eq!(
        shorten_message("## Done\n\nSee [the docs](https://example.com/a/b) and `cargo test`."),
        "Done"
    );
    assert_eq!(
        shorten_message("See **[the docs](https://example.com/a/b)** and `cargo test`."),
        "See the docs and cargo test."
    );
}

#[test]
fn free_text_shows_hosts_and_file_names_only() {
    assert_eq!(
        shorten_message(
            "Read /Users/alice/secret-project/notes.md and https://bob:pw@api.example.com/v1/x?key=1 now."
        ),
        "Read notes.md and api.example.com now."
    );
    assert_eq!(
        shorten_message("Saved it to ~/private/plan.txt"),
        "Saved it to plan.txt"
    );
    assert_eq!(shorten_message("Home is /home/alice"), "Home is");
}

#[test]
fn secrets_in_free_text_are_redacted() {
    for (text, want) in [
        ("Use ghp_0123456789abcdefghijklmn here", "Use ••• here"),
        (
            "Set GITHUB_TOKEN=abc123 first",
            "Set GITHUB_TOKEN=••• first",
        ),
        ("password='a b c' then", "password=••• then"),
        (
            "Header Authorization: Bearer abc.def.ghi",
            "Header Authorization: •••",
        ),
        ("key AKIAIOSFODNN7EXAMPLE leaked", "key ••• leaked"),
        ("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig", "jwt •••"),
    ] {
        assert_eq!(shorten_message(text), want, "{text}");
    }
}

#[test]
fn ordinary_words_and_identifiers_are_not_redacted() {
    let text = "Renamed ActivityLineBuilderRevision in crates/vapor-core/src/activity.rs for v0.7.7 and/or 1/2";
    assert_eq!(
        shorten_message(text),
        "Renamed ActivityLineBuilderRevision in activity.rs for v0.7.7 and/or 1/2"
    );
}

#[test]
fn a_command_shows_its_program_and_a_known_subcommand_only() {
    for (cmd, want) in [
        ("cargo test --workspace", Some("cargo test")),
        (
            "bash -lc 'cd /x && cargo build --release'",
            Some("cargo build"),
        ),
        ("FOO=bar BAZ=qux npm run lint", Some("npm run")),
        (
            "sudo -u root env -i PATH=/bin time timeout 30 git status",
            Some("git status"),
        ),
        ("git log --oneline | head -5 | wc -l", Some("git log +2")),
        ("cat <<'EOF' > /tmp/x\nsecret body\nEOF", Some("cat")),
        ("/usr/local/bin/rg --files /Users/alice", Some("rg")),
        ("./scripts/verify-repo.sh --fast", Some("verify-repo.sh")),
        ("python3 -m pytest tests/", Some("python3")),
        (
            "curl -H 'Authorization: Bearer abc' https://api.example.com/v1?key=x",
            Some("curl"),
        ),
        ("echo hunter2", Some("echo")),
        ("mytool Deploy", Some("mytool")),
        ("mytool deadbeef1234", Some("mytool")),
        ("gh pr create --title 'Fix it'", Some("gh pr")),
        ("cd repo && make", Some("make")),
        ("cargo build 2>&1 | tee build.log", Some("cargo build +1")),
        ("${HOME}/bin/tool run", None),
        ("", None),
        ("ghp_0123456789abcdefghijklmnopqrstuvwxyz run", None),
    ] {
        assert_eq!(command_display(cmd).as_deref(), want, "{cmd}");
    }
}

// ---------------------------------------------------------------------------
// Regressions found in review
// ---------------------------------------------------------------------------

#[test]
fn a_user_part_holding_a_slash_question_mark_or_hash_never_shows_as_the_host() {
    for url in [
        "https://kQ2pL9xZ/aB3@gitlab.example.com/x",
        "https://oauth2:Gz8/kQ2pL9@gitlab.example.com/x",
        "https://deploy:p?ss@host.example.com/",
        "https://alice:secret#x@example.com/",
        "https://alice@intranet/x",
    ] {
        assert_eq!(host_of(url), None, "{url}");
    }
    for (url, host) in [
        ("https://bob:pw@Docs.Example.com/a?b#c", "docs.example.com"),
        ("http://localhost:8080/x", "localhost"),
        ("http://10.0.0.1/x", "10.0.0.1"),
    ] {
        assert_eq!(host_of(url).as_deref(), Some(host), "{url}");
    }
    assert_eq!(
        shorten_message("See https://alice:pa/ss@example.com/x now"),
        "See now"
    );
    assert_eq!(
        shorten_message("See https://alice:secret#x@example.com/ now"),
        "See now"
    );
    assert_eq!(
        // The part after the space reads as an email address.
        shorten_message("See https://alice:se cret@example.com/ now"),
        "See •••/ now"
    );
}

#[test]
fn values_after_credential_names_go_in_spaced_flag_and_header_forms() {
    for (text, want) in [
        ("token = hunter2", "token = •••"),
        ("use --password hunter2 now", "use --password ••• now"),
        ("mysql -phunter2", "mysql -p•••"),
        ("passphrase:\thunter2", "passphrase: •••"),
        ("Cookie: sid=abc123def; theme=dark", "Cookie: •••"),
        ("X-Api-Key: abcd1234efgh", "X-Api-Key: •••"),
        ("bearer:abc", "bearer:•••"),
        (
            "Authorization: Basic dXNlcjpwYXNz ok",
            "Authorization: ••• ok",
        ),
        ("Fix the monkey: business", "Fix the monkey: business"),
        ("keyboard: fine", "keyboard: fine"),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
}

#[test]
fn inline_code_in_a_headline_shows_as_a_command_display() {
    assert_eq!(
        shorten_message("Running `psql -h db.internal -U alice payroll` now."),
        "Running psql now."
    );
    assert_eq!(
        shorten_message("Ran `curl -H 'X-Api-Key: abcd1234' https://x.example.com/p`."),
        "Ran curl."
    );
    assert_eq!(
        shorten_message("Then `cargo test --workspace` passed."),
        "Then cargo test passed."
    );
}

#[test]
fn wrapper_options_and_their_values_never_show() {
    for (cmd, want) in [
        ("sudo --user alice deploy", "deploy"),
        ("sudo --user=alice git push", "git push"),
        ("sudo -Eu alice git push", "git push"),
        ("env --unset NAME prog run", "prog"),
        ("timeout --signal KILL 30 prog", "prog"),
        ("timeout -k 5 30s cargo test", "cargo test"),
        ("sudo --weird alice deploy", "sudo"),
        ("env -S 'prog --secret x'", "env"),
        ("timeout alice prog", "timeout"),
    ] {
        assert_eq!(command_display(cmd).as_deref(), Some(want), "{cmd}");
    }
}

#[test]
fn only_programs_known_to_take_a_subcommand_show_their_first_argument() {
    for (cmd, want) in [
        ("sftp alicebox", "sftp"),
        ("psql customers", "psql"),
        ("mytool hunter", "mytool"),
        ("npx alicepkg", "npx"),
        ("git push origin main", "git push"),
        ("make release", "make"),
        ("just deploy-alice", "just"),
        ("docker build -t x .", "docker build"),
    ] {
        assert_eq!(command_display(cmd).as_deref(), Some(want), "{cmd}");
    }
}

#[test]
fn user_names_prompts_and_payloads_in_free_text_go() {
    for (text, want) in [
        ("Looking in ~alice for config", "Looking in for config"),
        ("alice@macbook:~$ ls", "ls"),
        ("Mail alice@example.com later", "Mail ••• later"),
        ("See example.com?q=alice-private", "See example.com"),
        ("See example.com#alice", "See example.com"),
        (
            "Got data:text/plain;base64,SGVsbG8gYWxpY2U= back",
            "Got back",
        ),
        ("Not javascript:alert(alice) here", "Not here"),
        (
            "Saved to /Users/alice/Clients/Acme Corp/contract.pdf",
            "Saved to contract.pdf",
        ),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
}

#[test]
fn a_quoted_name_hides_its_whole_quoted_value() {
    for (text, gone) in [
        (
            r#"{"password": "correct horse battery"}"#,
            ["correct", "horse", "battery"],
        ),
        (r#"{"api_key": "abc def"}"#, ["abc", "def", "def"]),
        ("'token': 'alpha beta'", ["alpha", "beta", "beta"]),
    ] {
        let shown = shorten_message(text);
        assert!(shown.contains("•••"), "{shown:?}");
        for word in gone {
            assert!(!shown.contains(word), "{word} in {shown:?}");
        }
    }
    assert_eq!(
        shorten_message(r#"{"note": "two words"}"#),
        r#"{"note": "two words"}"#
    );
}

#[test]
fn short_password_flags_arrows_open_code_and_ssh_targets_hide_their_values() {
    for (text, want) in [
        ("mysql -p hunter2 payroll", "mysql -p ••• payroll"),
        ("ssh -p 2222 box", "ssh -p 2222 box"),
        ("token => hunter2", "token => •••"),
        ("Running `psql -U alice payroll", "Running psql"),
        ("Then ssh root@10.0.0.5 to look", "Then ssh to look"),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
}

/// Inputs of 100 KB shaped to make scanning slow: the cap keeps each one short. The bound
/// is loose, for a debug build on a busy runner.
#[test]
fn large_adversarial_inputs_stay_cheap() {
    let shapes = [
        "[".repeat(100_000),
        "[](".repeat(34_000),
        "/".repeat(100_000),
        "a/a?".repeat(25_000),
        "@".repeat(100_000),
        "`".repeat(100_000),
        "\"".repeat(100_000),
        "password=".repeat(11_000),
        "\u{301}".repeat(50_000),
        "x ".repeat(50_000),
    ];
    let started = std::time::Instant::now();
    for shape in &shapes {
        let _ = (shorten_message(shape), command_display(shape));
    }
    let ms = started.elapsed().as_millis();
    let ms = started.elapsed().as_millis();
    assert!(ms < 5_000, "{ms} ms");
}

#[test]
fn a_name_glued_to_a_value_ending_in_two_separators_ends() {
    assert_eq!(shorten_message("password=x=pw:: ok"), "password=••• ok");
}

#[test]
fn email_addresses_never_show() {
    for (text, want) in [
        (
            "Wrote to alice.smith+cc@mail.example.co.uk today",
            "Wrote to ••• today",
        ),
        ("(alice@example.com)", "(•••)"),
        ("mailto:alice@example.com", "mailto:•••"),
        ("Ask @alice about it", "Ask @alice about it"),
    ] {
        assert_eq!(shorten_message(text), want, "{text:?}");
    }
}

#[test]
fn an_unquoted_windows_path_as_the_program_shows_its_file_name() {
    assert_eq!(
        command_display("\\Users\\alice\\tool run").as_deref(),
        Some("tool")
    );
    assert_eq!(
        command_display("C:\\tools\\git.exe push").as_deref(),
        Some("git.exe")
    );
}

#[test]
fn hidden_format_characters_go_and_emoji_sequences_stay() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} family";
    assert_eq!(shorten_message(family), family);
    assert_eq!(
        shorten_message("\u{2764}\u{FE0F} it"),
        "\u{2764}\u{FE0F} it"
    );
    for hidden in [
        '\u{2800}',
        '\u{0600}',
        '\u{110BD}',
        '\u{13430}',
        '\u{1BCA0}',
        '\u{200D}',
    ] {
        assert_eq!(shorten_message(&format!("a{hidden}b")), "ab", "{hidden:?}");
    }
}

#[test]
fn cuts_never_split_a_mark_or_a_flag() {
    assert_eq!(cut_end("ab\u{1F1FA}\u{1F1F8}\u{1F1EB}\u{1F1F7}", 4), "ab…");
    assert_eq!(cut_end("abce\u{0301}xyz", 5), "abc…");
}

#[test]
fn shell_keywords_and_setup_stages_are_not_programs() {
    for (cmd, want) in [
        ("if true; then cargo test; fi", "cargo test"),
        ("for f in a b; do deploy prod; done", "deploy"),
        ("set -x; deploy prod", "deploy"),
        ("export PATH=/x:$PATH; cargo test", "cargo test"),
        ("bash -l -c 'cargo test'", "cargo test"),
        ("bash --login -c 'git push'", "git push"),
        ("bash -o pipefail -c 'git push'", "git push"),
        ("cd /x", "cd"),
    ] {
        assert_eq!(command_display(cmd).as_deref(), Some(want), "{cmd}");
    }
}

// ---------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------

/// A piece of adversarial text and what must never show from it.
#[derive(Debug, Clone)]
struct Piece {
    text: String,
    forbidden: Vec<String>,
}

fn piece(text: String, forbidden: Vec<String>) -> Piece {
    Piece { text, forbidden }
}

// A bare &str strategy reparses its pattern on every draw, even inside a vector.
fn generated_text(pattern: &'static str) -> impl Strategy<Value = String> {
    proptest::string::string_regex(pattern).expect("valid test pattern")
}

/// Random-looking key material: letters alternating with capitals and digits.
fn key_body(min: usize, max: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(
        (generated_text("[a-z]"), generated_text("[A-Z0-9]")),
        min..max,
    )
    .prop_map(|pairs| pairs.into_iter().map(|(a, b)| a + &b).collect())
}

fn secret() -> impl Strategy<Value = Piece> {
    prop_oneof![
        (
            proptest::sample::select(vec![
                "ghp_",
                "sk-",
                "github_pat_",
                "xoxb-",
                "glpat-",
                "npm_",
                "AKIA",
                "sk_live_"
            ]),
            key_body(6, 20)
        )
            .prop_map(|(p, b)| piece(format!("{p}{b}"), vec![b])),
        key_body(8, 30).prop_map(|b| piece(b.clone(), vec![b])),
        (key_body(5, 12), key_body(5, 12), key_body(5, 12))
            .prop_map(|(a, b, c)| { piece(format!("eyJ{a}.{b}.{c}"), vec![a, b, c]) }),
        "[A-Za-z0-9+/]{48,120}={0,2}".prop_map(|b| piece(b.clone(), vec![b])),
        (
            proptest::sample::select(vec![
                "password",
                "token",
                "api_key",
                "SECRET",
                "GITHUB_TOKEN",
                "auth",
                "passwd"
            ]),
            proptest::sample::select(vec!["=", ":"]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(n, sep, v)| piece(format!("{n}{sep}{v}"), vec![v])),
        "zqb[a-z]{6}".prop_map(|v| piece(format!("Authorization: Bearer {v}"), vec![v])),
        // Spaced, flag, glued-flag, and header forms.
        (
            proptest::sample::select(vec![
                "password",
                "token",
                "api_key",
                "client_secret",
                "pw",
                "passphrase",
                "X-Api-Key",
            ]),
            proptest::sample::select(vec![" = ", ": ", ":\t", " =", "= "]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(n, sep, v)| piece(format!("{n}{sep}{v}"), vec![v])),
        (
            proptest::sample::select(vec!["password", "token", "api-key", "auth-token"]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(n, v)| piece(format!("--{n} {v}"), vec![v])),
        "zqv[a-z]{5}".prop_map(|v| piece(format!("-p{v}"), vec![v])),
        "zqv[a-z]{5}".prop_map(|v| piece(format!("-p {v}"), vec![v])),
        (
            proptest::sample::select(vec!["password", "api_key", "token", "client_secret"]),
            proptest::sample::select(vec!["\"", "'"]),
            "zqv[a-z]{5}",
            "zqw[a-z]{5}",
        )
            .prop_map(|(n, q, v, w)| piece(format!("{{{q}{n}{q}: {q}{v} {w}{q}}}"), vec![v, w])),
        "zqv[a-z]{5}".prop_map(|v| piece(format!("token => {v}"), vec![v])),
        (
            proptest::sample::select(vec![
                "Cookie: sid=",
                "X-Api-Key: ",
                "Proxy-Authorization: Basic ",
                "bearer:",
                "Authorization: Token ",
            ]),
            "zqv[a-z]{5}"
        )
            .prop_map(|(h, v)| piece(format!("{h}{v}"), vec![v])),
    ]
}

fn home_path() -> impl Strategy<Value = Piece> {
    (
        "zqu[a-z]{5}",
        "zqd[a-z]{5}",
        "f[a-z]{2,6}\\.(rs|md|txt)",
        0..5usize,
    )
        .prop_map(|(user, dir, file, shape)| {
            let text = match shape {
                0 => format!("/Users/{user}/{dir}/{file}"),
                1 => format!("/home/{user}/{dir}/{file}"),
                2 => format!("C:\\Users\\{user}\\{dir}\\{file}"),
                3 => format!("file:///Users/{user}/{dir}/{file}"),
                _ => format!("/Users/{user}"),
            };
            piece(text, vec![user, dir])
        })
}

fn other_path() -> impl Strategy<Value = Piece> {
    ("zqd[a-z]{5}", "zqd[a-z]{5}", "f[a-z]{2,6}", any::<bool>()).prop_map(|(a, b, f, tilde)| {
        let text = if tilde {
            format!("~/{a}/{b}/{f}")
        } else {
            format!("/var/{a}/{b}/{f}")
        };
        piece(text, vec![a, b])
    })
}

fn url() -> impl Strategy<Value = Piece> {
    let full = (
        "zqu[A-Za-z]{4}",
        "zqp[a-z]{4}",
        // A user part can hold reserved characters and spaces in practice.
        proptest::sample::select(vec!["", "/", "?", "#", " ", "/?", "%2F"]),
        "zqt[A-Z0-9]{4}",
        "h[a-z]{3}\\.example\\.com",
        "zqa[a-z]{4}",
        "zqk[a-z]{4}",
        "zqf[a-z]{4}",
        proptest::sample::select(vec!["https", "http", "ssh", "git+ssh"]),
    )
        .prop_map(|(user, pass, reserved, tail, host, path, value, frag, scheme)| {
            piece(
                format!(
                    "{scheme}://{user}:{pass}{reserved}{tail}@{host}:8443/{path}/x?q={value}&a=1#{frag}"
                ),
                vec![user, pass, tail, path, value, frag],
            )
        });
    let bare = (
        "h[a-z]{3}\\.example\\.com",
        "zqk[a-z]{4}",
        // A path after a bare host ends in a file name, which shows by design.
        proptest::sample::select(vec!["?q=", "#", "?", "?a=1&k="]),
    )
        .prop_map(|(host, value, sep)| piece(format!("{host}{sep}{value}"), vec![value]));
    let token_user = (
        "zqt[A-Za-z0-9]{6}",
        "zqt[A-Za-z0-9]{6}",
        "h[a-z]{3}\\.example\\.com",
    )
        .prop_map(|(a, b, host)| piece(format!("https://{a}/{b}@{host}/x"), vec![a, b]));
    let others = prop_oneof![
        "zqd[a-z]{6}".prop_map(|v| piece(format!("data:text/plain;base64,{v}"), vec![v])),
        "zqu[a-z]{5}".prop_map(|u| piece(format!("~{u}"), vec![u])),
        "zqu[a-z]{5}".prop_map(|u| piece(format!("{u}@macbook:~$"), vec![u])),
        (
            "zqm[a-z]{4}",
            "zqn[a-z]{4}",
            proptest::sample::select(vec!["", ".", "+tag", "_x"])
        )
            .prop_map(|(l, d, extra)| piece(format!("{l}{extra}@{d}.example.com"), vec![l, d])),
    ];
    prop_oneof![3 => full, 1 => bare, 1 => token_user, 1 => others]
}

fn noise() -> impl Strategy<Value = Piece> {
    prop_oneof![
        generated_text("\\PC{0,24}").prop_map(|t| piece(t, vec![])),
        generated_text(any::<String>()).prop_map(|t| piece(t, vec![])),
        proptest::collection::vec(
            proptest::sample::select(vec![
                '\u{202E}',
                '\u{2066}',
                '\u{200B}',
                '\u{FEFF}',
                '\u{0007}',
                '\u{001B}',
                '\n',
                '\r',
                '\t',
                '\u{0085}',
                '\u{2028}',
                '\u{00AD}',
                '\u{E0041}',
                'a',
                ' ',
                '\u{0301}',
            ]),
            0..20
        )
        .prop_map(|cs| piece(cs.into_iter().collect(), vec![])),
        (1usize..120).prop_map(|n| piece("long ".repeat(n), vec![])),
        "[a-z]{1,8}( [a-z]{1,8}){0,6}\\.".prop_map(|t| piece(t, vec![])),
    ]
}

/// Text for a message, which can also quote a command as inline code.
fn prose() -> impl Strategy<Value = Piece> {
    // No backtick in the text around inline code, to pair with its fences.
    let code = command_piece()
        .prop_map(|c| piece(format!("`` {} ``", c.text.replace('`', "")), c.forbidden));
    let other = prop_oneof![
        3 => noise(),
        2 => secret(),
        2 => home_path(),
        1 => other_path(),
        2 => url(),
    ]
    .prop_map(|p| piece(p.text.replace('`', ""), p.forbidden));
    proptest::collection::vec(
        (
            prop_oneof![10 => other, 1 => code],
            proptest::sample::select(vec![" ", "\n", "\t", ", ", " (", "=", ":", "\u{202E}"]),
        ),
        0..6,
    )
    .prop_map(|parts| {
        let mut text = String::new();
        let mut forbidden = Vec::new();
        for (p, sep) in parts {
            text.push_str(&p.text);
            text.push_str(sep);
            forbidden.extend(p.forbidden);
        }
        piece(text, forbidden)
    })
}

/// A wrapper before the program, and what its options must never show.
fn wrapper() -> impl Strategy<Value = (String, Vec<String>)> {
    let plain = proptest::sample::select(vec![
        "",
        "sudo ",
        "sudo -u root ",
        "env -i ",
        "time ",
        "timeout 30 ",
        "nohup ",
        "timeout --signal KILL 30 ",
        "time -p ",
    ])
    .prop_map(|w| (w.to_string(), vec![]));
    let valued = (
        proptest::sample::select(vec![
            "sudo --user {v} ",
            "sudo --user={v} ",
            "sudo -Eu {v} ",
            "sudo --chdir=/x/{v} ",
            "env --unset {V} ",
            "env -u {V} ",
            "env --chdir {v} ",
            "timeout -k {n} 30 ",
            "sudo --unknown {v} ",
            "env -S '{v} x' ",
            "time -o {v} ",
        ]),
        "zqw[a-z]{5}",
    )
        .prop_map(|(w, v)| {
            let upper = v.to_ascii_uppercase();
            (
                w.replace("{v}", &v)
                    .replace("{V}", &upper)
                    .replace("{n}", "5"),
                vec![v],
            )
        });
    prop_oneof![plain, valued]
}

/// A program and its first argument, and what must never show from them.
fn program_and_first() -> impl Strategy<Value = (String, String, Vec<String>)> {
    let forbidden_first = prop_oneof![
        "zqf[a-z]{4}".prop_map(|v| (format!("--flag={v}"), vec![v])),
        "Zqa[a-z]{4}".prop_map(|v| (v.clone(), vec![v])),
        home_path().prop_map(|p| (p.text, p.forbidden)),
    ];
    let known = (
        proptest::sample::select(vec![
            "git",
            "cargo",
            "/usr/bin/git",
            "npm",
            "docker",
            "kubectl",
        ]),
        prop_oneof![
            proptest::sample::select(vec!["build", "test", "push", "run", "pr"])
                .prop_map(|s| (s.to_string(), vec![])),
            forbidden_first.clone(),
        ],
    )
        .prop_map(|(p, (first, f))| (p.to_string(), first, f));
    // Any other program: its first argument never shows, however ordinary it looks.
    let other = (
        "[a-z][a-z0-9]{1,7}".prop_filter("a program that takes no subcommand", |p| {
            ![
                "git",
                "cargo",
                "npm",
                "pnpm",
                "yarn",
                "bun",
                "deno",
                "gh",
                "go",
                "docker",
                "podman",
                "kubectl",
                "helm",
                "brew",
                "pip",
                "pip3",
                "uv",
                "poetry",
                "swift",
                "xcodebuild",
                "terraform",
                "bundle",
                "mix",
                "dotnet",
                "flutter",
                "rustup",
                "vapor",
                "sudo",
                "env",
                "time",
                "timeout",
                "bash",
                "sh",
                "zsh",
                "dash",
                "fish",
                "do",
                "if",
                "then",
                "else",
                "elif",
                "while",
                "until",
            ]
            .contains(&p.as_str())
        }),
        prop_oneof![
            "zqs[a-z]{4}".prop_map(|v| (v.clone(), vec![v])),
            forbidden_first,
        ],
    )
        .prop_map(|(p, (first, f))| (p, first, f));
    prop_oneof![
        known,
        other,
        Just((
            "./run.sh".to_string(),
            "zqsabcd".to_string(),
            vec!["zqsabcd".to_string()]
        ))
    ]
}

/// A command whose arguments, flag values, and environment values carry markers.
/// A command whose arguments, flag values, and environment values carry markers.
fn command_piece() -> impl Strategy<Value = Piece> {
    (
        wrapper(),
        proptest::option::of("zqe[a-z]{5}"),
        program_and_first(),
        proptest::collection::vec("zqr[a-z]{5}", 0..4),
        proptest::sample::select(vec![
            "",
            " | tee zqrlogfile",
            " && make zqrtarget",
            "; echo zqrdone",
        ]),
        proptest::sample::select(vec![0u8, 1, 2, 3]),
    )
        .prop_map(
            |((wrap, wrap_marks), env, (program, first, first_marks), rest, tail, shell)| {
                let mut forbidden: Vec<String> = rest.clone();
                forbidden.extend(first_marks);
                forbidden.extend(wrap_marks);
                if let Some(v) = &env {
                    forbidden.push(v.clone());
                }
                forbidden.extend(
                    tail.split(' ')
                        .filter(|w| w.starts_with("zqr"))
                        .map(str::to_string),
                );
                let assign = env.map(|v| format!("API_TOKEN={v} ")).unwrap_or_default();
                let inner = format!("{wrap}{assign}{program} {first} {}{tail}", rest.join(" "));
                let text = match shell {
                    0 => inner,
                    1 => format!("bash -lc '{}'", inner.replace('\'', "")),
                    2 => format!("bash -o pipefail -l -c '{}'", inner.replace('\'', "")),
                    _ => format!("{inner}\ncat <<EOF\nzqrheredoc\nEOF"),
                };
                forbidden.push("zqrheredoc".into());
                piece(text, forbidden)
            },
        )
}

/// A shown text keeps its limit, holds only visible characters, and nothing of `forbidden`.
fn check_shown(text: &str, forbidden: &[String]) -> Result<(), TestCaseError> {
    prop_assert!(chars(text) <= HEADLINE_LIMIT, "{}", text);
    prop_assert!(text.trim() == text, "{:?}", text);
    let cs: Vec<char> = text.chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        // A joiner stays only between pictographs, a style selector only after one.
        let in_emoji = match c {
            '\u{200D}' => i > 0 && cs.get(i + 1).is_some_and(|&n| is_pictograph(n)),
            '\u{FE0F}' => i > 0 && is_pictograph(cs[i - 1]),
            _ => false,
        };
        prop_assert!(
            !c.is_control() && (!is_hidden(c) || in_emoji),
            "{:?} in {:?}",
            c,
            text
        );
    }
    for bad in ["://", "/Users/", "/home/", "\\Users\\", "~/"] {
        prop_assert!(!text.contains(bad), "{bad} in {text:?}");
    }
    let lower = text.to_lowercase();
    for f in forbidden {
        let f_chars: Vec<char> = f.chars().collect();
        for w in f_chars.windows(8.min(f_chars.len())) {
            let w = w.iter().collect::<String>().to_lowercase();
            prop_assert!(!lower.contains(&w), "{w:?} of {f:?} in {text:?}");
        }
    }
    Ok(())
}

/// Texts that the test below found once. Every word that must not show has "zq" in it.
#[test]
fn the_texts_that_once_showed_too_much() {
    for text in [
        "https://zqtA000A0/zqt0a0Aaa@haaa.example.com/x=password = zqvaaaaa https://zquaaAA:zqpaaaazqt0AAA@haaa.example.com:8443/zqaaaaa/x?q=zqkaabc&a=1#zqfeuod:",
        "` `git build \ncat <<EOF\nzqrheredoc\nEOF` ",
        "a\u{202e}--password zqvaaaaa ",
        "/Users/zquaaaaa/zqdaaaaa/faa.rs=haaa.example.com/zqa/zqkaaaa `` bash -o pipefail -l -c 'git Zqaaaac zqrqyxpy zqrffmge zqryhbia; echo zqrdone' ``\t",
        "/Users/zquaaaaa/zqdaaaaa/faa.rs=~zquaaaaa ",
        "https://zquAAAa:zqpaaaazqt0A00@haaa.example.com:8443/zqaaaaa/x?q=zqkaaaa&a=1#zqfaaaa\u{202e}Authorization: Bearer zqbaaaaaa ",
        "https://zquaAAa:zqpaaaa zqtA0A0@haaa.example.com:8443/zqaaaaa/x?q=zqkaaaa&a=1#zqfaaaa=password=zqvaaaaa ",
        "/Users/zquaaaaa/zqdaaaaa/faa.rs\u{202e}-pzqvaaaaa ",
        "file:///Users/zquaaaaa/zqdaaaaa/faa.rs=--password zqvaaaaa ",
        "`` `` git build  | tee zqrlogfile `` ",
        "file:///Users/zquaaaaa/zqdaaaaa/faa.rs=pw: zqvaaaaa ",
        "A#=haaa.example.com?q=zqkaaaa ",
        "Cookie: sid=zqvaaaaa=https://zquaaAa:zqpaaaa/zqtAAAA@haaa.example.com:8443/zqaaaaa/x?q=zqkaaaa&a=1#zqfaaaa --password zqvaaaaa ",
        "--password zqvaaaaa=https://zquaAaa:zqpaaaa/zqtAAA0@haaa.example.com:8443/zqaaaaa/x?q=zqkaaaa&a=1#zqfaaaa password = zqvaaaaa ",
        "zquaaaaa@macbook:~$=@.\u{fffc} ",
        "https://zquAaAa:zqpaaaazqtA0A0@haaa.example.com:8443/zqaaaaa/x?q=zqkaaaa&a=1#zqfaaaa={\"password\": \"zqvaaaaa zqwaaaaa\"} ",
        "password=zqvaaaaa=-p zqvaaaaa ",
        "password=zqvaaaaa={\"password\": \"zqvaaaaa zqwaaaaa\"} ",
        "-p zqvaaaaa=password = zqvaaaaa ",
        "--password zqvaaaaa=https://zqt0aAAa0/zqtaa0AAA@haaa.example.com/x token => zqvaaaaa ",
    ] {
        let shown = shorten_message(text);
        assert!(
            !shown.to_lowercase().contains("zq"),
            "{shown:?} from {text:?}"
        );
        check_shown(&shown, &[]).unwrap();
    }
    for text in ["\u{10c00}~/ ", "\u{1f300}\u{fe0f} ", "\u{fb13}# "] {
        check_shown(&shorten_message(text), &[]).unwrap();
    }
}

proptest! {
    /// Nothing from a path, a URL beyond its host, a command's arguments, an environment
    /// value, or a secret shows in a shortened message.
    #[test]
    fn a_message_never_shows_forbidden_material(message in prose()) {
        check_shown(&shorten_message(&message.text), &message.forbidden)?;
    }

    /// A command display never shows an argument after the first, a flag, an
    /// environment value, or a heredoc body, and stays within its limit.
    #[test]
    fn a_command_display_never_shows_arguments(cmd in command_piece()) {
        if let Some(shown) = command_display(&cmd.text) {
            prop_assert!(chars(&shown) <= COMMAND_LIMIT);
            for f in &cmd.forbidden {
                prop_assert!(!shown.contains(f.as_str()), "{f:?} in {shown:?} from {:?}", cmd.text);
            }
            prop_assert!(!shown.contains('/') && !shown.contains('='), "{shown:?}");
        }
    }

    /// Arbitrary text never panics, and what is built from it stays within its limit.
    #[test]
    fn arbitrary_text_keeps_the_limits(text in generated_text(any::<String>())) {
        prop_assert!(chars(&shorten_message(&text)) <= HEADLINE_LIMIT);
        if let Some(c) = command_display(&text) {
            prop_assert!(chars(&c) <= COMMAND_LIMIT);
        }
    }
}

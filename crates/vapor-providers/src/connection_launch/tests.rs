// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use std::ffi::OsStr;
use tempfile::tempdir;
use vapor_test_support::write_executable;

const SPACE: &str = "88888888-8888-4888-8888-888888888888";
const SECOND: &str = "77777777-8888-4888-8888-888888888888";
const KEY: &str = "synthetic-value";
const BASE: &str = "https://gateway.example/team/api";

fn connection(source: Source) -> Connection {
    use Source::*;
    Connection {
        id: "team".into(),
        source,
        model: "chosen-model".into(),
        payer: "Example".into(),
        profile: Some("west".into()),
        endpoint: matches!(source, CodexProvider | ClaudeGateway).then(|| BASE.into()),
        credential_env: (source != Bedrock).then(|| "TEAM_KEY".into()),
        project: matches!(source, Vertex | AgyAdc | Foundry).then(|| "demo-work".into()),
        location: match source {
            Vertex | AgyAdc => Some("eu".into()),
            Bedrock => Some("us-west-2".into()),
            _ => None,
        },
        provider: (source == CodexProvider).then(|| "team-proxy".into()),
        cloud_profile: (source == Bedrock).then(|| "team-role".into()),
    }
}

fn launch(home: &Path, c: &Connection, resume: Option<&str>) -> Result<Command, String> {
    build(home, home, c, SPACE, None, resume, |name| match name {
        "TEAM_KEY" if matches!(c.source, Source::Vertex | Source::AgyAdc) => {
            Some(home.join("adc").into())
        }
        "TEAM_KEY" => Some(KEY.into()),
        "PATH" => Some("/usr/bin:/bin".into()),
        _ => None,
    })
}

fn env<'a>(cmd: &'a Command, key: &str) -> Option<&'a OsStr> {
    cmd.get_envs().find(|(k, _)| *k == key)?.1
}

fn args(cmd: &Command) -> Vec<&str> {
    cmd.get_args().map(|s| s.to_str().unwrap()).collect()
}

// [sessions.by-hand]
#[test]
fn codex_uses_the_selected_responses_endpoint_on_start_and_resume() {
    for (source, endpoint, name) in [
        (Source::CodexApi, "https://api.openai.com/v1", "vapor-api"),
        (Source::CodexProvider, BASE, "team-proxy"),
    ] {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        let c = connection(source);
        let start = launch(home, &c, None).unwrap();
        let resume = launch(home, &c, Some(SECOND)).unwrap();
        for cmd in [&start, &resume] {
            let folder = client_home(home, &c, SPACE);
            assert_eq!(env(cmd, "CODEX_HOME"), Some(folder.as_os_str()));
            assert_eq!(env(cmd, CODEX_KEY), Some(OsStr::new(KEY)));
            let args = args(cmd);
            assert!(args.contains(&"--no-daemon") && args.contains(&"--strict-config"));
            assert!(args.windows(2).any(|a| a == ["--model", "chosen-model"]));
            let settings = args
                .windows(2)
                .filter(|w| w[0] == "-c")
                .map(|w| w[1])
                .collect::<Vec<_>>()
                .join("\n");
            let config = toml_edit::Document::parse(&settings).unwrap();
            assert_eq!(config["approvals_reviewer"].as_str(), Some("user"));
            assert_eq!(config["model_provider"].as_str(), Some(name));
            let provider = &config["model_providers"][name];
            assert_eq!(provider["base_url"].as_str(), Some(endpoint));
            assert_eq!(provider["env_key"].as_str(), Some(CODEX_KEY));
            assert_eq!(provider["wire_api"].as_str(), Some("responses"));
            assert_eq!(provider["requires_openai_auth"].as_bool(), Some(false));
            assert!(
                args.iter()
                    .all(|s| !s.contains(KEY) && !s.contains("TEAM_KEY"))
            );
        }
        assert!(!args(&start).contains(&"resume"));
        assert!(args(&resume).windows(2).any(|w| w == ["resume", SECOND]));
    }
}

// [sessions.by-hand]
#[test]
fn a_codex_override_cannot_merge_with_other_credentials_or_project_headers() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let c = connection(Source::CodexProvider);
    launch(home, &c, None).unwrap();
    let config = client_home(home, &c, SPACE).join("config.toml");
    std::fs::write(&config, "[projects.example]\ntrust_level='trusted'").unwrap();
    launch(home, &c, Some(SECOND)).unwrap();
    let project = home.join(".codex");
    std::fs::create_dir(&project).unwrap();
    for (path, text) in [
        (
            project.join("config.toml"),
            "[model_providers.team-proxy.http_headers]\nx = 'other'",
        ),
        (
            config.clone(),
            "[model_providers.team-proxy.auth]\ncommand='unknown'",
        ),
        (config, "model_provider='broken"),
    ] {
        std::fs::write(&path, text).unwrap();
        assert!(launch(home, &c, Some(SECOND)).is_err());
        std::fs::write(path, "").unwrap();
    }
    for file in ["auth.json", ".env"] {
        let path = client_home(home, &c, SPACE).join(file);
        std::fs::write(&path, "synthetic").unwrap();
        assert!(launch(home, &c, Some(SECOND)).is_err());
        std::fs::remove_file(&path).unwrap();
    }
}

// [sessions.by-hand]
#[test]
fn an_explicit_adc_file_cannot_fall_back_to_a_different_account() {
    for source in [Source::Vertex, Source::AgyAdc] {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        let mut c = connection(source);
        let file = home.join(".config/gcloud/application_default_credentials.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"").unwrap();
        assert!(launch(home, &c, None).is_err());
        c.credential_env = None;
        let start = launch(home, &c, None).unwrap();
        assert_eq!(
            env(&start, "GOOGLE_APPLICATION_CREDENTIALS"),
            Some(file.as_os_str())
        );
        std::fs::remove_file(file).unwrap();
        assert!(launch(home, &c, Some(SPACE)).is_err());
    }
}

// [sessions.by-hand]
#[test]
fn missing_key_bad_resume_or_redirected_home_stops_before_launch() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let c = connection(Source::ClaudeApi);
    for value in [None, Some(""), Some(" "), Some("made-up\nsecond")] {
        let r = build(home, home, &c, SPACE, None, None, |name| {
            (name == "TEAM_KEY")
                .then_some(value)
                .flatten()
                .map(Into::into)
        });
        assert!(r.err().is_some_and(|e| !e.contains("made-up")));
    }
    for (space, prompt, resume) in [
        ("../", None, None),
        (SPACE, None, Some("--continue")),
        (SPACE, Some("repeat"), Some(SPACE)),
    ] {
        assert!(build(home, home, &c, space, prompt, resume, |_| Some(KEY.into())).is_err());
    }
    assert!(!home.join(".config").exists());
    let target = home.join("personal");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir_all(home.join(".config/vapor")).unwrap();
    vapor_os::private_file::link(&target, &home.join(".config/vapor/connections")).unwrap();
    assert!(launch(home, &c, None).is_err());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

// [sessions.by-hand]
#[test]
fn claude_uses_the_selected_key_or_cloud_account_and_keeps_its_session_id() {
    use Source::*;
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let adc = home.join("adc");
    std::fs::write(&adc, b"").unwrap();
    for (source, vars) in [
        (ClaudeApi, vec![("ANTHROPIC_API_KEY", KEY)]),
        (
            ClaudeGateway,
            vec![("ANTHROPIC_API_KEY", KEY), ("ANTHROPIC_BASE_URL", BASE)],
        ),
        (
            Foundry,
            vec![
                ("CLAUDE_CODE_USE_FOUNDRY", "1"),
                ("ANTHROPIC_FOUNDRY_RESOURCE", "demo-work"),
                ("ANTHROPIC_FOUNDRY_API_KEY", KEY),
            ],
        ),
        (
            Bedrock,
            vec![
                ("CLAUDE_CODE_USE_BEDROCK", "1"),
                ("AWS_PROFILE", "team-role"),
                ("AWS_REGION", "us-west-2"),
            ],
        ),
        (
            Vertex,
            vec![
                ("CLAUDE_CODE_USE_VERTEX", "1"),
                ("ANTHROPIC_VERTEX_PROJECT_ID", "demo-work"),
                ("CLOUD_ML_REGION", "eu"),
                ("GOOGLE_APPLICATION_CREDENTIALS", adc.to_str().unwrap()),
            ],
        ),
    ] {
        let c = connection(source);
        let start = launch(home, &c, None).unwrap();
        let resume = launch(home, &c, Some(SPACE)).unwrap();
        for cmd in [&start, &resume] {
            let argv = args(cmd);
            assert!(argv.contains(&"--bare"));
            assert!(argv.windows(2).any(|a| a == ["--setting-sources", ""]));
            assert!(
                argv.windows(2)
                    .any(|a| a == ["--permission-mode", "manual"])
            );
            assert_eq!(
                env(cmd, "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"),
                Some(OsStr::new("1"))
            );
            assert!(argv.windows(2).any(|a| a == ["--model", "chosen-model"]));
            assert!(argv.iter().all(|s| !s.contains(KEY)));
            let folder = client_home(home, &c, SPACE);
            assert_eq!(env(cmd, "CLAUDE_CONFIG_DIR"), Some(folder.as_os_str()));
            for (name, value) in &vars {
                assert_eq!(env(cmd, name), Some(OsStr::new(value)), "{source:?} {name}");
            }
            if !matches!(source, ClaudeApi | ClaudeGateway) {
                assert_eq!(env(cmd, "ANTHROPIC_API_KEY"), None);
            }
        }
        assert!(
            args(&start)
                .windows(2)
                .any(|w| w == ["--session-id", SPACE])
        );
        assert!(args(&resume).windows(2).any(|w| w == ["--resume", SPACE]));
        assert!(!args(&resume).contains(&"--session-id"));
    }
}

// [sessions.by-hand]
#[test]
fn agy_chooses_a_private_server_and_distinguishes_gemini_from_adc() {
    for source in [Source::AgyGemini, Source::AgyAdc] {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        let adc = home.join("adc");
        std::fs::write(&adc, b"").unwrap();
        let c = connection(source);
        let cmd = build(
            home,
            home,
            &c,
            SPACE,
            Some("--server"),
            None,
            |name| match name {
                "TEAM_KEY" if source == Source::AgyAdc => Some(adc.clone().into()),
                "TEAM_KEY" => Some(KEY.into()),
                _ => None,
            },
        )
        .unwrap();
        let argv = args(&cmd);
        let root = Path::new(env(&cmd, "HOME").unwrap());
        let folder = client_home(home, &c, SPACE);
        assert_eq!(root.join(".gemini/antigravity-cli"), folder);
        assert!(folder.starts_with(home.join(".config/vapor/connections/team")));
        assert!(argv.contains(&"--no-server"));
        assert!(argv.contains(&"--prompt-interactive=--server"));
        assert!(!argv.contains(&"--server"));
        if source == Source::AgyAdc {
            assert_eq!(env(&cmd, "AGY_ADC_AUTH"), Some(OsStr::new("true")));
            assert_eq!(
                env(&cmd, "GOOGLE_CLOUD_QUOTA_PROJECT"),
                Some(OsStr::new("demo-work"))
            );
            assert_eq!(env(&cmd, "GOOGLE_CLOUD_LOCATION"), Some(OsStr::new("eu")));
            assert_eq!(
                env(&cmd, "GOOGLE_APPLICATION_CREDENTIALS"),
                Some(adc.as_os_str())
            );
            assert_eq!(env(&cmd, "GEMINI_API_KEY"), None);
        } else {
            assert_eq!(env(&cmd, "GEMINI_API_KEY"), Some(OsStr::new(KEY)));
            assert_eq!(env(&cmd, "AGY_ADC_AUTH"), None);
            let settings = std::fs::read_to_string(folder.join("settings.json")).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&settings).unwrap()["modelProvider"],
                "gemini"
            );
        }
        let resumed = launch(home, &c, Some(SECOND)).unwrap();
        assert!(
            args(&resumed)
                .windows(2)
                .any(|w| w == ["--conversation", SECOND])
        );
        assert!(!home.join(".gemini").exists());
        std::fs::write(folder.join("settings.json"), r#"{"customModelsConfig":{}}"#).unwrap();
        assert!(launch(home, &c, Some(SECOND)).is_err());
    }
}

// [sessions.by-hand]
#[test]
fn two_children_get_separate_keys_without_a_shared_profile_or_native_overrides() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let program = home.join("stand-in");
    write_executable(
        &program,
        r#"#!/bin/sh
set -e
test "$PATH" = /usr/bin:/bin
test "$DO_NOT_TRACK" = 1
test "$ANTHROPIC_API_KEY" = selected
test -z "$TEAM_KEY$OTHER_KEY$ANTHROPIC_AUTH_TOKEN$CLAUDE_CODE_OAUTH_TOKEN"
test -z "$AWS_PROFILE$CLAUDE_CODE_USE_BEDROCK$ANTHROPIC_BASE_URL$VAPOR_SOCKET"
test -z "$CLAUDE_ENV_FILE$ANTHROPIC_CUSTOM_HEADERS$OPENAI_API_KEY$GEMINI_API_KEY"
case "$CLAUDE_CONFIG_DIR" in
  "$HOME"/.config/vapor/connections/team/west/*/.claude) ;;
  *) exit 1 ;;
esac
"#,
        0o700,
    );
    let c = connection(Source::ClaudeApi);
    let mut cmd = build(
        home,
        home,
        &c,
        SECOND,
        Some("--resume"),
        None,
        |name| match name {
            "VAPOR_CLAUDE_BIN" => Some(program.clone().into()),
            "TEAM_KEY" => Some("selected".into()),
            "DO_NOT_TRACK" => Some("1".into()),
            "PATH" => Some(".:/usr/bin:bin:/bin:".into()),
            "OTHER_KEY" | "CLAUDE_ENV_FILE" | "ANTHROPIC_BASE_URL" | "AWS_PROFILE" => {
                Some("other".into())
            }
            _ => None,
        },
    )
    .unwrap();
    let other = launch(home, &c, None).unwrap();
    assert_ne!(
        env(&other, "ANTHROPIC_API_KEY"),
        env(&cmd, "ANTHROPIC_API_KEY")
    );
    assert_ne!(
        env(&other, "CLAUDE_CONFIG_DIR"),
        env(&cmd, "CLAUDE_CONFIG_DIR")
    );
    assert!(args(&cmd).ends_with(&["--", "--resume"]));
    assert!(cmd.status().unwrap().success());
    assert!(!home.join(".claude").exists());
}

// [sessions.by-hand]
#[test]
fn incompatible_fields_and_ambiguous_destinations_are_rejected() {
    use Source::*;
    let mut c = connection(ClaudeApi);
    c.endpoint = Some(BASE.into());
    assert!(validate(&c).is_err());
    let mut c = connection(CodexProvider);
    for provider in ["openai", "ollama", "gcp", "a.b", "b\"={"] {
        c.provider = Some(provider.into());
        assert!(validate(&c).is_err());
    }
    let mut c = connection(AgyAdc);
    c.location = Some("asia-northeast1".into());
    assert!(validate(&c).is_err());
    let mut c = connection(Foundry);
    c.project = Some("other.example".into());
    assert!(validate(&c).is_err());
    for url in [
        BASE,
        "https://api.example:8443",
        "http://127.0.0.1:3210/v1",
        "http://[::1]:8080",
    ] {
        assert!(validation::endpoint_allowed(url));
    }
    for url in [
        "",
        "http://api.example",
        "https:///v1",
        "https://name:pw@host.example",
        "https://example/api?token=value",
        "https://example/#token",
        "http://localhost.example:80",
        "https://example/../other",
        "https://example/%2e%2e",
        "https://example//v1",
        "https://example/#",
        "https://example\\@other",
        "https://127.1:44",
        "https://example:99999",
        "https://a..b",
        "https://example/\"",
    ] {
        assert!(!validation::endpoint_allowed(url), "{url}");
    }
}

proptest! {
    // [sessions.by-hand]
    #[test]
    fn an_endpoint_cannot_inject_headers_keys_or_toml(url in ".{0,128}") {
        let value = format!("https://example.org/{url}");
        if validation::endpoint_allowed(&value) {
            prop_assert!(!value.contains(['"', '\'', '\\', '#', '?', '%', '=', '@']));
            prop_assert!(value.bytes().all(|b| b.is_ascii_graphic()));
        }
    }
}

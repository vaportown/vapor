// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Property-based, differential, and crash-consistency tests for `vapor-update`.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use base64::Engine as _;
use proptest::prelude::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::{Digest, Sha256};

use vapor_update::check::{self, CheckResponse, Decision, Latest};
use vapor_update::fetch::Fetch;
use vapor_update::install::{InstallMethod, Receipt};
use vapor_update::layout::Layout;
use vapor_update::manifest::{self, Artifact, Manifest};
use vapor_update::settings::{Channel, Mode, Settings};
use vapor_update::version::Version;
use vapor_update::{Context, UpdateError, Updater, background_check};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vapor-update-formal-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct MemoryFetch {
    bodies: BTreeMap<String, Vec<u8>>,
}

impl Fetch for MemoryFetch {
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
        let body = self
            .bodies
            .get(url)
            .cloned()
            .ok_or_else(|| UpdateError::NotFound(url.to_string()))?;
        if body.len() as u64 > limit {
            return Err(UpdateError::Network("too large".into()));
        }
        Ok(body)
    }

    fn download(&self, url: &str, dest: &Path, limit: u64) -> Result<(), UpdateError> {
        let body = self.get(url, limit)?;
        fs::write(dest, body).map_err(|e| UpdateError::Io(e.to_string()))
    }
}

/// Independent reference implementation of Vapor 0.7.85's line-based `config.toml`
/// `[update].mode` reader used as a differential oracle against `toml_edit`.
fn legacy_mode_0_7_85(text: &str) -> Mode {
    let mut inside = false;
    for line in text.lines() {
        let line = line.split_once('#').map_or(line, |(l, _)| l).trim();
        if line.starts_with('[') {
            inside = line == "[update]";
        } else if inside
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "mode"
        {
            return match value.trim() {
                r#""notify""# | "'notify'" => Mode::Notify,
                r#""off""# | "'off'" => Mode::Off,
                _ => Mode::Auto,
            };
        }
    }
    Mode::Auto
}

fn toml_mode_resolved(text: &str) -> Mode {
    Settings::resolve(|_| None, Some(text), InstallMethod::Script).mode
}

fn make_context(root: &Path, running: &str) -> Context {
    let config_dir = root.join("config");
    let config_text = fs::read_to_string(config_dir.join("config.toml")).ok();
    Context {
        layout: Layout {
            data_dir: root.join("share/vapor"),
            bin_dir: root.join("bin"),
        },
        receipt_dir: config_dir.clone(),
        config_dir,
        state_dir: root.join("state"),
        target: "test".into(),
        running: Version::parse(running).unwrap(),
        method: InstallMethod::Script,
        settings: Settings::resolve(|_| None, config_text.as_deref(), InstallMethod::Script),
        plain: false,
    }
}

fn seed_kept_release(ctx: &Context, folder_name: &str, reported_version: &str) {
    let dir = ctx.layout.versions_dir().join(folder_name);
    fs::create_dir_all(&dir).unwrap();
    let script = format!("#!/bin/sh\necho \"${{0##*/}} {reported_version}\"\n");
    for name in ["vapor", "vapord", "vapor-plugin-host"] {
        vapor_test_support::write_executable(dir.join(name), &script, 0o755);
    }
}

fn activate_folder(ctx: &Context, folder_name: &str) {
    let link = ctx.layout.current_link();
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    vapor_os::update::replace_with_symlink(&Path::new("versions").join(folder_name), &link)
        .unwrap();
}

fn hash_of(v: &Version) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn keypair(seed: u8) -> (Ed25519KeyPair, String) {
    let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
    let public = base64::engine::general_purpose::STANDARD.encode(pair.public_key().as_ref());
    (pair, public)
}

fn sign_bytes(pair: &Ed25519KeyPair, bytes: &[u8]) -> Vec<u8> {
    let mut out = base64::engine::general_purpose::STANDARD
        .encode(pair.sign(bytes).as_ref())
        .into_bytes();
    out.push(b'\n');
    out
}

fn arb_prerelease_id() -> impl Strategy<Value = String> {
    prop_oneof![
        // Zero
        Just("0".to_string()),
        // Small numeric without leading zero
        (1u64..1000).prop_map(|n| n.to_string()),
        // Large numeric exceeding u64::MAX (20..24 digits, no leading zero)
        "[1-9][0-9]{19,23}",
        // Alphanumeric / hyphenated identifiers (may start with 0 when non-numeric)
        "[a-zA-Z-][a-zA-Z0-9-]{0,6}",
        "0[a-zA-Z-][a-zA-Z0-9-]{0,4}",
    ]
}

fn arb_version() -> impl Strategy<Value = Version> {
    (
        prop_oneof![0u64..5, any::<u64>()],
        prop_oneof![0u64..5, any::<u64>()],
        prop_oneof![0u64..5, any::<u64>()],
        prop::collection::vec(arb_prerelease_id(), 0..=4),
    )
        .prop_map(|(major, minor, patch, pre)| Version {
            major,
            minor,
            patch,
            pre,
        })
}

// -----------------------------------------------------------------------------
// 1. Version: strict total order, parse/Display round-trip, panic freedom
// -----------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn version_strict_total_order_and_eq_consistency(
        a in arb_version(),
        b in arb_version(),
        c in arb_version(),
    ) {
        // Reflexivity & irreflexivity.
        prop_assert_eq!(a.cmp(&a), Ordering::Equal);
        prop_assert!(!(a < a));
        prop_assert!(!(a > a));
        prop_assert_eq!(&a, &a);

        // Antisymmetry & Ord/PartialOrd/Eq consistency.
        let ab = a.cmp(&b);
        let ba = b.cmp(&a);
        prop_assert_eq!(ab, ba.reverse());
        prop_assert_eq!(a.partial_cmp(&b), Some(ab));
        prop_assert_eq!(ab == Ordering::Equal, a == b);
        if a == b {
            prop_assert_eq!(hash_of(&a), hash_of(&b));
        }

        // Trichotomy: exactly one of <, ==, > holds.
        let relations = [a < b, a == b, a > b];
        prop_assert_eq!(relations.into_iter().filter(|&x| x).count(), 1);

        // Transitivity.
        if a < b && b < c {
            prop_assert!(a < c);
        }
        if a <= b && b <= c {
            prop_assert!(a <= c);
        }
        if a == b && b == c {
            prop_assert_eq!(a, c);
        }
    }

    #[test]
    fn version_parse_display_roundtrip(
        v in arb_version(),
        leading_v in any::<bool>(),
        build_meta in prop::option::of("[a-zA-Z0-9.-]{1,12}"),
        pad_left in "[ \t]{0,3}",
        pad_right in "[ \t\r\n]{0,3}",
    ) {
        let rendered = v.to_string();
        prop_assert_eq!(Version::parse(&rendered), Some(v.clone()));
        prop_assert_eq!(v.is_prerelease(), !v.pre.is_empty());

        let prefix = if leading_v { "v" } else { "" };
        let suffix = build_meta
            .as_deref()
            .map(|m| format!("+{m}"))
            .unwrap_or_default();
        let raw = format!("{pad_left}{prefix}{rendered}{suffix}{pad_right}");
        prop_assert_eq!(Version::parse(&raw), Some(v));
    }

    #[test]
    fn version_parse_never_panics_on_arbitrary_input(
        bytes in prop::collection::vec(any::<u8>(), 0..96),
        text in "\\PC{0,64}",
    ) {
        let lossy = String::from_utf8_lossy(&bytes);
        for candidate in [lossy.as_ref(), text.as_str()] {
            if let Some(parsed) = Version::parse(candidate) {
                prop_assert_eq!(Version::parse(&parsed.to_string()), Some(parsed.clone()));
                prop_assert_eq!(parsed.cmp(&parsed), Ordering::Equal);
            }
        }
    }
}

#[test]
fn version_rejects_leading_zero_numeric_prerelease_and_preserves_ord_eq() {
    for bad in ["1.0.0-01", "1.0.0-00", "1.0.0-alpha.01", "0.8.0-007"] {
        assert!(
            Version::parse(bad).is_none(),
            "leading-zero numeric pre-release must be rejected: {bad}"
        );
    }
    // Single zero and alphanumeric identifiers starting with zero are valid SemVer 2.0.0.
    assert!(Version::parse("1.0.0-0").is_some());
    assert!(Version::parse("1.0.0-0a").is_some());
    assert!(Version::parse("1.0.0-0-1").is_some());

    // Even for manually constructed structs, Ord and Eq must stay consistent.
    let padded = Version {
        major: 1,
        minor: 0,
        patch: 0,
        pre: vec!["01".into()],
    };
    let canonical = Version {
        major: 1,
        minor: 0,
        patch: 0,
        pre: vec!["1".into()],
    };
    assert_ne!(padded, canonical);
    assert_ne!(padded.cmp(&canonical), Ordering::Equal);
    assert_eq!(padded.cmp(&canonical), canonical.cmp(&padded).reverse());
}

#[test]
fn version_orders_large_numeric_prerelease_identifiers_without_u64_overflow() {
    let twenty = Version::parse("1.0.0-99999999999999999999").unwrap();
    let twenty_one = Version::parse("1.0.0-100000000000000000000").unwrap();
    let over_u64 = Version::parse("1.0.0-18446744073709551616").unwrap();
    let hyphen = Version::parse("1.0.0--a").unwrap();

    assert!(twenty < twenty_one);
    assert!(over_u64 < twenty);
    // Numeric pre-release identifiers always sort below non-numeric identifiers.
    assert!(over_u64 < hyphen);
    assert!(twenty_one < hyphen);
}

// -----------------------------------------------------------------------------
// 2. Manifest, CheckResponse, and decide: panic freedom & strict rejection
// -----------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn manifest_and_check_response_never_panic_on_arbitrary_bytes(
        manifest_bytes in prop::collection::vec(any::<u8>(), 0..256),
        sig_bytes in prop::collection::vec(any::<u8>(), 0..256),
        key_text in "\\PC{0,64}",
        bucket in 0u8..100,
    ) {
        let _ = serde_json::from_slice::<Manifest>(&manifest_bytes);
        let _ = manifest::is_valid_release_key(&key_text);
        let (_, public) = keypair(1);
        let _ = manifest::verify_signed(&manifest_bytes, &sig_bytes, &[public.as_str()]);
        let _ = manifest::verify_signed(&manifest_bytes, &sig_bytes, &[key_text.as_str()]);

        if let Ok(resp) = serde_json::from_slice::<CheckResponse>(&manifest_bytes) {
            let installed = Version::parse("0.8.0").unwrap();
            let _ = check::decide(&installed, &resp, bucket);
        }
    }

    #[test]
    fn manifest_rejects_bad_schema_product_version_or_tampered_bytes(
        schema in (0u32..10).prop_filter("non-v1", |&s| s != 1),
        product in "[a-z-]{1,12}".prop_filter("non-vapor", |p| p != "vapor"),
        bad_version in prop_oneof!["", "1.2", "01.2.3", "1.2.3-", "1.2.3-01", "not-a-ver"],
        target in "[a-z0-9_-]{1,16}",
        missing_target in "[a-z0-9_-]{1,16}",
    ) {
        prop_assume!(target != missing_target);
        let (pair, public) = keypair(7);
        let keys = [public.as_str()];

        let make_doc = |sch: u32, prod: &str, ver: &str| {
            serde_json::to_vec(&serde_json::json!({
                "schema": sch,
                "product": prod,
                "version": ver,
                "tag": format!("v{ver}"),
                "channel": "stable",
                "publishedAt": "2026-12-09T00:00:00Z",
                "daemonProtocol": {"min": 1, "max": 1},
                "artifacts": [{
                    "target": target,
                    "name": "vapor.tar.gz",
                    "url": "https://github.com/vaportown/vapor/releases/download/v0.8.0/vapor.tar.gz",
                    "sha256": hex_digest(b"payload"),
                    "size": 7u64,
                }],
            }))
            .unwrap()
        };

        let bad_schema = make_doc(schema, "vapor", "0.8.0");
        prop_assert!(matches!(
            manifest::verify_signed(&bad_schema, &sign_bytes(&pair, &bad_schema), &keys),
            Err(UpdateError::Malformed(_))
        ));

        let bad_prod = make_doc(1, &product, "0.8.0");
        prop_assert!(matches!(
            manifest::verify_signed(&bad_prod, &sign_bytes(&pair, &bad_prod), &keys),
            Err(UpdateError::Malformed(_))
        ));

        let bad_ver = make_doc(1, "vapor", &bad_version);
        prop_assert!(matches!(
            manifest::verify_signed(&bad_ver, &sign_bytes(&pair, &bad_ver), &keys),
            Err(UpdateError::Malformed(_))
        ));

        let good = make_doc(1, "vapor", "0.8.0");
        let sig = sign_bytes(&pair, &good);
        let parsed = manifest::verify_signed(&good, &sig, &keys).unwrap();
        prop_assert!(parsed.artifact_for(&target).is_some());
        prop_assert!(parsed.artifact_for(&missing_target).is_none());

        let mut tampered = good.clone();
        tampered[0] ^= 0x01;
        prop_assert_eq!(
            manifest::verify_signed(&tampered, &sig, &keys),
            Err(UpdateError::BadSignature)
        );
    }

    #[test]
    fn verify_artifact_rejects_bad_hash_or_size(
        payload in prop::collection::vec(any::<u8>(), 0..512),
        bad_hash in prop_oneof![
            "[0-9a-f]{0,63}",
            "[0-9a-f]{65,72}",
            "[g-zG-Z!@#]{64}",
        ],
        delta in 1u64..1024,
    ) {
        let dir = TempDir::new("artifact-pbt");
        let path = dir.path().join("archive.tar.gz");
        fs::write(&path, &payload).unwrap();
        let good_sha = hex_digest(&payload);
        let good_size = payload.len() as u64;

        let good = Artifact {
            target: "test".into(),
            name: "archive.tar.gz".into(),
            url: "https://github.com/vaportown/vapor/releases/download/v0.8.0/archive.tar.gz".into(),
            sha256: good_sha.to_ascii_uppercase(),
            size: good_size,
        };
        prop_assert!(manifest::verify_artifact(&path, &good).is_ok());

        let wrong_hash = Artifact {
            sha256: bad_hash,
            ..good.clone()
        };
        let wrong_hash_res = manifest::verify_artifact(&path, &wrong_hash);
        prop_assert!(
            matches!(wrong_hash_res, Err(UpdateError::ChecksumMismatch { .. })),
            "expected ChecksumMismatch for bad hash, got {:?}",
            wrong_hash_res
        );

        let wrong_size = Artifact {
            size: good_size.saturating_add(delta),
            ..good
        };
        let wrong_size_res = manifest::verify_artifact(&path, &wrong_size);
        prop_assert!(
            matches!(wrong_size_res, Err(UpdateError::ChecksumMismatch { .. })),
            "expected ChecksumMismatch for bad size, got {:?}",
            wrong_size_res
        );
    }

    #[test]
    fn decide_never_offers_downgrade_or_blocked_release(
        installed in arb_version(),
        latest in prop::option::of(arb_version()),
        blocked in prop::collection::vec(arb_version(), 0..=4),
        min_supported in prop::option::of(arb_version()),
        rollout_percent in any::<u8>(),
        critical in any::<bool>(),
        bucket in 0u8..100,
        seed in prop::collection::vec(any::<u8>(), 0..64),
    ) {
        prop_assert!(check::rollout_bucket(&seed) < 100);
        let resp = CheckResponse {
            product: Some("vapor".into()),
            channel: Some("stable".into()),
            latest: latest.as_ref().map(|v| Latest {
                version: v.to_string(),
                published_at: None,
                tag: None,
                manifest_url: check::github_manifest_url(v),
                notes_url: None,
                critical,
            }),
            rollout_percent,
            blocked: blocked.iter().map(ToString::to_string).collect(),
            min_supported: min_supported.as_ref().map(ToString::to_string),
            checked_at: None,
        };
        let decision = check::decide(&installed, &resp, bucket);
        if blocked.contains(&installed) {
            prop_assert_eq!(decision, Decision::RollBack);
        } else {
            match decision {
                Decision::Available { version, .. } => {
                    prop_assert!(version > installed);
                    prop_assert!(!blocked.contains(&version));
                }
                Decision::Waiting { version } => {
                    prop_assert!(version > installed);
                    prop_assert!(!blocked.contains(&version));
                    prop_assert!(bucket >= rollout_percent);
                }
                Decision::LatestBlocked { version } => {
                    prop_assert!(version > installed);
                    prop_assert!(blocked.contains(&version));
                }
                Decision::Current => {
                    if let Some(ref l) = latest {
                        prop_assert!(l <= &installed);
                    }
                }
                Decision::RollBack => prop_assert!(false, "unexpected RollBack for unblocked version"),
            }
        }
    }
}

// -----------------------------------------------------------------------------
// 3. Differential PBT: rollback.rs TOML editing vs. legacy 0.7.85 line reader
// -----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum UpdateModeSpec {
    Absent,
    AutoDouble,
    AutoSingle,
    NotifyDouble,
    NotifySingle,
    OffDouble,
    OffSingle,
}

#[derive(Clone, Debug)]
struct ConfigSpec {
    leading_comment: Option<String>,
    top_level_kv: bool,
    before_table: bool,
    after_table: bool,
    has_update_table: bool,
    has_update_subtable: bool,
    update_header_comment: bool,
    channel_before_mode: bool,
    include_channel: bool,
    mode_spec: UpdateModeSpec,
    mode_inline_comment: bool,
    crlf: bool,
    trailing_newline: bool,
}

impl ConfigSpec {
    fn expected_initial_mode(&self) -> Mode {
        if !self.has_update_table {
            return Mode::Auto;
        }
        match self.mode_spec {
            UpdateModeSpec::Absent | UpdateModeSpec::AutoDouble | UpdateModeSpec::AutoSingle => {
                Mode::Auto
            }
            UpdateModeSpec::NotifyDouble | UpdateModeSpec::NotifySingle => Mode::Notify,
            UpdateModeSpec::OffDouble | UpdateModeSpec::OffSingle => Mode::Off,
        }
    }

    fn render(&self) -> String {
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let mut lines: Vec<String> = Vec::new();
        if let Some(comment) = &self.leading_comment {
            lines.push(format!("# {comment}"));
        }
        if self.top_level_kv {
            lines.push(r#"mode = "off" # top-level key, not in [update]"#.into());
        }
        if self.before_table {
            lines.push("[screen] # preserve me".into());
            lines.push(r#"mode = "off""#.into());
            lines.push(r#"title = "hello # not a comment""#.into());
        }
        if self.has_update_subtable {
            lines.push("[update.custom]".into());
            lines.push("retries = 3".into());
        }
        if self.has_update_table {
            let hdr = if self.update_header_comment {
                "[update] # update prefs"
            } else {
                "[update]"
            };
            lines.push(hdr.into());
            let chan = r#"channel = 'beta' # keep channel"#.to_string();
            let mode_line = match self.mode_spec {
                UpdateModeSpec::Absent => None,
                UpdateModeSpec::AutoDouble => Some(r#"mode = "auto""#),
                UpdateModeSpec::AutoSingle => Some("mode  = 'auto'"),
                UpdateModeSpec::NotifyDouble => Some(r#"mode = "notify""#),
                UpdateModeSpec::NotifySingle => Some("mode = 'notify'"),
                UpdateModeSpec::OffDouble => Some(r#"mode = "off""#),
                UpdateModeSpec::OffSingle => Some("mode = 'off'"),
            }
            .map(|m| {
                if self.mode_inline_comment {
                    format!("{m} # keep mode comment")
                } else {
                    m.to_string()
                }
            });
            if self.include_channel && self.channel_before_mode {
                lines.push(chan.clone());
            }
            if let Some(m) = mode_line {
                lines.push(m);
            }
            if self.include_channel && !self.channel_before_mode {
                lines.push(chan);
            }
        }
        if self.after_table {
            lines.push("[missions]".into());
            lines.push(r#"mode = "off" # unrelated"#.into());
            lines.push("limit = 500".into());
        }
        let mut out = lines.join(nl);
        if self.trailing_newline && !out.is_empty() {
            out.push_str(nl);
        }
        out
    }
}

fn arb_config_spec() -> impl Strategy<Value = ConfigSpec> {
    let mode_spec = prop_oneof![
        Just(UpdateModeSpec::Absent),
        Just(UpdateModeSpec::AutoDouble),
        Just(UpdateModeSpec::AutoSingle),
        Just(UpdateModeSpec::NotifyDouble),
        Just(UpdateModeSpec::NotifySingle),
        Just(UpdateModeSpec::OffDouble),
        Just(UpdateModeSpec::OffSingle),
    ];
    (
        (
            prop::option::of("[a-zA-Z0-9 _.-]{1,18}"),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
        (
            any::<bool>(),
            any::<bool>(),
            mode_spec,
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
    )
        .prop_map(
            |(
                (
                    leading_comment,
                    top_level_kv,
                    before_table,
                    after_table,
                    has_update_table,
                    has_update_subtable,
                    update_header_comment,
                ),
                (
                    channel_before_mode,
                    include_channel,
                    mode_spec,
                    mode_inline_comment,
                    crlf,
                    trailing_newline,
                ),
            )| ConfigSpec {
                leading_comment,
                top_level_kv,
                before_table,
                after_table,
                has_update_table,
                has_update_subtable,
                update_header_comment,
                channel_before_mode,
                include_channel,
                mode_spec,
                mode_inline_comment,
                crlf,
                trailing_newline,
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn rollback_toml_edit_matches_legacy_0_7_85_reader_and_preserves_unrelated_config(
        spec in arb_config_spec(),
    ) {
        let original = spec.render();
        let initial_mode = spec.expected_initial_mode();
        prop_assert_eq!(toml_mode_resolved(&original), initial_mode);
        prop_assert_eq!(legacy_mode_0_7_85(&original), initial_mode);

        let root = TempDir::new("diff-toml");
        let ctx = make_context(root.path(), "0.8.0");
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        seed_kept_release(&ctx, "0.7.85", "0.7.85");
        activate_folder(&ctx, "0.8.0");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        let cfg_path = ctx.config_dir.join("config.toml");
        fs::write(&cfg_path, &original).unwrap();

        let fake = MemoryFetch::default();
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[],
        };
        let (from, to, paused) = updater.manual_rollback(&[]).unwrap();
        prop_assert_eq!(from, Version::parse("0.8.0").unwrap());
        prop_assert_eq!(to, Version::parse("0.7.85").unwrap());
        prop_assert!(paused, "valid config must pause: {:?}", original);

        let after_pause = fs::read_to_string(&cfg_path).unwrap();
        let note_path = ctx.state_dir.join("rollback.json");

        match initial_mode {
            Mode::Off | Mode::Notify => {
                // Personal non-auto modes remain untouched and create no rollback note.
                prop_assert_eq!(&after_pause, &original);
                prop_assert!(!note_path.exists());
                prop_assert_eq!(toml_mode_resolved(&after_pause), initial_mode);
                prop_assert_eq!(legacy_mode_0_7_85(&after_pause), initial_mode);
            }
            Mode::Auto => {
                // (a) Both toml_edit and the legacy 0.7.85 line reader agree on Mode::Notify.
                prop_assert_eq!(toml_mode_resolved(&after_pause), Mode::Notify);
                prop_assert_eq!(legacy_mode_0_7_85(&after_pause), Mode::Notify);
                prop_assert!(note_path.exists());

                // (b) Unrelated tables, keys, and comments remain byte-for-byte intact.
                for marker in [
                    r#"mode = "off" # top-level key, not in [update]"#,
                    "[screen] # preserve me",
                    r#"title = "hello # not a comment""#,
                    "[update.custom]",
                    "retries = 3",
                    r#"channel = 'beta' # keep channel"#,
                    "[missions]",
                    r#"mode = "off" # unrelated"#,
                    "limit = 500",
                ] {
                    prop_assert_eq!(
                        original.contains(marker),
                        after_pause.contains(marker),
                        "marker {:?} changed in {:?}",
                        marker,
                        after_pause
                    );
                }
                if let Some(comment) = &spec.leading_comment {
                    let needle = format!("# {comment}");
                    prop_assert!(after_pause.contains(&needle));
                }
                if spec.has_update_table && !matches!(spec.mode_spec, UpdateModeSpec::Absent) && spec.mode_inline_comment {
                    prop_assert!(after_pause.contains("# keep mode comment"));
                }

                // (c) Upgrading past the rollback target restores original mode and semantics.
                seed_kept_release(&ctx, "0.8.1", "0.8.1");
                activate_folder(&ctx, "0.8.1");
                let upgraded = make_context(root.path(), "0.8.1");
                upgraded.resume_rollback();

                let after_resume = fs::read_to_string(&cfg_path).unwrap();
                prop_assert!(!note_path.exists());
                prop_assert_eq!(toml_mode_resolved(&after_resume), Mode::Auto);
                prop_assert_eq!(legacy_mode_0_7_85(&after_resume), Mode::Auto);
                if spec.include_channel && spec.has_update_table {
                    prop_assert_eq!(
                        Settings::resolve(|_| None, Some(&after_resume), InstallMethod::Script)
                            .channel,
                        Channel::Beta
                    );
                }
                prop_assert!(
                    after_resume == original
                        || (!spec.trailing_newline && after_resume == format!("{original}\n")),
                    "unexpected restored config: got {:?}, original {:?}",
                    after_resume,
                    original
                );
            }
        }
    }
}

// -----------------------------------------------------------------------------
// 4. Regression tests for bugs discovered in rollback.rs
// -----------------------------------------------------------------------------

#[test]
fn rollback_does_not_skip_pause_when_multiline_string_fools_legacy_reader() {
    let root = TempDir::new("multiline-fake-notify");
    let ctx = make_context(root.path(), "0.8.0");
    seed_kept_release(&ctx, "0.8.0", "0.8.0");
    seed_kept_release(&ctx, "0.7.85", "0.7.85");
    activate_folder(&ctx, "0.8.0");
    fs::create_dir_all(&ctx.config_dir).unwrap();
    let cfg_path = ctx.config_dir.join("config.toml");
    let original =
        "[other]\nnote = \"\"\"\n[update]\nmode = \"notify\"\n\"\"\"\n[update]\nmode = \"auto\"\n";
    fs::write(&cfg_path, original).unwrap();
    assert_eq!(toml_mode_resolved(original), Mode::Auto);
    assert_eq!(legacy_mode_0_7_85(original), Mode::Notify);

    let fake = MemoryFetch::default();
    let updater = Updater {
        ctx: &ctx,
        fetch: &fake,
        keys: &[],
    };
    let (_, _, paused) = updater.manual_rollback(&[]).unwrap();
    let after = fs::read_to_string(&cfg_path).unwrap();
    assert!(paused);
    assert_eq!(
        toml_mode_resolved(&after),
        Mode::Notify,
        "current vapord must see Mode::Notify after rollback, got: {after:?}"
    );
    assert_eq!(legacy_mode_0_7_85(&after), Mode::Notify);
}

#[test]
fn rollback_never_overwrites_multiline_off_with_notify() {
    let root = TempDir::new("multiline-off");
    let ctx = make_context(root.path(), "0.8.0");
    seed_kept_release(&ctx, "0.8.0", "0.8.0");
    seed_kept_release(&ctx, "0.7.85", "0.7.85");
    activate_folder(&ctx, "0.8.0");
    fs::create_dir_all(&ctx.config_dir).unwrap();
    let cfg_path = ctx.config_dir.join("config.toml");
    let original = "[update]\nmode = \"\"\"off\"\"\"\n";
    fs::write(&cfg_path, original).unwrap();
    assert_eq!(toml_mode_resolved(original), Mode::Off);

    let fake = MemoryFetch::default();
    let updater = Updater {
        ctx: &ctx,
        fetch: &fake,
        keys: &[],
    };
    let (_, to, paused) = updater.manual_rollback(&[]).unwrap();
    assert_eq!(to, Version::parse("0.7.85").unwrap());
    let after = fs::read_to_string(&cfg_path).unwrap();
    assert_eq!(
        after, original,
        "user's Mode::Off must never be overwritten with notify"
    );
    assert_eq!(toml_mode_resolved(&after), Mode::Off);
    assert!(!paused);
}

#[test]
fn rollback_pauses_when_only_update_subtable_exists() {
    let root = TempDir::new("update-subtable");
    let ctx = make_context(root.path(), "0.8.0");
    seed_kept_release(&ctx, "0.8.0", "0.8.0");
    seed_kept_release(&ctx, "0.7.85", "0.7.85");
    activate_folder(&ctx, "0.8.0");
    fs::create_dir_all(&ctx.config_dir).unwrap();
    let cfg_path = ctx.config_dir.join("config.toml");
    let original = "[update.custom]\nfoo = 1\n";
    fs::write(&cfg_path, original).unwrap();

    let fake = MemoryFetch::default();
    let updater = Updater {
        ctx: &ctx,
        fetch: &fake,
        keys: &[],
    };
    let (_, _, paused) = updater.manual_rollback(&[]).unwrap();
    assert!(paused, "implicit [update] parent must still allow pausing");
    let after = fs::read_to_string(&cfg_path).unwrap();
    assert_eq!(toml_mode_resolved(&after), Mode::Notify);
    assert_eq!(legacy_mode_0_7_85(&after), Mode::Notify);
    assert!(after.contains("[update.custom]\nfoo = 1\n"));

    seed_kept_release(&ctx, "0.8.1", "0.8.1");
    activate_folder(&ctx, "0.8.1");
    make_context(root.path(), "0.8.1").resume_rollback();
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), original);
}

#[test]
fn failed_rollback_restores_auto_config_even_with_stale_rollback_note() {
    let root = TempDir::new("stale-note-failed-activate");
    let ctx = make_context(root.path(), "0.8.0");
    seed_kept_release(&ctx, "0.8.0", "0.8.0");
    seed_kept_release(&ctx, "0.7.85", "0.7.85");
    fs::create_dir_all(&ctx.config_dir).unwrap();
    fs::create_dir_all(&ctx.state_dir).unwrap();
    let cfg_path = ctx.config_dir.join("config.toml");
    let original = "[update]\nmode = \"auto\"\n";
    fs::write(&cfg_path, original).unwrap();
    // Stale rollback.json left by a crash before config.toml was edited (or after user re-enabled auto).
    fs::write(
        ctx.state_dir.join("rollback.json"),
        r#"{"from":"0.8.1","to":"0.8.0","paused_folder":null,"previous":"\"auto\"","added_table":false}"#,
    )
    .unwrap();
    // Block `current` symlink replacement so activate() fails before switching current.
    fs::create_dir_all(ctx.layout.current_link()).unwrap();

    let fake = MemoryFetch::default();
    let updater = Updater {
        ctx: &ctx,
        fetch: &fake,
        keys: &[],
    };
    assert!(updater.manual_rollback(&[]).is_err());
    let after = fs::read_to_string(&cfg_path).unwrap();
    assert_eq!(
        after, original,
        "failed rollback before current switch must restore config.toml back to auto"
    );
    assert_eq!(toml_mode_resolved(&after), Mode::Auto);
}

// -----------------------------------------------------------------------------
// 5. Crash consistency between every rollback and install filesystem step
// -----------------------------------------------------------------------------

#[test]
fn rollback_crash_between_every_step_is_recoverable() {
    let fake = MemoryFetch::default();

    // Crash 1: after writing rollback.json, before editing config.toml.
    {
        let root = TempDir::new("crash-step1");
        let ctx = make_context(root.path(), "0.8.0");
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        seed_kept_release(&ctx, "0.7.85", "0.7.85");
        activate_folder(&ctx, "0.8.0");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        fs::create_dir_all(&ctx.state_dir).unwrap();
        let cfg_path = ctx.config_dir.join("config.toml");
        let original = "[update]\nmode = \"auto\"\n";
        fs::write(&cfg_path, original).unwrap();
        fs::write(
            ctx.state_dir.join("rollback.json"),
            r#"{"from":"0.8.0","to":"0.7.85","paused_folder":null,"previous":"\"auto\"","added_table":false}"#,
        )
        .unwrap();

        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[],
        };
        let (from, to, paused) = updater.manual_rollback(&[]).unwrap();
        assert_eq!(
            (from, to, paused),
            (
                Version::parse("0.8.0").unwrap(),
                Version::parse("0.7.85").unwrap(),
                true
            )
        );
        assert_eq!(ctx.installed(), Version::parse("0.7.85").unwrap());
        assert_eq!(
            toml_mode_resolved(&fs::read_to_string(&cfg_path).unwrap()),
            Mode::Notify
        );
        assert_eq!(Receipt::load(&ctx.config_dir).unwrap().version, "0.7.85");
    }

    // Crash 2a: after writing rollback.json and config.toml, before switching current (first rollback).
    // Recovery path A: daemon restarts on 0.8.0 and undoes the pause.
    {
        let root = TempDir::new("crash-step2-resume");
        let ctx = make_context(root.path(), "0.8.0");
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        seed_kept_release(&ctx, "0.7.85", "0.7.85");
        activate_folder(&ctx, "0.8.0");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        fs::create_dir_all(&ctx.state_dir).unwrap();
        let cfg_path = ctx.config_dir.join("config.toml");
        fs::write(&cfg_path, "[update]\nmode = \"notify\"\n").unwrap();
        fs::write(
            ctx.state_dir.join("rollback.json"),
            r#"{"from":"0.8.0","to":"0.7.85","paused_folder":null,"previous":"\"auto\"","added_table":false}"#,
        )
        .unwrap();

        ctx.resume_rollback();
        assert_eq!(
            fs::read_to_string(&cfg_path).unwrap(),
            "[update]\nmode = \"auto\"\n"
        );
        assert!(!ctx.state_dir.join("rollback.json").exists());
    }

    // Crash 2b: after writing rollback.json and config.toml, before switching current (first rollback).
    // Recovery path B: user retries `vapor update --rollback`, completes switch, then upgrades.
    {
        let root = TempDir::new("crash-step2-retry");
        let ctx = make_context(root.path(), "0.8.0");
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        seed_kept_release(&ctx, "0.7.85", "0.7.85");
        activate_folder(&ctx, "0.8.0");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        fs::create_dir_all(&ctx.state_dir).unwrap();
        let cfg_path = ctx.config_dir.join("config.toml");
        fs::write(&cfg_path, "[update]\nmode = \"notify\"\n").unwrap();
        fs::write(
            ctx.state_dir.join("rollback.json"),
            r#"{"from":"0.8.0","to":"0.7.85","paused_folder":null,"previous":"\"auto\"","added_table":false}"#,
        )
        .unwrap();

        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[],
        };
        let (_, to, paused) = updater.manual_rollback(&[]).unwrap();
        assert_eq!(to, Version::parse("0.7.85").unwrap());
        assert!(paused);
        assert_eq!(ctx.installed(), Version::parse("0.7.85").unwrap());
        assert_eq!(
            toml_mode_resolved(&fs::read_to_string(&cfg_path).unwrap()),
            Mode::Notify
        );

        // Fresh reinstall of 0.8.0 (new folder name) restores auto mode.
        seed_kept_release(&ctx, "0.8.0+reinstall", "0.8.0");
        activate_folder(&ctx, "0.8.0+reinstall");
        make_context(root.path(), "0.8.0").resume_rollback();
        assert_eq!(
            fs::read_to_string(&cfg_path).unwrap(),
            "[update]\nmode = \"auto\"\n"
        );
        assert!(!ctx.state_dir.join("rollback.json").exists());
    }

    // Crash 2c: second rollback (0.8.2 -> 0.8.1 -> 0.8.0) crashes after recording paused_folder
    // for 0.8.1 and before switching current to 0.8.0. Daemon restart on 0.8.1 MUST keep pause.
    {
        let root = TempDir::new("crash-second-rollback");
        let ctx = make_context(root.path(), "0.8.2");
        seed_kept_release(&ctx, "0.8.2", "0.8.2");
        seed_kept_release(&ctx, "0.8.1", "0.8.1");
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        activate_folder(&ctx, "0.8.2");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        let cfg_path = ctx.config_dir.join("config.toml");
        fs::write(&cfg_path, "[update]\nmode = \"auto\"\n").unwrap();

        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[],
        };
        assert!(updater.manual_rollback(&[]).unwrap().2);
        assert_eq!(ctx.installed(), Version::parse("0.8.1").unwrap());

        // Simulate crash right after second rollback updates rollback.json with paused_folder = "0.8.1".
        fs::write(
            ctx.state_dir.join("rollback.json"),
            r#"{"from":"0.8.1","to":"0.8.0","paused_folder":"0.8.1","previous":"\"auto\"","added_table":false}"#,
        )
        .unwrap();
        // Startup on 0.8.1 must keep config paused.
        make_context(root.path(), "0.8.1").resume_rollback();
        assert_eq!(
            toml_mode_resolved(&fs::read_to_string(&cfg_path).unwrap()),
            Mode::Notify
        );
        assert!(ctx.state_dir.join("rollback.json").exists());

        // Retry completes rollback to 0.8.0.
        let (_, to, paused) = updater.manual_rollback(&[]).unwrap();
        assert_eq!(to, Version::parse("0.8.0").unwrap());
        assert!(paused);
        assert_eq!(ctx.installed(), Version::parse("0.8.0").unwrap());
    }

    // Crash 3: after switching current to 0.7.85, before writing install.json.
    {
        let root = TempDir::new("crash-step3-receipt");
        let ctx = make_context(root.path(), "0.8.0");
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        seed_kept_release(&ctx, "0.7.85", "0.7.85");
        activate_folder(&ctx, "0.7.85");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        fs::create_dir_all(&ctx.state_dir).unwrap();
        let cfg_path = ctx.config_dir.join("config.toml");
        fs::write(&cfg_path, "[update]\nmode = \"notify\"\n").unwrap();
        fs::write(
            ctx.state_dir.join("rollback.json"),
            r#"{"from":"0.8.0","to":"0.7.85","paused_folder":null,"previous":"\"auto\"","added_table":false}"#,
        )
        .unwrap();
        // Stale install.json still names 0.8.0.
        Receipt {
            install_method: "script".into(),
            install_dir: ctx.layout.bin_dir.clone(),
            version: "0.8.0".into(),
            target: "test".into(),
            installed_at: "2026-12-09T00:00:00Z".into(),
            layout: Some("linked".into()),
        }
        .save(&ctx.config_dir)
        .unwrap();

        // current symlink is authoritative; daemon at 0.7.85 stays paused and never auto-installs.
        let rolled = make_context(root.path(), "0.7.85");
        assert_eq!(rolled.installed(), Version::parse("0.7.85").unwrap());
        rolled.resume_rollback();
        assert_eq!(
            toml_mode_resolved(&fs::read_to_string(&cfg_path).unwrap()),
            Mode::Notify
        );
        assert_eq!(background_check(&rolled, &fake, &[]).switched, None);
    }
}

#[test]
fn install_crash_after_stage_or_activate_is_recoverable() {
    // Crash 1: after staging a release folder (0.8.0), before switching `current`.
    // Retry stages into a fresh folder name and activates without trusting the partial attempt.
    {
        let root = TempDir::new("install-crash-stage");
        let ctx = make_context(root.path(), "0.7.9");
        seed_kept_release(&ctx, "0.7.9", "0.7.9");
        activate_folder(&ctx, "0.7.9");
        // Leftover folder from a crashed earlier staging attempt.
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        assert_eq!(ctx.installed(), Version::parse("0.7.9").unwrap());

        let (pair, public) = keypair(12);
        let top = "vapor-v0.8.0-test";
        let src = root.path().join("src-0.8.0");
        let dir = src.join(top);
        fs::create_dir_all(&dir).unwrap();
        let script = "#!/bin/sh\necho \"${0##*/} 0.8.0\"\n";
        for name in ["vapor", "vapor-plugin-host"] {
            vapor_test_support::write_executable(dir.join(name), script, 0o755);
        }
        fs::hard_link(dir.join("vapor"), dir.join("vapord")).unwrap();
        let archive = root.path().join("vapor-v0.8.0-test.tar.gz");
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg(top)
            .status()
            .unwrap();
        assert!(status.success());
        let bytes = fs::read(&archive).unwrap();
        let archive_url =
            "https://github.com/vaportown/vapor/releases/download/v0.8.0/vapor-v0.8.0-test.tar.gz";
        let manifest_bytes = serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "product": "vapor",
            "version": "0.8.0",
            "tag": "v0.8.0",
            "channel": "stable",
            "publishedAt": "2026-12-09T00:00:00Z",
            "daemonProtocol": {"min": 1, "max": 1},
            "artifacts": [{
                "target": "test",
                "name": "vapor-v0.8.0-test.tar.gz",
                "url": archive_url,
                "sha256": hex_digest(&bytes),
                "size": bytes.len(),
            }],
        }))
        .unwrap();
        let manifest_url =
            "https://github.com/vaportown/vapor/releases/download/v0.8.0/vapor-release.json";
        let mut fetch = MemoryFetch::default();
        fetch.bodies.insert(archive_url.into(), bytes);
        fetch
            .bodies
            .insert(manifest_url.into(), manifest_bytes.clone());
        fetch.bodies.insert(
            format!("{manifest_url}.sig"),
            sign_bytes(&pair, &manifest_bytes),
        );
        let keys = [public.as_str()];
        let updater = Updater {
            ctx: &ctx,
            fetch: &fetch,
            keys: &keys,
        };
        let manifest = updater.manifest(manifest_url).unwrap();
        assert_eq!(
            updater.install(&manifest, &[]).unwrap(),
            Version::parse("0.8.0").unwrap()
        );
        let current = ctx.layout.current().unwrap();
        assert_eq!(current.version, Version::parse("0.8.0").unwrap());
        assert_ne!(
            current.name, "0.8.0",
            "retry must stage into a fresh folder"
        );
        assert_eq!(Receipt::load(&ctx.config_dir).unwrap().version, "0.8.0");
    }

    // Crash 2: after activating `current` to 0.8.0, before writing `install.json`.
    {
        let root = TempDir::new("install-crash-activate");
        let ctx = make_context(root.path(), "0.7.9");
        seed_kept_release(&ctx, "0.7.9", "0.7.9");
        seed_kept_release(&ctx, "0.8.0", "0.8.0");
        activate_folder(&ctx, "0.8.0");
        // Receipt still names 0.7.9.
        Receipt {
            install_method: "script".into(),
            install_dir: ctx.layout.bin_dir.clone(),
            version: "0.7.9".into(),
            target: "test".into(),
            installed_at: "2026-12-09T00:00:00Z".into(),
            layout: Some("linked".into()),
        }
        .save(&ctx.config_dir)
        .unwrap();
        assert_eq!(ctx.installed(), Version::parse("0.8.0").unwrap());
        // Manual rollback still works and updates install.json to 0.7.9.
        let fake = MemoryFetch::default();
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[],
        };
        let (from, to, paused) = updater.manual_rollback(&[]).unwrap();
        assert_eq!(
            (from, to, paused),
            (
                Version::parse("0.8.0").unwrap(),
                Version::parse("0.7.9").unwrap(),
                true
            )
        );
        assert_eq!(Receipt::load(&ctx.config_dir).unwrap().version, "0.7.9");
    }
}

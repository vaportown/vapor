// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use vapor_proto::portable_app::{AppField, AppLayout};

const FIXTURE: &str = include_str!("../../../vapor-proto/fixtures/portable-app-v1.json");

// Take each signed object verbatim. Parsing through a JSON map could reorder its keys.
fn wire(name: &str) -> &'static str {
    let prefix = format!("\"{name}\": ");
    FIXTURE
        .lines()
        .find_map(|line| line.trim_start().strip_prefix(&prefix))
        .unwrap()
        .trim_end_matches(',')
}

fn example() -> AppRelease {
    serde_json::from_str(wire("release")).unwrap()
}

fn encode(release: &AppRelease) -> Vec<u8> {
    serde_json::to_vec(release).unwrap()
}

// Sign altered definitions to distinguish schema refusals from broken signatures.
fn signed(mut release: AppRelease) -> Vec<u8> {
    let key = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
    release.publisher = crate::hex_encode(key.public_key().as_ref());
    let body = signing_input(&release).unwrap();
    release.digest = crate::hex_encode(&Sha256::digest(&body));
    release.signature = crate::hex_encode(key.sign(&body).as_ref());
    encode(&release)
}

// spec[verify app.revision.signed+3]
#[test]
fn accepts_both_published_releases_but_no_proposal_or_unsigned_definition() {
    assert_eq!(
        crate::hex_encode(&Sha256::digest(FIXTURE.as_bytes())),
        "f2e26912f9189b971e9172752f7568e2db13849f0908eeec22213f49c1c67ad6"
    );
    for (name, version, layout) in [
        ("release", 1, AppLayout::List),
        ("update", 2, AppLayout::Author),
    ] {
        let bytes = wire(name).as_bytes();
        let verified = verify_release(bytes).unwrap();
        let app = &verified.release().definition;
        assert_eq!((app.version, app.layout), (version, layout));
        assert_eq!(encode(verified.release()), bytes);
        assert!(verify_release(&serde_json::to_vec(app).unwrap()).is_err());
    }
    assert!(verify_release(wire("proposal").as_bytes()).is_err());
}

#[test]
fn verifies_nonreusable_apps_and_counts_unicode_scalars() {
    let mut release = example();
    release.reusable = false;
    let app = &mut release.definition;
    app.id = "a".repeat(64);
    app.name = "🎵".repeat(80);
    app.item_label = "é".repeat(40);
    app.version = i32::MAX as u32;
    app.layout = AppLayout::Tag;
    app.fields.clear();
    let verified = verify_release(&signed(release)).unwrap();
    assert!(!verified.release().reusable);
    assert_eq!(verified.release().definition.name.chars().count(), 80);
}

// spec[verify app.definition.portable+2]
#[test]
fn a_signature_cannot_extend_the_definition() {
    let mutations: &[fn(&mut AppRelease)] = &[
        |r| r.format.push('2'),
        |r| r.definition.format.push('2'),
        |r| r.definition.query = "items.write".into(),
        |r| r.definition.version = 0,
        |r| r.definition.version = i32::MAX as u32 + 1,
        |r| r.definition.id.clear(),
        |r| r.definition.id = "a".repeat(65),
        |r| r.definition.id = "1abc".into(),
        |r| r.definition.id = "aB".into(),
        |r| r.definition.id = "a/b".into(),
        |r| r.definition.id = "aé".into(),
        |r| r.definition.name = "🎵".repeat(81),
        |r| r.definition.item_label = "é".repeat(41),
        |r| r.definition.fields.push(AppField::Note),
    ];
    for change in mutations {
        let mut release = example();
        change(&mut release);
        assert!(verify_release(&signed(release)).is_err());
    }
    for bad in [
        "",
        " a",
        "a\u{a0}",
        "\u{feff}a",
        "a\u{feff}",
        "a\0b",
        "a\u{7f}b",
        "a\u{9f}b",
        "a\u{061c}b",
        "a\u{200f}b",
        "a\u{2028}b",
        "a\u{202e}b",
        "a\u{2069}b",
    ] {
        let mut release = example();
        release.definition.item_label = bad.into();
        assert!(verify_release(&signed(release)).is_err(), "{bad:?}");
    }
}

#[test]
fn rejects_ambiguous_or_noncanonical_json_even_with_the_original_values() {
    let original = wire("release");
    for (before, after) in [
        (r#""version":1"#, r#""version":1e0"#),
        (r#""version":1"#, r#""version":1.0"#),
        (r#""version":1"#, r#""version":1,"\u0076ersion":1"#),
        (r#""version":1"#, r#""version":1,"source":"any""#),
        (r#""reusable":true"#, r#""reusable":true,"reusable":true"#),
        (r#""reusable":true"#, r#""reusable":true,"records":[]"#),
        (
            r#""name":"Friday picks","itemLabel":"Song""#,
            r#""itemLabel":"Song","name":"Friday picks""#,
        ),
        ("Song", r#"\u0053ong"#),
        ("Song", r#"\ud800"#),
        ("Song", r#"\udfff"#),
        ("\"list\"", r#"{"list":null}"#),
        ("\"list\"", "\"unknown\""),
        ("\"date\"", "\"unknown\""),
        ("{", "{ "),
    ] {
        let changed = original.replacen(before, after, 1);
        assert_ne!(changed, original);
        assert!(verify_release(changed.as_bytes()).is_err(), "{after}");
    }
    for extra in ["\n", "\0", "{}", " "] {
        assert!(verify_release(format!("{original}{extra}").as_bytes()).is_err());
    }
    assert!(verify_release(&original.as_bytes()[..original.len() - 1]).is_err());
    assert!(verify_release(&[b' '; MAX_APP_BYTES + 1]).is_err());
}

#[test]
fn checks_the_signature_separately_from_the_digest_and_requires_lowercase_hex() {
    let mut changed = example();
    changed.reusable = false;
    changed.digest = crate::hex_encode(&Sha256::digest(signing_input(&changed).unwrap()));
    assert!(verify_release(&encode(&changed)).is_err());
    for change in [
        |r: &mut AppRelease| r.signature.make_ascii_uppercase(),
        |r: &mut AppRelease| r.digest.make_ascii_uppercase(),
        |r: &mut AppRelease| r.publisher.make_ascii_uppercase(),
        |r: &mut AppRelease| r.signature.push(' '),
        |r: &mut AppRelease| r.digest.clear(),
    ] {
        let mut release = example();
        change(&mut release);
        assert!(verify_release(&encode(&release)).is_err());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn every_one_byte_change_fails(pos in any::<usize>(), xor in 1u8..=255) {
        let mut bytes = wire("release").as_bytes().to_vec();
        let index = pos % bytes.len();
        bytes[index] ^= xor;
        prop_assert!(verify_release(&bytes).is_err());
    }

    #[test]
    fn short_or_interrupted_input_is_refused(bytes in prop::collection::vec(any::<u8>(), 0..128)) {
        prop_assert!(verify_release(&bytes).is_err());
    }

    #[test]
    fn generated_releases_round_trip_exactly(
        id in "[a-z][a-z0-9-]{0,63}",
        version in 1..=i32::MAX as u32,
        name in r#"[a-z0-9é🎵"\\]{1,80}"#,
        reusable in any::<bool>(),
    ) {
        let mut release = example();
        release.definition.id = id;
        release.definition.version = version;
        release.definition.name = name;
        release.reusable = reusable;
        let bytes = signed(release);
        let verified = verify_release(&bytes).unwrap();
        prop_assert_eq!(encode(verified.release()), bytes);
    }
}

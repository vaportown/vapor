// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::path::PathBuf;
use vapor_proto::local_apps::{
    AppProperty::{self, *},
    AppReview, AppReviewKind, AppValues,
    AppsCommand::*,
};

struct Client {
    root: PathBuf,
    seen: AppsReply,
}

impl Drop for Client {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

fn list(path: &Path) -> AppsReply {
    execute(
        path,
        AppsRequest {
            revision: None,
            command: List,
        },
    )
    .unwrap()
}

#[test]
fn refreshing_another_window_while_adding_and_removing_apps_sees_a_committed_revision() {
    let mut writer = Client::new();
    let root = writer.root.clone();
    let initial = writer.seen.revision;
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            start.wait();
            let mut last = initial;
            for _ in 0..64 {
                let current = list(&root);
                assert!(current.revision >= last);
                assert_eq!(current.apps.len() as u64, (current.revision - initial) % 2);
                last = current.revision;
            }
        });
        start.wait();
        for _ in 0..16 {
            writer.send(Create {
                name: "Ideas".into(),
            });
            writer.send(DeleteApp {
                app: writer.seen.apps[0].id.clone(),
            });
        }
        reader.join().unwrap();
    });
    assert_eq!(list(&root), writer.seen);
}

impl Client {
    fn new() -> Self {
        let root = app_test_parent()
            .unwrap()
            .join(format!("vapor-library-{}", storage::id().unwrap()));
        let seen = list(&root);
        Self { root, seen }
    }

    fn send(&mut self, command: AppsCommand) -> &AppsReply {
        let revision = self.seen.revision;
        self.seen = execute(
            &self.root,
            AppsRequest {
                revision: Some(revision),
                command,
            },
        )
        .unwrap();
        if self.seen.review.is_some() {
            assert!(self.seen.file.is_none());
            assert_eq!(self.seen.revision, revision);
        } else {
            assert_eq!(self.seen.revision, revision + 1);
        }
        &self.seen
    }

    fn refused(&self, command: AppsCommand) {
        let request = AppsRequest {
            revision: Some(self.seen.revision),
            command,
        };
        assert!(execute(&self.root, request).is_err());
        let loaded = list(&self.root);
        assert_eq!(loaded.revision, self.seen.revision);
        assert_eq!(loaded.apps, self.seen.apps);
    }

    fn create(&mut self) -> String {
        self.send(Create {
            name: "Books".into(),
        })
        .focus
        .clone()
        .unwrap()
    }

    fn edit(&mut self, change: impl FnOnce(&mut AppDefinition)) {
        let mut view = self.seen.apps[0].view.clone();
        change(&mut view);
        self.send(Edit {
            app: self.seen.apps[0].id.clone(),
            source: files::encode(&view).unwrap(),
        });
    }

    fn share(&mut self, selection: Option<Vec<AppProperty>>) -> String {
        let app = self.seen.apps[0].id.clone();
        let review = self
            .send(PreviewShare {
                app: app.clone(),
                selection: selection.clone(),
            })
            .review
            .clone()
            .unwrap();
        let file = self.send(Share { app, selection }).file.clone().unwrap();
        assert!(file.contains(&review.digest));
        file
    }

    fn open(&mut self, file: &str, selection: Option<Vec<AppProperty>>) -> AppReview {
        let review = self
            .send(PreviewOpen { file: file.into() })
            .review
            .clone()
            .unwrap();
        self.send(Open {
            file: file.into(),
            selection,
        });
        review
    }

    fn favorite(&mut self, title: &str) {
        let app = self.seen.apps[0].id.clone();
        let values = AppValues {
            title: title.into(),
            note: "Private\ncanary".into(),
            date: "2024-02-29".into(),
            url: "https://example.test/private".into(),
            tag: "Private tag".into(),
        };
        let saved = self.send(SaveItem {
            app: app.clone(),
            id: None,
            values,
        });
        let id = saved.apps[0].items[0].id.clone();
        self.send(Favorite {
            app,
            id,
            favorite: true,
        });
    }
}

// spec[verify app.native.local+3]
// spec[verify app.share.definition]
// spec[verify app.revision.proposal]
// spec[verify app.revision.update]
// spec[verify app.install.binding]
#[test]
fn two_libraries_share_only_the_design_and_review_partial_edits() {
    let mut owner = Client::new();
    let mut friend = Client::new();
    let id = owner.create();
    owner.favorite("Secret title");
    let first = owner.share(None);
    assert_eq!(owner.share(None), first);
    for secret in [
        "Secret",
        "Private",
        "example.test",
        &id,
        "favorite",
        "history",
    ] {
        assert!(!first.contains(secret));
    }
    assert_eq!(friend.open(&first, None).kind, AppReviewKind::Add);
    assert!(!friend.seen.apps[0].mine);
    assert_ne!(friend.seen.apps[0].id, id);
    assert!(friend.seen.apps[0].items.is_empty());
    friend.favorite("Friend’s secret");
    let saved = friend.seen.apps[0].items.clone();
    friend.edit(|v| {
        v.name = "My shelves".into();
        v.item_label = "Book".into();
        v.layout = AppLayout::Cards;
    });
    assert_eq!(friend.share(None), first);
    let suggestion = friend.share(Some(vec![Layout, ItemLabel]));
    for secret in [
        "My shelves",
        "Friend",
        "Private",
        "example.test",
        &friend.seen.apps[0].id,
    ] {
        assert!(!suggestion.contains(secret));
    }
    let review = owner.open(&suggestion, Some(vec![Layout]));
    assert_eq!(review.kind, AppReviewKind::Proposal);
    assert_eq!(review.changes, [ItemLabel, Layout]);
    let draft = &owner.seen.apps[0];
    assert_eq!(draft.view.item_label, "Item");
    assert_eq!(draft.view.layout, AppLayout::Cards);
    assert_eq!(draft.base.as_ref().unwrap().layout, AppLayout::List);
    assert!(draft.items[0].favorite);

    owner.edit(|v| v.name = "Our books".into());
    let update = owner.share(None);
    assert_eq!(owner.seen.apps[0].view.version, 2);
    owner.refused(PreviewOpen { file: suggestion });
    let review = friend.open(&update, None);
    assert_eq!(review.kind, AppReviewKind::Update);
    assert_eq!(review.changes, [Name, Layout]);
    assert_eq!(review.conflicts, [Name]);
    let app = &friend.seen.apps[0];
    assert_eq!(app.view.name, "My shelves");
    assert_eq!(app.view.item_label, "Book");
    assert_eq!(app.base.as_ref().unwrap().name, "Our books");
    assert_eq!(app.items, saved);
    assert!(app.items[0].favorite);
    assert_eq!(friend.share(None), update);
    assert_eq!(friend.seen.apps, list(&friend.root).apps);
}

fn wire(name: &str) -> &'static str {
    const FIXTURE: &str = include_str!("../../../vapor-proto/fixtures/portable-app-v1.json");
    let prefix = format!("\"{name}\": ");
    FIXTURE
        .lines()
        .find_map(|line| line.trim_start().strip_prefix(&prefix))
        .unwrap()
        .trim_end_matches(',')
}

// spec[verify app.revision.signed+3]
// spec[verify app.revision.proposal]
#[test]
fn the_shared_files_match_generated_release_and_proposal_bodies() {
    use files::Incoming;
    let Incoming::Release(base) = files::read(wire("release")).unwrap() else {
        panic!()
    };
    let Incoming::Release(update) = files::read(wire("update")).unwrap() else {
        panic!()
    };
    let Incoming::Proposal(proposal) = files::read(wire("proposal")).unwrap() else {
        panic!()
    };
    assert_eq!(files::encode(&proposal).unwrap(), wire("proposal"));
    let mut next = proposal.reviewed(&base).unwrap();
    assert_eq!(proposal.edits().properties(), [Layout]);
    let edits = files::Edits::between(&base.definition, &next);
    let generated = files::Proposal::new(proposal.contributor(), &base, edits).unwrap();
    assert_eq!(generated.digest, proposal.digest);
    next.version += 1;
    assert_eq!(next, update.definition);
    assert_eq!(
        files::release(&base.publisher, next).unwrap().digest,
        update.digest
    );
    assert!(proposal.reviewed(&update).is_err());
}

#[test]
fn review_is_exact_per_revision_and_can_be_replaced_by_another_window() {
    let mut client = Client::new();
    let app = client.create();
    let share = Share {
        app: app.clone(),
        selection: None,
    };
    let preview = PreviewShare {
        app: app.clone(),
        selection: None,
    };
    client.refused(share.clone());
    client.send(preview.clone());
    let old = client.seen.revision;
    let incoming = wire("release").to_owned();
    let open = Open {
        file: incoming.clone(),
        selection: None,
    };
    client.send(PreviewOpen { file: incoming });
    client.refused(share.clone());
    client.refused(Open {
        file: wire("update").into(),
        selection: None,
    });
    client.send(preview);
    client.refused(open);
    client.favorite("Before approval");
    assert!(
        execute(
            &client.root,
            AppsRequest {
                revision: Some(old),
                command: share.clone()
            }
        )
        .is_err()
    );
    client.refused(share);
    let release = client.share(None);

    let mut recipient = Client::new();
    recipient.open(&release, None);
    recipient.edit(|v| {
        v.name = "My name".into();
        v.layout = AppLayout::Date;
    });
    let app = recipient.seen.apps[0].id.clone();
    recipient.send(PreviewShare {
        app: app.clone(),
        selection: Some(vec![Layout]),
    });
    for selection in [
        None,
        Some(vec![]),
        Some(vec![Layout, Layout]),
        Some(vec![Name]),
        Some(vec![Fields]),
    ] {
        recipient.refused(Share {
            app: app.clone(),
            selection,
        });
    }
    let file = recipient
        .send(Share {
            app,
            selection: Some(vec![Layout]),
        })
        .file
        .clone()
        .unwrap();
    assert!(!file.contains("My name"));
    client.send(PreviewOpen { file: file.clone() });
    for selection in [
        None,
        Some(vec![]),
        Some(vec![Name]),
        Some(vec![Layout, Layout]),
    ] {
        client.refused(Open {
            file: file.clone(),
            selection,
        });
    }
    client.edit(|v| v.layout = AppLayout::Tag);
    let review = client
        .send(PreviewOpen { file: file.clone() })
        .review
        .as_ref()
        .unwrap();
    assert_eq!(review.conflicts, [Layout]);
    client.refused(Open {
        file,
        selection: Some(vec![Layout]),
    });
    assert_eq!(client.seen.apps[0].view.layout, AppLayout::Tag);
}

#[test]
fn version_floor_survives_removal_and_separates_publishers() {
    use ring::signature::KeyPair;
    let key = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
    let sign = |version, name: &str, key: &Ed25519KeyPair| {
        let mut view =
            serde_json::from_str::<vapor_proto::portable_app::AppRelease>(wire("release"))
                .unwrap()
                .definition;
        view.name = name.into();
        view.version = version;
        let mut r = files::release(&crate::hex_encode(key.public_key().as_ref()), view).unwrap();
        files::sign(&mut r, key).unwrap();
        files::encode(&r).unwrap()
    };
    let v1 = sign(1, "Original", &key);
    let v2 = sign(2, "Latest", &key);
    let fork = sign(2, "Changed at same version", &key);
    let mut client = Client::new();
    client.open(&v1, None);
    client.open(&v2, None);
    client.refused(PreviewOpen { file: v2.clone() });
    client.favorite("Do not restore");
    client.send(DeleteApp {
        app: client.seen.apps[0].id.clone(),
    });
    for file in [v1, fork] {
        client.refused(PreviewOpen { file });
    }
    let fresh = client.open(&v2, None);
    assert_eq!(fresh.kind, AppReviewKind::Add);
    assert!(client.seen.apps[0].items.is_empty());
    let other_key = Ed25519KeyPair::from_seed_unchecked(&[99; 32]).unwrap();
    let other = sign(1, "Independent", &other_key);
    assert_eq!(client.open(&other, None).kind, AppReviewKind::Add);
    assert_eq!(client.seen.apps.len(), 2);
}

#[test]
fn only_one_writer_can_commit_at_a_revision() {
    let client = Client::new();
    let command = Create {
        name: "Books".into(),
    };
    let request = AppsRequest {
        revision: Some(client.seen.revision),
        command,
    };
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let write = || {
            barrier.wait();
            execute(&client.root, request.clone())
        };
        let other = scope.spawn(write);
        let first = write();
        let second = other.join().unwrap();
        // A failed open must not count as rejecting a stale edit.
        let (accepted, refused) = match (first, second) {
            (Ok(accepted), Err(refused)) | (Err(refused), Ok(accepted)) => (accepted, refused),
            _ => panic!("exactly one edit must commit"),
        };
        assert_eq!(accepted.revision, client.seen.revision + 1);
        assert_eq!(refused, "Your apps changed. Reload and try again.");
    });
    let fresh = list(&client.root);
    assert_eq!(fresh.apps.len(), 1);
    assert_eq!(fresh.revision, client.seen.revision + 1);
}

#[test]
fn malformed_designs_and_signed_files_are_refused_before_preview() {
    let proposal = wire("proposal");
    for file in [
        proposal.replace("author", "cards"),
        proposal.replace("\"layout\"", "\"layout\":\"list\",\"layout\""),
        proposal.replace("\"layout\"", r#""\u006cayout":"list","layout""#),
        proposal.replace("\"layout\"", r#""name":null,"layout""#),
        proposal.replace("\"edits\":{", "\"edits\":{\"run\":\"no\","),
        proposal.replace("\"contributor\":", "\"contributor\":\"\",\"contributor\":"),
        proposal.replace("5bcdb3", "5BCDB3"),
        proposal.replace("ae5d22", "fe5d22"),
        format!("{proposal}\n"),
        " ".repeat(8193),
    ] {
        assert!(files::read(&file).is_err());
    }
    let files::Incoming::Release(release) = files::read(wire("release")).unwrap() else {
        panic!()
    };
    let original = release.definition;
    let json = files::encode(&original).unwrap();
    assert_eq!(
        files::edit(&format!("\n{json}\n"), &original).unwrap(),
        original
    );
    for text in [
        r#"["vapor-app-v1","listening-club",1,"Friday picks","Song","items.list","list",["note","date","author"]]"#.to_string(),
        json.replace("\"version\":1", "\"version\":1e0"),
        json.replace("\"version\":1", "\"version\":1.0"),
        json.replace("\"name\":", r#""\u006eame":"books","name":"#),
        json.replace("Friday picks", "Bad\u{202e}label"),
        json.replace("listening-club", "new-id"),
        json.replace("\"version\":1", "\"version\":2"),
        json.replace("items.list", "items.run"),
        json.replace("\"note\"", "\"note\",\"note\""),
        format!("{}{}", " ".repeat(8192), json),
    ] {
        assert!(files::edit(&text, &original).is_err());
    }
}

#[test]
fn a_valid_signature_does_not_override_the_publishers_reuse_choice() {
    use ring::signature::KeyPair;
    use sha2::{Digest, Sha256};
    let key = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
    let files::Incoming::Release(mut release) = files::read(wire("release")).unwrap() else {
        panic!()
    };
    release.publisher = crate::hex_encode(key.public_key().as_ref());
    release.reusable = false;
    release.digest = crate::hex_encode(&Sha256::digest(
        crate::portable_app::signing_input(&release).unwrap(),
    ));
    files::sign(&mut release, &key).unwrap();
    let file = files::encode(&release).unwrap();
    assert!(crate::portable_app::verify_release(file.as_bytes()).is_ok());
    assert!(files::read(&file).is_err());
}

#[test]
fn restoring_a_view_keeps_the_signed_base_items_and_favorites() {
    let mut client = Client::new();
    let app = client.create();
    let _ = client.share(None);
    client.favorite("Book");
    client.edit(|v| v.layout = AppLayout::Cards);
    let _ = client.share(None);
    let base = client.seen.apps[0].base.clone();
    let initial = client.seen.apps[0].items[0].clone();
    client.send(Restore {
        app: app.clone(),
        index: 0,
    });
    let restored = &client.seen.apps[0];
    assert_eq!(restored.view.layout, AppLayout::List);
    assert_eq!(restored.view.version, 2);
    assert_eq!(restored.base, base);
    assert_eq!(restored.items[0], initial);
    for values in [
        AppValues::default(),
        AppValues {
            title: "A".repeat(121),
            ..Default::default()
        },
        AppValues {
            title: "A".into(),
            note: "A".repeat(1501),
            ..Default::default()
        },
        AppValues {
            title: "A".into(),
            tag: "A".repeat(41),
            ..Default::default()
        },
        AppValues {
            title: "A".into(),
            date: "1900-02-29".into(),
            ..Default::default()
        },
        AppValues {
            title: "A".into(),
            date: "2024-04-31".into(),
            ..Default::default()
        },
        AppValues {
            title: "A".into(),
            url: "http://example.test".into(),
            ..Default::default()
        },
        AppValues {
            title: "A".into(),
            url: "https://name@example.test".into(),
            ..Default::default()
        },
        AppValues {
            title: "A".into(),
            url: "file:///path/to/file".into(),
            ..Default::default()
        },
    ] {
        client.refused(SaveItem {
            app: app.clone(),
            id: Some(initial.id.clone()),
            values,
        });
    }
    let mut values = initial.values.clone();
    values.title = "Changed".into();
    client.send(SaveItem {
        app: app.clone(),
        id: Some(initial.id.clone()),
        values,
    });
    assert!(client.seen.apps[0].items[0].favorite);
    client.send(DeleteItem {
        app: app.clone(),
        id: initial.id,
    });
    assert!(client.seen.apps[0].items.is_empty());
    client.refused(Restore {
        app,
        index: u32::MAX,
    });
}

#[test]
fn proposal_receipt_is_atomic_and_never_reassigned() {
    use vapor_proto::panel::{Kind, Subject};
    let mut client = Client::new();
    let subject = Subject {
        host_id: "host_a".into(),
        kind: Kind::Session,
        id: "task_a".into(),
    };
    let target = "draft-v1.0123456789abcdef0123456789abcdef.date.note-date";
    let propose = |subject: Subject, tab: &str, title: &str, target: &str| CreateFromTab {
        subject,
        tab_id: tab.into(),
        title: title.into(),
        target: target.into(),
    };
    let original = || propose(subject.clone(), "reading", "Reading", target);
    let mission = Subject {
        kind: Kind::Mission,
        ..subject.clone()
    };
    client.refused(propose(subject.clone(), "bad:tab", "Reading", target));
    client.refused(propose(
        subject.clone(),
        "reading",
        "Reading",
        "app-without-a-nonce",
    ));
    let (path, _) = vapor_os::private_file::prepare_app_database(&client.root).unwrap();
    let sql = |statement: &str| {
        crate::sqlite_ffi::SqliteConn::open_observer(&path)
            .unwrap()
            .exec_batch(statement)
            .unwrap()
    };
    sql("CREATE TRIGGER interrupt BEFORE UPDATE ON library BEGIN SELECT RAISE(ABORT,'stop'); END");
    client.refused(original());
    sql("DROP TRIGGER interrupt");
    let id = client.send(original()).focus.clone().unwrap();
    let first = client.seen.clone();
    for invalid in [
        propose(mission.clone(), "reading", "Reading", target),
        propose(
            Subject {
                host_id: "host_b".into(),
                ..subject.clone()
            },
            "reading",
            "Reading",
            target,
        ),
        propose(
            Subject {
                id: "task_b".into(),
                ..subject.clone()
            },
            "reading",
            "Reading",
            target,
        ),
        propose(subject.clone(), "other", "Reading", target),
        propose(subject.clone(), "reading", "Other", target),
        propose(
            subject.clone(),
            "reading",
            "Reading",
            &target.replace(".date.", ".list."),
        ),
    ] {
        client.refused(invalid);
    }
    let review = client
        .send(PreviewShare {
            app: id.clone(),
            selection: None,
        })
        .review
        .clone()
        .unwrap();
    let retry = execute(
        &client.root,
        AppsRequest {
            revision: Some(first.revision),
            command: original(),
        },
    )
    .unwrap();
    assert_eq!(retry, first);
    // A retry that merely returns focus preserves a pending local review.
    let shared = client
        .send(Share {
            app: id.clone(),
            selection: None,
        })
        .file
        .as_ref()
        .unwrap();
    assert!(shared.contains(&review.digest));
    for private in ["task_a", "host_a", "0123456789abcdef0123456789abcdef", &id] {
        assert!(!shared.contains(private));
    }
    client.edit(|view| view.layout = AppLayout::List);
    client.refused(original());
    client.send(DeleteApp { app: id });
    client.refused(original());
    assert!(client.seen.apps.is_empty());
    let distinct = target.replace("01234567", "81234567");
    let other = client.send(propose(mission, "reading", "Reading", &distinct));
    assert!(
        other
            .focus
            .as_ref()
            .is_some_and(|installed| !installed.is_empty())
    );
}

#[test]
fn damaged_data_or_an_unknown_schema_is_never_replaced() {
    let mut client = Client::new();
    client.create();
    let (path, _) = vapor_os::private_file::prepare_app_database(&client.root).unwrap();
    for change in [
        "PRAGMA user_version=2",
        "PRAGMA user_version=1; UPDATE library SET apps=x'ff'",
        "UPDATE library SET apps=x'5b5d'; DELETE FROM signer",
    ] {
        crate::sqlite_ffi::SqliteConn::open_observer(&path)
            .unwrap()
            .exec_batch(change)
            .unwrap();
        for _ in 0..2 {
            let error = execute(
                &client.root,
                AppsRequest {
                    revision: None,
                    command: List,
                },
            )
            .unwrap_err();
            assert!(!error.contains(client.root.to_str().unwrap()));
        }
    }
}

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    // spec[verify app.revision.proposal]
    #[test]
    fn changing_any_proposal_byte_breaks_verification(index in any::<usize>(), bit in 0u8..8) {
        let mut bytes = wire("proposal").as_bytes().to_vec();
        let at = index % bytes.len();
        bytes[at] ^= 1 << bit;
        if let Ok(file) = String::from_utf8(bytes) {
            prop_assert!(files::read(&file).is_err());
        }
    }

    #[test]
    fn arbitrary_source_has_no_implicit_actions(source in ".{0,512}") {
        let files::Incoming::Release(release) = files::read(wire("release")).unwrap() else {panic!()};
        if let Ok(def) = files::edit(&source, &release.definition) {
            prop_assert!(crate::portable_app::supported(&def));
            prop_assert_eq!(def.id, release.definition.id);
            prop_assert_eq!(def.version, release.definition.version);
        }
        let _ = files::read(&source);
    }

    #[test]
    fn selected_properties_copy_only_the_values_reviewed(name in "[A-Za-z]{1,8}", mask in 1u8..16) {
        let files::Incoming::Release(release) = files::read(wire("release")).unwrap() else {panic!()};
        let base = release.definition;
        let view = AppDefinition {name, item_label:"Novel".into(),layout:AppLayout::Cards,fields:vec![],..base.clone()};
        let keys: Vec<_> = [Name, ItemLabel, Layout, Fields].into_iter().enumerate()
            .filter_map(|(i,key)| (mask & (1<<i) != 0).then_some(key)).collect();
        let selected = files::Edits::between(&base,&view).selected(&keys).unwrap();
        let applied = selected.apply(base.clone());
        prop_assert_eq!(files::Edits::between(&base,&applied).properties(),keys);
        prop_assert_eq!(selected.apply(applied.clone()),applied);
    }
}

#[test]
fn stale_command_cannot_initialize_a_new_library_or_block_first_use() {
    let root = app_test_parent()
        .unwrap()
        .join(format!("vapor-library-{}", storage::id().unwrap()));
    let stale = AppsRequest {
        revision: Some(1),
        command: Create {
            name: "Stale".into(),
        },
    };
    assert!(execute(&root, stale).is_err());
    assert!(!root.exists());
    assert!(list(&root).apps.is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn history_is_bounded_even_after_repeated_restores() {
    let mut app = Stored::new(
        serde_json::from_str::<vapor_proto::portable_app::AppRelease>(wire("release"))
            .unwrap()
            .definition,
        None,
    )
    .unwrap();
    for n in 0..25 {
        let mut next = app.view.clone();
        next.name = format!("Design {n}");
        app.edit(next);
    }
    app.restore(19).unwrap();
    assert_eq!(app.view.name, "Design 4");
    assert!(app.restore(20).is_err());
}

// spec[verify app.revision.signed+3]
// spec[verify app.revision.proposal]
#[test]
fn native_signed_bytes_match_independent_ed25519_and_json_stringify_vectors() {
    use ring::signature::KeyPair;
    use sha2::{Digest, Sha256};
    // Generated offline with Node's crypto.sign(null, Buffer.from(JSON.stringify(body)), key).
    // Each expected hash covers the entire compact file, including its signature.
    let publisher = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
    let contributor = Ed25519KeyPair::from_seed_unchecked(&[99; 32]).unwrap();
    let files::Incoming::Release(example) = files::read(wire("release")).unwrap() else {
        panic!()
    };
    let mut release = files::release(
        &crate::hex_encode(publisher.public_key().as_ref()),
        example.definition,
    )
    .unwrap();
    files::sign(&mut release, &publisher).unwrap();
    assert_eq!(
        crate::hex_encode(&Sha256::digest(files::encode(&release).unwrap())),
        "57d63bd8b413166bc1c80f72a3c9268c8dc42e5b4c179f4f0887bc6df60bb27b"
    );
    let view = AppDefinition {
        name: "Été \"🎵\"".into(),
        item_label: "Piece".into(),
        layout: AppLayout::Cards,
        fields: vec![AppField::Url, AppField::Note],
        ..release.definition.clone()
    };
    let edits = files::Edits::between(&release.definition, &view);
    let proposal = files::Proposal::new(
        &crate::hex_encode(contributor.public_key().as_ref()),
        &release,
        edits,
    )
    .unwrap();
    let signed = proposal.sign(&contributor).unwrap();
    assert_eq!(
        crate::hex_encode(&Sha256::digest(&signed)),
        "0ef949f69bd9c09850b1296bb2d3ed7119b695e0b8a3ed96b83a6669122e8233"
    );
    let files::Incoming::Proposal(decoded) = files::read(&signed).unwrap() else {
        panic!()
    };
    assert_eq!(decoded.reviewed(&release).unwrap(), view);
}

#[test]
fn interrupted_initialization_can_resume_on_list_only() {
    for setup in [
        "",
        "PRAGMA journal_mode=WAL; BEGIN IMMEDIATE; CREATE TABLE signer(id INTEGER); ROLLBACK;",
    ] {
        let root = app_test_parent()
            .unwrap()
            .join(format!("vapor-library-{}", storage::id().unwrap()));
        let (path, _) = vapor_os::private_file::prepare_app_database(&root).unwrap();
        if !setup.is_empty() {
            crate::sqlite_ffi::SqliteConn::open_observer(&path)
                .unwrap()
                .exec_batch(setup)
                .unwrap();
        }
        let stale = AppsRequest {
            revision: Some(1),
            command: Create {
                name: "Stale".into(),
            },
        };
        let before = std::fs::read(&path).unwrap();
        assert!(execute(&root, stale).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let seen = list(&root);
        let mut client = Client { root, seen };
        assert!(client.seen.apps.is_empty());
        client.create();
        assert_eq!(list(&client.root).apps, client.seen.apps);
    }
}

#[test]
fn unversioned_foreign_or_previously_used_databases_are_never_initialized() {
    for setup in [
        "CREATE TABLE other(id INTEGER)",
        "CREATE TABLE other(id INTEGER); DROP TABLE other",
        "PRAGMA application_id=16",
        "PRAGMA user_version=2",
    ] {
        let root = app_test_parent()
            .unwrap()
            .join(format!("vapor-library-{}", storage::id().unwrap()));
        let (path, _) = vapor_os::private_file::prepare_app_database(&root).unwrap();
        crate::sqlite_ffi::SqliteConn::open_observer(&path)
            .unwrap()
            .exec_batch(setup)
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(
            execute(
                &root,
                AppsRequest {
                    revision: None,
                    command: List
                }
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn two_windows_can_refresh_an_initialized_library_while_the_other_closes() {
    let mut client = Client::new();
    client.send(Create {
        name: "Books".into(),
    });
    let initial = list(&client.root);
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let read = || {
            start.wait();
            for _ in 0..16 {
                assert_eq!(list(&client.root), initial);
            }
        };
        let second = scope.spawn(read);
        read();
        second.join().unwrap();
    });
}

#[test]
fn two_windows_can_open_a_new_library_together() {
    let root = app_test_parent()
        .unwrap()
        .join(format!("vapor-library-{}", storage::id().unwrap()));
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let start = || {
            barrier.wait();
            list(&root)
        };
        let other = scope.spawn(start);
        assert_eq!(start(), other.join().unwrap());
    });
    std::fs::remove_dir_all(root).unwrap();
}

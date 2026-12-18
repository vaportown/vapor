// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Native clients use one local app library. Paths come from the host.
pub use vapor_proto::local_apps::*;
pub use vapor_store::local_apps::execute;

/// Apple and Android call the same operations as the terminal. The path comes
/// from the client, never from an imported file. Run this off the UI thread.
// spec[impl app.native.local+3]
#[cfg(feature = "surface")]
#[uniffi::export]
pub fn native_apps(
    directory: String,
    request: String,
) -> Result<String, crate::bindings::SurfaceError> {
    use crate::bindings::SurfaceError;
    use std::path::Path;

    let root = Path::new(&directory);
    // Allow the full app file, JSON quoting, and the surrounding command.
    if !root.is_absolute() || request.len() > 64 * 1024 || !request.trim_start().starts_with('{') {
        return Err(SurfaceError::Invalid {
            message: "Invalid app request".into(),
        });
    }
    let action: AppsRequest =
        serde_json::from_str(&request).map_err(|_| SurfaceError::Invalid {
            message: "Invalid app request".into(),
        })?;
    let result = execute(root, action).map_err(|message| SurfaceError::Invalid { message })?;
    serde_json::to_string(&result).map_err(|_| SurfaceError::Unavailable {
        message: "Could not display your apps".into(),
    })
}

#[cfg(all(test, feature = "surface"))]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn send(
        root: &std::path::Path,
        revision: Option<u64>,
        command: Value,
    ) -> Result<AppsReply, String> {
        let input = json!({"revision":revision,"command":command});
        let output = native_apps(root.to_str().unwrap().to_owned(), input.to_string())
            .map_err(|e| e.to_string())?;
        Ok(serde_json::from_str(&output).unwrap())
    }

    #[test]
    fn invalid_native_messages_do_not_create_a_library() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("apps");
        for raw in [
            "{}".to_owned(),
            r#"[null,{"action":"list"}]"#.into(),
            r#"{"command":{"action":"list","action":"delete_app"}}"#.into(),
            r#"{"command":{"action":"list","path":"other"}}"#.into(),
            " ".repeat(65537),
        ] {
            assert!(native_apps(path.to_str().unwrap().into(), raw).is_err());
            assert!(!path.exists());
        }
        assert!(native_apps("apps".into(), r#"{"command":{"action":"list"}}"#.into()).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn a_reviewed_session_tab_creates_one_private_app_per_library() {
        let temp =
            tempfile::tempdir_in(vapor_store::local_apps::app_test_parent().unwrap()).unwrap();
        let a = temp.path().join("desktop");
        let b = temp.path().join("phone");
        let list = json!({"action":"list"});
        let create = json!({
            "action":"create_from_tab",
            "subject":{"host_id":"host_a","kind":"session","id":"task_a"},
            "tab_id":"reading", "title":"Reading",
            "target":"draft-v1.0123456789abcdef0123456789abcdef.cards.note-url-tag"
        });
        let first = send(&a, None, list.clone()).unwrap();
        for (key, value) in [("source", json!("file")), ("app", json!("imported"))] {
            let mut forged = create.clone();
            forged[key] = value;
            assert!(send(&a, Some(first.revision), forged).is_err());
        }
        let made = send(&a, Some(first.revision), create.clone()).unwrap();
        assert_eq!(made.revision, first.revision + 1);
        let app = &made.apps[0];
        assert_eq!(made.focus.as_ref(), Some(&app.id));
        assert!(app.mine && app.base.is_none() && app.items.is_empty() && app.history.is_empty());
        assert_eq!(app.view.name, "Reading");
        assert_eq!(app.view.item_label, "Item");
        assert_eq!(app.view.query, "items.list");
        assert_eq!(serde_json::to_value(app.view.layout).unwrap(), "cards");
        assert_eq!(
            serde_json::to_value(&app.view.fields).unwrap(),
            json!(["note", "url", "tag"])
        );
        assert!(send(&a, Some(first.revision), create.clone()).is_err());
        let fresh = send(&a, None, list.clone()).unwrap();
        assert_eq!(
            send(&a, Some(fresh.revision), create.clone()).unwrap(),
            made
        );
        let second = send(&b, None, list).unwrap();
        let other = send(&b, Some(second.revision), create).unwrap();
        assert_ne!(other.focus, made.focus);
        assert_ne!(other.apps[0].view.id, app.view.id);
    }

    #[test]
    fn mission_and_session_receipts_cannot_alias() {
        let temp =
            tempfile::tempdir_in(vapor_store::local_apps::app_test_parent().unwrap()).unwrap();
        let dir = temp.path().join("device");
        let first = send(&dir, None, json!({"action":"list"})).unwrap();
        let mut proposal = json!({
            "action":"create_from_tab",
            "subject":{"host_id":"host_a","kind":"mission","id":"review"},
            "tab_id":"library", "title":"Review reports",
            "target":"draft-v1.0123456789abcdef0123456789abcdef.author.note-author"
        });
        let created = send(&dir, Some(first.revision), proposal.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(created.apps[0].view.layout).unwrap(),
            "author"
        );
        proposal["subject"]["kind"] = json!("session");
        assert!(send(&dir, Some(created.revision), proposal).is_err());
        let current = send(&dir, None, json!({"action":"list"})).unwrap();
        assert_eq!(created.apps, current.apps);
        assert_eq!(created.revision, current.revision);
    }

    // spec[verify app.native.local+3]
    #[test]
    fn a_signed_file_takes_only_the_design_to_a_second_client() {
        let temp =
            tempfile::tempdir_in(vapor_store::local_apps::app_test_parent().unwrap()).unwrap();
        let a = temp.path().join("sender");
        let b = temp.path().join("recipient");
        let list = json!({"action":"list"});
        let first = send(&a, None, list.clone()).unwrap();
        let created = send(
            &a,
            Some(first.revision),
            json!({"action":"create","name":"Books"}),
        )
        .unwrap();
        let id = created.focus.unwrap();
        let add = json!({"action":"save_item","app":id,"values":{"title":"Private title"}});
        let saved = send(&a, Some(created.revision), add.clone()).unwrap();
        let preview = send(
            &a,
            Some(saved.revision),
            json!({"action":"preview_share","app":id}),
        )
        .unwrap();
        assert!(preview.file.is_none());
        let signed = send(&a, Some(saved.revision), json!({"action":"share","app":id})).unwrap();
        let file = signed.file.unwrap();
        assert!(!file.contains("Private title"));
        assert!(file.contains(&preview.review.unwrap().digest));
        let fresh = send(&b, None, list.clone()).unwrap();
        let seen = send(
            &b,
            Some(fresh.revision),
            json!({"action":"preview_open","file":file}),
        )
        .unwrap();
        assert!(seen.apps.is_empty());
        let opened = send(
            &b,
            Some(seen.revision),
            json!({"action":"open","file":file}),
        )
        .unwrap();
        assert_eq!(opened.apps[0].view.name, "Books");
        assert!(!opened.apps[0].mine && opened.apps[0].items.is_empty());
        assert!(send(&a, Some(created.revision), add).is_err());
        let persisted = send(&a, None, list).unwrap();
        assert_eq!(persisted.apps[0].items[0].values.title, "Private title");
    }
}

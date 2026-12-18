// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private receipt for the separate steps of creating an app and pinning it.
//! A failed panel write can be retried without adding a second installation.
use super::{Change, Library, Result, Stored, storage};
use sha2::{Digest, Sha256};
use vapor_os::rusqlite::{Connection, OptionalExtension, params};
use vapor_proto::local_apps::AppsReply;
use vapor_proto::panel::{
    Subject, Tab,
    design::{Design, installation_id},
};
use vapor_proto::portable_app::AppDefinition;

const INVALID: &str = "This app proposal is invalid. Ask for a new proposal.";
const CHANGED: &str = "This proposal was already used. Ask for a new proposal.";
const STORAGE: &str = "Could not save the app proposal. Check your app library.";

impl Library {
    pub(super) fn create_from_tab(
        &mut self,
        db: &Connection,
        subject: &Subject,
        tab_id: &str,
        title: &str,
        target: &str,
        reply: &mut AppsReply,
    ) -> Result<Change> {
        if !subject.valid() || !Tab::valid_id(tab_id) {
            return Err(INVALID);
        }
        let design = Design::parse(title, target).ok_or(INVALID)?;
        let binding = Sha256::digest(
            serde_json::to_vec(&("vapor-panel-app-v1", subject, tab_id, title, target))
                .map_err(|_| INVALID)?,
        );
        // Use the existing private library transaction. Older clients leave
        // this table untouched. Keep receipts even after an app is removed.
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS tab_receipts(
                nonce TEXT PRIMARY KEY, binding BLOB NOT NULL,
                installation TEXT NOT NULL UNIQUE, definition TEXT NOT NULL
             ) WITHOUT ROWID;",
        )
        .map_err(|_| STORAGE)?;
        let prior: Option<(Vec<u8>, String, String)> = db
            .query_row(
                "SELECT binding,installation,definition FROM tab_receipts WHERE nonce=?1",
                [design.nonce],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|_| STORAGE)?;
        let definition = |id| AppDefinition {
            format: "vapor-app-v1".into(),
            id,
            version: 1,
            name: title.to_owned(),
            item_label: "Item".into(),
            query: "items.list".into(),
            layout: design.layout,
            fields: design.fields,
        };
        if let Some((seen, installation, id)) = prior {
            if seen.as_slice() != &binding[..] || !installation_id(&installation) {
                return Err(CHANGED);
            }
            let app = &self.apps[self.index(&installation).map_err(|_| CHANGED)?];
            if !app.mine(&self.publisher) || app.view != definition(id) {
                return Err(CHANGED);
            }
            reply.focus = Some(installation);
            return Ok(Change::None);
        }
        let app = Stored::new(definition(format!("app-{}", storage::id()?)), None)?;
        db.execute(
            "INSERT INTO tab_receipts(nonce,binding,installation,definition) VALUES(?1,?2,?3,?4)",
            params![design.nonce, &binding[..], app.id, app.view.id],
        )
        .map_err(|_| STORAGE)?;
        self.add(app, reply)?;
        Ok(Change::Library)
    }
}

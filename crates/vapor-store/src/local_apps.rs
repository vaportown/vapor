// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Native app designs and private items. Only Share returns a signed file.
//! No definition can request execution, network access, or a device resource.

mod design;
mod files;
mod records;
mod review;
mod storage;

use std::path::Path;

use records::Stored;
use ring::signature::Ed25519KeyPair;
#[doc(hidden)]
pub use vapor_os::private_file::app_test_parent;
use vapor_os::rusqlite::Connection;
use vapor_proto::local_apps::{AppsCommand, AppsReply, AppsRequest};
use vapor_proto::portable_app::{AppDefinition, AppField, AppLayout};

const MAX_APPS: usize = 128;
type Result<T> = std::result::Result<T, &'static str>;

/// Perform one command in a dedicated, host-selected data folder. List gives
/// the revision needed by every other command. A preview reserves one exact
/// review at that revision. Another preview can replace it, so clients may
/// need to show a fresh preview before they can share or open the file.
// spec[impl app.native.local+3]
pub fn execute(directory: &Path, request: AppsRequest) -> std::result::Result<AppsReply, String> {
    storage::execute(directory, request).map_err(String::from)
}

enum Change {
    None,
    Library,
    Review,
}

struct Library {
    revision: u64,
    key: Ed25519KeyPair,
    publisher: String,
    review: Option<Vec<u8>>,
    apps: Vec<Stored>,
}

impl Library {
    fn index(&self, id: &str) -> Result<usize> {
        self.apps
            .iter()
            .position(|app| app.id == id)
            .ok_or("This app is missing. Reload your apps.")
    }

    fn add(&mut self, app: Stored, reply: &mut AppsReply) -> Result<()> {
        if self.apps.len() >= MAX_APPS {
            return Err("Your library holds up to 128 apps.");
        }
        reply.focus = Some(app.id.clone());
        self.apps.insert(0, app);
        Ok(())
    }

    fn run(
        &mut self,
        db: &Connection,
        command: AppsCommand,
        reply: &mut AppsReply,
    ) -> Result<Change> {
        use AppsCommand::*;
        match command {
            List => return Ok(Change::None),
            CreateFromTab {
                subject,
                tab_id,
                title,
                target,
            } => {
                return self.create_from_tab(db, &subject, &tab_id, &title, &target, reply);
            }
            Create { name } => {
                if !crate::portable_app::label(&name, 80) {
                    return Err("Enter an app name of up to 80 characters.");
                }
                let view = AppDefinition {
                    format: "vapor-app-v1".into(),
                    id: format!("app-{}", storage::id()?),
                    version: 1,
                    name,
                    item_label: "Item".into(),
                    query: "items.list".into(),
                    layout: AppLayout::List,
                    fields: vec![AppField::Note, AppField::Url, AppField::Date, AppField::Tag],
                };
                self.add(Stored::new(view, None)?, reply)
            }
            DeleteApp { app } => {
                self.apps.remove(self.index(&app)?);
                Ok(())
            }
            PreviewShare { app, selection } => {
                self.share(db, &app, selection.as_deref(), true, reply)
            }
            Share { app, selection } => self.share(db, &app, selection.as_deref(), false, reply),
            PreviewOpen { file } => self.open(db, &file, None, true, reply),
            Open { file, selection } => self.open(db, &file, selection.as_deref(), false, reply),
            Edit { app, source } => {
                let target = self.focus(app, reply)?;
                target.edit(files::edit(&source, &target.view)?);
                Ok(())
            }
            SaveItem { app, id, values } => self.focus(app, reply)?.save(id, values),
            Favorite { app, id, favorite } => {
                self.focus(app, reply)?.item(&id)?.favorite = favorite;
                Ok(())
            }
            DeleteItem { app, id } => self.focus(app, reply)?.remove(&id),
            Restore { app, index } => self.focus(app, reply)?.restore(index),
        }?;
        Ok(if reply.review.is_some() {
            Change::Review
        } else {
            Change::Library
        })
    }

    fn focus(&mut self, app: String, reply: &mut AppsReply) -> Result<&mut Stored> {
        let index = self.index(&app)?;
        reply.focus = Some(app);
        Ok(&mut self.apps[index])
    }
}

#[cfg(test)]
mod tests;

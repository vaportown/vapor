// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::files::{self, Edits, Incoming, Proposal, encode};
use super::{Library, Result, Stored, storage};
use sha2::{Digest, Sha256};
use vapor_os::rusqlite::Connection;
use vapor_proto::local_apps::{AppProperty, AppReview, AppReviewKind, AppsReply};
use vapor_proto::portable_app::{AppDefinition, AppRelease};

fn conflicts(
    base: &AppDefinition,
    local: &AppDefinition,
    next: &AppDefinition,
) -> Vec<AppProperty> {
    let mine = Edits::between(base, local).properties();
    let theirs = Edits::between(base, next).properties();
    Edits::between(local, next)
        .properties()
        .into_iter()
        .filter(|key| mine.contains(key) && theirs.contains(key))
        .collect()
}

impl Library {
    // Bind approval to direction, revision, the exact reviewed content, and the
    // share selection. An incoming suggestion allows a subset chosen in review.
    fn review(
        &mut self,
        preview: bool,
        review: AppReview,
        file: Option<&str>,
        selection: Option<&[AppProperty]>,
        reply: &mut AppsReply,
    ) -> Result<()> {
        let token = Sha256::digest(encode(&(self.revision, &review, file, selection))?).to_vec();
        reply.focus.clone_from(&review.app);
        if preview {
            self.review = Some(token);
            reply.review = Some(review);
        } else if self.review.as_ref() != Some(&token) {
            return Err("Review this app again before continuing.");
        }
        Ok(())
    }

    // spec[impl app.share.definition]
    pub fn share(
        &mut self,
        db: &Connection,
        id: &str,
        selection: Option<&[AppProperty]>,
        preview: bool,
        reply: &mut AppsReply,
    ) -> Result<()> {
        let index = self.index(id)?;
        let app = &self.apps[index];
        if let Some(selection) = selection {
            if app.mine(&self.publisher) {
                return Err("Share this design to publish your edits.");
            }
            let base = app.release.as_ref().ok_or("Open a published app first.")?;
            let edits = Edits::between(&base.definition, &app.view).selected(selection)?;
            let proposal = Proposal::new(&self.publisher, base, edits)?;
            let review = AppReview {
                kind: AppReviewKind::Suggest,
                app: Some(id.into()),
                publisher: self.publisher.clone(),
                digest: proposal.digest.clone(),
                definition: proposal.reviewed(base)?,
                changes: proposal.edits().properties(),
                conflicts: vec![],
            };
            self.review(preview, review, None, Some(selection), reply)?;
            if !preview {
                reply.file = Some(proposal.sign(&self.key)?);
            }
            return Ok(());
        }

        // A recipient forwards the original bytes. Only a changed owner design
        // gets a new version, and only after successful confirmation.
        let base = app.release.as_ref();
        let mut release = match base {
            Some(original) if !app.mine(&self.publisher) || original.definition == app.view => {
                original.clone()
            }
            _ => {
                let mut view = app.view.clone();
                if base.is_some() {
                    view.version = view
                        .version
                        .checked_add(1)
                        .ok_or("This app has reached its last version.")?;
                }
                files::release(&self.publisher, view)?
            }
        };
        storage::check_version(db, &release)?;
        let review = AppReview {
            kind: AppReviewKind::Share,
            app: Some(id.into()),
            publisher: release.publisher.clone(),
            digest: release.digest.clone(),
            definition: release.definition.clone(),
            changes: base
                .map(|b| Edits::between(&b.definition, &release.definition).properties())
                .unwrap_or_default(),
            conflicts: vec![],
        };
        self.review(preview, review, None, None, reply)?;
        if !preview {
            if release.signature.is_empty() {
                files::sign(&mut release, &self.key)?;
                storage::remember(db, &release)?;
                self.apps[index].view = release.definition.clone();
                self.apps[index].release = Some(release.clone());
            }
            reply.file = Some(encode(&release)?);
        }
        Ok(())
    }

    pub fn open(
        &mut self,
        db: &Connection,
        file: &str,
        selection: Option<&[AppProperty]>,
        preview: bool,
        reply: &mut AppsReply,
    ) -> Result<()> {
        match files::read(file)? {
            Incoming::Release(release) => {
                if selection.is_some() {
                    return Err("Choose changes only for a suggestion.");
                }
                storage::check_version(db, &release)?;
                let (review, index) = self.inspect(&release)?;
                self.review(preview, review, Some(file), None, reply)?;
                if !preview {
                    storage::remember(db, &release)?;
                    self.install(index, release, reply)?;
                }
            }
            Incoming::Proposal(proposal) => {
                let index = self
                    .apps
                    .iter()
                    .position(|a| {
                        a.mine(&self.publisher)
                            && a.release
                                .as_ref()
                                .is_some_and(|base| proposal.targets(base))
                    })
                    .ok_or("This suggestion needs the publisher’s copy of the same app version.")?;
                let app = &self.apps[index];
                let base = app
                    .release
                    .as_ref()
                    .ok_or("Open the published app first.")?;
                let proposed = proposal.reviewed(base)?;
                let overlaps = conflicts(&base.definition, &app.view, &proposed);
                let review = AppReview {
                    kind: AppReviewKind::Proposal,
                    app: Some(app.id.clone()),
                    publisher: proposal.contributor().into(),
                    digest: proposal.digest.clone(),
                    definition: proposed,
                    changes: proposal.edits().properties(),
                    conflicts: overlaps.clone(),
                };
                self.review(preview, review, Some(file), None, reply)?;
                if !preview {
                    let chosen = selection.unwrap_or_default();
                    let edits = proposal.edits().selected(chosen)?;
                    if chosen.iter().any(|key| overlaps.contains(key)) {
                        return Err(
                            "Keep your own edits or undo them before applying these changes.",
                        );
                    }
                    let app = &mut self.apps[index];
                    app.edit(edits.apply(app.view.clone()));
                }
            }
        }
        Ok(())
    }

    fn inspect(&self, release: &AppRelease) -> Result<(AppReview, Option<usize>)> {
        let mut review = AppReview {
            kind: AppReviewKind::Add,
            app: None,
            publisher: release.publisher.clone(),
            digest: release.digest.clone(),
            definition: release.definition.clone(),
            changes: vec![],
            conflicts: vec![],
        };
        for (i, app) in self.apps.iter().enumerate() {
            let Some(base) = &app.release else { continue };
            if base.publisher != release.publisher || base.definition.id != release.definition.id {
                continue;
            }
            if base.definition.version >= release.definition.version {
                return Err("You already have this version or a newer one.");
            }
            review.kind = AppReviewKind::Update;
            review.app = Some(app.id.clone());
            review.changes = Edits::between(&base.definition, &release.definition).properties();
            review.conflicts = conflicts(&base.definition, &app.view, &release.definition);
            return Ok((review, Some(i)));
        }
        Ok((review, None))
    }

    // spec[impl app.install.binding]
    fn install(
        &mut self,
        index: Option<usize>,
        release: AppRelease,
        reply: &mut AppsReply,
    ) -> Result<()> {
        if let Some(index) = index {
            let app = &mut self.apps[index];
            let base = app
                .release
                .as_ref()
                .ok_or("Open the published app first.")?;
            let local = Edits::between(&base.definition, &app.view);
            app.edit(local.apply(release.definition.clone()));
            app.release = Some(release);
            Ok(())
        } else {
            self.add(
                Stored::new(release.definition.clone(), Some(release))?,
                reply,
            )
        }
    }
}

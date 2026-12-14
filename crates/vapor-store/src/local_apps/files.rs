// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only a release and a selected set of edits can cross the file boundary.

use crate::hex_encode;
use crate::portable_app::{lowercase_hex, signing_input, supported, verify_release};
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vapor_proto::local_apps::AppProperty::{self, *};
use vapor_proto::portable_app::{AppDefinition, AppField, AppLayout, AppRelease, MAX_APP_BYTES};

use super::Result;

const INVALID: &str = "Choose a signed Vapor app file.";
const SELECTION: &str = "Choose one or more of the changes shown.";

pub fn encode<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| "Could not prepare this app.")
}

pub fn edit(source: &str, current: &AppDefinition) -> Result<AppDefinition> {
    if source.len() > MAX_APP_BYTES {
        return Err("Keep the design within 8,192 bytes.");
    }
    // Serde also decodes structs from positional arrays. Designs always
    // require named properties, even when pasted into the editor.
    if !source.trim_start().starts_with('{') {
        return Err("Enter a JSON object for this design.");
    }
    let next: AppDefinition =
        serde_json::from_str(source).map_err(|_| "Check the design’s JSON, layout, and fields.")?;
    if next.id != current.id || next.version != current.version {
        return Err("Keep the app ID and version unchanged.");
    }
    if !supported(&next) {
        return Err("Check the name, item label, and fields. Keep the format and query unchanged.");
    }
    Ok(next)
}

// spec[impl app.revision.signed+3]
pub fn release(publisher: &str, definition: AppDefinition) -> Result<AppRelease> {
    if !supported(&definition) {
        return Err("This design cannot be shared.");
    }
    let mut release = AppRelease {
        format: "vapor-app-release-v1".into(),
        publisher: publisher.into(),
        definition,
        reusable: true,
        digest: String::new(),
        signature: String::new(),
    };
    release.digest = hex_encode(&Sha256::digest(signing_input(&release)?));
    Ok(release)
}

pub fn sign(release: &mut AppRelease, key: &Ed25519KeyPair) -> Result<()> {
    release.signature = hex_encode(key.sign(&signing_input(release)?).as_ref());
    Ok(())
}

// The declaration order is the signed wire order.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Edits {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<AppLayout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fields: Option<Vec<AppField>>,
}

impl Edits {
    pub fn between(base: &AppDefinition, view: &AppDefinition) -> Self {
        Self {
            name: (base.name != view.name).then(|| view.name.clone()),
            item_label: (base.item_label != view.item_label).then(|| view.item_label.clone()),
            layout: (base.layout != view.layout).then_some(view.layout),
            fields: (base.fields != view.fields).then(|| view.fields.clone()),
        }
    }

    pub fn properties(&self) -> Vec<AppProperty> {
        [
            self.name.as_ref().map(|_| Name),
            self.item_label.as_ref().map(|_| ItemLabel),
            self.layout.map(|_| Layout),
            self.fields.as_ref().map(|_| Fields),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub fn selected(&self, selection: &[AppProperty]) -> Result<Self> {
        let keys = self.properties();
        if selection.is_empty()
            || selection.len() > keys.len()
            || selection
                .iter()
                .enumerate()
                .any(|(i, key)| !keys.contains(key) || selection[..i].contains(key))
        {
            return Err(SELECTION);
        }
        let mut selected = self.clone();
        if !selection.contains(&Name) {
            selected.name = None;
        }
        if !selection.contains(&ItemLabel) {
            selected.item_label = None;
        }
        if !selection.contains(&Layout) {
            selected.layout = None;
        }
        if !selection.contains(&Fields) {
            selected.fields = None;
        }
        Ok(selected)
    }

    pub fn apply(&self, mut view: AppDefinition) -> AppDefinition {
        if let Some(name) = &self.name {
            view.name.clone_from(name);
        }
        if let Some(label) = &self.item_label {
            view.item_label.clone_from(label);
        }
        if let Some(layout) = self.layout {
            view.layout = layout;
        }
        if let Some(fields) = &self.fields {
            view.fields.clone_from(fields);
        }
        view
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Base {
    publisher: String,
    id: String,
    version: u32,
    digest: String,
}

impl From<&AppRelease> for Base {
    fn from(release: &AppRelease) -> Self {
        Self {
            publisher: release.publisher.clone(),
            id: release.definition.id.clone(),
            version: release.definition.version,
            digest: release.digest.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    format: String,
    contributor: String,
    base: Base,
    edits: Edits,
}

#[derive(Serialize, Deserialize)]
pub struct Proposal {
    #[serde(flatten)]
    body: Body,
    pub digest: String,
    signature: String,
}

// spec[impl app.revision.proposal]
impl Proposal {
    pub fn new(contributor: &str, base: &AppRelease, edits: Edits) -> Result<Self> {
        let body = Body {
            format: "vapor-app-proposal-v1".into(),
            contributor: contributor.into(),
            base: base.into(),
            edits,
        };
        let digest = hex_encode(&Sha256::digest(encode(&body)?));
        Ok(Self {
            body,
            digest,
            signature: String::new(),
        })
    }

    pub fn sign(mut self, key: &Ed25519KeyPair) -> Result<String> {
        self.signature = hex_encode(key.sign(encode(&self.body)?.as_bytes()).as_ref());
        encode(&self)
    }

    pub fn targets(&self, release: &AppRelease) -> bool {
        self.body.base == Base::from(release)
    }

    pub fn contributor(&self) -> &str {
        &self.body.contributor
    }

    pub fn edits(&self) -> &Edits {
        &self.body.edits
    }

    pub fn reviewed(&self, base: &AppRelease) -> Result<AppDefinition> {
        let proposed = self.edits().apply(base.definition.clone());
        if !self.targets(base)
            || !supported(&proposed)
            || self.edits().properties().is_empty()
            || Edits::between(&base.definition, &proposed) != *self.edits()
        {
            return Err("This suggestion does not change this version of the app.");
        }
        Ok(proposed)
    }
}

pub enum Incoming {
    Release(AppRelease),
    Proposal(Proposal),
}

pub fn read(file: &str) -> Result<Incoming> {
    if file.len() > MAX_APP_BYTES {
        return Err("Choose an app file up to 8,192 bytes.");
    }
    if !file.starts_with(r#"{"format":"vapor-app-proposal-v1","#) {
        let verified = verify_release(file.as_bytes()).map_err(|_| INVALID)?;
        if !verified.release().reusable {
            return Err("The publisher does not allow copies of this app.");
        }
        return Ok(Incoming::Release(verified.release().clone()));
    }
    let proposal: Proposal = serde_json::from_str(file).map_err(|_| INVALID)?;
    // This exact round trip also rejects extra or duplicate keys, nulls, and
    // alternative spellings that could change what another client displays.
    if encode(&proposal)? != file || proposal.contributor() == proposal.body.base.publisher {
        return Err(INVALID);
    }
    let key = lowercase_hex(proposal.contributor(), 32).map_err(|_| INVALID)?;
    let sig = lowercase_hex(&proposal.signature, 64).map_err(|_| INVALID)?;
    let body = encode(&proposal.body)?;
    if proposal.digest != hex_encode(&Sha256::digest(&body)) {
        return Err(INVALID);
    }
    UnparsedPublicKey::new(&ED25519, key)
        .verify(body.as_bytes(), &sig)
        .map_err(|_| INVALID)?;
    Ok(Incoming::Proposal(proposal))
}

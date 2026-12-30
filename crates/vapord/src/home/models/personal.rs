// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [prompt.default] The subscription preferences, independent of the list of
//! models offered today and of the reviewed payer for each client.

use super::{DaemonState, ONE, Saved, file, read, saved, write_private_atomic};
use std::path::Path;
use vapor_core::choice;
use vapor_proto::ProviderKind;
use vapor_proto::home::{
    Client, DefaultEdit, Effort, Family, Home, HomeReply, Personal, Refusal, Target,
};
use vapor_proto::settings::Quality;
use vapor_providers::{connections, defaults};

const CHANGED: &str = "The choices changed. Review New sessions and try again.";
const HISTORY: &str = "Vapor couldn't save choices.json. Check the file and try again.";

fn provider(client: Client) -> Result<ProviderKind, String> {
    match client {
        Client::Claude => Ok(ProviderKind::Claude),
        Client::Codex => Ok(ProviderKind::Codex),
        Client::Antigravity => Ok(ProviderKind::Antigravity),
        Client::OpenCode => Err(CHANGED.into()),
    }
}

fn special(old: &Saved) -> bool {
    old.chosen
        && matches!(
            old.choices.default.target,
            Target::Mission | Target::Model(Family::Local)
        )
}

/// Keep each explicit setting in the file, filling in only missing preferences
/// from older versions. Never import a login, paid model, or recent choice.
fn inherit(state: &DaemonState, old: &Saved, p: &mut Personal) {
    if old.imported {
        return;
    }
    let chosen = &old.choices.default;
    let first = match chosen.target {
        Target::Model(f) if old.chosen && f.client() != Client::OpenCode => Some(f),
        _ => None,
    };
    if p.order.is_none() {
        p.home = p.home.or(first.map(Family::client));
    }
    for family in first.into_iter().chain(old.choices.models.iter().copied()) {
        let client = family.client();
        if client != Client::OpenCode
            && !p.problems.contains_key(&client)
            && !p.models.iter().any(|other| other.client() == client)
        {
            p.models.push(family);
        }
    }
    for (family, effort) in first
        .zip(chosen.effort)
        .into_iter()
        .chain(old.choices.efforts.iter().copied())
    {
        // An older screen copied the initial placeholder on the first
        // save, even on a computer without a single Claude login.
        if (family, effort) == (Family::Opus, Effort::Max)
            && !first
                .into_iter()
                .chain(old.choices.models.iter().copied())
                .any(|f| f.client() == Client::Claude)
        {
            continue;
        }
        if family.client() != Client::OpenCode
            && !p.efforts.iter().any(|(f, _)| *f == family)
            && (!p.ultra.contains(&family) || matches!(effort, Effort::Xhigh | Effort::Max))
        {
            p.efforts.push((family, effort));
        }
    }
    if let Some(f) = first
        && chosen.ultra
        && !p.ultra.contains(&f)
        && !p
            .efforts
            .iter()
            .any(|(model, level)| *model == f && !matches!(level, Effort::Xhigh | Effort::Max))
    {
        p.ultra.push(f);
    }
    p.quality = p.quality.or_else(|| crate::settings::legacy_quality(state));
}

fn persist(home: &Path, p: &Personal) -> Result<(), String> {
    defaults::save(
        home,
        p,
        (!p.revision.is_empty()).then_some(p.revision.as_str()),
    )
}

fn retire(state: &DaemonState, mut old: Saved, reset_home: bool) -> Result<(), String> {
    if old.imported && !reset_home {
        return Ok(());
    }
    let Some(file) = file(state) else {
        return Ok(());
    };
    old.imported = true;
    old.choices.models.clear();
    old.choices.efforts.clear();
    old.choices.personal = Personal::default();
    if reset_home || !special(&old) {
        old.chosen = false;
        old.choices.default = Home::empty().choices.default;
    }
    write_private_atomic(&file, &serde_json::to_vec(&old).map_err(|_| HISTORY)?)
        .map_err(|_| HISTORY.into())
}

/// Import once on daemon startup. Writing TOML first makes a retry after a
/// crash idempotent. Reading a screen or inspecting a folder writes nothing.
pub(crate) fn import(state: &DaemonState) -> Result<(), String> {
    let Some(home) = state.clients_home() else {
        return Ok(());
    };
    let _guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let old = super::load(state)
        .map_err(|_| "Vapor couldn't read choices.json. Check the file and try again.")?;
    if old.imported {
        return Ok(());
    }
    let mut legacy = Personal::default();
    inherit(state, &old, &mut legacy);
    if legacy == Personal::default() {
        return Ok(());
    }
    let original = defaults::read(&home)?.unwrap_or_default();
    let mut merged = original.clone();
    inherit(state, &old, &mut merged);
    if original != merged {
        persist(&home, &merged)?;
    }
    retire(state, old, false)
}

pub(super) fn current(state: &DaemonState) -> Saved {
    let mut old = saved(state);
    let result = state
        .clients_home()
        .map_or(Ok(None), |home| defaults::read(&home));
    let mut p = match result {
        Ok(p) => p.unwrap_or_default(),
        Err(why) => Personal {
            error: Some(why),
            ..Personal::default()
        },
    };
    if p.error.is_none() {
        inherit(state, &old, &mut p);
    }
    let keep = special(&old);
    let choices = &mut old.choices;
    choices.quality = p.quality.unwrap_or_default();
    choices.models.clone_from(&p.models);
    choices.models.sort_unstable();
    choices.efforts.clone_from(&p.efforts);
    if !keep {
        let client = p.subscription_order().clients()[0];
        let family = choice::first_model(choices, client);
        old.chosen = p.home.is_some() || p.order.is_some();
        choices.default.target = Target::Model(family);
        choices.default.effort = choices
            .efforts
            .iter()
            .find_map(|(f, e)| (*f == family).then_some(*e));
        choices.default.ultra = p.ultra.contains(&family);
    }
    choices.personal = p;
    old
}

fn check(home: &Path, revision: &str) -> Result<Personal, String> {
    let p = defaults::read(home)?.unwrap_or_default();
    if p.revision != revision {
        return Err(CHANGED.into());
    }
    Ok(p)
}

fn apply(state: &DaemonState, revision: &str, edit: DefaultEdit) -> Result<(), String> {
    let home = state.clients_home().ok_or(CHANGED)?;
    if matches!(
        edit,
        DefaultEdit::PaidFallback { .. } | DefaultEdit::WeeklyAllowance { .. }
    ) {
        if !matches!(edit, DefaultEdit::PaidFallback { enabled: false, .. }) {
            state.allow_subscriptions()?;
        }
        return vapor_providers::opencode::wallet::Wallet::for_home(&home)?
            .change(&edit)
            .map_err(Into::into);
    }
    let _guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = check(&home, revision)?;
    let old = super::load(state).map_err(|_| HISTORY)?;
    inherit(state, &old, &mut p);
    let mut reset_home = false;
    match edit {
        DefaultEdit::PaidFallback { .. } | DefaultEdit::WeeklyAllowance { .. } => unreachable!(),
        DefaultEdit::Connection {
            selection,
            previous,
            folder,
        } => {
            let provider = selection.source.provider();
            return connections::review_default(
                &home,
                provider,
                previous.as_ref(),
                Some(&selection),
                |catalog| {
                    check(&home, revision)?;
                    if let Some(folder) = folder.as_deref() {
                        let folder = Path::new(folder);
                        if !folder.is_absolute()
                            || vapor_providers::trail::profile_key(folder).is_none()
                            || connections::project_id(&catalog.projects, folder)?.is_some()
                        {
                            return Err(
                                "Choose a folder without a connection rule to set a default."
                                    .into(),
                            );
                        }
                    }
                    Ok(())
                },
            );
        }
        DefaultEdit::ForgetConnection { client, previous } => {
            return connections::review_default(
                &home,
                provider(client)?,
                Some(&previous),
                None,
                |_| check(&home, revision).map(|_| ()),
            );
        }
        DefaultEdit::Order { order } => {
            state.allow_subscriptions()?;
            p.home = None;
            p.order = Some(order);
            reset_home = special(&old);
        }
        DefaultEdit::Home { client } => {
            if let Some(client) = client {
                provider(client)?;
                let catalog = connections::read(&home)?;
                let connected = catalog
                    .connections
                    .iter()
                    .any(|b| Client::for_connection(&b.selection()) == client);
                if !connected
                    && (state.allow_subscriptions().is_err()
                        || !read(state).iter().any(|row| row.client == client))
                {
                    return Err(CHANGED.into());
                }
            }
            p.home = client;
            p.order = None;
            reset_home = special(&old);
        }
        DefaultEdit::Model {
            client,
            model,
            effort,
            ultra,
            previous,
        } => {
            state.allow_subscriptions()?;
            let provider = provider(client)?;
            let rows = read(state);
            let row = rows.iter().find(|r| r.client == client).ok_or(CHANGED)?;
            p.models.retain(|f| f.client() != client);
            if let Some(family) = model {
                let offer = row
                    .models
                    .iter()
                    .find(|m| m.family == family)
                    .ok_or(CHANGED)?;
                if family.client() != client
                    || effort.is_some_and(|level| !offer.efforts.contains(&level))
                    || ultra && !offer.efforts.contains(&Effort::Ultra)
                {
                    return Err(CHANGED.into());
                }
                p.models.push(family);
                if let Some(level) = effort {
                    p.efforts.retain(|(f, _)| *f != family);
                    p.efforts.push((family, level));
                    p.ultra.retain(|f| *f != family);
                }
                if ultra && !p.ultra.contains(&family) {
                    p.ultra.push(family);
                }
            } else if effort.is_some() || ultra {
                return Err(CHANGED.into());
            }
            return connections::review_default(
                &home,
                provider,
                previous.as_ref(),
                None,
                |catalog| {
                    catalog.allow_logins()?;
                    persist(&home, &p)?;
                    retire(state, old, false)
                },
            );
        }
        DefaultEdit::ResetEffort { family } => {
            state.allow_subscriptions()?;
            provider(family.client())?;
            p.efforts.retain(|(f, _)| *f != family);
            p.ultra.retain(|f| *f != family);
        }
        DefaultEdit::Effort { quality } => {
            state.allow_subscriptions()?;
            if p.quality.is_none()
                && quality == Quality::default()
                && p.error.is_none()
                && p.problems.is_empty()
            {
                return Ok(());
            }
            p.quality = Some(quality);
        }
    }
    persist(&home, &p)?;
    retire(state, old, reset_home)
}

pub(crate) async fn change_default(
    state: &DaemonState,
    revision: String,
    edit: DefaultEdit,
) -> super::Reply {
    let writer = state.clone();
    let result = crate::blocking::run(move || apply(&writer, &revision, edit)).await;
    result
        .map_err(|_| super::No::new(Refusal::Failed, HISTORY))?
        .map_err(|why| super::No::new(Refusal::Changed, why))?;
    super::super::touch(state);
    Ok(HomeReply::Done)
}

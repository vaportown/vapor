// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [prompt.models] The broker and OpenCode see the same offers. Choosing
//! one model never authorizes a second model on its own.

use super::{SessionPolicy, ask, confirm, effective_cloud_policy};
use vapor_providers::opencode::{
    allowance::Usd,
    routing::{Catalog, Offer},
};

/// Keep the launch model first. For every alternative the same tool policy
/// and retention guarantees must hold for the life of the client.
pub(super) fn alternatives<'a>(
    catalog: &'a Catalog,
    first: &Offer,
    funds: Usd,
    policy: SessionPolicy,
    explicit_auto: bool,
) -> Vec<&'a Offer> {
    catalog
        .reviewed()
        .filter(|other| {
            other.id != first.id
                && other.maximum <= funds
                && other.zdr == first.zdr
                && (!first.zdr || !first.strict_zdr || other.strict_zdr)
                && effective_cloud_policy(policy, other, explicit_auto) == policy
        })
        .collect()
}

pub(super) fn review(others: &[&Offer]) -> Result<Option<Vec<String>>, String> {
    if others.is_empty() {
        return Ok(confirm("Start in this folder? [y/N]")?.then(Vec::new));
    }
    let input = ask("Start in this folder? [y/N] · m to review more models for /models")?;
    match input
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "y" | "yes" => Ok(Some(Vec::new())),
        "m" => {
            eprintln!(
                "Switch with /models in OpenCode. Each model uses the same OpenRouter account."
            );
            eprintln!("USD per million input/output tokens · hold per request");
            for offer in others {
                eprintln!(
                    "  {}  {}/{}  {}",
                    offer.id,
                    offer.input.per_million(),
                    offer.output.per_million(),
                    offer.maximum.precise()
                );
            }
            let start = confirm("Start with the selected model and allow these switches? [y/N]")?;
            Ok(start.then(|| others.iter().map(|offer| offer.id.clone()).collect()))
        }
        _ => Ok(None),
    }
}

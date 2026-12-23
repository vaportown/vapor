// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Passes the permission menu on this session's screen to the daemon, and the person's
//! answer back. `crate::approvals::answers` checks and presses it.

use super::{DaemonEndpoint, VaporClient, http_request_async_with_auth};
use crate::approvals::answers::Answers;
use std::time::Duration;
use vapor_notify::menu::{Menu, PATH, Reply, Report};

const CONNECT: Duration = Duration::from_secs(1);
/// Longer than the daemon holds a report while it waits for the person.
const RETURN: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_secs(1);
/// An earlier daemon has no such route. An update can replace it while this session runs.
const EARLIER: Duration = Duration::from_secs(60);

pub(super) async fn watch(
    client: VaporClient,
    endpoint: DaemonEndpoint,
    session: String,
    instance: String,
    answers: Answers,
) {
    let mut offers = answers.subscribe();
    let home = std::env::var("HOME").ok();
    // The last menu that the fixed rules read. It goes out again and again.
    let mut read: Option<Menu> = None;
    // Whether the daemon may still list a menu of this session.
    let mut listed = false;
    loop {
        let (offer, took) = {
            let now = offers.borrow_and_update();
            (now.menu.clone(), now.took)
        };
        let menu = match offer {
            Some(offer) if read.as_ref().is_none_or(|menu| menu.id != offer.id) => {
                read = tokio::select! {
                    biased;
                    _ = offers.changed() => continue,
                    menu = offer.menu(answers.clone(), home.clone()) => Some(menu),
                };
                read.clone()
            }
            Some(_) => read.clone(),
            None => None,
        };
        let report = Report {
            session_id: session.clone(),
            instance: instance.clone(),
            menu,
            took,
        };
        if report.menu.is_none() && report.took.is_none() && !listed {
            // This task holds a sender too, so the channel stays open.
            let _ = offers.changed().await;
            continue;
        }
        listed |= report.menu.is_some();
        let generation = client.reports.wrapper_generation();
        let posted = tokio::select! {
            // A reply that is here already may hold the answer.
            biased;
            posted = post(&client, &endpoint, &report) => posted,
            // The screen moved on. The daemon hears of it at once.
            _ = offers.changed() => continue,
        };
        match posted {
            Ok(reply) => {
                listed = report.menu.is_some();
                if let Some(took) = report.took {
                    answers.told(took);
                }
                if let Some(answer) = reply.answer {
                    answers.give(answer);
                }
            }
            Err(wait) => client.reports.wait_for_wrapper(generation, wait).await,
        }
    }
}

/// Sends one report. When that fails, says how long to wait before the next.
async fn post(
    client: &VaporClient,
    endpoint: &DaemonEndpoint,
    report: &Report,
) -> Result<Reply, Duration> {
    let token = client
        .reports
        .session_approval_token(&report.session_id)
        .await
        .ok_or(RETRY)?;
    let body = serde_json::to_vec(report).map_err(|_| RETRY)?;
    let response = http_request_async_with_auth(
        endpoint,
        "POST",
        PATH,
        Some(&body),
        Some(&token),
        CONNECT,
        RETURN,
    )
    .await
    .map_err(|_| RETRY)?;
    match response.status {
        200 => serde_json::from_slice(&response.body).map_err(|_| RETRY),
        404 => Err(EARLIER),
        _ => Err(RETRY),
    }
}

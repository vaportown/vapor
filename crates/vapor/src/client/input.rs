// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Deliver a local person’s correction or reply through this wrapper only.

use super::{IO_TIMEOUT, VaporClient};

impl VaporClient {
    /// A person's reply is claimed once by the enrolled wrapper. Never ask
    /// for it with a session, cloud or person token, even after a restart.
    pub(crate) async fn receive_input(
        &self,
        mut presence: vapor_proto::session_input::ReceiveInput,
        channel: Option<&crate::steering::Channel>,
        current: impl Fn() -> bool,
    ) -> Option<vapor_proto::InboxMessage> {
        use vapor_proto::{selection_effects::request_id, session_input};
        if !self
            .endpoint
            .as_ref()
            .is_some_and(|ep| ep.is_local() && !ep.is_tls())
        {
            return None;
        }
        let generation = self.reports.wrapper_generation();
        let token = self.reports.input_token(&presence.session_id).await?;
        let turn = if let Some(channel) = channel
            && !presence.idle
            && self.reports.steering().await
            && current()
        {
            channel.active().await.filter(|_| current())
        } else {
            None
        };
        presence.steer_turn = turn.as_ref().map(crate::steering::Turn::token);
        let body = serde_json::to_vec(&presence).ok()?;
        let (status, bytes) = self
            .v2_send(
                "POST",
                "/v2/session-input/receive",
                Some(&body),
                Some(&token),
                IO_TIMEOUT,
            )
            .await
            .ok()?;
        if status != 200
            || (!presence.idle && turn.is_none())
            || bytes.len() > 4096
            || self.reports.wrapper_generation() != generation
        {
            return None;
        }
        let answer = serde_json::from_slice::<session_input::ClaimedInput>(&bytes).ok()?;
        if !request_id(&answer.request_id)
            || answer.instance != presence.instance
            || answer.binding != presence.binding
            || answer.steer_turn != presence.steer_turn
        {
            return None;
        }
        let id = format!("{}{}", session_input::INBOX_REF, answer.request_id);
        if let Some(turn) = turn {
            use vapor_proto::selection_effects::WrapperObservation;
            let observation = turn
                .steer(&answer.text, || {
                    self.reports.wrapper_generation() == generation && current()
                })
                .await;
            let outcome = match observation {
                WrapperObservation::Untyped => crate::autopilot::INBOX_REFUSED,
                WrapperObservation::Submitted => vapor_proto::InboxSettle::SENT,
                WrapperObservation::Uncertain => crate::autopilot::INBOX_UNCONFIRMED,
            };
            let _ = self.settle_inbox(&presence.session_id, &id, outcome).await;
            return None;
        }
        let mut message = vapor_proto::InboxMessage::simple(id, answer.text);
        message.selection_binding = Some(answer.binding);
        Some(message)
    }
}

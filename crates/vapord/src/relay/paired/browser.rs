// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One signed-in phone and one selected host. Only the Browser can open the
//! envelope. Nothing here is callable through a daemon route or an agent RPC.

use super::{DaemonState, RelayConfig, same_link};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};
use vapor_os::browser_channel;
use vapor_proto::session_views::paired::{PairedSessionAudience, device_identifier};

const MAX_INPUT: usize = 8192;
pub(in crate::relay) const KIND: &str = "browser_view_request";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::relay) struct Request {
    #[serde(rename = "type")]
    kind: String,
    request_id: String,
    authority: PairedSessionAudience,
    envelope: String,
}

// This is the entire interface to the native process. Neither a path, a URL,
// a credential, nor a method name can be supplied by the remote caller.
#[derive(Serialize)]
struct Packet<'a> {
    account_id: &'a str,
    host_id: &'a str,
    host_device_id: &'a str,
    device_id: &'a str,
    envelope: &'a str,
}

#[derive(Serialize)]
struct Reply<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    request_id: &'a str,
    envelope: Option<String>,
}

impl Request {
    pub(in crate::relay) fn decode(text: &str, host: &str) -> Option<Self> {
        if text.len() > browser_channel::MAX_REQUEST {
            return None;
        }
        let request: Self = serde_json::from_str(text).ok()?;
        if request.kind != KIND
            || !device_identifier(&request.request_id)
            || !request.authority.valid_for_browser()
            || request.authority.host_id != host
            || request.envelope.is_empty()
            || request.envelope.len() > MAX_INPUT.div_ceil(3) * 4
            || STANDARD.decode(&request.envelope).ok()?.len() > MAX_INPUT
        {
            return None;
        }
        Some(request)
    }

    fn packet(&self) -> Option<Vec<u8>> {
        let auth = &self.authority;
        serde_json::to_vec(&Packet {
            account_id: &auth.account_id,
            host_id: &auth.host_id,
            host_device_id: &auth.host_device_id,
            device_id: &auth.device_id,
            envelope: &self.envelope,
        })
        .ok()
    }

    pub(in crate::relay) async fn answer(
        self,
        state: &DaemonState,
        cfg: &RelayConfig,
    ) -> Option<String> {
        self.forward(state, cfg, async |home, bytes| {
            browser_channel::exchange(&home, &bytes).await.ok()
        })
        .await
    }

    // spec[impl view.remote.stills-sealed] The caller keeps at most one
    // exchange alive per host socket. Recheck local sign-in on both sides.
    async fn forward(
        &self,
        state: &DaemonState,
        cfg: &RelayConfig,
        exchange: impl AsyncFnOnce(PathBuf, Vec<u8>) -> Option<Vec<u8>>,
    ) -> Option<String> {
        let registered = async || {
            let (state, cfg) = (state.clone(), cfg.clone());
            let device = self.authority.host_device_id.clone();
            crate::blocking::run(move || same_link(&state, &cfg, Some(&device)))
                .await
                .unwrap_or(false)
        };
        let deliver = async {
            if !registered().await {
                return None;
            }
            let bytes = exchange(state.effective_home_dir(), self.packet()?).await?;
            if !(1..=browser_channel::MAX_REPLY).contains(&bytes.len()) || !registered().await {
                return None;
            }
            Some(STANDARD.encode(bytes))
        };
        let envelope = tokio::time::timeout(Duration::from_secs(4), deliver)
            .await
            .ok()
            .flatten();
        serde_json::to_string(&Reply {
            kind: "browser_view_reply",
            request_id: &self.request_id,
            envelope,
        })
        .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::cloud_config_path;
    use proptest::prelude::*;
    use serde_json::{Value, json};
    use vapor_core::RoutingPolicy;
    use vapor_proto::{HostId, session_views::paired::BROWSER_VIEW_FEATURE};

    fn fixture() -> Value {
        serde_json::from_str(include_str!(
            "../../../../vapor-proto/fixtures/browser-view-v1.json"
        ))
        .unwrap()
    }

    fn request() -> Request {
        Request::decode(&fixture()["request"].to_string(), "mac1").unwrap()
    }

    fn setup() -> (tempfile::TempDir, DaemonState, RelayConfig) {
        let home = tempfile::tempdir().unwrap();
        let path = cloud_config_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            json!({
                "relay_url": "https://vapor.town", "token": "fixture",
                "host_id": "mac1", "device_id": "host-token"
            })
            .to_string(),
        )
        .unwrap();
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(home.path().to_owned())
            .with_host_id(HostId("mac1".into()));
        let cfg = RelayConfig {
            relay_url: "https://vapor.town".into(),
            token: "fixture".into(),
            host_id: "mac1".into(),
            host_name: "Mac".into(),
        };
        (home, state, cfg)
    }

    // spec[verify view.remote.stills-sealed] Shared worker fixture, one private packet,
    // no remote choice of file, method, command, host, or callback URL.
    #[tokio::test]
    async fn relay_round_trip_exposes_only_the_paired_context_and_envelope() {
        let (home, state, cfg) = setup();
        let expected = fixture();
        assert_eq!(expected["feature"], BROWSER_VIEW_FEATURE);
        let reply = request()
            .forward(&state, &cfg, async |dir, packet| {
                assert_eq!(dir, home.path());
                assert_eq!(
                    serde_json::from_slice::<Value>(&packet).unwrap(),
                    json!({
                        "account_id":"user", "host_id":"mac1","host_device_id":"host-token",
                        "device_id":"phone-token", "envelope":expected["input"]["envelope"]
                    })
                );
                Some(vec![1, 2, 3, 4, 5, 63])
            })
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&reply).unwrap(),
            expected["reply"]
        );

        let mut changed = request();
        changed.authority.host_device_id = "replacement".to_string();
        let refused = changed
            .forward(&state, &cfg, async |_, _| panic!("unbound host"))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&refused).unwrap()["envelope"],
            Value::Null
        );
        let signed_out = request()
            .forward(&state, &cfg, async |dir, _| {
                std::fs::remove_file(cloud_config_path(&dir)).unwrap();
                Some(vec![1])
            })
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&signed_out).unwrap()["envelope"],
            Value::Null
        );
        assert!(
            !super::super::features(&state, &cfg)
                .await
                .contains(&BROWSER_VIEW_FEATURE)
        );
    }

    #[test]
    fn rejects_wrong_audience_cross_host_self_requests_and_extra_fields() {
        let wire = fixture()["request"].clone();
        assert!(Request::decode(&wire.to_string(), "another").is_none());
        assert!(super::super::Request::decode(Some(KIND), &wire.to_string()).is_none());
        for (field, value) in [
            ("issuer", "https://other.test"),
            ("audience", "vapor.sessions.paired.v1"),
            ("device_id", "host-token"),
            ("host_device_id", ""),
            ("account_id", "a/b"),
        ] {
            let mut bad = wire.clone();
            bad["authority"][field] = json!(value);
            assert!(Request::decode(&bad.to_string(), "mac1").is_none());
        }
        for (field, value) in [
            ("type", "rpc_request"),
            ("request_id", ""),
            ("path", "x"),
            ("envelope", ""),
            ("envelope", "AB=="),
            ("envelope", "AA"),
        ] {
            let mut bad = wire.clone();
            bad[field] = json!(value);
            assert!(Request::decode(&bad.to_string(), "mac1").is_none());
        }
        for size in [MAX_INPUT - 1, MAX_INPUT, MAX_INPUT + 1] {
            let mut candidate = wire.clone();
            candidate["envelope"] = json!(STANDARD.encode(vec![255; size]));
            assert_eq!(
                Request::decode(&candidate.to_string(), "mac1").is_some(),
                size <= MAX_INPUT
            );
        }
    }

    proptest! {
        #[test]
        fn carrier_keeps_the_exact_opaque_bytes(bytes in prop::collection::vec(any::<u8>(),1..300)) {
            let mut wire = fixture()["request"].clone();
            wire["envelope"] = json!(STANDARD.encode(&bytes));
            let input = Request::decode(&wire.to_string(), "mac1").unwrap();
            let packet:Value = serde_json::from_slice(&input.packet().unwrap()).unwrap();
            prop_assert_eq!(STANDARD.decode(packet["envelope"].as_str().unwrap()).unwrap(), bytes);
        }
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! [sessions.chapters] One completed exchange. No project, tools, retries,
//! or interactive client. A live quote precedes the host's final permission.

use super::super::{Account, assist, profile_path};
use super::*;
use vapor_providers::{
    digest::{self as chapter, Attempt, Input},
    opencode::routing,
};

const MODEL: &str = "deepseek/deepseek-v4-flash";
const RELEASE: &str = "deepseek/deepseek-v4-flash-20260423";
const PROVIDER: &str = "cohere/fp8";
const INPUT: u64 = 65_536;
const OUTPUT: u64 = 1_536;
const UNAVAILABLE: &str = "capacity";

fn quote(data: &Value, max_microfuel: u64) -> Option<Offer> {
    let mut matching = data["data"]
        .as_array()?
        .iter()
        .filter(|row| row["model_id"] == MODEL && row["tag"] == PROVIDER);
    let row = matching.next()?;
    if matching.next().is_some()
        || row["name"] != format!("Cohere | {RELEASE}")
        || row["safety_retention"] != false
        || row["status"] != 0
        || row["context_length"].as_u64()? < INPUT + OUTPUT
        || row["max_completion_tokens"].as_u64()? < OUTPUT
        || !["max_tokens", "response_format"].iter().all(|key| {
            row["supported_parameters"]
                .as_array()
                .is_some_and(|p| p.iter().any(|v| v == key))
        })
    {
        return None;
    }
    let mut pricing = row["pricing"].clone();
    if let Some(discount) = pricing.as_object_mut()?.remove("discount")
        && discount != 0
    {
        return None;
    }
    let (input, output) = routing::ceilings(&pricing)?;
    if input > Usd::charge(&json!("0.00000007"))? || output > Usd::charge(&json!("0.00000014"))? {
        return None;
    }
    let maximum = input.times(INPUT)?.plus(output.times(OUTPUT)?)?;
    (maximum.microfuel() <= max_microfuel).then(|| Offer {
        id: MODEL.into(),
        canonical: RELEASE.into(),
        input,
        output,
        maximum,
    })
}

/// A successful check holds the OpenCode wallet until the owner of
/// this value either cancels or submits one authorized summary.
pub struct SummaryRoute {
    wallet: Wallet,
    exclusive: FileLock,
    login: Login,
    router: Router,
    usage: Usage,
    balance: Option<Balance>,
    offer: Offer,
}

impl SummaryRoute {
    pub async fn prepare(max_microfuel: u64) -> Option<Self> {
        let account = Account {
            wallet: assist::inspect_wallet(&profile_path().ok()?).ok()?,
            router: Router::OpenRouter,
        };
        account.wallet.snapshot().ok()?.limit?;
        let login = account.load().ok()??;
        timeout(
            Duration::from_secs(15),
            Self::check(account.wallet, account.router, login, max_microfuel),
        )
        .await
        .ok()?
    }

    pub(super) async fn check(
        wallet: Wallet,
        router: Router,
        login: Login,
        max_microfuel: u64,
    ) -> Option<Self> {
        let exclusive = wallet.exclusive().ok()?;
        let ledger = wallet.read().ok()?;
        ready(&ledger, login.id()).ok()?;
        ledger.limit?;
        let (usage, balance, data) = tokio::try_join!(
            router.usage(&login),
            router.balance(&login),
            router.zdr(&login)
        )
        .ok()?;
        let offer = quote(&data, max_microfuel)?;
        if available(&ledger, usage, balance) < offer.maximum {
            return None;
        }
        Some(Self {
            wallet,
            exclusive,
            router,
            login,
            usage,
            balance,
            offer,
        })
    }

    fn reserve(self) -> Result<(Router, Login, Debit), &'static str> {
        let Self {
            wallet,
            exclusive,
            router,
            login,
            usage,
            balance,
            offer,
        } = self;
        let number = wallet.update(|ledger| {
            ready(ledger, login.id())?;
            ledger.limit.ok_or(EXHAUSTED)?;
            let funds = available(ledger, usage, balance);
            let number = ledger.reserve(
                login.id(),
                MODEL,
                offer.maximum,
                funds,
                usage.weekly,
                now()?,
            )?;
            ledger.hold(number)?.canonical = Some(RELEASE.into());
            Ok(number)
        })?;
        Ok((
            router,
            login,
            Debit {
                wallet,
                number,
                offer,
                _exclusive: exclusive,
            },
        ))
    }

    /// Call only after reserving the same excerpt against the summary budget.
    pub async fn write(self, input: &Input<'_>) -> Result<(Attempt, u64), &'static str> {
        let prompt = chapter::prompt(input).map_err(|_| "unqualified")?;
        // Allow a token per byte of the complete prompt plus the chat template.
        if prompt.len() as u64 + 2048 > INPUT {
            return Err("unqualified");
        }
        let mut provider = self.offer.provider();
        provider["only"] = json!([PROVIDER]);
        provider["data_collection"] = json!("deny");
        provider["zdr"] = json!(true);
        let bytes = serde_json::to_vec(&json!({
            "model":MODEL,"provider":provider,"stream":true,"max_tokens":OUTPUT,
            "response_format":{"type":"json_object"},
            "messages":[{"role":"user","content":prompt}]
        }))
        .map_err(|_| "unqualified")?;
        let (router, login, debit) = self.reserve().map_err(|_| UNAVAILABLE)?;
        let result = router
            .chat(&login, bytes.into())
            .await
            .map_err(|_| "usage")?;
        let status = result.status();
        if status != StatusCode::OK {
            if matches!(
                status.as_u16(),
                400 | 401 | 402 | 403 | 404 | 413 | 422 | 429
            ) {
                debit
                    .wallet
                    .update(|l| l.reject(debit.number))
                    .map_err(|_| "usage")?;
                return Err(UNAVAILABLE);
            }
            return Err("usage");
        }
        if !result
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
        {
            return Err("usage");
        }
        let body = result.into_body();
        timeout(Duration::from_secs(60), receive(body, &debit, input))
            .await
            .map_err(|_| "usage")?
    }
}

async fn receive(
    mut body: Incoming,
    debit: &Debit,
    input: &Input<'_>,
) -> Result<(Attempt, u64), &'static str> {
    let mut stream = Stream::default();
    let mut answer = String::new();
    let mut usage = None;
    let mut stopped = false;
    let mut remaining = 512 * 1024_usize;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| "usage")?.into_data() else {
            continue;
        };
        remaining = remaining.checked_sub(data.len()).ok_or("usage")?;
        let new = stream.generation.is_none();
        let events = stream.push(&data, &debit.offer);
        if new && let Some(id) = stream.generation.as_deref() {
            debit.generation(id).map_err(|_| "usage")?;
        }
        for event in events.map_err(|_| "usage")? {
            let choice = &event["choices"][0];
            if let Some(text) = choice["delta"]["content"].as_str() {
                answer.push_str(text);
            }
            stopped |= choice["finish_reason"] == "stop";
            let read = &event["usage"];
            if let (Some(i), Some(o)) = (
                read["prompt_tokens"].as_u64(),
                read["completion_tokens"].as_u64(),
            ) && (1..=INPUT).contains(&i)
                && (1..=OUTPUT).contains(&o)
            {
                usage = Some(chapter::Usage {
                    input_tokens: i,
                    output_tokens: o,
                    cache_read_input_tokens: 0,
                    cache_creation_input_tokens: 0,
                    cache_creation: None,
                });
            }
        }
    }
    let cost = stream.receipt().ok_or("usage")?.microfuel();
    debit.settle(&stream).map_err(|_| "usage")?;
    let (digest, turn_only) = if stopped {
        chapter::parse_answer(&answer, input)
    } else {
        (None, None)
    };
    Ok((
        Attempt {
            usage,
            digest,
            turn_only,
        },
        cost,
    ))
}

#[cfg(test)]
pub(super) fn listing() -> Value {
    json!({"data":[{"name":format!("Cohere | {RELEASE}"), "model_id":MODEL,"tag":PROVIDER,
        "safety_retention":false,"status":0,"context_length":1048576,"max_completion_tokens":131072,
        "supported_parameters":["max_tokens","response_format"],
        "pricing":{"prompt":"0.00000007","completion":"0.00000014","discount":0}}]})
}

#[test]
fn a_changed_price_route_or_retention_policy_cannot_spend() {
    let exact = quote(&listing(), 2_000_000).unwrap().maximum.microfuel();
    assert_eq!(exact, 480_256);
    assert!(quote(&listing(), exact - 1).is_none());
    for (field, change) in [
        ("safety_retention", json!(true)),
        ("safety_retention", Value::Null),
        ("tag", json!("other")),
        ("status", json!(-1)),
        ("supported_parameters", json!([])),
        (
            "pricing",
            json!({"prompt":"0.00000008","completion":"0.00000014"}),
        ),
        (
            "pricing",
            json!({"prompt":"0.00000007","completion":"0.00000014","request":1}),
        ),
    ] {
        let mut data = listing();
        data["data"][0][field] = change;
        assert!(quote(&data, 2_000_000).is_none(), "{field}");
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Usage requests for logins paused in an earlier release and work waiting for a reset.

use super::DEFAULT_HOLD_REASON;
use super::{Change, Changed, act, changes, read};
use crate::claude_login::{settle, tell};
use crate::home::{No, sessions};
use crate::resets::{YES, item};
use crate::state::DaemonState;
use vapor_core::usage_outlook::{clock, login_name};
use vapor_events::Timestamp;
use vapor_notify::{Content, Reason};
use vapor_proto::home::{LoginAct, Outlook, Secs};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord};
use vapor_providers::model_cache::client;
use vapor_store::VaporStore;

/// What the key of a login's item begins with. Its ID follows.
const HELD: &str = "usage-held:";
const PROVIDER_HOLD: &str = "usage-provider-hold:";
pub(in crate::home) const SIGN_IN: &str = "usage-sign-in:";
/// The key of the one item for everything that waits.
const EMPTY: &str = "usage-empty";
/// A shorter wait needs nobody.
const LONG: Secs = 3 * 3_600;
/// In basis points, the minimum room to suggest resuming a login.
const ROOM: u16 = 1_000;

struct Item {
    key: String,
    content: Content,
    /// An answer from before is about something else.
    since: Secs,
}

/// Brings these items up to date after a pass over the logins, or after a change of one.
pub(crate) fn refresh(state: &DaemonState) {
    if state.allow_subscriptions().is_err() {
        return;
    }
    let state = state.clone();
    let files = state.clone();
    crate::spawn_background(async move { super::files::look(&files).await });
    crate::spawn_background(crate::blocking::run(move || {
        if let Err(error) = look(&state, DaemonState::now_secs()) {
            eprintln!("vapord: could not bring the queue's items about usage up to date: {error}");
        }
    }));
}

fn look(state: &DaemonState, now: Secs) -> Result<(), String> {
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let mut open = db.home_queue(state.notifications().recovering_results())?;
    // A snapshot from before a turn failed cannot clear its sign-in request.
    let Some(logins) = state.logins_now(now) else {
        return Ok(());
    };
    for row in &open {
        if let Some(id) = row.key.strip_prefix(PROVIDER_HOLD)
            && !logins
                .iter()
                .any(|login| login.id.0 == id && vapor_providers::interrupted::account_held(login))
        {
            settle(state, &row.key);
        }
        if let Some(id) = row.key.strip_prefix(SIGN_IN)
            && logins
                .iter()
                .find(|login| login.id.0 == id)
                .is_none_or(|login| {
                    *vapor_core::lease::provider_readiness(login) == AccountReadiness::Ready
                })
        {
            settle(state, &row.key);
        }
    }
    open.retain(|row| row.key == EMPTY || row.key.starts_with(HELD));
    let changes = changes(state);
    let mut items = Vec::new();
    for login in &logins {
        items.extend(held(login, &logins, changes.get(&login.id), now));
    }
    let told = open.iter().any(|row| row.key == EMPTY);
    items.extend(empty(state, &logins, told, now));
    for row in &open {
        if !items.iter().any(|item| item.key == row.key) {
            settle(state, &row.key);
        }
    }
    for item in items {
        if !answered_before(&db, &item, now)? {
            tell(state, &item.key, item.content);
        }
    }
    Ok(())
}

pub(in crate::home) fn name(login: &AccountRecord, all: &[AccountRecord]) -> String {
    let others = all
        .iter()
        .filter(|other| other.id != login.id && other.provider == login.provider)
        .map(AccountRecord::display_name);
    login_name(client(login.provider), login.display_name(), others)
}

/// [usage.actions] Only an older version could write this pause. Its event can
/// have expired. Offer recovery without guessing why it was set or lifting it.
fn held(
    login: &AccountRecord,
    all: &[AccountRecord],
    change: Option<&Change>,
    now: Secs,
) -> Option<Item> {
    let AccountReadiness::Held { reason } = &login.readiness else {
        return None;
    };
    let usage = login.usage.as_ref()?;
    let since = change
        .filter(|c| c.what == Changed::Held)
        .map_or(0, |c| c.at);
    if usage.observed_at_secs <= since || vapor_core::ranking::left_at(login, now)? < ROOM {
        return None;
    }
    let mut body = "An earlier release paused this login. Resume lets Vapor use it for new sessions and automatic switches.".to_owned();
    if !reason.trim().is_empty() && reason != DEFAULT_HOLD_REASON {
        body.push_str(&format!(
            " The reason was “{}”.",
            reason.trim().trim_end_matches('.')
        ));
    }
    let title = format!("{} is paused. Resume this login?", name(login, all));
    Some(Item {
        key: format!("{HELD}{}", login.id.0),
        content: item(Some(&login.id), title, body, Some("Resume")),
        since,
    })
}

fn moment(at: Secs, now: Secs) -> String {
    // The clocks can change between this reading and the reset.
    let local = |t: Secs| {
        let offset = vapor_os::terminal::utc_offset(t).unwrap_or(0);
        t.saturating_add_signed(i64::from(offset))
    };
    clock(local(at), local(now), 0)
}

/// One item covers all the work that waits. It stays until a manager can run.
fn empty(state: &DaemonState, logins: &[AccountRecord], told: bool, now: Secs) -> Option<Item> {
    let active = crate::missions::any_active(state);
    if !active && !sessions::any_waits(state) {
        return None;
    }
    let Outlook::Empty { resets, to_claim } = read(state).outlook else {
        return None;
    };
    let super::ManagerRoom::Empty { until: managers } =
        super::room_for_manager(logins, state.host_id(), &[], true, 0, now, None)
    else {
        return None;
    };
    let sessions = resets?;
    let until = managers
        .filter(|at| active && *at < sessions)
        .unwrap_or(sessions);
    if !told && until < now + LONG {
        return None;
    }
    let sooner = match to_claim {
        0 => "add a login",
        _ => "claim a free reset",
    };
    let (title, wait) = if until < sessions {
        (
            "No login has room".to_owned(),
            format!(
                "Missions resume {} and sessions resume {}.",
                moment(until, now),
                moment(sessions, now)
            ),
        )
    } else {
        (
            format!("No login has room until {}", moment(until, now)),
            "Sessions and missions wait, and go on by themselves then.".to_owned(),
        )
    };
    let body = format!("{wait} To go on sooner, {sooner} on the usage page.");
    let mut content = item(None, title, body, None);
    if let Some(request) = &mut content.request {
        request.expires = Some(Timestamp::from_secs(until));
    }
    Some(Item {
        key: EMPTY.into(),
        content,
        since: 0,
    })
}

/// Whether the person has answered this already, for the same hold or until the same reset.
fn answered_before(db: &VaporStore, item: &Item, now: Secs) -> Result<bool, String> {
    let Some(last) = db.newest_notification(&item.key)? else {
        return Ok(false);
    };
    let ends = last.content.request.and_then(|request| request.expires);
    let answered = last
        .life
        .resolution
        .is_some_and(|end| end.reason == Reason::Answered);
    Ok(answered
        && last.life.opened >= Timestamp::from_secs(item.since)
        && ends.is_none_or(|at| at > Timestamp::from_secs(now)))
}

/// What to do about a login that is signed in and has no access to Claude Code.
const NO_ACCESS: &str = "The plan ended or isn't paid, the organization took the seat away, or it \
                         doesn't allow Claude Code. Check the plan at \
                         https://claude.ai/settings/billing, or ask an owner of the organization.";

/// Only the provider can lift this restriction. Keep its appeal link and
/// give the person no renewal or reset action.
pub(crate) fn provider_held(state: &DaemonState, login: &AccountRecord, reason: &str) {
    settle(state, &format!("{SIGN_IN}{}", login.id.0));
    let (title, body) = if reason == vapor_providers::interrupted::CLAUDE_NO_ACCESS {
        ("This login can't use Claude Code".into(), NO_ACCESS)
    } else {
        let name = client(login.provider).name();
        (format!("{name} account on hold"), reason)
    };
    let mut notice = item(Some(&login.id), title, body.to_owned(), None);
    notice.need = vapor_notify::Need::Error;
    tell(state, &format!("{PROVIDER_HOLD}{}", login.id.0), notice);
}

/// Only a turn interrupted by this login opens the request. A later
/// probe can close it, but cannot reopen a dismissed request.
pub(crate) fn sign_in_needed(state: &DaemonState, login: &AccountRecord) {
    let mut ask = item(
        Some(&login.id),
        format!("Sign in to {} again", client(login.provider).name()),
        "The sign-in expired during a turn.".into(),
        Some("Sign in"),
    );
    ask.need = vapor_notify::Need::Auth;
    tell(state, &format!("{SIGN_IN}{}", login.id.0), ask);
}

/// The person answered an item.
pub(crate) fn answered(state: &DaemonState, key: &str, action: &str) {
    super::files::answered(state, key, action);
    if action != YES {
        return;
    }
    if let Some(id) = key.strip_prefix(SIGN_IN) {
        let (state, id) = (state.clone(), AccountId(id.to_owned()));
        crate::spawn_background(async move {
            if let Err(No(_, why)) = act(&state, id.0.clone(), LoginAct::SignIn).await {
                eprintln!("vapord: {why}");
                if let Some(login) = state.account(&id).await
                    && *vapor_core::lease::provider_readiness(&login) != AccountReadiness::Ready
                {
                    sign_in_needed(&state, &login);
                }
            }
        });
        return;
    }
    let Some(id) = key.strip_prefix(HELD) else {
        return;
    };
    let (state, id) = (state.clone(), id.to_owned());
    crate::spawn_background(async move {
        if let Err(No(_, why)) = act(&state, id.clone(), LoginAct::Resume).await {
            eprintln!("vapord: could not take {id} off hold: {why}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::needs;
    use crate::home::sessions::tests::task;
    use crate::home::usage::lock;
    use crate::home::usage::tests::login;
    use std::collections::BTreeMap;
    use std::time::Duration;
    use vapor_core::ranking::hold_readiness;
    use vapor_proto::home::{Given, Reply};
    use vapor_proto::{AttentionKind, BasisPoints, QuotaWindow, TaskAttention, UsageSnapshot};

    const HOUR: Secs = 3_600;
    const DAY: Secs = 24 * HOUR;

    /// Percent used of the week.
    fn week(read: Secs, used: u8, resets: Secs) -> UsageSnapshot {
        UsageSnapshot {
            observed_at_secs: read,
            weekly: Some(QuotaWindow {
                used: BasisPoints::from_percent(used),
                resets_at_secs: Some(resets),
                window_secs: 7 * DAY,
            }),
            ..Default::default()
        }
    }

    fn with(usage: UsageSnapshot) -> AccountRecord {
        AccountRecord {
            usage: Some(usage),
            ..login("codex:work", 0, 0)
        }
    }

    fn change(at: Secs) -> Change {
        Change {
            what: Changed::Held,
            by: None,
            at,
        }
    }

    fn texts(state: &DaemonState) -> Vec<String> {
        let needs = needs::read(state).into_iter();
        needs.map(|need| need.text).collect()
    }

    async fn answer(state: &DaemonState, action: &str) {
        let need = needs::read(state).remove(0);
        let given = Given::One(action.into());
        let done = needs::answer(state, need.id, need.seen, given).await;
        done.ok().unwrap();
    }

    #[tokio::test]
    async fn a_claude_appeal_leaves_the_queue_when_the_login_works_again() {
        use vapor_providers::interrupted::{CLAUDE_ACCOUNT_HELD, CLAUDE_NO_ACCESS};
        let held = ["Claude account on hold", CLAUDE_ACCOUNT_HELD];
        leaves_when_it_works_again(CLAUDE_ACCOUNT_HELD, &held).await;
        // Its plan, its seat, or its organization: a sign-in helps with none of them.
        let without = [
            "This login can't use Claude Code",
            "plan ended or isn't paid",
            "took the seat away",
            "doesn't allow Claude Code",
            "https://claude.ai/settings/billing, or ask an owner of the organization",
        ];
        leaves_when_it_works_again(CLAUDE_NO_ACCESS, &without).await;
    }

    async fn leaves_when_it_works_again(reason: &str, says: &[&str]) {
        let state = DaemonState::new(Default::default(), None, None);
        let row = AccountRecord {
            provider: vapor_proto::ProviderKind::Claude,
            readiness: AccountReadiness::Limited {
                resets_at_secs: None,
                reason: reason.into(),
            },
            usage: None,
            ..login("claude:work", 0, 0)
        };
        state.upsert_account(row.clone()).await.unwrap();
        provider_held(&state, &row, reason);
        look(&state, DaemonState::now_secs()).unwrap();
        let open = texts(&state);
        assert_eq!(open.len(), 1);
        for words in says {
            assert!(open[0].contains(words), "{words}: {}", open[0]);
        }
        assert!(!open[0].to_lowercase().contains("sign"), "{}", open[0]);
        state
            .ledger()
            .write()
            .await
            .observe_account_readiness(&row.id, AccountReadiness::Ready)
            .unwrap();
        look(&state, DaemonState::now_secs()).unwrap();
        assert!(texts(&state).is_empty());
    }

    #[tokio::test]
    async fn a_deactivated_codex_account_gets_one_notice_without_a_sign_in_action() {
        let reason = "Your account has been deactivated. https://help.openai.com/";
        check_login_item(
            login("codex:work", 0, 0),
            reason,
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: reason.into(),
            },
        )
        .await;
    }

    #[tokio::test]
    async fn an_expired_codex_sign_in_opens_one_item_until_the_login_returns() {
        check_login_item(
            login("codex:work", 0, 0),
            vapor_providers::interrupted::CODEX_SIGN_IN_EXPIRED,
            vapor_providers::onboarding::signed_out_of_codex(),
        )
        .await;
    }

    #[tokio::test]
    async fn a_blocked_antigravity_login_gets_one_appeal_without_a_sign_in_action() {
        let reason = "Your account is blocked due to a Terms of Service violation. https://forms.gle/ExampleAppeal";
        check_login_item(
            AccountRecord {
                provider: vapor_proto::ProviderKind::Antigravity,
                ..login("antigravity:local", 0, 0)
            },
            reason,
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: reason.into(),
            },
        )
        .await;
    }

    #[tokio::test]
    async fn an_expired_antigravity_sign_in_opens_one_item_until_the_login_returns() {
        check_login_item(
            AccountRecord {
                provider: vapor_proto::ProviderKind::Antigravity,
                ..login("antigravity:local", 0, 0)
            },
            vapor_providers::interrupted::ANTIGRAVITY_SIGN_IN_EXPIRED,
            AccountReadiness::SignedOut,
        )
        .await;
    }

    async fn check_login_item(
        mut original: AccountRecord,
        reason: &str,
        expected: AccountReadiness,
    ) {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        original.usage = Some(week(now, 10, now + DAY));
        let id = &original.id;
        state.upsert_account(original.clone()).await.unwrap();
        let lease = state
            .acquire_lease(vapor_proto::AcquireLeaseRequest {
                session_id: vapor_proto::SessionId("session".into()),
                host_id: state.host_id().clone(),
                provider: original.provider,
                tier: vapor_proto::ModelTier::Standard,
                exclude_accounts: vec![],
                allow_model_fallback: false,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 60,
            })
            .await
            .unwrap()
            .unwrap();
        let report = async |session: &vapor_proto::SessionId| {
            state
                .note_limit_seen(session, id, original.provider, reason)
                .await
                .unwrap();
        };
        report(&vapor_proto::SessionId("other".into())).await;
        assert!(texts(&state).is_empty());
        let held = vapor_providers::interrupted::provider_hold(original.provider, reason);
        for _ in 0..2 {
            report(&lease.session_id).await;
            look(&state, now).unwrap();
            let row = state.account(id).await.unwrap();
            assert_eq!(row.readiness, expected);
            assert_eq!(row.usage, original.usage);
            assert_eq!(texts(&state).len(), 1);
            let need = needs::read(&state).remove(0);
            let Reply::One { answers } = need.reply else {
                panic!("missing login actions")
            };
            if held {
                assert!(need.text.contains(reason));
                assert!(!crate::auto_claim::unattended_allowed(&row));
                assert_eq!(answers.len(), 1);
                assert_eq!(answers[0].label, "Dismiss");
            } else {
                assert_eq!(answers[0].label, "Sign in");
            }
        }
        if held {
            state
                .ledger()
                .write()
                .await
                .observe_account_readiness(id, AccountReadiness::Ready)
                .unwrap();
        } else {
            state.upsert_account(original).await.unwrap();
        }
        look(&state, now).unwrap();
        assert!(texts(&state).is_empty());
    }

    // [usage.actions] A login can outlive the event that recorded the pause.
    #[tokio::test]
    async fn a_full_login_can_ask_to_resume_after_the_log_rolls_over() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let mut row = with(week(now, 100, now + HOUR));
        row.readiness = hold_readiness("a review".into(), None);
        state.upsert_account(row.clone()).await.unwrap();
        look(&state, now).unwrap();
        assert!(texts(&state).is_empty());
        row.usage = Some(week(now + DAY, 0, now + 7 * DAY));
        state.upsert_account(row.clone()).await.unwrap();
        assert!(changes(&state).is_empty());
        look(&state, now + DAY).unwrap();
        assert_eq!(texts(&state).len(), 1);
        assert!(texts(&state)[0].contains("a review"));
        assert_eq!(
            state.account(&row.id).await.unwrap().readiness,
            row.readiness
        );
    }

    // [usage.actions]
    #[tokio::test(start_paused = true)]
    async fn a_login_that_has_room_again_asks_once_to_come_off_hold() {
        let state = DaemonState::new(Default::default(), None, None);
        let (now, id) = (DaemonState::now_secs(), login("codex:work", 0, 0).id);
        // It was full when it was put on hold, and has been read again since.
        let hold = async |at, read, usage| {
            let held = BTreeMap::from([(id.clone(), change(at))]);
            *lock(&state.usage_notes().changed) = Some(held);
            state
                .upsert_account(with(week(read, usage, read + 6 * DAY)))
                .await
                .unwrap();
            let reason = DEFAULT_HOLD_REASON.into();
            state.hold_account(&id, reason).await.unwrap();
        };
        let asks = "Codex work is paused. Resume this login?\n\
                    An earlier release paused this login. Resume lets Vapor use it for new sessions and automatic switches.";
        hold(now - DAY, now - HOUR, 4).await;
        for _ in 0..2 {
            look(&state, now).unwrap();
            assert_eq!(texts(&state), [asks]);
            assert_eq!(needs::read(&state)[0].from, "Codex work");
        }
        answer(&state, "dismiss").await;
        look(&state, now).unwrap();
        assert!(texts(&state).is_empty(), "the person said no for this hold");

        // The next hold is another question, which ends when the login is full again.
        hold(now + DAY, now + 2 * DAY, 0).await;
        look(&state, now + 2 * DAY).unwrap();
        let need = needs::read(&state).remove(0);
        let Reply::One { answers } = need.reply else {
            panic!("no answers")
        };
        let labels: Vec<_> = answers.iter().map(|answer| &answer.label).collect();
        assert_eq!(labels, ["Resume", "Dismiss"]);
        hold(now + DAY, now + 2 * DAY, 100).await;
        look(&state, now + 2 * DAY).unwrap();
        assert!(texts(&state).is_empty());

        hold(now + DAY, now + 2 * DAY, 0).await;
        look(&state, now + 2 * DAY).unwrap();
        answer(&state, YES).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let row = state.account(&id).await.unwrap();
        assert_eq!(row.readiness, AccountReadiness::Ready);
    }

    // Trial 64. [usage.actions]
    #[tokio::test]
    async fn the_queue_names_a_held_login_like_its_usage_row() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let mut row = with(week(now, 4, now + 6 * DAY));
        row.provider = vapor_proto::ProviderKind::Antigravity;
        row.id.0 = "antigravity:ana-example".into();
        row.label = "ana@example.test".into();
        row.readiness = hold_readiness(DEFAULT_HOLD_REASON.into(), None);
        state.upsert_account(row.clone()).await.unwrap();
        let check = |names: &[&str]| {
            look(&state, now).unwrap();
            let needs = needs::read(&state);
            let mut shown = Vec::new();
            for need in &needs {
                assert!(need.text.starts_with(&format!("{} is paused.", need.from)));
                shown.push(need.from.as_str());
            }
            shown.sort_unstable();
            assert_eq!(shown, names);
        };
        check(&["Antigravity ana"]);
        row.id.0 = "antigravity:other".into();
        row.label = "ana@example.org".into();
        state.upsert_account(row).await.unwrap();
        check(&[
            "Antigravity ana@example.org",
            "Antigravity ana@example.test",
        ]);
    }

    #[test]
    fn recovery_waits_for_room_and_skips_pauses_with_an_end_time() {
        let now = 1_800_000_000;
        let mut login = with(week(now, 10, now + DAY));
        let ask =
            |login: &AccountRecord| held(login, &[], Some(&change(now - HOUR)), now).is_some();
        assert!(!ask(&login));
        login.readiness = hold_readiness("travel".into(), Some(now + HOUR));
        assert!(!ask(&login));
        login.readiness = hold_readiness("travel".into(), None);
        assert!(ask(&login));
        login.usage.as_mut().unwrap().five_hour = Some(QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: Some(now + HOUR),
            window_secs: 5 * HOUR,
        });
        assert!(!ask(&login));
        login.usage = Some(week(now - DAY, 10, now + DAY));
        assert!(!ask(&login));
        // A passed reset alone doesn't confirm that the login has room.
        login.usage = Some(week(now - 60, 100, now - 30));
        assert!(!ask(&login));
        // Some logins report a five-hour limit alone.
        login.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            five_hour: Some(QuotaWindow {
                used: BasisPoints::ZERO,
                resets_at_secs: Some(now + HOUR),
                window_secs: 5 * HOUR,
            }),
            ..Default::default()
        });
        assert!(ask(&login));
    }

    // Finding 4. [missions.wait] [missions.reserve]
    #[tokio::test]
    async fn a_manager_can_work_while_sessions_wait_for_the_last_hour() {
        let state = DaemonState::new(Default::default(), None, None);
        // Opening the store restores mission activity from the empty database.
        state.vapor_store().unwrap();
        let now = DaemonState::now_secs();
        state.mission_memory().note(true, 0);
        let reset = now + 4 * HOUR;
        let mut usage = week(now - 60, 95, reset);
        usage.five_hour = Some(QuotaWindow {
            used: BasisPoints::from_percent(20),
            resets_at_secs: Some(reset),
            window_secs: 5 * HOUR,
        });
        state.upsert_account(with(usage)).await.unwrap();
        look(&state, now).unwrap();
        assert!(texts(&state).is_empty());
        let shown = read(&state);
        assert_eq!(shown.logins[0].state, vapor_proto::home::LoginState::Kept);
        assert_eq!(shown.logins[0].windows[0].left, 5);
        assert!(
            matches!(shown.outlook, Outlook::Depleted { resets: Some(at), .. }
            if at == reset - HOUR)
        );

        state
            .upsert_account(with(week(now, 100, reset)))
            .await
            .unwrap();
        look(&state, now).unwrap();
        assert!(texts(&state).iter().any(|s| s.contains("missions wait")));

        let mut other = login("codex:other", 0, 0);
        for (usage, waits) in [(None, true), (Some(week(now, 10, reset)), false)] {
            other.usage = usage;
            state.upsert_account(other.clone()).await.unwrap();
            look(&state, now).unwrap();
            // Until its first reading, each token of the new login may cost money.
            assert_ne!(texts(&state).is_empty(), waits);
        }
    }

    // Finding 4. [missions.wait] [missions.reserve]
    #[tokio::test]
    async fn a_reset_can_let_managers_resume_before_sessions() {
        let state = DaemonState::new(Default::default(), None, None);
        state.vapor_store().unwrap();
        state.mission_memory().note(true, 0);
        let now = DaemonState::now_secs();
        let managers = now + 4 * HOUR;
        let sessions = now + 8 * HOUR;
        let mut usage = week(now, 92, sessions + HOUR);
        usage.five_hour = Some(QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: Some(managers),
            window_secs: 5 * HOUR,
        });
        state.upsert_account(with(usage)).await.unwrap();
        look(&state, now).unwrap();
        assert_eq!(
            read(&state).outlook,
            Outlook::Empty {
                resets: Some(sessions),
                to_claim: 0,
            }
        );
        let queue = texts(&state);
        assert_eq!(queue.len(), 1);
        assert!(queue[0].contains(&format!("Missions resume {}", moment(managers, now))));
        assert!(queue[0].contains(&format!("sessions resume {}", moment(sessions, now))));
    }

    // Trial 64. [missions.wait]
    #[test]
    fn the_wait_names_the_day_only_when_it_isnt_today() {
        // Wednesday, 16 December 2026, at 11:38am on the local clock.
        let local: Secs = 1_797_519_600 - DAY - 4 * HOUR + 38 * 60;
        let offset = vapor_os::terminal::utc_offset(local).unwrap_or(0);
        let at = local.saturating_add_signed(-i64::from(offset));
        assert_eq!(moment(at, at - 4 * HOUR), "11:38am");
        assert_eq!(moment(at, at - 60), "11:38am");
        assert_eq!(moment(at, at - DAY), "Wed 11:38am");
        assert_eq!(moment(at, at - 8 * DAY), "16 Dec");
    }

    /// One item speaks for the sessions that go on by themselves, and only for those.
    #[tokio::test]
    async fn a_session_that_keeps_its_login_stays_in_the_queue_while_no_login_has_room() {
        let state = DaemonState::new(Default::default(), None, None);
        let now = DaemonState::now_secs();
        let mut row = with(week(now, 100, now + 2 * HOUR));
        row.id.0 = "codex:a".into();
        state.upsert_account(row).await.unwrap();
        look(&state, now).unwrap();
        let kept = format!("Usage limit reached. {}", vapor_proto::KEPT_BY_TEXT);
        for (id, message) in [("waits", "Usage limit reached."), ("kept", kept.as_str())] {
            let mut task = task(id);
            task.attention = Some(TaskAttention {
                kind: AttentionKind::Limit,
                message: message.into(),
                since_secs: 1,
            });
            state.hold_tasks().upsert(task.clone());
            crate::notifications_v2::session_changed(&state, &task);
        }
        assert_eq!(texts(&state), [kept]);
    }

    // [missions.wait]
    #[tokio::test]
    async fn one_item_says_that_no_login_has_room_for_hours() {
        check_wait_notice(DaemonState::new(Default::default(), None, None)).await;
    }

    // [missions.wait] Suppressing the individual waits must leave their
    // shared explanation visible, even while a result cannot be read.
    #[tokio::test]
    async fn an_unreadable_result_does_not_hide_the_wait_notice() {
        let (_dir, state) = needs::tests::unreadable_result();
        check_wait_notice(state).await;
    }

    async fn check_wait_notice(state: DaemonState) {
        let now = DaemonState::now_secs();
        let set = async |id: &str, used, resets| {
            let mut row = with(week(now, used, now + resets));
            row.id.0 = id.into();
            state.upsert_account(row).await.unwrap();
            look(&state, now).unwrap();
        };
        set("codex:a", 100, 5 * HOUR).await;
        assert!(texts(&state).is_empty(), "nothing waits");
        for id in ["one", "two"] {
            let mut task = task(id);
            task.attention = Some(TaskAttention {
                kind: AttentionKind::Limit,
                message: "Usage limit reached".into(),
                since_secs: 1,
            });
            state.hold_tasks().upsert(task.clone());
            crate::notifications_v2::session_changed(&state, &task);
        }
        set("codex:a", 100, 2 * HOUR).await;
        assert!(texts(&state).is_empty(), "two hours need nobody");

        let says = |resets| {
            format!(
                "No login has room until {}\nSessions and missions wait, and go on by \
                 themselves then. To go on sooner, add a login on the usage page.",
                moment(now + resets, now)
            )
        };
        set("codex:a", 100, 5 * HOUR).await;
        assert_eq!(texts(&state), [says(5 * HOUR)]);
        // The words stay true until a login has room.
        set("codex:a", 100, 2 * HOUR).await;
        assert_eq!(texts(&state), [says(2 * HOUR)]);
        set("codex:a", 100, 5 * HOUR).await;
        answer(&state, "dismiss").await;
        set("codex:a", 100, 4 * HOUR).await;
        assert!(texts(&state).is_empty(), "the person knows");

        // Something else than usage keeps these two from going on.
        set("codex:b", 10, 5 * DAY).await;
        assert_eq!(texts(&state), ["Usage limit reached"; 2]);
    }
}

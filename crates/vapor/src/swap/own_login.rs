// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Resume the interrupted turn in the editor that still owns the conversation.

use super::*;
use vapor_core::order::{CLAIM_SECS, Door, Login};
use vapor_proto::{BasisPoints, LimitKind, QuotaWindow};
use vapor_providers::at_limit::describe;

const FIVE_HOURS: u64 = 5 * 60 * 60;
const WEEK: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Copy)]
enum WaitFor {
    Usage,
    // The first pool snapshot can still predate the wrapper's report.
    Unavailable,
    Restored,
}

#[derive(Clone)]
pub(super) struct OwnWait {
    account: AccountId,
    /// The limit cut off a turn, which goes on once the login has room.
    pub(super) turn: bool,
    waiting_for: WaitFor,
    refused: u64,
    /// The limit that the client named.
    pub(super) limit: Option<LimitKind>,
    /// The free resets that the session asked for since then. The worker that asks can outlive
    /// the refusal.
    claims: Arc<Mutex<BTreeMap<AccountId, Claim>>>,
    /// When the client said that the limit ends.
    ends: Option<u64>,
    /// The same, until a later reading knows better.
    reset: Option<u64>,
    after: Option<Instant>,
    available: bool,
    blocked: bool,
    pub(super) ready_since: Option<Instant>,
}

/// A free reset that the session asked for.
#[derive(Clone, Copy)]
pub(super) struct Claim {
    /// What the daemon said to it, once it did.
    answer: Option<ClaimResetStatus>,
    /// Another claim would do no more before this time.
    again: u64,
}

impl OwnWait {
    pub(super) fn new(
        login: &AccountRecord,
        refused: u64,
        reset: Option<u64>,
        failures: usize,
    ) -> Self {
        Self {
            account: login.id.clone(),
            turn: true,
            waiting_for: WaitFor::Usage,
            refused,
            limit: None,
            claims: Arc::default(),
            ends: reset,
            // A second refusal needs a newer reading even after the displayed reset.
            reset: reset.filter(|_| failures == 0),
            after: delay(failures).map(|delay| Instant::now() + delay),
            available: false,
            blocked: false,
            ready_since: None,
        }
    }

    pub(super) fn require_recovery(&mut self) {
        self.waiting_for = WaitFor::Unavailable;
        self.reset = None;
    }

    /// The person can take the session over before the daemon answers.
    pub(super) fn note_claim(&self, login: &AccountId, answer: Option<ClaimResetStatus>) {
        let wait = match answer {
            None | Some(ClaimResetStatus::Restored | ClaimResetStatus::Submitted) => CLAIM_SECS,
            // Each question has the daemon read the login anew.
            Some(_) => 30 * 60,
        };
        let again = now_secs() + wait;
        let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.insert(login.clone(), Claim { answer, again });
    }

    /// The last claim on this login, for as long as another one would do no more.
    pub(super) fn claim_of(&self, login: &AccountId, now: u64) -> Option<Claim> {
        let claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.get(login).copied().filter(|claim| now < claim.again)
    }

    /// What the daemon said to a claim on the session's own login a moment ago.
    fn own_claim(&self, now: u64) -> Option<ClaimResetStatus> {
        self.claim_of(&self.account, now)?.answer
    }

    /// Whether Vapor has just claimed the free reset of the session's own login.
    pub(super) fn claimed(&self) -> bool {
        let done = [ClaimResetStatus::Restored, ClaimResetStatus::Submitted];
        let answer = self.own_claim(now_secs());
        answer.is_some_and(|answer| done.contains(&answer))
    }

    /// A reading from before the refusal can show room. The limit that it is about is full.
    pub(super) fn fill(&self, login: &mut Login, read: Option<u64>) {
        if read.is_some_and(|at| at > self.refused) {
            return;
        }
        let far = self.ends.is_some_and(|at| at > self.refused + FIVE_HOURS);
        let (limit, window_secs) = match self.limit {
            Some(LimitKind::Model) => (&mut login.model, WEEK),
            Some(LimitKind::Week) => (&mut login.week, WEEK),
            Some(LimitKind::Session) => (&mut login.five_hour, FIVE_HOURS),
            None if far => (&mut login.week, WEEK),
            None => return,
        };
        let limit = limit.get_or_insert(QuotaWindow {
            used: BasisPoints::FULL,
            resets_at_secs: self.ends,
            window_secs,
        });
        limit.used = BasisPoints::FULL;
    }

    fn ready(&self, now: u64, at: Instant) -> bool {
        !self.blocked
            && self.after.is_none_or(|due| at >= due)
            && (self.available || self.reset.is_some_and(|reset| now >= reset))
    }
}

fn delay(failures: usize) -> Option<Duration> {
    match failures {
        0 => None,
        1 => Some(Duration::from_secs(30)),
        2 => Some(Duration::from_secs(120)),
        _ => Some(Duration::from_secs(600)),
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// The model that the session runs in this client, as far as Vapor knows it.
    pub(super) fn model_in(&self, client: ProviderKind) -> Option<vapor_proto::dispatch::Started> {
        self.used(client)
            .started(client)
            .or_else(|| self.picked().filter(|_| client == self.config.provider))
    }

    /// Whether the login that the session runs on has room. It runs on this machine, by whatever
    /// name the login's pin knows it.
    pub(super) fn own_eligible(&self, login: &AccountRecord, now: u64) -> bool {
        let here = login.pinned_host.as_ref().unwrap_or(&self.config.host_id);
        ranking::is_account_eligible(login, here, &[], false, now)
    }

    pub(super) fn own_login_returned(&self, accounts: &[AccountRecord], now: u64) -> bool {
        let mut wait = self.own_wait.borrow_mut();
        let Some(wait) = wait.as_mut() else {
            return false;
        };
        let Some(login) = accounts.iter().find(|a| a.id == wait.account) else {
            wait.blocked = true;
            return false;
        };
        let eligible = self.own_eligible(login, now);
        wait.blocked = matches!(
            login.readiness,
            AccountReadiness::Held { .. } | AccountReadiness::SignedOut
        ) || vapor_core::ranking::operator_hold(&login.readiness)
            || (login.readiness == AccountReadiness::Ready
                && !eligible
                && !vapor_core::ranking::account_limit(login, now))
            || availability::reserved(login);
        let provider = login.provider;
        let model = self.model_in(provider).map(|started| started.family);
        let full = model.map_or_else(
            || {
                // Any full meter can be the one of a model that Vapor doesn't know.
                login.usage.as_ref().is_some_and(|usage| {
                    availability::windows(usage)
                        .any(|w| ranking::window_limited(w, usage.observed_at_secs, now))
                })
            },
            |model| model_cache::room(login, model, now) != Room::Ready,
        );
        // A client can refuse a turn while the meter still shows one percent.
        let model = model.map(|model| model.name().to_ascii_lowercase());
        let full = full || !describe(login, model.as_deref(), now).has_turns(now);
        let reading = login
            .usage
            .as_ref()
            .filter(|usage| {
                // A confirmed Claude reset can arrive as just the receipt time.
                (provider == ProviderKind::Claude && usage.groups.is_empty())
                    || availability::windows(usage).next().is_some()
            })
            .map(|usage| usage.observed_at_secs);
        if matches!(wait.waiting_for, WaitFor::Unavailable) {
            let readiness = vapor_core::lease::provider_readiness(login);
            if *readiness == AccountReadiness::SignedOut
                || vapor_providers::interrupted::account_held(login)
                || provider == ProviderKind::Codex
                    && *readiness == vapor_providers::onboarding::signed_out_of_codex()
            {
                wait.waiting_for = WaitFor::Restored;
            }
        }
        wait.available = eligible
            && !full
            && match wait.waiting_for {
                WaitFor::Usage => {
                    // Codex can confirm the session's own claim in the second of its refusal.
                    let confirmed = wait.own_claim(now) == Some(ClaimResetStatus::Restored);
                    reading.is_some_and(|at| {
                        at <= now && (at > wait.refused || confirmed && at == wait.refused)
                    })
                }
                WaitFor::Unavailable => false,
                WaitFor::Restored => login.readiness == AccountReadiness::Ready,
            };
        if wait
            .reset
            .is_some_and(|reset| reading.is_some_and(|at| at >= reset))
        {
            // A response from after the reset supersedes the client's estimate.
            wait.reset = None;
        }
        wait.ready(now, Instant::now())
    }

    /// Whether the login that the session runs on takes its turns, after it refused one.
    pub(super) fn own_door(&self, accounts: &[AccountRecord], now: u64) -> Door {
        let back = self.own_login_returned(accounts, now);
        match &*self.own_wait.borrow() {
            Some(_) if back => Door::Open,
            Some(wait) if wait.blocked || !matches!(wait.waiting_for, WaitFor::Usage) => Door::Shut,
            Some(wait) => Door::Refused(wait.ends),
            // Nothing was cut off here, so nothing waits for this login.
            None => Door::Refused(None),
        }
    }

    pub(super) fn own_ready(&self, now: Instant) -> bool {
        self.own_wait
            .borrow()
            .as_ref()
            .is_some_and(|wait| wait.ready(now_secs(), now))
    }
}

/// The limit that the client's refusal names. Codex names only a model's own.
pub(super) fn named_limit(active: &LivePty) -> Option<LimitKind> {
    if active.provider == ProviderKind::Claude && claude_limited_model(&active.screen).is_some() {
        return Some(LimitKind::Model);
    }
    let lines = active.screen.visible_lines();
    let start = lines.iter().rposition(|line| line.contains("hit your "))?;
    let refusal: Vec<_> = lines[start..].iter().take(2).map(|l| l.trim()).collect();
    let refusal = refusal.join(" ");
    let (_, limit) = refusal.split_once("hit your ")?;
    if limit.starts_with("usage limit for ") {
        Some(LimitKind::Model)
    } else if limit.starts_with("weekly limit") {
        Some(LimitKind::Week)
    } else if limit.starts_with("session limit") || limit.starts_with("5-hour limit") {
        Some(LimitKind::Session)
    } else {
        None
    }
}

/// A timestamp printed by a client can outlive the connection to the service.
/// Read only the refusal's rows, never an arbitrary date in a conversation.
pub(super) fn reset_time(screen: &VtScreen, refused_at: u64) -> Option<u64> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    let deadline = |seconds| {
        (1..=WEEK)
            .contains(&seconds)
            .then(|| refused_at.saturating_add(seconds))
    };
    let antigravity = screen.antigravity_limit();
    if let Some(seconds) = antigravity.and_then(|notice| notice.reset_after_secs) {
        return deadline(seconds);
    }
    let lines = screen.visible_lines();
    let start = lines.iter().rposition(|line| {
        // An Antigravity refusal without a delay can still name a clock
        // time. Stop at its warning even if only an older turn names one.
        if antigravity.is_some() {
            return line.starts_with("⚠ ");
        }
        let row = line.trim_start();
        row.starts_with("⚠ Usage limit reached")
            || row.starts_with('⎿') && row.contains("hit your")
            || row.starts_with('■') && row.contains("hit your usage limit")
            || row.contains("Wait here, then continue automatically at")
    })?;
    let notice = lines[start..]
        .iter()
        .take(4)
        .map(|s| s.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let text = notice.to_ascii_lowercase();
    let (_, time) = ["resets ", "try again at ", "continue automatically at "]
        .into_iter()
        .find_map(|mark| text.split_once(mark))?;
    if let Some(relative) = time.strip_prefix("in ") {
        let mut span = relative.split_whitespace().next()?.trim_end_matches('.');
        let mut seconds = 0u64;
        for (unit, factor) in [('d', 86400), ('h', 3600), ('m', 60), ('s', 1)] {
            if let Some((count, rest)) = span.split_once(unit) {
                seconds = seconds.checked_add(count.parse::<u64>().ok()?.checked_mul(factor)?)?;
                span = rest;
            }
        }
        return deadline(seconds).filter(|_| span.is_empty());
    }
    let end = time.find("am").into_iter().chain(time.find("pm")).min()? + 2;
    let utc = time[end..].trim_start().starts_with("(utc)")
        || time[end..].trim_start().starts_with("(etc/utc)");
    let offset = |at| {
        if utc {
            Some(0)
        } else {
            vapor_os::terminal::utc_offset(at).map(i64::from)
        }
    };
    let local = refused_at.checked_add_signed(offset(refused_at)?)?;
    let label = format!("{} (UTC)", &time[..end]);
    let reset = vapor_providers::claude_usage::parse_utc_reset_label(&label, local, WEEK)?;
    let estimate = reset.checked_add_signed(-offset(refused_at)?)?;
    reset
        .checked_add_signed(-offset(estimate)?)
        .filter(|&at| at > refused_at)
}

pub(super) const UNSENT: &str = "Vapor couldn't continue the turn. Check the editor.";
const REFUSED: &str =
    "The client refused to continue three times although this login has room. Check the session.";

pub(super) fn report(tracker: &mut StatusTracker, message: &str) {
    tracker.forget_base();
    tracker.set_hold_immediate(Some(Status::needs_you(AttentionKind::Error, message)));
}

#[derive(Default)]
pub(super) struct Attempts {
    pub(super) refusals: usize,
    sent: Option<Sent>,
}

struct Sent {
    generation: u64,
    digest: u64,
    at_ms: u64,
    next: Instant,
}

pub(super) enum Response {
    Waiting,
    Worked,
    Refused,
}

impl Attempts {
    #[cfg(test)]
    pub(super) fn pending(&self) -> bool {
        self.sent.is_some()
    }

    #[cfg(test)]
    pub(super) fn set_sent_at(&mut self, at_ms: u64) {
        self.sent.as_mut().unwrap().at_ms = at_ms;
    }

    pub(super) fn submitted(&mut self, client: &LivePty, generation: u64) {
        let now = Instant::now();
        self.sent = Some(Sent {
            generation,
            digest: client.screen_digest,
            at_ms: unix_ms(SystemTime::now()),
            next: now,
        });
    }

    pub(super) fn observe(
        &mut self,
        client: &LivePty,
        view: &ScreenView,
        input: MenuSelection<'_>,
        reader: &mut FailureReader,
        tracker: &mut StatusTracker,
    ) -> Response {
        let Some(sent) = &mut self.sent else {
            return Response::Waiting;
        };
        if !input.current() || input.generation != sent.generation {
            *self = Self::default();
            return Response::Waiting;
        }
        // [limit.wait] Another editor can show work or a fresh refusal while
        // the continuation is waiting for a reply in the main conversation.
        if view.agent_focus {
            return Response::Waiting;
        }
        let now = Instant::now();
        let mut worked = view.conversation_working()
            || client.turn_activity() == SessionActivity::Working
                && client.work_is_foreground(view);
        // A repaint can increment the epoch even when it restores the
        // original refusal. The log can still prove another failed turn.
        let mut refused = client.screen_digest != sent.digest
            && is_limit_state(view.classification).is_some()
            && !is_codex_warning(view.classification);
        if !worked && !refused && now >= sent.next && client.output_current() {
            sent.next = now + Duration::from_secs(1);
            refused = reader
                .read_fresh_usage_limit(client.last_change)
                .is_some_and(|failure| failure.at_ms >= sent.at_ms);
            worked = matches!(reader.read_completed_turn(client.last_change),
                CompletedTurnRead::Found(turn)
                    if vapor_providers::completed_turn::can_follow(turn.at_ms, sent.at_ms)
                    && turn.user_prompt.as_deref() == Some(CONTINUE_PROMPT)
                    && !turn.assistant_response.trim().is_empty());
        }
        if worked {
            tracker.set_hold(None);
            *self = Self::default();
            Response::Worked
        } else if refused {
            self.sent = None;
            self.refusals += 1;
            if self.refusals == 3 {
                report(tracker, REFUSED);
            }
            Response::Refused
        } else {
            Response::Waiting
        }
    }
}

impl LivePty {
    pub(super) fn codex_model_offer(&self) -> bool {
        self.provider == ProviderKind::Codex
            && self.screen.frame_complete()
            && self.screen.drawn_since_resize()
            && vapor_vt::codex_model_offer(&self.screen.visible_lines())
    }

    pub(super) fn can_continue(&self, view: &ScreenView) -> bool {
        self.editor_is_free(view)
            && self.turn_activity() == SessionActivity::Idle
            && !self.reserved()
            && !view.recap_card
    }

    /// Whether words that the person hasn't sent stand in the editor. The client's own hint in the
    /// editor of an open agent is none.
    pub(super) fn holds_draft(&self, view: &ScreenView) -> bool {
        !view.elsewhere && shows_draft(to_vt_provider(self.provider), &self.screen)
    }

    /// The conversation's editor is empty, and nothing else on the screen takes the keys.
    pub(super) fn editor_is_free(&self, view: &ScreenView) -> bool {
        let editor = match view.classification {
            ScreenClassification::ClaudeCode(ClaudeCodeState::ClientResetWait)
            | ScreenClassification::Grok(GrokState::UsageLimitRefusal)
            | ScreenClassification::Antigravity(AntigravityState::UsageLimitRefusal) => true,
            ScreenClassification::Codex(
                CodexState::UsageLimitRefusal | CodexState::EmptyInputBox,
            ) => matches!(
                vapor_vt::codex_editor(&self.screen.visible_lines()),
                Some(vapor_vt::CodexEditor::EmptyAtLimit | vapor_vt::CodexEditor::Empty)
            ),
            _ => view.at_empty_prompt,
        };
        editor
            && !view.elsewhere
            && !view.agent_focus
            && self.output_current()
            && !view.model_change
            && view.dialog.is_none()
            && view.approval.is_none()
            && view.folder_question.is_none()
            && view.account_copy.is_none()
            && !view.person_question()
            && !offers_paid_usage(&self.screen)
            && !shows_draft(to_vt_provider(self.provider), &self.screen)
    }

    pub(super) fn queue_continuation(
        &mut self,
        input: MenuSelection<'_>,
        settle: Duration,
    ) -> bool {
        self.blocked_handoff = None;
        if self.keeper.as_ref().is_some_and(|k| !k.entered) {
            // A limit interrupted the handoff before Enter. Finish that
            // same prompt instead of replacing it with a continuation.
            return false;
        }
        let mut keep = keeper::Keeper::new(
            keeper::Kind::Own,
            CONTINUE_PROMPT,
            input.generation,
            Instant::now(),
        );
        if let Some(previous) = self.keeper.take() {
            keep.rest = previous.waiting();
        }
        keep.settle(settle);
        self.keeper = Some(Box::new(keep));
        true
    }

    /// Check both writes under the input writer lock. A look at the pane isn't typing, even
    /// if it arrives between the writes.
    pub(super) fn continue_the_turn(
        &mut self,
        host: &mut impl Write,
        input: MenuSelection<'_>,
        config: &RunnerConfig,
    ) -> Result<bool, String> {
        if !self.queue_continuation(input, Duration::ZERO) {
            return Ok(false);
        }
        let entered = self.send_continuation(host, input, config)?;
        let pasted_on = self.paste_screen.take();
        if self.blocked_handoff.is_some() {
            self.keeper = None;
        } else if let Some(keep) = &mut self.keeper {
            keep.wrote(pasted_on, entered, Instant::now());
        }
        Ok(entered)
    }

    pub(super) fn send_continuation(
        &mut self,
        host: &mut impl Write,
        input: MenuSelection<'_>,
        config: &RunnerConfig,
    ) -> Result<bool, String> {
        let current = || input.current() && !input.router.has_draft();
        if !self.can_continue(&ScreenView::read(self)) {
            return Ok(false);
        }
        let Ok(text) = self.modes.typed_text(CONTINUE_PROMPT) else {
            return Ok(false);
        };
        let epoch = self.screen.screen_epoch();
        let progress = self.turn_progress();
        let delay = config.pace.enter_delay;
        let allowed = self.handoff_allowed(host, config.answer_status_query)?;
        if allowed == Allowed::No {
            self.blocked_handoff =
                PromptDelivery::Paused { typed: false }.blocked(&self.account.label, false);
        }
        if allowed != Allowed::Yes {
            return Ok(false);
        }
        if !self
            .write_handoff_part(&text, host, config.answer_status_query, delay, |pty| {
                current() && pty.can_continue(&ScreenView::read(pty))
            })
            .unwrap_or(false)
        {
            return Ok(false);
        }
        let safe = |pty: &Self| {
            let view = ScreenView::read(pty);
            current()
                && pty.turn_progress() == progress
                && pty.turn_activity() == SessionActivity::Idle
                && !view.agent_focus
                && !at_work(view.classification)
                && view.classification
                    != ScreenClassification::ClaudeCode(ClaudeCodeState::LimitDialog)
                && !is_codex_warning(view.classification)
                && !pty.codex_model_offer()
                && !view.model_change
                && !view.recap_card
                && view.dialog.is_none()
                && view.approval.is_none()
                && view.folder_question.is_none()
                && view.account_copy.is_none()
                && !offers_paid_usage(&pty.screen)
                && (!shows_draft(to_vt_provider(pty.provider), &pty.screen)
                    || vapor_vt::classify::prompt_progress(
                        to_vt_provider(pty.provider),
                        &pty.screen,
                        CONTINUE_PROMPT,
                    )
                    .is_some())
        };
        let started = Instant::now();
        let ready = |pty: &Self| {
            started.elapsed() >= delay
                && pty.output_current()
                && (pty.shows_prompt(CONTINUE_PROMPT) || pty.screen.screen_epoch() == epoch)
        };
        if self.pump_while(
            host,
            config.answer_status_query,
            delay * PROMPT_DRAWN_STEPS,
            ready,
            safe,
        )? == prompt::PromptWait::Changed
            || !self.drain_while(host, config.answer_status_query, safe)?
            || !(self.shows_prompt(CONTINUE_PROMPT)
                || self.screen.screen_epoch() == epoch
                    && self.can_continue(&ScreenView::read(self)))
        {
            return Ok(false);
        }
        let allowed = self.handoff_allowed(host, config.answer_status_query)?;
        if allowed == Allowed::No {
            self.blocked_handoff =
                PromptDelivery::Paused { typed: true }.blocked(&self.account.label, false);
        }
        if allowed != Allowed::Yes {
            return Ok(false);
        }
        Ok(self
            .write_handoff_part(b"\r", host, config.answer_status_query, delay, |pty| {
                !pty.reserved()
                    && safe(pty)
                    && (pty.shows_prompt(CONTINUE_PROMPT)
                        || pty.screen.screen_epoch() == epoch
                            && pty.can_continue(&ScreenView::read(pty)))
            })
            .unwrap_or(false))
    }
}

#[test]
fn antigravity_delays_start_when_the_wrapper_first_saw_the_refusal() {
    let (_, editor) = vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT
        .split_once("Error ID:")
        .unwrap();
    let refused_at = 12_345;
    for (notice, delay) in [
        (
            "⚠ You have exhausted your capacity on this model. Your quota will reset after 44s.",
            Some(44_u64),
        ),
        (
            "⚠ Third-party quota reached. Please switch to Gemini models\r\n\
             or upgrade your subscription to increase your limits. Resets in 7d.",
            Some(604_800),
        ),
        (
            "⚠ 5-hour third-party usage limit reached. Switch to Gemini models or wait\r\n\
             for your limit to reset. Resets in 1h12m3s.",
            Some(4_323),
        ),
        ("⚠ You have exhausted your quota on this model.", None),
    ] {
        let mut screen = VtScreen::new(24, 100, 0);
        // A previous notice cannot supply a missing reset.
        screen.feed("  ⚠ Usage limit reached · limit resets 10pm (UTC)\r\n\r\n".as_bytes());
        screen.feed(format!("\x1b[?2026h{notice}\r\nError ID:{editor}").as_bytes());
        assert_eq!(reset_time(&screen, refused_at), None);
        screen.feed(b"\x1b[?2026l");
        assert_eq!(
            reset_time(&screen, refused_at),
            delay.map(|s| refused_at + s),
            "{notice}"
        );
    }
}

#[test]
fn antigravity_accepts_only_delays_from_one_second_through_one_week() {
    for (span, expected) in [
        ("0s", None),
        ("1s", Some(101)),
        ("7d", Some(604_900)),
        ("7d1s", None),
        ("3s1h", None),
    ] {
        let mut screen = VtScreen::new(16, 54, 0);
        screen.feed(
            vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT
                .replace("21h4m32s", span)
                .as_bytes(),
        );
        assert_eq!(reset_time(&screen, 100), expected, "{span}");
    }
}

#[cfg(all(test, unix))]
#[test]
fn only_the_first_attempt_can_use_a_deadline_instead_of_a_reading() {
    let login: AccountRecord = serde_json::from_value(serde_json::json!({
        "id":"codex:test", "provider":"codex", "label":"Test", "readiness":"ready",
        "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
    }))
    .unwrap();
    let now = Instant::now();
    let first = OwnWait::new(&login, 100, Some(110), 0);
    assert!(!first.ready(109, now));
    assert!(first.ready(110, now));
    for (refusals, delay) in [(1, 30), (2, 120), (3, 600)] {
        let mut wait = OwnWait::new(&login, 100, Some(110), refusals);
        let due = wait.after.unwrap();
        assert!(due >= now + Duration::from_secs(delay));
        assert!(!wait.ready(111, due));
        wait.available = true;
        assert!(!wait.ready(111, due - Duration::from_millis(1)));
        assert!(wait.ready(111, due));
    }
}

#[cfg(all(test, unix))]
#[test]
fn a_parked_turn_waits_for_this_login_to_sign_back_in() {
    for (provider, out) in [
        ("claude", AccountReadiness::SignedOut),
        (
            "claude",
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD.into(),
            },
        ),
        ("codex", vapor_providers::onboarding::signed_out_of_codex()),
        ("antigravity", AccountReadiness::SignedOut),
    ] {
        let mut login: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":format!("{provider}:test"), "provider":provider, "label":"Test", "readiness":"ready",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
        }))
        .unwrap();
        let runner = PtySessionRunner::new(
            RunnerConfig::new(login.provider, "/work"),
            crate::client::LocalPoolStore::in_memory(),
        );
        let mut wait = OwnWait::new(&login, 100, Some(110), 0);
        wait.require_recovery();
        runner.own_wait.replace(Some(wait));
        let returned =
            |row: &AccountRecord| runner.own_login_returned(std::slice::from_ref(row), 120);
        assert!(!returned(&login));
        login.readiness = out;
        assert!(!returned(&login));
        assert!(!runner.own_login_returned(&[], 120));
        login.readiness = AccountReadiness::Ready;
        assert!(returned(&login));
    }
}

// [limit.wait] On Linux an imported Antigravity login is pinned to the machine by its name, while
// a session calls the machine "local". The person holds the login right after the refusal.
#[cfg(all(test, unix))]
#[test]
fn a_login_pinned_to_this_machine_by_its_name_is_back_after_its_reset_and_a_hold() {
    let mut login: AccountRecord = serde_json::from_value(serde_json::json!({
        "id":"agy:local", "provider":"antigravity", "label":"Test", "readiness":"ready",
        "pinned_host":"the-name-of-this-machine",
        "active_sessions":0,"active_frontier_sessions":0,"supports_images":false,
    }))
    .unwrap();
    let reading = |at, used| {
        Some(vapor_proto::UsageSnapshot {
            observed_at_secs: at,
            five_hour: Some(vapor_proto::QuotaWindow {
                used: vapor_proto::BasisPoints(used),
                resets_at_secs: Some(9_000),
                window_secs: 18_000,
            }),
            ..Default::default()
        })
    };
    let mut config = RunnerConfig::new(login.provider, "/work");
    config.host_id = HostId("local".into());
    let runner = PtySessionRunner::new(config, crate::client::LocalPoolStore::in_memory());
    runner
        .own_wait
        .replace(Some(OwnWait::new(&login, 100, None, 0)));
    let returned = |row: &AccountRecord| runner.own_login_returned(std::slice::from_ref(row), 120);
    login.usage = reading(90, 9_000);
    login.readiness = AccountReadiness::Held {
        reason: "On hold".into(),
    };
    assert!(!returned(&login));
    login.usage = reading(110, 800);
    assert!(!returned(&login));
    login.readiness = AccountReadiness::Ready;
    assert!(returned(&login));
}

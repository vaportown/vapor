// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A refused Gemini turn can use a second allowance in the same Antigravity
//! conversation. The one-turn command leaves the person's preferred model alone.
use super::*;

pub(super) struct Client {
    program: String,
    cwd: String,
    home: Option<String>,
    attempted: Option<u64>,
    watch: Option<Watch>,
}

impl Client {
    pub(super) fn new(spec: &SpawnSpec) -> Self {
        Self {
            program: spec.program.clone(),
            cwd: spec.cwd.clone(),
            home: spec
                .env
                .iter()
                .rev()
                .find(|(k, _)| k == "HOME")
                .map(|(_, v)| v.clone()),
            attempted: None,
            watch: None,
        }
    }
}

/// The reader can queue several complete screens while the model command
/// runs. A later repaint cannot undo a witnessed interruption.
struct Watch {
    refusal: String,
    epoch: u64,
    remaining: usize,
    interrupted: bool,
}

impl Client {
    pub(super) fn watching(&self) -> bool {
        self.watch.as_ref().is_some_and(|watch| !watch.interrupted)
    }

    pub(super) fn observe(&mut self, screen: &VtScreen) {
        let Some(watch) = &mut self.watch else { return };
        if watch.interrupted || !screen.frame_complete() || watch.epoch == screen.screen_epoch() {
            return;
        }
        watch.epoch = screen.screen_epoch();
        // Bound the work for a client flooding the terminal with cursor moves.
        watch.interrupted =
            watch.remaining == 0 || vapor_vt::antigravity_retry_interrupted(screen, &watch.refusal);
        watch.remaining = watch.remaining.saturating_sub(1);
    }
}

pub(super) struct Refusal<'a> {
    pub router: &'a InputRouter,
    pub input: u64,
    pub reader: &'a FailureReader,
    pub source: Option<&'a Path>,
    pub snapshot: Option<&'a AntigravityLimitSnapshot>,
}

impl Refusal<'_> {
    fn unchanged(&self) -> bool {
        self.reader
            .antigravity_conversation()
            .is_ok_and(|path| self.source == path.as_deref())
            && match (self.source, self.snapshot) {
                (None, None) => true,
                (Some(_), Some(logs)) => logs.unchanged(),
                _ => false,
            }
    }
}

pub(super) enum Outcome {
    Rotate,
    Recheck,
    Submitted,
    Withheld,
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    /// An unavailable allowance allows normal rotation. A replaced or
    /// unverifiable profile invalidates the entire in-flight decision.
    fn agy_balance(
        &self,
        pty: &mut LivePty,
        host: &mut impl Write,
        refusal: &Refusal<'_>,
    ) -> Result<Option<AccountRecord>, String> {
        let pool = Arc::clone(&self.transport);
        let Some(Ok(accounts)) = pty.ask_at_limit(
            host,
            self.config.answer_status_query,
            refusal.router,
            refusal.input,
            move |reply| reply.send(pool.list_accounts()),
        )?
        else {
            return Ok(None);
        };
        let active = &pty.account;
        let Some(mut a) = accounts.into_iter().find(|a| {
            a.id == active.id
                && a.provider == ProviderKind::Antigravity
                && a.host_id == active.host_id
                && a.config_dir == active.config_dir
                && a.has_agy_profile() == active.has_agy_profile()
                && a.agy_profile() == active.agy_profile()
        }) else {
            return Ok(None);
        };
        if !self.own_eligible(&a, now_secs()) {
            a.usage = None;
        }
        Ok(Some(a))
    }

    pub(super) fn retry_with_opus<W: Write>(
        &self,
        pty: &mut LivePty,
        host: &mut W,
        refusal: Refusal<'_>,
    ) -> Result<Outcome, String> {
        let Some(id) = vapor_vt::antigravity_limit_id(&pty.screen) else {
            return Ok(Outcome::Rotate);
        };
        if vapor_vt::antigravity_gemini_editor(&pty.screen).as_ref() != Some(&id) {
            return Ok(Outcome::Rotate);
        }
        let Some(client) = &mut pty.agy else {
            return Ok(Outcome::Rotate);
        };
        client.watch = Some(Watch {
            refusal: id.clone(),
            epoch: pty.screen.screen_epoch(),
            remaining: 512,
            interrupted: false,
        });
        let outcome = self.try_armed_retry(pty, host, refusal, &id);
        if let Some(client) = &mut pty.agy {
            client.watch = None;
        }
        outcome
    }

    fn try_armed_retry<W: Write>(
        &self,
        pty: &mut LivePty,
        host: &mut W,
        refusal: Refusal<'_>,
        id: &str,
    ) -> Result<Outcome, String> {
        let Some(client) = &pty.agy else {
            return Ok(Outcome::Rotate);
        };
        let Refusal { router, input, .. } = refusal;
        let enters = router.enters() + pty.enters_written.get();
        if client.attempted == Some(enters) {
            // The provider refused the retry. Never try a third model.
            return Ok(Outcome::Rotate);
        }
        let policy = self.approval_control.current();
        if !self.config.allow_model_fallback || !policy.enabled {
            return Ok(Outcome::Rotate);
        }

        let progress = pty.progress_seq;
        let pty_dialog = pty.native_dialog_progress;
        let current = |p: &LivePty| {
            p.agy.as_ref().is_some_and(Client::watching)
                && p.progress_seq == progress
                && p.native_activity() == SessionActivity::Idle
                && p.native_dialog_progress == pty_dialog
                && router.can_leave_limit(p.provider)
                && router.input_current(input)
        };
        let Some(account) = self.agy_balance(pty, host, &refusal)? else {
            return Ok(Outcome::Recheck);
        };
        let allowance = account
            .usage
            .as_ref()
            .and_then(|u| antigravity::OpusAllowance::read(u, now_secs()));
        let model = allowance.as_ref().and_then(|a| {
            let client = pty.agy.as_ref()?;
            a.advertised_model(
                &account,
                &client.program,
                &client.cwd,
                client.home.as_deref(),
            )
        });
        let eligible = |model: &str, p: &mut LivePty, host: &mut W| {
            self.agy_balance(p, host, &refusal).map(|reading| {
                reading.map(|a| {
                    a.usage
                        .as_ref()
                        .and_then(|u| antigravity::OpusAllowance::read(u, now_secs()))
                        .is_some_and(|a| a.includes(model))
                })
            })
        };
        let model = match model {
            Some(model) => match eligible(&model, pty, host)? {
                Some(true) => Some(model),
                Some(false) => None,
                None => return Ok(Outcome::Recheck),
            },
            None => None,
        };
        // A catalog lookup can take seconds. Recheck the same conversation
        // even if the command returned no Opus model. With no allowance we
        // never ran the command. Leave writer verification to the ordinary
        // handoff so a transient child exit cannot cancel it mid-decision.
        if !pty.drain_before_key(host, self.config.answer_status_query)?
            || !current(pty)
            || self.approval_control.current() != policy
            || vapor_vt::antigravity_gemini_editor(&pty.screen).as_deref() != Some(id)
            || vapor_vt::antigravity_limit_id(&pty.screen).as_deref() != Some(id)
            || !pty.output_current()
            || (allowance.is_some() && !refusal.unchanged())
        {
            return Ok(Outcome::Recheck);
        }
        let Some(model) = model else {
            return Ok(Outcome::Rotate);
        };
        let line = format!(
            "/model {model} {}",
            vapor_providers::interrupted::CONTINUE_PROMPT
        );
        let Ok(typed) = pty.modes.typed_text(&line) else {
            return Ok(Outcome::Rotate);
        };
        let send = |p: &LivePty, bytes: &[u8]| {
            self.approval_control
                .if_current(policy, || {
                    p.send_turn_while(bytes, router, input, || current(p) && refusal.unchanged())
                })
                .transpose()
                .map(|sent| sent == Some(true))
                .map_err(|e| format!("Could not send the Antigravity retry ({e})"))
        };
        match pty.handoff_allowed(host, self.config.answer_status_query)? {
            Allowed::Yes => {}
            Allowed::No => return Ok(Outcome::Rotate),
            Allowed::Unknown => return Ok(Outcome::Recheck),
        }
        if !send(pty, &typed)? {
            return Ok(Outcome::Recheck);
        }
        // From the first byte on, leave an interrupted draft with its owner.
        // No second paste or Enter, even if the original refusal is redrawn.
        let echo = |p: &LivePty| {
            vapor_vt::antigravity_gemini_editor(&p.screen).as_deref() == Some(id)
                && vapor_vt::prompt_echo(to_vt_provider(p.provider), &p.screen, &line)
                    == Some(vapor_vt::PromptEcho::Complete)
        };
        let step = self.config.pace.enter_delay.max(Duration::from_millis(1));
        pty.pump(
            host,
            self.config.answer_status_query,
            step * PROMPT_DRAWN_STEPS,
            |p| {
                !current(p)
                    || self.approval_control.current() != policy
                    || (echo(p) && p.last_output.elapsed() >= step)
            },
        )?;
        let sent = current(pty)
            && echo(pty)
            && eligible(&model, pty, host)? == Some(true)
            && pty.drain_before_key(host, self.config.answer_status_query)?
            && echo(pty)
            && pty.last_output.elapsed() >= step
            && pty.handoff_allowed(host, self.config.answer_status_query)? == Allowed::Yes
            && send(pty, b"\r")?;
        if let Some(client) = &mut pty.agy {
            client.attempted = Some(enters + u64::from(sent));
        }
        Ok(if sent {
            Outcome::Submitted
        } else {
            Outcome::Withheld
        })
    }
}

// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A refused Gemini turn can use a second allowance in the same Antigravity
//! conversation. The one-turn command leaves the person's preferred model alone.
use super::*;
use vapor_proto::TranscriptWatermark;

pub(super) struct Client {
    program: String,
    cwd: String,
    home: Option<String>,
    attempted: Option<u64>,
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
        }
    }
}

pub(super) struct Refusal<'a> {
    pub router: &'a InputRouter,
    pub input: u64,
    pub reader: &'a FailureReader,
    pub source: Option<&'a Path>,
    pub watermark: Option<&'a TranscriptWatermark>,
}

impl Refusal<'_> {
    fn unchanged(&self) -> bool {
        self.reader
            .antigravity_conversation()
            .is_ok_and(|path| self.source == path.as_deref())
            && match (self.source, self.watermark) {
                (None, None) => true,
                (Some(_), Some(w)) => stage::watermark_unchanged(w).unwrap_or(false),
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
    // spec[impl session.rotation.at-limit]
    pub(super) fn retry_with_opus<W: Write>(
        &self,
        pty: &mut LivePty,
        host: &mut W,
        refusal: Refusal<'_>,
    ) -> Result<Outcome, String> {
        let Some(client) = &pty.agy else {
            return Ok(Outcome::Rotate);
        };
        if !vapor_vt::antigravity_gemini_editor(&pty.screen) {
            return Ok(Outcome::Rotate);
        }
        let Some(id) = vapor_vt::antigravity_limit_id(&pty.screen) else {
            return Ok(Outcome::Rotate);
        };
        let Refusal { router, input, .. } = refusal;
        let enters = router.enters() + pty.enters_written.get();
        if client.attempted == Some(enters) {
            // The provider refused the retry. Never try a third model.
            return Ok(Outcome::Rotate);
        }
        let policy = self.approval_control.current();
        if !self.config.allow_model_fallback
            || !policy.enabled
            || self.config.mission_class.is_some()
            || self.config.mission_run_id.is_some()
            || self.mission_route.borrow().is_some()
        {
            return Ok(Outcome::Rotate);
        }

        let progress = pty.progress_seq;
        let pty_dialog = pty.native_dialog_progress;
        let current = |p: &LivePty| {
            p.progress_seq == progress
                && p.native_activity() == SessionActivity::Idle
                && p.native_dialog_progress == pty_dialog
                && router.can_leave_limit(p.provider)
                && router.input_current(input)
        };
        let model = self
            .find_account(&pty.account.id)
            .ok()
            .filter(|a| {
                a.provider == ProviderKind::Antigravity
                    && a.host_id == pty.account.host_id
                    && a.config_dir == pty.account.config_dir
                    && vapor_core::ranking::is_account_eligible(
                        a,
                        &self.config.host_id,
                        &[],
                        false,
                        now_secs(),
                    )
            })
            .and_then(|a| a.usage)
            .and_then(|usage| {
                antigravity::opus_for_gemini_limit(
                    &client.program,
                    &client.cwd,
                    client.home.as_deref(),
                    &usage,
                    now_secs(),
                )
            });
        // Account and model lookups can take time. Do not act on the old
        // decision, even a decision to rotate, after the source has changed.
        if !pty.drain_before_key(host, self.config.answer_status_query)?
            || !current(pty)
            || self.approval_control.current() != policy
            || !vapor_vt::antigravity_gemini_editor(&pty.screen)
            || vapor_vt::antigravity_limit_id(&pty.screen).as_ref() != Some(&id)
            || !pty.output_current()
            || !refusal.unchanged()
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
        if !send(pty, &typed)? {
            return Ok(Outcome::Recheck);
        }
        // From the first byte on, leave an interrupted draft with its owner.
        // No second paste or Enter, even if the original refusal is redrawn.
        let echo = |p: &LivePty| {
            vapor_vt::antigravity_gemini_editor(&p.screen)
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
        let sent = pty.drain_before_key(host, self.config.answer_status_query)?
            && echo(pty)
            && pty.last_output.elapsed() >= step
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

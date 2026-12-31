// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code's classic renderer leaves an empty editor below a panel during a turn
//! and after it. Keep words typed at that editor until the person presses Esc and
//! the same client draws an editor that can take them. Never save or repeat Enter.

use super::*;

/// Leave time for a redraw or the rest of a paste over a slow terminal.
const RETURN_WINDOW: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Aside,
    Model,
    Status,
}

impl Panel {
    /// Only keys advertised in the current footer or visible model choices qualify.
    /// A different tab of Settings can take text of its own.
    fn read(client: &LivePty, view: &ScreenView) -> Option<(Self, Vec<u8>)> {
        if view.dialog != Some(vapor_vt::ClientDialog::Other) {
            return None;
        }
        let title = view.panel.as_ref()?;
        // A covered draft blocks automation. Keep its keys with the client,
        // since a second draft could replace or join the first one.
        if !is_admitted_state(view.classification)
            && !vapor_vt::has_empty_working_composer(
                vapor_vt::ProviderKind::ClaudeCode,
                &client.screen,
            )
        {
            return None;
        }
        let lines = client.screen.visible_lines();
        let rows = VtScreen::claude_panel_rows(&lines)?;
        let mut footer: Vec<_> = rows
            .iter()
            .rev()
            .map(|r| r.trim())
            .skip_while(|r| r.is_empty())
            .take_while(|r| !r.is_empty())
            .collect();
        footer.reverse();
        let footer = footer.join(" ");
        let offers = |hint: &str| footer.split(" · ").any(|s| s == hint);
        let mut keys = Vec::new();
        let panel = match title {
            ClaudePanel::Opened(name) if name == "/btw" && offers("esc to close") => {
                for hint in ["c to copy", "f to fork", "x to clear history"] {
                    if offers(hint) {
                        keys.push(hint.as_bytes()[0]);
                    }
                }
                Self::Aside
            }
            ClaudePanel::Opened(name) | ClaudePanel::Titled(name)
                if name == "Select model" && offers("enter to save") && offers("esc to cancel") =>
            {
                if offers("s to use this session only") {
                    keys.push(b's');
                }
                for row in rows
                    .iter()
                    .rev()
                    .take_while(|r| r.is_empty() || r.starts_with(' '))
                {
                    if let [key @ b'1'..=b'9', b'.', b' ', ..] =
                        row.trim_start_matches([' ', '❯']).as_bytes()
                    {
                        keys.push(*key);
                    }
                }
                Self::Model
            }
            ClaudePanel::Opened(name)
                if name == "Settings" && footer == "←/→ to switch · esc to close" =>
            {
                Self::Status
            }
            _ => return None,
        };
        Some((panel, keys))
    }
}

/// A key can begin a word. Only a separate Enter after the hint can choose it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shortcut {
    Typed,
    Offered,
    Chosen,
}

#[derive(Default)]
pub(super) struct Draft {
    owner: Option<Instant>,
    conversation: Option<String>,
    size: (usize, usize),
    panel: Option<Panel>,
    text: Vec<u8>,
    paste: Option<Instant>,
    refused: bool,
    shortcut: Option<Shortcut>,
    /// The person closed the panel. A different dialog or turn cancels the paste.
    returning: Option<Instant>,
    redrawing: Option<Instant>,
    working: bool,
    progress: u64,
    epoch: u64,
    discard_paste: bool,
}

impl Draft {
    pub(super) fn holding(&self) -> bool {
        self.paste.is_some() || self.refused || !self.text.is_empty()
    }

    pub(super) fn watches(&self) -> bool {
        self.panel.is_some() || self.returning.is_some() || self.paste.is_some()
    }

    fn clear(&mut self) {
        self.text.clear();
        self.refused = false;
        self.shortcut = None;
        self.returning = None;
        self.redrawing = None;
        self.discard_paste = self.paste.is_some();
    }

    fn paste_stalled(&self) -> bool {
        self.paste
            .is_some_and(|last| last.elapsed() >= RETURN_WINDOW)
    }

    fn lone_key(&self, advertised: &[u8]) -> Option<u8> {
        let [key] = *self.text.as_slice() else {
            return None;
        };
        (self.shortcut.is_some() && advertised.contains(&key)).then_some(key)
    }

    fn push(&mut self, b: u8) {
        if self.text.len() < typed_input::MAX_TYPED_BYTES {
            self.text.push(b);
        } else {
            self.refused = true;
        }
    }

    /// Only whole terminal inputs reach this reader. Reports, pointer events, and
    /// navigation keys keep their destination, also between pieces of a word.
    pub(super) fn pass(&mut self, whole: &[u8]) -> Vec<u8> {
        // A missing end marker cannot turn the rest of a paste into keys.
        // Only a separate clear after the pause discards the unfinished paste.
        if whole == b"\x15" && self.paste_stalled() {
            self.paste = None;
            self.clear();
            return Vec::new();
        }
        let mut pass = Vec::new();
        for (kind, part) in terminal_inputs(whole) {
            match part {
                b"\x1b[201~" if self.paste.is_some() => {
                    self.paste = None;
                    self.discard_paste = false;
                }
                _ if self.paste.is_some() => {
                    self.paste = Some(Instant::now());
                    if !self.discard_paste {
                        for &byte in part {
                            self.push(byte);
                        }
                    }
                }
                _ if kind == TerminalInput::Report => pass.extend_from_slice(part),
                _ if kind == TerminalInput::Pointer => {
                    self.shortcut = None;
                    pass.extend_from_slice(part);
                }
                b"\x1b" | b"\x1b[27u" if self.panel.is_some() => {
                    self.shortcut = None;
                    self.returning = Some(Instant::now());
                    pass.extend_from_slice(part);
                }
                b"\r" | b"\n" | b"\x1b[13u" | b"\x1b[13;1u" if self.holding() => {
                    self.shortcut = (self.shortcut == Some(Shortcut::Offered) && whole == part)
                        .then_some(Shortcut::Chosen);
                }
                _ if self.panel.is_none() && self.returning.is_none() => {
                    pass.extend_from_slice(part)
                }
                b"\x1b[200~" => {
                    self.shortcut = None;
                    self.paste = Some(Instant::now());
                }
                [0x1b, ..] => {
                    self.shortcut = None;
                    if self.returning.is_some() {
                        self.clear();
                    }
                    pass.extend_from_slice(part);
                }
                _ => {
                    for &byte in part {
                        self.shortcut = None;
                        match byte {
                            b'\r' | b'\n' if self.holding() => {}
                            0x15 if self.holding() => self.clear(),
                            0x7f | 8 if self.holding() => {
                                while self.text.pop().is_some_and(|b| (b & 0xc0) == 0x80) {}
                            }
                            b' ' if self.panel == Some(Panel::Aside)
                                && !self.holding()
                                && self.returning.is_none() =>
                            {
                                pass.push(byte)
                            }
                            0x20..=0x7e | 0x80..=0xff => {
                                if !self.holding() && self.returning.is_none() && whole.len() == 1 {
                                    self.shortcut = Some(Shortcut::Typed);
                                }
                                self.push(byte);
                            }
                            _ => {
                                if self.returning.is_some() {
                                    self.clear();
                                }
                                pass.push(byte);
                            }
                        }
                    }
                }
            }
        }
        pass
    }

    fn observe(&mut self, client: &LivePty, panel: Option<Panel>, view: &ScreenView) -> bool {
        let size = (client.screen.rows(), client.screen.cols());
        let epoch = client.screen.screen_epoch();
        let working =
            view.conversation_working() || client.turn_activity() == SessionActivity::Working;
        let changed = self.owner != Some(client.started)
            || self.conversation != client.native_id
            || self.size != size
            || self.progress != client.progress_seq
            || (!self.working && working)
            || self
                .returning
                .into_iter()
                .chain(self.redrawing)
                .any(|at| at.elapsed() >= RETURN_WINDOW);
        let mut editor = false;
        if !changed && panel.is_none() && (self.returning.is_some() || self.holding()) {
            match destination(client, view) {
                Destination::Redrawing => {
                    // The panel itself can repaint before Esc. Keep the
                    // words, but a shortcut needs a visible offer again.
                    self.redrawing.get_or_insert_with(Instant::now);
                    self.shortcut = None;
                    return false;
                }
                Destination::Editor => editor = self.returning.is_some(),
                Destination::Other => {}
            }
        }
        self.redrawing = None;
        if changed || (!editor && (self.panel != panel || panel.is_none())) {
            self.clear();
            self.owner = Some(client.started);
            self.conversation.clone_from(&client.native_id);
        }
        if epoch != self.epoch {
            self.shortcut = None;
        }
        self.panel = panel;
        if editor && !self.holding() {
            self.returning = None;
        }
        self.working = working;
        self.size = size;
        self.epoch = epoch;
        self.progress = client.progress_seq;
        editor
    }

    fn notice(&self) -> Option<&'static str> {
        if self.paste_stalled() {
            Some("Paste paused. Ctrl+U discards it.")
        } else if self.refused {
            Some("Draft refused. Ctrl+U to clear.")
        } else if self.returning.is_some() {
            Some("Waiting for the editor.")
        } else if self.redrawing.is_some() {
            None
        } else if self.holding() && self.panel.is_some() {
            Some("Esc to edit draft. Ctrl+U clears it.")
        } else if self.panel.is_some() {
            Some("Panel open. Esc returns to prompt.")
        } else {
            None
        }
    }
}

impl InputProgress {
    /// A question took or returned rows. Keep the draft for this panel, but a
    /// shortcut needs a fresh offer after the redraw.
    pub(in crate::swap) fn panel_rows(&self, old: TermSize, rows: u16) {
        let mut counts = self.counts();
        let draft = &mut counts.panel;
        if draft.size == (usize::from(old.rows), usize::from(old.cols)) {
            draft.size.0 = usize::from(rows);
            draft.shortcut = None;
        }
    }

    pub(in crate::swap) fn watches_panel(&self) -> bool {
        self.counts().panel.watches()
    }

    /// Reject an intervening menu even if the same read ends at the expected editor.
    pub(in crate::swap) fn absorb_panel(
        &self,
        client: &mut LivePty,
        chunk: &[u8],
        answer: bool,
    ) -> bool {
        let mut frames = 128;
        client.absorb_observing(chunk, answer, &mut |pty| {
            if !self.watches_panel() || pty.screen_erased() {
                return;
            }
            if frames == 0 {
                self.counts().panel.clear();
                return;
            }
            frames -= 1;
            let view = ScreenView::read(pty);
            let panel = Panel::read(pty, &view).map(|(panel, _)| panel);
            self.counts().panel.observe(pty, panel, &view);
        })
    }
}

enum Destination {
    Redrawing,
    Editor,
    Other,
}

/// The person can edit the same working composer. Only a verified empty
/// editor takes a draft. A partial repaint can wait but cannot take text.
fn destination(client: &LivePty, view: &ScreenView) -> Destination {
    if client.provider != ProviderKind::Claude
        || view.elsewhere
        || view.agent_focus
        || view.asks()
        || view.dialog.is_some()
        || view.approval.is_some()
        || view.panel.is_some()
        || client.screen.alternate()
        || client.turn_activity() == SessionActivity::NeedsYou
        || offers_paid_usage(&client.screen)
        || is_limit_state(client.editor_state()).is_some()
        || shows_draft(to_vt_provider(client.provider), &client.screen)
    {
        Destination::Other
    } else if (view.at_empty_prompt || view.at_empty_working_composer) && client.screen.redrawn() {
        Destination::Editor
    } else if matches!(
        view.classification,
        ScreenClassification::ClaudeCode(ClaudeCodeState::Unknown)
    ) || client.screen.claude_panel_erased()
    {
        Destination::Redrawing
    } else {
        Destination::Other
    }
}

impl InputRouter {
    pub(in crate::swap) fn classic_panel(
        &self,
        client: &LivePty,
        view: &ScreenView,
        notice: &mut renewal::SwitchNotice,
        host: &mut impl Write,
    ) -> Result<(), String> {
        let (panel, advertised) = Panel::read(client, view)
            .map_or_else(|| (None, Vec::new()), |(panel, keys)| (Some(panel), keys));
        if panel.is_none() {
            let counts = self.input.counts();
            if !counts.panel.watches() && !counts.panel.holding() {
                drop(counts);
                return notice
                    .clear(host, &client.screen)
                    .map_err(|err| err.to_string());
            }
        }
        if !client.screen.frame_complete() || client.screen_erased() || client.looks.on() {
            return Ok(());
        }
        let mut keys = self.keys.lock().map_err(|err| err.to_string())?;
        let mut counts = self.input.counts();
        let seen = counts.read;
        // Once the client has the opening marker, it must get the whole paste.
        // A read on its way to the client can already hold that marker.
        let key = TerminalInput::Keys as usize;
        if !counts.panel.watches()
            && (keys.in_paste || counts.split_at.is_some() || seen[key] != counts.flushed[key])
        {
            return Ok(());
        }
        let ready = seen == counts.flushed && counts.split_at.is_none();
        let draft = &mut counts.panel;
        let editor = draft.observe(client, panel, view);
        let mut write = None;
        if ready && draft.paste.is_none() && !draft.refused && !draft.text.is_empty() {
            let restoring = editor && draft.returning.is_some();
            let send = if restoring {
                let text = std::str::from_utf8(&draft.text)
                    .ok()
                    .and_then(|text| client.modes.typed_text(text).ok());
                draft.refused = text.is_none();
                text
            } else if draft.shortcut == Some(Shortcut::Chosen) {
                draft.lone_key(&advertised).map(|key| vec![key])
            } else {
                None
            };
            // A writer can itself be recording the last read. Never wait for it while
            // holding the input counters. Recheck the output under both locks.
            if let Some(bytes) = send
                && let Ok(writer) = client.writer.try_lock()
                && client.output_current()
            {
                if restoring {
                    keys.read(&bytes, false, false);
                }
                draft.clear();
                write = Some((writer, bytes));
            }
        }
        let offer = draft
            .lone_key(&advertised)
            .filter(|_| ready && client.screen.cols() >= 32);
        let hint = offer.map(|key| format!("Enter uses {}. Esc edits draft.", char::from(key)));
        let text = hint.as_deref().or_else(|| draft.notice());
        drop(counts);
        drop(keys);
        if let Some((mut writer, bytes)) = write {
            writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .map_err(|err| err.to_string())?;
        }
        match text {
            Some(text) => notice.show(host, &client.screen, false, text),
            None => notice.clear(host, &client.screen),
        }
        .map_err(|err| err.to_string())?;
        if offer.is_some() && notice.is_shown() && client.output_current() {
            let mut counts = self.input.counts();
            if counts.read == seen && counts.panel.shortcut == Some(Shortcut::Typed) {
                counts.panel.shortcut = Some(Shortcut::Offered);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(panel: Panel) -> Draft {
        Draft {
            panel: Some(panel),
            ..Default::default()
        }
    }

    // [queue.person-answers] [queue.unsure] A panel and a question below it can both hold words.
    #[test]
    fn a_question_below_a_panel_gets_only_its_own_words() {
        use crate::below::tests as below;
        use vapor_proto::home::Given;

        let rows = below::folders();
        let mut requests = rows.requests().unwrap();
        let mut input = InputCounts {
            panel: at(Panel::Aside),
            below: Some(rows.clone()),
            ..Default::default()
        };
        for part in [b"draft\x11".as_slice(), b"\x1b[20", b"0~answer\x1b[201~"] {
            assert!(input.take(part).bytes.is_empty());
        }
        rows.wait(below::PAUSE);
        assert!(input.take(b"\r").bytes.is_empty());
        let given = below::answered(requests.try_recv().ok());
        assert_eq!(given, Some(Given::Text("answer".into())));
        assert_eq!(input.panel.text, b"draft");
        assert!(!rows.here());

        // The next Escape closes the panel and returns its draft to the editor.
        rows.wait(below::PAUSE);
        assert!(input.take(b"\x1b").bytes.is_empty());
        assert_eq!(input.give_up().bytes, b"\x1b");
        assert!(input.panel.returning.is_some());
    }

    #[test]
    fn only_a_lone_shortcut_reaches_a_classic_panel() {
        for key in b"cfxs123456789" {
            let mut draft = at(Panel::Aside);
            assert!(draft.pass(&[*key]).is_empty());
            assert_eq!(draft.lone_key(&[*key]), Some(*key));
            assert!(draft.lone_key(&[]).is_none());
            assert_eq!(draft.pass(b"\x1b[I"), b"\x1b[I");
            assert!(draft.pass(&[*key, b'\r', b'\r']).is_empty());
            assert!(draft.shortcut.is_none());
            assert_eq!(draft.text, [*key, *key]);
        }
        for input in [
            b"\x1b[A".as_slice(),
            b"\x1b[<0;9;8M",
            b"\x03",
            b"\x1b[99;5u",
        ] {
            let mut draft = at(Panel::Model);
            draft.pass(b"s");
            assert_eq!(draft.pass(input), input);
            assert!(draft.shortcut.is_none());
        }
    }

    #[test]
    fn the_classic_panel_keeps_navigation_and_a_person_can_clear_their_words() {
        for panel in [Panel::Aside, Panel::Model, Panel::Status] {
            let mut draft = at(panel);
            for keys in [b"\r".as_slice(), b"\x1b[27u", b"\x1b[B", b"\x1b[<0;1;2M"] {
                assert_eq!(draft.pass(keys), keys);
            }
            assert!(draft.pass("a文\u{7f}".as_bytes()).is_empty());
            assert_eq!(draft.text, b"a");
            assert!(draft.pass(b"\x1b[13u\r\n").is_empty());
            assert!(draft.pass(b"b\x15").is_empty());
            assert!(!draft.holding());
        }
    }

    #[test]
    fn a_lost_paste_end_can_be_discarded_after_a_client_change() {
        let mut draft = at(Panel::Model);
        assert!(draft.pass(b"\x1b[200~partial").is_empty());
        draft.clear();
        draft.panel = None;
        assert!(draft.pass(b"tail\r").is_empty());
        assert!(draft.pass(b"\x15").is_empty());
        assert!(draft.watches());
        draft.paste = Some(Instant::now() - RETURN_WINDOW);
        assert!(draft.notice().unwrap().contains("Ctrl+U"));
        assert!(draft.pass(b"\x15").is_empty());
        assert!(!draft.watches());
        assert_eq!(draft.pass(b"fresh"), b"fresh");
    }

    #[test]
    fn a_classic_panel_keeps_a_bounded_paste_even_across_reads() {
        let paste = "\x1b[200~c文\tend\nline\x1b[201~\r";
        for split in 0..=paste.len() {
            let mut input = InputCounts {
                panel: at(Panel::Aside),
                ..Default::default()
            };
            let (first, second) = paste.as_bytes().split_at(split);
            for part in [first, second] {
                let read = input.take(part);
                assert!(read.bytes.is_empty() && read.whole.is_empty(), "{split}");
            }
            assert_eq!(input.panel.text, "c文\tend\nline".as_bytes());
            assert!(input.panel.paste.is_none() && input.panel.shortcut.is_none());
            assert!(
                input
                    .panel
                    .pass(&vec![b'x'; typed_input::MAX_TYPED_BYTES])
                    .is_empty()
            );
            assert!(input.panel.refused);
            assert_eq!(input.panel.text.len(), typed_input::MAX_TYPED_BYTES);
            assert!(input.panel.pass(b"\x15").is_empty());
            assert!(!input.panel.holding());
        }
    }
}

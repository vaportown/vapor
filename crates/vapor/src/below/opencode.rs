// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.changed] Only the OpenCode broker can own this form. The
//! terminal supplies the person's edit, never the destination or a key.

use super::Rows;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use tokio::sync::watch;
use vapor_notify::question::Field;
use vapor_proto::home::{Need, Reply};
use vapor_vt::VtScreen;

#[derive(Default)]
pub(super) struct Reader {
    pages: Option<Pages>,
    need: Option<Arc<Need>>,
    frame: Option<(u64, (usize, usize), bool)>,
    // [queue.changed] A redraw above the form must not reassign a
    // previous draft. Remember a local comparison value, not the words.
    key: RandomState,
    claimed: Option<(u64, Arc<Need>)>,
    // [queue.changed] A person can answer in OpenCode and start the
    // next form before the broker learns that the first one closed.
    // Ask once at the start of an edit, without sending the text.
    check: watch::Sender<u64>,
    owner: Owner,
    prior: Option<String>,
    answer: Option<(String, Vec<usize>)>,
}

#[derive(Default)]
enum Owner {
    #[default]
    Unknown,
    Checking,
    Current,
}

struct Pages {
    fields: Vec<Field>,
    active: watch::Sender<Option<usize>>,
}

impl Reader {
    pub(super) fn set(&mut self, asks: &super::Asks) {
        let mut candidates = asks
            .needs
            .iter()
            .chain(asks.editor.as_deref())
            .filter(|n| vapor_proto::below::opencode_field(n));
        let active = candidates.next().filter(|_| candidates.next().is_none());
        if active != self.need.as_deref() {
            self.owner = Owner::Unknown;
            self.need = active.cloned().map(Arc::new);
            self.frame = None;
            self.answer = None;
        }
    }

    pub(super) fn draft(&self) -> Option<(&Need, &str, &[usize])> {
        if self.check.is_closed() {
            return None;
        }
        let (text, picks) = self.answer.as_ref()?;
        Some((self.need.as_deref()?, text, picks))
    }

    // Moving away from the same field can hide trailing spaces.
    // This must not let another request claim its previous contents.
    fn fingerprint(key: &RandomState, value: &str) -> u64 {
        key.hash_one(value.trim_end_matches(' '))
    }

    fn read(&self, screen: &VtScreen) -> Option<(String, Vec<usize>)> {
        let rows = screen.visible_lines();
        let read = |prompt: &str, labels: &[&str], many: bool| {
            vapor_vt::question::opencode_write_in(
                screen,
                &rows,
                prompt,
                labels,
                many,
                self.answer.as_ref().map(|(text, _)| text.as_str()),
            )
            .filter(|(text, _)| text.is_empty() || vapor_core::question::shareable(text))
        };
        // The form API doesn't report the tab being edited. Match the
        // complete page against all fields before choosing one, even if
        // two tabs have identical prompts and options. Only the index
        // goes to the broker. Review always follows the original order.
        let page = if let Some(pages) = &self.pages {
            let mut matches = pages
                .fields
                .iter()
                .enumerate()
                .filter_map(|(index, field)| {
                    let labels = field.labels.iter().map(String::as_str).collect::<Vec<_>>();
                    read(&field.prompt, &labels, field.many).map(|answer| (index, field, answer))
                });
            let hit = matches.next().filter(|_| matches.next().is_none());
            let index = hit
                .as_ref()
                .filter(|(_, _, (text, _))| !text.is_empty())
                .map(|(i, _, _)| *i);
            pages.active.send_if_modified(|current| {
                if *current == index {
                    return false;
                }
                *current = index;
                true
            });
            Some(hit?)
        } else {
            None
        };
        // A fresh menu can appear and accept a paste before the next
        // poll reaches us. The old field can prove the editor was emptied.
        // Only a live need can take an answer.
        let need = self
            .need
            .as_ref()
            .or_else(|| self.claimed.as_ref().map(|(_, n)| n))?;
        let (labels, many) = Self::options(need)?;
        let answer = if let Some((_, field, answer)) = page {
            (field.prompt == need.text && field.many == many && field.labels == labels)
                .then_some(answer)?
        } else {
            read(&need.text, &labels, many)?
        };
        // Compare the visible form. OpenCode can omit the title, so
        // unequal broker descriptions can match the same terminal draw.
        if let Some((previous, owner)) = &self.claimed
            && owner.seen != need.seen
            && *previous == Self::fingerprint(&self.key, &answer.0)
            && let Some((labels, many)) = Self::options(owner)
            && read(&owner.text, &labels, many).is_some()
        {
            return None;
        }
        Some(answer)
    }

    fn options(need: &Need) -> Option<(Vec<&str>, bool)> {
        let (answers, many) = match &need.reply {
            Reply::One { answers } => (answers, false),
            Reply::Several { answers } => (answers, true),
            _ => return None,
        };
        let (other, named) = answers.split_last()?;
        if other.id != "other"
            || !named
                .iter()
                .enumerate()
                .all(|(i, answer)| answer.id.parse() == Ok(i))
        {
            return None;
        }
        let labels = named.iter().map(|a| a.label.as_str()).collect::<Vec<_>>();
        Some((labels, many))
    }
}

impl Rows {
    // Register before the broker asks for the first field. A field
    // already on screen at that point belongs to the previous form.
    pub(crate) fn opencode_checks(&self) -> watch::Receiver<u64> {
        let mut state = self.state();
        let source = &mut state.opencode;
        source.prior = source.need.as_ref().map(|n| n.seen.clone());
        source.owner = Owner::Unknown;
        source.frame = None;
        let checks = source.check.subscribe();
        if source.answer.take().is_some() {
            state.version += 1;
            self.tell(&mut state);
        }
        checks
    }

    pub(crate) fn opencode_confirm(&self, ticket: u64) {
        let mut state = self.state();
        let source = &mut state.opencode;
        if matches!(source.owner, Owner::Checking)
            && *source.check.borrow() == ticket
            && !source.check.is_closed()
        {
            source.owner = Owner::Current;
            // Read the latest terminal draw, including anything typed
            // while the broker checked the form.
            source.frame = None;
        }
    }

    pub(crate) fn opencode_pages(&self, fields: &[Field], active: watch::Sender<Option<usize>>) {
        let mut state = self.state();
        state.opencode.pages = Some(Pages {
            fields: fields.to_vec(),
            active,
        });
        state.opencode.frame = None;
    }

    pub(crate) fn opencode(&self, screen: &VtScreen) {
        let mut state = self.state();
        let source = &mut state.opencode;
        if source.pages.take_if(|p| p.active.is_closed()).is_some() {
            source.frame = None;
        }
        if source.need.is_none() && source.pages.is_none() && source.claimed.is_none() {
            return;
        }
        let frame = (screen.frame_complete() && screen.drawn_since_resize()).then(|| {
            (
                screen.screen_epoch(),
                screen.cursor(),
                screen.cursor_shown(),
            )
        });
        if frame == source.frame && !(source.answer.is_some() && source.check.is_closed()) {
            return;
        }
        source.frame = frame;
        let answer = frame.and_then(|_| {
            // Between requests, skip copying the screen unless it has
            // a possible Questions heading in the OpenCode rail.
            if source.need.is_none()
                && source.pages.is_none()
                && !screen.grid().iter().any(|row| {
                    matches!(
                        row.as_slice(),
                        [' ', '┃', ' ', ' ', 'Q', ..] | [' ', ' ', '┃', ' ', ' ', 'Q', ..]
                    )
                })
            {
                return None;
            }
            source.read(screen)
        });
        let answer = match answer {
            Some((text, _)) if text.is_empty() => {
                source.claimed = None;
                source.owner = Owner::Unknown;
                None
            }
            Some(answer) => source.need.as_ref().and_then(|need| {
                if source.check.is_closed() || source.prior.as_ref() == Some(&need.seen) {
                    return None;
                }
                match source.owner {
                    Owner::Unknown => {
                        source.owner = Owner::Checking;
                        source.check.send_modify(|n| *n = n.wrapping_add(1));
                        None
                    }
                    Owner::Checking => None,
                    Owner::Current => {
                        source.claimed = Some((
                            Reader::fingerprint(&source.key, &answer.0),
                            Arc::clone(need),
                        ));
                        Some(answer)
                    }
                }
            }),
            None => {
                source.owner = Owner::Unknown;
                None
            }
        };
        if answer != source.answer {
            source.answer = answer;
            state.version += 1;
            self.tell(&mut state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::below::tests::question;
    use vapor_proto::{
        below::Fetch,
        home::{Client, Need, Reply},
    };

    fn field(many: bool) -> Need {
        let mut n = question("native-1", &["Phone", "Tablet"]);
        n.id = format!("native-{:032x}", 1);
        n.seen = vapor_proto::below::opencode_version(1, many);
        n.client = Some(Client::OpenCode);
        n.text = "Target\nWhich targets?\n\nPhone\nUse Phone\n\nTablet\nUse Tablet".into();
        if many && let Reply::One { answers } = n.reply {
            n.reply = Reply::Several { answers };
        }
        n
    }

    fn panel(many: bool, answer: &str) -> String {
        let choices = if many {
            "Target  Submit\n\nWhich targets?\n\n1. [✓] Phone\n       Use Phone\n2. [ ] Tablet\n       Use Tablet\n3. [✓] "
        } else {
            "Which targets?\n\n1. Phone\n   Use Phone\n2. Tablet\n   Use Tablet\n3. "
        };
        let keys = if many {
            "⇆ tab  enter done  esc close"
        } else {
            "enter submit  esc close"
        };
        let mut raw = String::from("\x1b[H\x1b[2J");
        for line in format!("\nQuestions\n\n{choices}{answer}\n\n{keys}\n\n").lines() {
            raw.push_str("  ┃");
            if !line.is_empty() {
                raw.push_str("  ");
                raw.push_str(line);
            }
            raw.push_str("\r\n");
        }
        raw + &format!(
            "\x1b[{};{}H",
            if many { 12 } else { 10 },
            if many { 13 } else { 9 } + answer.len()
        )
    }

    fn asking(needs: Vec<Need>) -> (Rows, watch::Receiver<u64>) {
        let rows = crate::below::tests::asking(vec![]);
        let checks = rows.opencode_checks();
        rows.ask(needs);
        (rows, checks)
    }

    fn see(rows: &Rows, screen: &mut VtScreen, raw: &str) {
        screen.feed(raw.as_bytes());
        rows.opencode(screen);
        // The usual case has a live form on the private server.
        let ticket = *rows.state().opencode.check.borrow();
        rows.opencode_confirm(ticket);
        rows.opencode(screen);
        rows.draw();
    }

    // [queue.changed] The broker has the field even when the person
    // turned off the second copy of the question below the session.
    #[test]
    fn opencode_custom_answer_survives_leaving_the_field_and_wrapping() {
        for many in [false, true] {
            let (rows, _checks) = asking(vec![]);
            let mut screen = VtScreen::new(32, 44, 0);
            rows.set(super::super::Asks {
                editor: Some(Box::new(field(many))),
                ..Default::default()
            });
            let original =
                "a long answer with some spaces and maybe many more sample words to wrap";
            let (active, saved) = if many {
                let active = panel(
                    true,
                    "a long answer with some\n       spaces and maybe many more\n       sample words to wrap",
                );
                let active = active.rsplit_once("\x1b[").unwrap().0.to_owned() + "\x1b[14;33H";
                let saved = active.replace(
                    "⇆ tab  enter done  esc close",
                    "⇆     ↑↓       enter      esc\r\n  ┃  tab   select   toggle     dismiss",
                );
                (active, saved)
            } else {
                let active = panel(
                    false,
                    "a long answer with some spaces\n   and maybe many more sample\n   words to wrap",
                );
                let active = active.rsplit_once("\x1b[").unwrap().0.to_owned() + "\x1b[12;22H";
                let saved = active
                    .replace(
                        "enter submit  esc close",
                        "↑↓ select  enter submit  esc dismiss",
                    )
                    .replace("spaces\r", "spaces✓\r");
                (active, saved)
            };
            for frame in [&active, &saved] {
                see(&rows, &mut screen, frame);
                let writing = rows.told().borrow().writing.clone();
                assert_eq!(writing.len(), 1, "{frame}");
                assert!(rows.latest().lines.is_empty());
                let copy = rows
                    .draft(Fetch {
                        writing: writing[0].clone(),
                        request: 10,
                    })
                    .unwrap();
                assert_eq!(copy.text.0, original);
                assert_eq!(copy.picks, if many { vec![0] } else { vec![] });
            }
            let unchecked = if many {
                saved.replace("3. [✓]", "3. [ ]")
            } else {
                saved.replace("spaces✓", "spaces")
            };
            see(&rows, &mut screen, &unchecked);
            assert!(rows.told().borrow().writing.is_empty());
        }
    }

    // [queue.person-answers] Even a field with identical wording from
    // the session itself has no claim on a brokered answer.
    #[test]
    fn only_a_brokered_field_can_request_opencodes_private_editor() {
        let mut other = field(false);
        other.seen = vapor_proto::below::native_version(1, false);
        let mut changed = field(false);
        changed.id = format!("native-{:032x}", 2);
        for fields in [vec![other], vec![changed], vec![field(false), field(true)]] {
            let (rows, _checks) = asking(fields);
            let mut screen = VtScreen::new(32, 82, 0);
            see(&rows, &mut screen, &panel(false, "Watch"));
            assert!(rows.told().borrow().writing.is_empty());
        }
    }

    // [queue.first] Switching tabs before answering follows the active
    // edit, with no draft transfer to a different or ambiguous field.
    #[test]
    fn a_draft_on_a_later_opencode_tab_has_one_destination() {
        let mut target = field(true);
        target.text = target.text.replace("Target", "Target · 2 of 2");
        let mut format = target.clone();
        format.text = format
            .text
            .replace("Target · 2", "Format · 1")
            .replace("Which targets?", "Which format?");
        let (rows, _checks) = asking(vec![format.clone()]);
        let mut screen = VtScreen::new(32, 82, 0);
        let frame = panel(true, "Mine").replace("Target  Submit", "Format  Target  Submit");
        let page = |n: &Need| Field {
            prompt: n.text.clone(),
            labels: vec!["Phone".into(), "Tablet".into()],
            many: true,
        };
        let (show, tab) = watch::channel(None);
        rows.opencode_pages(&[page(&format), page(&target)], show);
        see(&rows, &mut screen, &frame);
        assert_eq!(*tab.borrow(), Some(1));
        assert!(rows.told().borrow().writing.is_empty());
        rows.ask(vec![target.clone()]);
        see(&rows, &mut screen, &frame);
        let writing = rows.told().borrow().writing.clone();
        assert_eq!(writing.len(), 1);
        assert_eq!(
            rows.draft(Fetch {
                writing: writing[0].clone(),
                request: 1
            })
            .unwrap()
            .text
            .0,
            "Mine"
        );
        let (show, tab) = watch::channel(None);
        format.text = format.text.replace("Which format?", "Which targets?");
        rows.opencode_pages(&[page(&format), page(&target)], show);
        see(&rows, &mut screen, &frame);
        assert!(rows.told().borrow().writing.is_empty());
        assert!(tab.borrow().is_none());
    }

    // [queue.changed] The single-page menu omits the title. A change
    // to that invisible title cannot make an old edit new.
    #[test]
    fn changing_an_unshown_opencode_title_cannot_reclaim_the_old_words() {
        let mut n = field(false);
        let (rows, _checks) = asking(vec![n.clone()]);
        let mut screen = VtScreen::new(32, 82, 0);
        see(&rows, &mut screen, &panel(false, "Watch"));
        assert_eq!(rows.told().borrow().writing.len(), 1);
        n.id = format!("native-{:032x}", 2);
        n.seen = vapor_proto::below::opencode_version(2, false);
        n.text = n.text.replace("Target", "Another");
        rows.ask(vec![n]);
        see(&rows, &mut screen, "");
        assert!(rows.told().borrow().writing.is_empty());
    }

    // [queue.changed] A character left at the old right edge on
    // resize is outside the editor. Wait for a complete redraw.
    #[test]
    fn opencode_does_not_copy_a_stale_cell_past_the_right_margin() {
        let (rows, _checks) = asking(vec![field(false)]);
        let mut screen = VtScreen::new(32, 48, 0);
        let line = "Check the choice and then check the";
        let frame = panel(false, &format!("{line}\n   end"));
        let frame = frame.rsplit_once("\x1b[").unwrap().0.to_owned() + "\x1b[11;12H";
        see(
            &rows,
            &mut screen,
            &frame.replace(line, &format!("{line}    X")),
        );
        assert!(rows.told().borrow().writing.is_empty());
        see(&rows, &mut screen, &frame);
        assert_eq!(rows.told().borrow().writing.len(), 1);
    }

    // [queue.changed] OpenCode tightens both margins and wraps the
    // key bar on a compact terminal. Never join rows from two widths.
    #[test]
    fn compact_opencode_frames_require_one_rail_and_preserve_repeat_edits() {
        for (cols, many) in [(40, false), (40, true), (32, false), (32, true), (30, true)] {
            let mut n = field(many);
            let (rows, _checks) = asking(vec![n.clone()]);
            let mut screen = VtScreen::new(32, cols, 0);
            let frame = panel(many, "Watch")
                .replace("  ┃", " ┃")
                .replace(";14H", ";13H")
                .replace(";18H", ";17H");
            let frame = if cols <= 32 {
                frame.replace(
                    "⇆ tab  enter done  esc close",
                    "⇆     enter      esc\r\n ┃  tab   done       close",
                )
            } else {
                frame
            };
            see(&rows, &mut screen, &frame);
            assert_eq!(rows.told().borrow().writing.len(), 1);
            see(&rows, &mut screen, &frame.replacen(" ┃  3.", "  ┃  3.", 1));
            assert!(rows.told().borrow().writing.is_empty());
            rows.ask(vec![]);
            let keys = match (cols, many) {
                (30, true) => {
                    "⇆   ↑↓    enter  esc\r\n ┃  ta  sele  toggl  dismi\r\n ┃  b   ct    e      ss"
                }
                (32, false) => "↑↓      enter    esc\r\n ┃  select  submit   dismiss\r\n ┃",
                (32, true) => {
                    "⇆   ↑↓     enter   esc\r\n ┃  ta  selec  toggle  dismi\r\n ┃  b   t              ss"
                }
                (_, false) => "↑↓        enter       esc\r\n ┃  select    submit      dismiss",
                (_, true) => "⇆     ↑↓      enter     esc\r\n ┃  tab   select  toggle    dismiss",
            };
            let hint = if cols <= 32 && many {
                "Type your own\n       answer"
            } else {
                "Type your own answer"
            };
            let menu = panel(many, hint)
                .replace("  ┃", " ┃")
                .replace("3. [✓]", "3. [ ]")
                .replace("⇆ tab  enter done  esc close", keys)
                .replace("enter submit  esc close", keys);
            let menu = if cols == 30 {
                menu.replace("3. [ ]", "3 [ ]")
                    .replace("       answer", ".     answer")
            } else {
                menu
            };
            see(&rows, &mut screen, &menu);
            see(&rows, &mut screen, &frame);
            assert!(rows.told().borrow().writing.is_empty());
            n.id = format!("native-{:032x}", 2);
            n.seen = vapor_proto::below::opencode_version(2, many);
            rows.ask(vec![n]);
            see(&rows, &mut screen, "");
            assert_eq!(rows.told().borrow().writing.len(), 1);
        }
    }

    // [queue.changed] Answering in OpenCode can replace a form before
    // the broker's next poll. The first request is still registered
    // when the next empty menu and the person's paste both arrive.
    #[test]
    fn a_retiring_opencode_request_cannot_claim_the_next_paste() {
        for many in [true, false] {
            let mut old = field(many);
            let (rows, mut checks) = asking(vec![old.clone()]);
            let mut screen = VtScreen::new(32, 82, 0);
            let frame = panel(many, "Watch");
            see(&rows, &mut screen, &frame);
            assert_eq!(rows.told().borrow().writing.len(), 1);
            let hint = panel(many, "Type your own answer")
                .replace(";29H", ";9H")
                .replace(";33H", ";13H");
            see(&rows, &mut screen, &hint);
            checks.borrow_and_update();
            screen.feed(frame.as_bytes());
            rows.opencode(&screen);
            assert!(checks.has_changed().unwrap());
            assert!(
                rows.told().borrow().writing.is_empty(),
                "old ID claimed the paste"
            );
            // The local server rejected the old ID. Even if a fresh
            // broker starts before withdrawal, it cannot bless that ID.
            let rejected = *checks.borrow_and_update();
            drop(checks);
            let mut fresh = rows.opencode_checks();
            rows.opencode(&screen);
            assert!(!fresh.has_changed().unwrap());
            rows.ask(vec![]);
            old.id = format!("native-{:032x}", 2);
            old.seen = vapor_proto::below::opencode_version(2, many);
            rows.ask(vec![old]);
            rows.opencode(&screen);
            assert!(fresh.has_changed().unwrap());
            rows.opencode_confirm(rejected);
            rows.opencode(&screen);
            assert!(rows.told().borrow().writing.is_empty());
            rows.opencode_confirm(*fresh.borrow_and_update());
            rows.opencode(&screen);
            assert_eq!(rows.told().borrow().writing.len(), 1);
            screen.feed(panel(many, "Watch again").as_bytes());
            rows.opencode(&screen);
            assert!(!fresh.has_changed().unwrap(), "one check per edit");
            drop(fresh);
            rows.opencode(&screen);
            assert!(rows.told().borrow().writing.is_empty());
        }
    }

    // [queue.changed] A quick paste can open the editor and fill it
    // in one draw. Only the menu ever showed the empty field.
    #[test]
    fn opencode_can_repeat_the_same_words_without_a_focused_hint_draw() {
        for (many, delayed) in [(false, true), (true, true), (false, false), (true, false)] {
            let mut n = field(many);
            let (rows, _checks) = asking(vec![n.clone()]);
            let mut screen = VtScreen::new(32, 82, 0);
            let frame = panel(many, "Watch");
            see(&rows, &mut screen, &frame);
            let before = rows.told().borrow().writing.clone();
            assert_eq!(before.len(), 1);
            n.id = format!("native-{:032x}", 2);
            n.seen = vapor_proto::below::opencode_version(2, many);
            // The client can draw and fill the next question before
            // the broker reports the new field to this terminal.
            rows.ask(if delayed { vec![] } else { vec![n.clone()] });
            let hint = panel(many, "Type your own answer")
                .replace("3. [✓] ", "3. [ ] ")
                .replace(
                    "⇆ tab  enter done  esc close",
                    "⇆ tab  ↑↓ select  enter toggle  esc dismiss",
                )
                .replace(
                    "enter submit  esc close",
                    "↑↓ select  enter submit  esc dismiss",
                );
            see(&rows, &mut screen, &hint);
            assert!(rows.told().borrow().writing.is_empty());
            see(&rows, &mut screen, &frame);
            if delayed {
                assert!(rows.told().borrow().writing.is_empty());
                rows.ask(vec![n]);
                see(&rows, &mut screen, "");
            }
            let after = rows.told().borrow().writing.clone();
            assert_eq!(after.len(), 1, "many={many}, delayed={delayed}");
            assert_ne!(after[0].seen, before[0].seen);
        }
    }

    // [queue.first] A change in the caret alone can insert spaces.
    // It must revoke any read of the shorter draft.
    #[test]
    fn opencode_word_breaks_survive_the_private_read() {
        for many in [true, false] {
            let (rows, _checks) = asking(vec![field(many)]);
            let mut screen = VtScreen::new(32, 82, 0);
            let mut prior = None;
            for text in ["North", "North ", "North   "] {
                see(
                    &rows,
                    &mut screen,
                    &format!("{}\x1b[?25h", panel(many, text)),
                );
                let writing = rows.told().borrow().writing[0].clone();
                if let Some(before) = prior.replace(writing.clone()) {
                    assert!(
                        rows.draft(Fetch {
                            writing: before,
                            request: 7
                        })
                        .is_none()
                    );
                }
                let copy = rows
                    .draft(Fetch {
                        writing,
                        request: 8,
                    })
                    .unwrap();
                assert_eq!(copy.text.0, text);
            }
        }
    }

    // [queue.changed] The terminal can show the caret in a separate
    // packet without changing any cell or moving the insertion point.
    #[test]
    fn opencode_rechecks_a_word_break_when_only_the_caret_changes() {
        for many in [false, true] {
            let (rows, _checks) = asking(vec![field(many)]);
            let mut screen = VtScreen::new(32, 82, 0);
            see(&rows, &mut screen, &panel(many, "North "));
            assert!(rows.told().borrow().writing.is_empty());
            see(&rows, &mut screen, "\x1b[?25h");
            let shown = rows.told().borrow().writing.clone();
            assert_eq!(shown.len(), 1);
            let get = || {
                rows.draft(Fetch {
                    writing: shown[0].clone(),
                    request: 9,
                })
            };
            assert_eq!(get().unwrap().text.0, "North ");
            see(&rows, &mut screen, "\x1b[?25l");
            assert!(rows.told().borrow().writing.is_empty());
            assert!(get().is_none());
        }
    }

    // [queue.changed] A closed checkbox row hides the right margin.
    // A different word or a new question must not inherit the spaces.
    #[test]
    fn opencode_saved_notes_restore_the_last_space() {
        let (rows, _checks) = asking(vec![field(true)]);
        let mut screen = VtScreen::new(32, 82, 0);
        let closed = |text: &str| {
            panel(true, text).replace(
                "⇆ tab  enter done  esc close",
                "⇆ tab  ↑↓ select  enter toggle  esc dismiss",
            )
        };
        let copy = || {
            let writing = rows.told().borrow().writing[0].clone();
            rows.draft(Fetch {
                writing,
                request: 8,
            })
            .unwrap()
            .text
            .0
        };
        let open = panel(true, "North ") + "\x1b[?25h";
        see(&rows, &mut screen, &open);
        assert_eq!(copy(), "North ");
        see(&rows, &mut screen, &closed("North"));
        assert_eq!(copy(), "North ");
        see(&rows, &mut screen, &panel(true, "North"));
        assert_eq!(copy(), "North");
        see(&rows, &mut screen, &open);
        see(&rows, &mut screen, &closed("West"));
        assert_eq!(copy(), "West");
        see(&rows, &mut screen, &open);
        rows.ask(vec![]);
        let mut next = field(true);
        next.id = format!("native-{:032x}", 2);
        next.seen = vapor_proto::below::opencode_version(2, true);
        rows.ask(vec![next]);
        see(&rows, &mut screen, &closed("North"));
        assert!(rows.told().borrow().writing.is_empty());
    }

    #[test]
    fn opencode_custom_answer_is_available_only_for_the_matching_live_form() {
        for many in [true, false] {
            let need = field(many);
            let (rows, _checks) = asking(vec![need.clone()]);
            let mut screen = VtScreen::new(32, 82, 0);
            let frame = panel(many, "Watch");
            see(&rows, &mut screen, &frame);
            let writing = rows.told().borrow().writing.clone();
            assert_eq!(writing.len(), 1);
            assert!(!serde_json::to_string(&writing).unwrap().contains("Watch"));
            let get = || {
                rows.draft(Fetch {
                    writing: writing[0].clone(),
                    request: 9,
                })
            };
            let copy = get().unwrap();
            assert_eq!(copy.text.0, "Watch");
            assert_eq!(copy.picks, if many { vec![0] } else { vec![] });
            see(&rows, &mut screen, &panel(many, "Laptop"));
            assert!(get().is_none());
            assert_eq!(rows.told().borrow().writing.len(), 1);
            for wrong in [
                frame.replace("Which targets?", "Which sizes?"),
                frame.replace("Phone", "Desktop"),
                frame.replace("esc close", "esc dismiss"),
                format!("{frame}\x1b[H"),
                format!("{frame}\x1b[25;1H❯ hello"),
                panel(many, "Type your own answer")
                    .replace(";29H", ";9H")
                    .replace(";33H", ";13H"),
            ] {
                see(&rows, &mut screen, &wrong);
                assert!(rows.told().borrow().writing.is_empty(), "{wrong:?}");
            }
            see(&rows, &mut screen, &frame);
            assert_eq!(rows.told().borrow().writing.len(), 1);
            rows.ask(vec![]);
            assert!(rows.told().borrow().writing.is_empty());
            assert!(rows.requests().unwrap().try_recv().is_err());
            // [queue.changed] A new request with identical wording cannot
            // take the draft from the last draw of the previous request.
            let mut next = need;
            next.id = format!("native-{:032x}", 2);
            next.seen = vapor_proto::below::opencode_version(2, many);
            rows.ask(vec![next]);
            see(&rows, &mut screen, "");
            assert!(rows.told().borrow().writing.is_empty());
            // A status update outside Questions is not a new editor.
            let (row, col) = screen.cursor();
            see(
                &rows,
                &mut screen,
                &format!("\x1b[1;1H.\x1b[{};{}H", row + 1, col + 1),
            );
            assert!(rows.told().borrow().writing.is_empty());
            // The person can also enter the same words in a new,
            // visibly empty editor. Only that field gets the new copy.
            let hint = panel(many, "Type your own answer")
                .replace(";29H", ";9H")
                .replace(";33H", ";13H");
            see(&rows, &mut screen, &hint);
            assert!(rows.told().borrow().writing.is_empty());
            see(&rows, &mut screen, &frame);
            assert_eq!(rows.told().borrow().writing.len(), 1);
            see(&rows, &mut screen, &panel(many, "Fresh"));
            assert_eq!(rows.told().borrow().writing.len(), 1);
            assert!(get().is_none());
        }
    }
}

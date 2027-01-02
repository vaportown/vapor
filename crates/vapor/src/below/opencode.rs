// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.changed] Only the OpenCode broker can own this form. The
//! terminal supplies the person's edit, never the destination or a key.

use super::Rows;
use tokio::sync::watch;
use vapor_notify::question::Field;
use vapor_proto::home::{Need, Reply};
use vapor_vt::VtScreen;

#[derive(Default)]
pub(super) struct Reader {
    pages: Option<Pages>,
    need: Option<Need>,
    frame: Option<(u64, (usize, usize))>,
    // [queue.changed] A poll or cursor move cannot give an earlier
    // answer to a different request with identical wording.
    claimed: Option<(u64, String)>,
    answer: Option<(String, Vec<usize>)>,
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
        if active != self.need.as_ref() {
            *self = Self {
                need: active.cloned(),
                pages: self.pages.take(),
                claimed: self.claimed.take(),
                ..Self::default()
            };
        }
    }

    pub(super) fn draft(&self) -> Option<(&Need, &str, &[usize])> {
        let (text, picks) = self.answer.as_ref()?;
        Some((self.need.as_ref()?, text, picks))
    }

    fn read(&self, screen: &VtScreen) -> Option<(String, Vec<usize>)> {
        let rows = screen.visible_lines();
        let read = |prompt: &str, labels: &[&str], many: bool| {
            vapor_vt::question::opencode_write_in(screen, &rows, prompt, labels, many)
                .filter(|(text, _)| vapor_core::question::shareable(text))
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
            let index = hit.as_ref().map(|(i, _, _)| *i);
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
        let need = self.need.as_ref()?;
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
        if let Some((_, field, answer)) = page {
            return (field.prompt == need.text && field.many == many && field.labels == labels)
                .then_some(answer);
        }
        read(&need.text, &labels, many)
    }
}

impl Rows {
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
        if source.need.is_none() && source.pages.is_none() {
            return;
        }
        let frame = (screen.frame_complete() && screen.drawn_since_resize())
            .then(|| (screen.screen_epoch(), screen.cursor()));
        if frame == source.frame {
            return;
        }
        source.frame = frame;
        let answer = frame.and_then(|(epoch, _)| {
            if let Some((draw, owner)) = &source.claimed
                && *draw == epoch
                && source.need.as_ref().is_none_or(|n| n.seen != *owner)
            {
                return None;
            }
            let answer = source.read(screen)?;
            source.claimed = Some((epoch, source.need.as_ref()?.seen.clone()));
            Some(answer)
        });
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
    use crate::below::tests::{asking, question};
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

    fn see(rows: &Rows, screen: &mut VtScreen, raw: &str) {
        screen.feed(raw.as_bytes());
        rows.opencode(screen);
        rows.draw();
    }

    // [queue.changed] The broker has the field even when the person
    // turned off the second copy of the question below the session.
    #[test]
    fn opencode_custom_answer_survives_leaving_the_field_and_wrapping() {
        for many in [false, true] {
            let rows = asking(vec![]);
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
            let rows = asking(fields);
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
        let rows = asking(vec![format.clone()]);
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

    #[test]
    fn opencode_custom_answer_is_available_only_for_the_matching_live_form() {
        for many in [true, false] {
            let need = field(many);
            let rows = asking(vec![need.clone()]);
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
            rows.opencode(&screen);
            assert!(rows.told().borrow().writing.is_empty());
            see(&rows, &mut screen, &panel(many, "Fresh"));
            assert_eq!(rows.told().borrow().writing.len(), 1);
            assert!(get().is_none());
        }
    }
}

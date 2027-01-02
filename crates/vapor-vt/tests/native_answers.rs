// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.first] [queue.person-answers] A write-in belongs to the
//! active question. The buttons, feed and logs never carry its words.

use vapor_vt::{
    ClientDialog, ProviderKind, VtScreen, client_dialog_lines, client_rows,
    question::{Question, read_live_question},
};

const CLAUDE: &str = "\
─────────────────────────────────────────────────────────────
  \x1b[1mAsk\x1b[m · Size

  Which size?
    1. Original
       Keep the dimensions
    2. Fit
       Fit the window
  ❯ 3. my draft

  ↑/↓ to navigate · enter to submit · ctrl+g to edit in Vim · esc to cancel";

const AGY: &str = "\
Question
─────────────────────────────────────────────────────────────

\x1b[1mQuestion 1/1: Which size?\x1b[m

  1. Original
  2. Fit
> 3. Write-in...

  Your answer:
  my draft



  \x1b[1menter\x1b[m submit · \x1b[1mesc\x1b[m back
esc to cancel                       ⚑ 1 needs you · alt+[ agents";

const GROK: &str = "\
   ◆ Waiting for answers: Which size?…              1.5s ⇣40 [stop]

  ┃
  ┃  Which size?
  ┃
  ┃
  ┃  1 (○) Original
  ┃  2 (○) Fit
  ┃  z (●) ❯ my draft
  ┃
  ┃  ↑/↓ navigate · y copy                             Enter:edit
  ┃

  \x1b[1mEnter\x1b[m:submit  │  Esc:back                       [unified]";

fn draw(provider: ProviderKind, text: &str, chunk: usize) -> (VtScreen, Vec<String>) {
    let mut screen = VtScreen::new(35, 90, 0);
    let mut raw = text.replace('\n', "\r\n");
    if let Some((row, line)) = text
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("my draft"))
    {
        let end = line.split_once("my draft").unwrap().0.chars().count() + 8;
        raw += &format!("\x1b[{};{}H", row + 1, end + 1);
    }
    for part in raw.as_bytes().chunks(chunk) {
        screen.feed(part);
    }
    let rows = client_rows(provider, &screen);
    (screen, rows)
}

fn live(provider: ProviderKind, text: &str, chunk: usize) -> Option<Question> {
    let (screen, rows) = draw(provider, text, chunk);
    read_live_question(provider, &screen, &rows)
}

const CLIENTS: [(ProviderKind, &str); 3] = [
    (ProviderKind::ClaudeCode, CLAUDE),
    (ProviderKind::Antigravity, AGY),
    (ProviderKind::Grok, GROK),
];

fn verify(provider: ProviderKind, text: &str) {
    for chunk in [1, 13, 4096] {
        let (screen, rows) = draw(provider, text, chunk);
        assert_eq!(
            client_dialog_lines(provider, &rows),
            Some(ClientDialog::Question)
        );
        let q = read_live_question(provider, &screen, &rows).unwrap();
        assert_eq!(q.choice_prompt(), Some("Which size?"));
        assert!(q.original.contains("Original") && q.original.contains("Fit"));
        assert!(!q.original.contains("my draft") && !q.body.contains("my draft"));
        assert_eq!(q.write_in(), Some("my draft"));
    }
}

#[test]
fn claude_keeps_the_options_in_its_editor() {
    verify(ProviderKind::ClaudeCode, CLAUDE);
}
#[test]
fn antigravity_keeps_the_options_in_its_editor() {
    verify(ProviderKind::Antigravity, AGY);
}
#[test]
fn grok_keeps_the_options_in_its_editor() {
    verify(ProviderKind::Grok, GROK);
}

// [queue.first] Escape can uncheck the draft while retaining its text.
#[test]
fn grok_keeps_its_unchecked_draft_when_the_boxes_are_reset() {
    let inactive = GROK.replace("(○)", "[ ]").replace("(●)", "[ ]");
    assert!(live(ProviderKind::Grok, &inactive, 2).is_none());
    let menu = inactive.replace("Enter:edit", "Enter:submit").replace(
        "Enter\x1b[m:submit  │  Esc:back",
        "Tab\x1b[m:next answer  │  Esc:scrollback",
    );
    verify(ProviderKind::Grok, &menu);
    assert!(live(ProviderKind::Grok, &menu.replace("❯ my draft", "❯"), 1).is_none());
}

// [queue.unsure] No draft in a quote, a partial draw, or another prompt.
#[test]
fn a_footer_or_an_old_question_is_insufficient() {
    for (provider, text) in CLIENTS {
        for wrong in [
            text.lines().next_back().unwrap().to_string(),
            format!("{text}\n❯ "),
            text.replace("\x1b[1m", ""),
            text.replace("2. Fit", "1. Fit").replace("2 (○)", "1 (○)"),
        ] {
            if let Some(q) = live(provider, &wrong, 4) {
                assert!(q.write_in().is_none());
                assert!(!q.original.contains("my draft") && !q.body.contains("my draft"));
            }
        }
    }
}

// [queue.unsure] Grok draws only a one-line summary outside the
// editor. A second row left behind by a redraw cannot mean "empty".
#[test]
fn a_grok_preview_with_a_stray_editor_row_is_not_an_empty_editor() {
    let wrong = GROK
        .replace("my draft", "my draft…\n  ┃          tail")
        .replace("Enter\x1b[m:submit  │  Esc:back", "Tab\x1b[m:next answer");
    let panel = live(ProviderKind::Grok, &wrong, 3);
    assert!(panel.is_none_or(|q| q.control == vapor_vt::question::Control::Preview));
}

proptest::proptest! {
    // [queue.person-answers] A split UTF-8 sequence, style or cursor
    // command must not change the identity, text or actions of a form.
    #[test]
    fn a_native_draft_is_independent_of_input_packets(
        which in 0usize..3, text in "[a-zA-Z][a-zA-Z0-9]{1,15}",
        pieces in proptest::collection::vec(1usize..90,1..24)
    ){
        let (provider,panel)=CLIENTS[which];
        let answer=format!("my draft {text} 🪴");
        let raw=panel.replace("my draft",&answer).replace('\n',"\r\n");
        let row=raw.lines().position(|l|l.contains("my draft")).unwrap();
        let col=raw.lines().nth(row).unwrap().split_once("my draft").unwrap().0.chars().count();
        let raw=format!("{raw}\x1b[{};{}H",row+1,col+8+1+text.len()+1+2+1);
        let mut whole=VtScreen::new(35,90,0);
        whole.feed(raw.as_bytes());
        let mut split=VtScreen::new(35,90,0);
        let mut bytes=raw.as_bytes();
        for size in pieces {
            let (next,remaining)=bytes.split_at(size.min(bytes.len()));
            split.feed(next);
            bytes=remaining;
        }
        split.feed(bytes);
        let read=|s:&VtScreen|read_live_question(provider,s,&client_rows(provider,s));
        let full=read(&whole).unwrap();
        proptest::prop_assert_eq!(full.write_in(),Some(answer.as_str()));
        proptest::prop_assert!(!full.body.contains("my draft") && !full.original.contains("my draft"));
        proptest::prop_assert!(read(&split) == Some(full));
    }
}

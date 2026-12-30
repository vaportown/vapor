// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! An OpenRouter search has its own text cursor. Only a chosen ID leaves the list.

pub mod launch;

use crate::cursor::{Field, Typed};
use crate::ends;
use crate::fit::Token;
use crate::picker::{Hit, around, shown, tail, thumb};
use crate::run::Event;
use crate::view::{CellWidth, Code, Cx, Foot, Key, LIST, Line, Piece, Tap, Tone};
use std::sync::{Arc, OnceLock, Weak, mpsc::Sender};
use vapor_proto::home::OpenRouterModel;

/// The client loads the catalog once per visit. Filtering uses only the downloaded data.
pub trait Catalog: std::fmt::Debug + Send + Sync {
    fn search(&self, query: &str, all: bool) -> Matches;
}

#[derive(Debug, Clone, Default)]
pub struct Matches {
    pub models: Vec<Model>,
    pub hidden: usize,
    pub exact_notice: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub id: OpenRouterModel,
    pub price: String,
}

type Loaded = Result<Box<dyn Catalog>, String>;
pub type Load = fn() -> Loaded;
type Answer = Arc<OnceLock<Loaded>>;

#[derive(Debug, Clone, Default)]
pub(crate) struct Reader {
    pub(crate) source: Option<(Load, Sender<Event>)>,
    pub(crate) pending: Weak<OnceLock<Loaded>>,
}

impl Reader {
    /// Leaving and reopening the list during a slow read shares that one read.
    pub(crate) fn load(&mut self) -> Answer {
        if let Some(answer) = self.pending.upgrade()
            && answer.get().is_none()
        {
            return answer;
        }
        let answer = Answer::default();
        if let Some((load, wake)) = self.source.clone() {
            let reply = answer.clone();
            std::thread::spawn(move || {
                let _ = reply.set(load());
                let _ = wake.send(Event::Learned);
            });
            self.pending = Arc::downgrade(&answer);
        } else {
            let _ = answer.set(Err(
                "Run vapor opencode models in a terminal to search.".into()
            ));
        }
        answer
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Search {
    pub(crate) field: Field,
    answer: Answer,
    ready: bool,
    all: bool,
    found: Matches,
    at: usize,
}

impl Search {
    pub(crate) fn new(answer: Answer) -> Self {
        let mut search = Self {
            field: Field::one_line(),
            answer,
            ready: false,
            all: false,
            found: Matches::default(),
            at: 0,
        };
        search.completed();
        search
    }

    pub(crate) fn completed(&mut self) {
        if !self.ready && self.answer.get().is_some() {
            self.ready = true;
            self.filter();
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.ready && self.answer.get().is_some_and(Result::is_err)
    }

    pub(crate) fn retry(&mut self, answer: Answer) {
        self.answer = answer;
        self.ready = false;
        self.completed();
    }

    fn filter(&mut self) {
        self.at = 0;
        if self.ready
            && let Some(Ok(catalog)) = self.answer.get()
        {
            self.found = if self.field.text().len() > 256 {
                Matches::default()
            } else {
                catalog.search(self.field.text(), self.all)
            };
        }
    }

    pub(crate) fn chosen(&self) -> Option<&OpenRouterModel> {
        self.found.models.get(self.at).map(|model| &model.id)
    }

    pub(crate) fn contains(&self, id: &OpenRouterModel) -> bool {
        self.found.models.iter().any(|model| model.id == *id)
    }

    pub(crate) fn paste(&mut self, text: &str) {
        self.field.paste(text);
        self.filter();
    }

    pub(crate) fn key(&mut self, key: Key, cx: &Cx) {
        match key.code {
            Code::Up | Code::Down => {
                self.at = around(self.at, self.found.models.len(), key.code == Code::Down);
            }
            Code::Char('*') => {
                self.all = !self.all;
                self.filter();
            }
            _ if self.field.key(key, cx) == Typed::Changed => self.filter(),
            _ => {}
        }
    }

    pub(crate) fn tap(&mut self, tap: &Tap, cell: u16, cx: &Cx) -> bool {
        self.field.tap_in("search", tap, cell, cx)
    }

    pub(crate) fn foot(&self, cx: &Cx) -> Foot {
        let mut keys = vec![Token::new(Tone::Dim, "Esc back").tap(Hit::Undo.tap())];
        if self.failed() || self.chosen().is_some() {
            let action = if self.failed() { "retry" } else { "choose" };
            let key = ends::key(cx, "Enter", "↵");
            keys.push(Token::new(Tone::Dim, format!("{key} {action}")).tap(Hit::Start.tap()));
        }
        let left = self
            .chosen()
            .map(|id| Token::title(Tone::Dim, id.as_str(), 8));
        Foot {
            left: left.into_iter().collect(),
            right: keys,
        }
    }

    pub(crate) fn lines(&self, cx: &Cx) -> Vec<Line> {
        let hint = if cx.width >= 46 {
            "Find a model · try effort:high or persistent"
        } else {
            "Find a model or try effort:high"
        };
        let mut lines = self.field.lines_in("search", hint, cx);
        let width = usize::from(cx.width);
        if !self.ready {
            lines.push(Line::new(
                LIST,
                vec![Piece::new(Tone::Dim, "Loading OpenRouter models…")],
            ));
            return lines;
        }
        if let Some(Err(why)) = self.answer.get() {
            lines.extend(Line::flow(LIST, Tone::Low, why, width));
            return lines;
        }
        let models = &self.found.models;
        let label = if models.is_empty() {
            "Models".into()
        } else {
            format!("{} of {}", self.at + 1, models.len())
        };
        let toggle = if self.all { "* filtered" } else { "* all" };
        let mut keys = ends::keys(&[(toggle, Hit::Filters)]);
        if !models.is_empty() {
            let arrows = if cx.narrow() {
                "↑↓ · "
            } else {
                "↑↓ move · "
            };
            keys.insert(0, Piece::new(Tone::Dim, arrows));
        }
        lines.push(Line::heading(LIST, label).right(keys));
        if let Some(notice) = self.found.exact_notice {
            lines.extend(Line::flow(LIST, Tone::Dim, notice, width));
        }
        if models.is_empty() {
            let why = if self.field.text().len() > 256 {
                "Shorten the search."
            } else if self.found.hidden > 0 {
                "No matches. Press * to show all."
            } else {
                "No matches. Try another name."
            };
            lines.push(Line::new("empty", vec![Piece::new(Tone::Dim, why)]));
        }
        for i in shown(self.at, models.len(), 6, cx) {
            let model = &models[i];
            let id = model.id.as_str();
            let tap = Hit::OpenRouter(model.id.clone()).tap();
            let tone = if i == self.at { Tone::On } else { Tone::Text };
            let text = tail(id, width.saturating_sub(2));
            let mut row = Line::new(
                format!("model {id}"),
                vec![Piece::tap(tone, format!(" {text} "), tap.clone())],
            );
            row.tap = Some(Tap(tap));
            row.marked = i == self.at;
            if text.width() + model.price.width() + 4 <= width {
                row.right = vec![Piece::new(Tone::Dim, &*model.price)];
            }
            lines.push(row);
            lines.extend(thumb(cx));
        }
        lines
    }
}

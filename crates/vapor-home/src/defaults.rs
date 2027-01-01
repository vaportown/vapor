// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Personal choices for new sessions. The picker and Settings use the same
//! confirmation and send the exact revision the person reviewed.

use crate::cursor::Field;
use crate::fit::Token;
use crate::picker::{self, Pick};
use crate::view::{Code, Cx, Did, Foot, Line, Piece, Tap, Then, Tone, flow};
use vapor_core::strength;
use vapor_proto::connection::{ConnectionDefault, Selection};
use vapor_proto::home::{
    Client, DefaultEdit, Family, Home, HomeRequest, PaidFallback, SUGGESTED_WEEKLY_USD,
    SubscriptionOrder, Target,
};
use vapor_proto::settings::Quality;

pub(crate) const OPEN: &str = "new-sessions";

fn client(home: &Home) -> Option<Client> {
    let personal = &home.choices.personal;
    match home.choices.default.target {
        Target::Mission | Target::Model(Family::Local) => None,
        Target::Model(_) if home.models.is_empty() => personal.home,
        Target::Model(f) => personal.home.or(Some(f.client())),
        Target::Connection(c) => Some(c),
    }
}

pub(crate) fn paid(home: &Home, client: Client) -> Option<&ConnectionDefault> {
    home.choices
        .connection_policy
        .defaults
        .get(&client.provider()?)
}

fn saved(home: &Home, client: Client) -> Option<Family> {
    home.choices
        .personal
        .models
        .iter()
        .copied()
        .find(|f| f.client() == client)
}

fn automatic(home: &Home, client: Client) -> Option<Family> {
    strength::models(client)
        .iter()
        .copied()
        .find(|f| picker::find(home, *f).is_some())
}

fn only_connections(home: &Home, client: Client) -> bool {
    connections(home, client).next().is_some()
        && !home
            .models
            .iter()
            .any(|r| r.client == client && !r.models.is_empty())
}

/// If the requested client has no row, or its logins have no room,
/// the substitute's own source must be safe to use too.
fn review_client(home: &Home) -> Option<Client> {
    let p = &home.choices.personal;
    let requested = client(home)?;
    let model_client = |target| match target {
        Target::Model(family) => Some(family.client()),
        _ => None,
    };
    [
        Some(requested),
        model_client(home.choices.default.target),
        home.choices
            .instead
            .as_ref()
            .and_then(|offer| model_client(offer.choice.target)),
    ]
    .into_iter()
    .flatten()
    .find(|&c| {
        paid(home, c).is_some()
            || p.problems.contains_key(&c)
            || p.home == Some(c) && only_connections(home, c)
    })
}

pub(crate) fn needs_choice(home: &Home) -> bool {
    review_client(home).is_some() || home.choices.personal.error.is_some() && client(home).is_some()
}

/// A saved connection is a suggestion, never consent to use it. The person
/// can choose a subscription from the same list for one start.
pub(crate) fn notice(pick: &Pick, home: &Home) -> Option<String> {
    let choice = pick.choice(home);
    if picker::restricted(home) || picker::binding(&choice, home).is_some() {
        return None;
    }
    let prefs = &home.choices.personal;
    let client = match choice.target {
        Target::Connection(c) if pick.unselected(home) => c,
        _ if pick.explicit() => return None,
        _ => review_client(home).or_else(|| client(home))?,
    };
    if let Some(d) = paid(home, client)
        && (pick.unselected(home) || home.models.is_empty())
    {
        return Some(if d.stale {
            format!("{} changed. Press Tab to review.", d.id)
        } else {
            format!(
                "{} default · {} · Tab to choose",
                client.product_name(),
                d.id
            )
        });
    }
    if let Some(why) = prefs.error.as_ref().or_else(|| prefs.problems.get(&client)) {
        return Some(why.clone());
    }
    if prefs.home == Some(client) && only_connections(home, client) && pick.unselected(home) {
        return Some(format!(
            "Tab to choose a {} connection.",
            client.product_name()
        ));
    }
    let Target::Model(shown) = choice.target else {
        return None;
    };
    if pick.instead(home).is_some() {
        return None;
    }
    if let Some(wish) = saved(home, client)
        && wish != shown
        && picker::find(home, wish).is_none()
    {
        return Some(format!(
            "{} unavailable. Using {}.",
            wish.name(),
            shown.name()
        ));
    }
    (prefs.home.is_some()
        && client != shown.client()
        && !home.models.iter().any(|row| row.client == client))
    .then(|| {
        format!(
            "{} unavailable. Using {}.",
            client.product_name(),
            shown.client().product_name()
        )
    })
}

pub(crate) fn request(home: &Home, edit: DefaultEdit) -> HomeRequest {
    HomeRequest::ChangeDefault {
        revision: home.choices.personal.revision.clone(),
        edit,
    }
}

/// [prompt.default] Give the next step from the screen that shows the reply.
pub(crate) enum SavedIn {
    Prompt,
    Models,
    NewSessions,
}

pub(crate) fn result(home: &Home, edit: &DefaultEdit, place: SavedIn) -> String {
    let (which, what) = match edit {
        DefaultEdit::PaidFallback { enabled, .. } => {
            return if *enabled {
                "Paid fallback on. OpenCode uses your weekly OpenRouter allowance.".into()
            } else {
                "Paid fallback off. Your weekly limit stays in place.".into()
            };
        }
        DefaultEdit::WeeklyAllowance { amount, .. } => {
            return format!("Weekly OpenRouter limit set to ${amount}.");
        }
        DefaultEdit::Order { order } => {
            return format!("Subscription order saved. {}", order_label(*order));
        }
        DefaultEdit::Model { client, model, .. } => {
            (*client, model.map_or("Automatic", Family::name))
        }
        DefaultEdit::Connection { selection, .. } => {
            (Client::for_connection(selection), selection.id.as_str())
        }
        DefaultEdit::ForgetConnection { client, .. } => {
            return format!("{} connection default removed.", client.product_name());
        }
        DefaultEdit::ResetEffort { family } => {
            return format!("{} uses the default effort.", family.name());
        }
        DefaultEdit::Effort { quality } => {
            return format!("Default effort set to {}.", quality.label());
        }
        DefaultEdit::Home { client } => {
            return client.map_or_else(
                || "Home chooses automatically.".into(),
                |c| format!("Home starts with {}.", c.product_name()),
            );
        }
    };
    if home.models.is_empty() {
        return format!(
            "{what} saved for {}. Use Tab to choose a connection.",
            which.product_name()
        );
    }
    let model = matches!(edit, DefaultEdit::Model { .. }).then_some(which);
    with_home(
        home,
        model,
        place,
        format!("{what} saved for {}.", which.product_name()),
    )
}

pub(crate) fn already(home: &Home, model: Family, place: SavedIn) -> String {
    let which = model.client();
    with_home(
        home,
        Some(which),
        place,
        format!("{} is your {} default.", model.name(), which.product_name()),
    )
}

fn with_home(
    home: &Home,
    model_client: Option<Client>,
    place: SavedIn,
    mut result: String,
) -> String {
    let starts = match home.choices.default.target {
        Target::Model(Family::Local) => "Local",
        _ => client(home).map_or("a mission", Client::product_name),
    };
    result.push_str(&format!(" Home starts with {starts}."));
    if model_client.is_some() && client(home) != model_client {
        match place {
            SavedIn::Models => result.push_str(" Press Esc, F4, then N to change Home."),
            SavedIn::Prompt => result.push_str(" Press F4 then N to change Home."),
            SavedIn::NewSessions => {
                result.push_str(&format!(" To change it, select “{}”.", Page::Home.title()));
            }
        }
    }
    result
}

fn lines(text: &str, tone: Tone, cx: &Cx) -> Vec<Line> {
    Line::flow(OPEN, tone, text, cx.width.into())
}

pub(crate) const REVIEW: &str = "connection/review/";
pub(crate) const ACCEPT: &str = "save-default";
pub(crate) const CANCEL: &str = "cancel-default";

/// Keep the proposed change separate from the current highlight and draft.
/// Losing the feed discards the confirmation together with its tap targets.
#[derive(Debug, Clone)]
pub(crate) struct Review {
    revision: String,
    edit: DefaultEdit,
}

impl Review {
    pub(crate) fn needed(edit: &DefaultEdit) -> bool {
        matches!(
            edit,
            DefaultEdit::Connection { .. }
                | DefaultEdit::PaidFallback { enabled: true, .. }
                | DefaultEdit::WeeklyAllowance { .. }
                | DefaultEdit::Model {
                    previous: Some(_),
                    ..
                }
                | DefaultEdit::ForgetConnection { .. }
        )
    }

    pub(crate) fn new(home: &Home, edit: DefaultEdit) -> Self {
        Self {
            revision: home.choices.personal.revision.clone(),
            edit,
        }
    }

    pub(crate) fn confirm(self, home: &Home) -> Result<DefaultEdit, String> {
        let available = match &self.edit {
            DefaultEdit::PaidFallback { seen, .. } | DefaultEdit::WeeklyAllowance { seen, .. } => {
                !picker::restricted(home) && home.choices.paid_fallback.as_ref() == Some(seen)
            }
            DefaultEdit::Connection {
                selection,
                previous,
                ..
            } => {
                home.choices.connections.contains(selection)
                    && paid(home, Client::for_connection(selection)) == previous.as_ref()
                    && home
                        .choices
                        .connection_policy
                        .can_remember(selection.source.provider())
            }
            DefaultEdit::Model {
                client,
                model,
                previous,
                ..
            } => {
                !picker::restricted(home)
                    && paid(home, *client) == previous.as_ref()
                    && model.is_none_or(|f| picker::find(home, f).is_some())
            }
            DefaultEdit::ForgetConnection { client, previous } => {
                paid(home, *client) == Some(previous)
            }
            _ => false,
        };
        if !available
            || home.choices.connections_invalid
            || home.choices.personal.revision != self.revision
        {
            return Err("Your choices changed. Review the default again.".into());
        }
        Ok(self.edit)
    }

    pub(crate) fn foot(&self, cx: &Cx) -> Foot {
        let (short, full) = match self.edit {
            DefaultEdit::PaidFallback { .. } => ("↵ allow paid", "Enter allow paid fallback"),
            DefaultEdit::WeeklyAllowance { .. } => ("↵ set limit", "Enter set weekly limit"),
            _ => ("↵ save", "Enter save default"),
        };
        Foot {
            left: vec![Token::new(Tone::Dim, "Esc cancel").tap(CANCEL)],
            right: vec![Token::new(Tone::Text, if cx.narrow() { short } else { full }).tap(ACCEPT)],
        }
    }

    pub(crate) fn lines(&self, cx: &Cx) -> Vec<Line> {
        let (title, detail, button) = match &self.edit {
            DefaultEdit::PaidFallback {
                seen,
                enabled: true,
            } => {
                let limit = seen
                    .weekly
                    .clone()
                    .unwrap_or_else(|| format!("${SUGGESTED_WEEKLY_USD}"));
                let model = PaidFallback::MODEL;
                let (input, output) = (PaidFallback::MAX_INPUT, PaidFallback::MAX_OUTPUT);
                let terms = if cx.rows < 8 {
                    format!(
                        "All plans full? Home asks first.\nLive sessions automatically send\nturns to OpenCode · {model}\nZDR · Max per 1M · ${input} in, ${output} out"
                    )
                } else if cx.narrow() || cx.rows < 12 {
                    format!(
                        "All plans full? Home asks first.\nRunning sessions send recent turns\nautomatically to {model}.\nOpenCode · Zero Data Retention\nMax per 1M tokens · ${input} in, ${output} out"
                    )
                } else {
                    format!(
                        "When all subscriptions are full, Home asks first. Running personal sessions continue automatically in OpenCode. {model} receives recent turns.\nPer million tokens, up to ${input} for input and ${output} for output. Zero Data Retention required.\nAll Vapor use of OpenRouter on this computer shares the limit."
                    )
                };
                (
                    format!("OpenRouter · {limit}/week"),
                    terms,
                    "Allow paid fallback",
                )
            }
            DefaultEdit::WeeklyAllowance { amount, seen } => (
                format!("Set weekly limit to ${amount}?"),
                format!(
                    "All Vapor OpenRouter use on this computer counts toward this limit. It resets Monday at 00:00 UTC.\nPaid fallback stays {}.",
                    if seen.enabled { "on" } else { "off" }
                ),
                "Set weekly limit",
            ),
            DefaultEdit::Connection { selection: c, .. } => (
                format!(
                    "Use {} for new {} sessions?",
                    c.id,
                    Client::for_connection(c).product_name()
                ),
                format!(
                    "{} · {}\nPayer label · {}\nAPI or cloud charges may apply.",
                    picker::source(c),
                    c.model,
                    c.payer
                ),
                "Use connection",
            ),
            DefaultEdit::Model {
                client,
                model,
                previous: Some(old),
                ..
            } => (
                format!("Use your {} subscription?", client.product_name()),
                format!(
                    "New sessions use {}. You can choose {} for one start.",
                    model.map_or("the automatic model", Family::name),
                    old.id
                ),
                "Use subscription",
            ),
            DefaultEdit::ForgetConnection { client, previous } => (
                format!("Remove the {} default?", client.product_name()),
                format!("You can choose {} for one start.", previous.id),
                "Remove default",
            ),
            _ => return Vec::new(),
        };
        let mut rows = lines(&title, Tone::Title, cx);
        for part in detail.lines() {
            rows.extend(lines(part, Tone::Text, cx));
        }
        rows.push(Line::new(
            OPEN,
            vec![
                Piece::tap(Tone::Changed, button, ACCEPT),
                Piece::tap(Tone::Dim, "   Cancel", CANCEL),
            ],
        ));
        // Use the same movement guard as the connection picker. Even an
        // identical name needs a fresh review after an endpoint change.
        let key = format!(
            "{REVIEW}{}",
            serde_json::to_string(&self.edit).unwrap_or_default()
        );
        for line in &mut rows {
            line.key.clone_from(&key);
            line.asks = true;
        }
        rows[0].marked = cx.focused;
        rows
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Page {
    #[default]
    Main,
    Home,
    Client(Client),
    Effort,
    Paid,
    Weekly,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Main => "New sessions",
            Self::Home => "Home starts with",
            Self::Client(c) => c.product_name(),
            Self::Effort => Quality::LABEL,
            Self::Paid => "Paid fallback",
            Self::Weekly => "Weekly limit",
        }
    }
}

#[derive(Debug)]
enum Action {
    Open(Page),
    Save(DefaultEdit),
}

struct Row {
    key: String,
    text: String,
    action: Action,
    on: bool,
    group: Option<&'static str>,
}

impl Row {
    fn open(page: Page, value: &str) -> Self {
        let label = page.title();
        Self {
            key: label.into(),
            text: format!("{label:<17}  {value}"),
            action: Action::Open(page),
            on: false,
            group: None,
        }
    }

    fn save(label: impl Into<String>, edit: DefaultEdit, on: bool) -> Self {
        let text = label.into();
        let key = match &edit {
            DefaultEdit::Connection { selection, .. } => selection.token(),
            _ => serde_json::to_string(&edit).unwrap_or_default(),
        };
        Self {
            key,
            text,
            action: Action::Save(edit),
            on,
            group: None,
        }
    }
}

fn connections(home: &Home, client: Client) -> impl Iterator<Item = &Selection> {
    home.choices
        .connections
        .iter()
        .filter(move |c| Client::for_connection(c) == client)
}

fn clients(home: &Home) -> Vec<Client> {
    home.choices
        .personal
        .subscription_order()
        .clients()
        .into_iter()
        .filter(|&c| {
            home.models
                .iter()
                .any(|r| r.client == c && !r.models.is_empty())
                || connections(home, c).next().is_some()
                || paid(home, c).is_some()
        })
        .collect()
}

fn summary(home: &Home, c: Client) -> String {
    if let Some(d) = paid(home, c) {
        return if d.stale {
            format!("{} · changed", d.id)
        } else {
            format!("{} · connection", d.id)
        };
    }
    if let Some(f) = saved(home, c) {
        return if picker::find(home, f).is_some() {
            f.name().into()
        } else {
            format!("{} · unavailable", f.name())
        };
    }
    if let Some(f) = automatic(home, c) {
        format!("Automatic · {}", f.name())
    } else {
        "Choose each time".into()
    }
}

fn client_options(home: &Home, c: Client) -> Vec<Row> {
    let mut rows = Vec::new();
    let policy = &home.choices.connection_policy;
    let previous = paid(home, c);
    let choices = connections(home, c);
    let mixed = connections(home, c).next().is_some() || previous.is_some();
    if let Some(row) = home
        .models
        .iter()
        .find(|r| r.client == c && !r.models.is_empty())
        && !previous.is_some_and(|d| d.admin)
    {
        let mut model = |family: Option<Family>, label: String| {
            let edit = DefaultEdit::Model {
                client: c,
                model: family,
                effort: None,
                ultra: false,
                previous: previous.cloned(),
            };
            rows.push(Row::save(
                label,
                edit,
                previous.is_none() && saved(home, c) == family,
            ));
        };
        let auto = automatic(home, c).map_or("unavailable", Family::name);
        model(None, format!("Automatic · {auto}"));
        for m in crate::chooser::best_first(row) {
            model(Some(m.family), m.family.name().to_owned());
        }
        if mixed {
            rows[0].group = Some("Subscription");
        }
    }
    let first = rows.len();
    if let Some(provider) = c.provider()
        && policy.can_remember(provider)
    {
        for selection in choices {
            let text = format!(
                "{} · {}\nPayer label · {}",
                selection.id, selection.model, selection.payer
            );
            let edit = DefaultEdit::Connection {
                selection: selection.clone(),
                previous: previous.cloned(),
                folder: None,
            };
            rows.push(Row::save(
                text,
                edit,
                previous.is_some_and(|d| d.matches(selection)),
            ));
        }
        if let Some(previous) = previous.filter(|p| first == 0 || p.stale) {
            let edit = DefaultEdit::ForgetConnection {
                client: c,
                previous: previous.clone(),
            };
            rows.push(Row::save(
                format!("Remove {} default", previous.id),
                edit,
                false,
            ));
        }
    }
    if let Some(row) = rows.get_mut(first) {
        row.group = Some("API or cloud");
    }
    rows
}

fn order_label(order: SubscriptionOrder) -> String {
    order.clients().map(Client::name).join(" → ")
}

fn subscription_options(home: &Home) -> bool {
    !picker::restricted(home) && home.models.iter().any(|r| r.client != Client::OpenCode)
}

fn home_options(home: &Home) -> Vec<Row> {
    let personal = &home.choices.personal;
    let active = !matches!(
        home.choices.default.target,
        Target::Mission | Target::Model(Family::Local)
    );
    let subscriptions = subscription_options(home);
    let mut rows = Vec::new();
    if subscriptions {
        let on = active && !personal.home.is_some_and(|c| only_connections(home, c));
        let current = personal.subscription_order();
        let mut orders = vec![SubscriptionOrder::default()];
        for client in current.clients() {
            let order = current.prefer(client.provider().expect("subscription"));
            if !orders.contains(&order) {
                orders.push(order);
            }
        }
        for order in orders {
            let mut row = Row::save(
                order_label(order),
                DefaultEdit::Order { order },
                on && personal.subscription_order() == order,
            );
            if order == SubscriptionOrder::default() {
                row.group = Some("Default subscription order");
            } else if rows.len() == 1 {
                row.group = Some("Move a client to the front");
            }
            rows.push(row);
        }
    } else {
        rows.push(Row::save(
            "Automatic",
            DefaultEdit::Home { client: None },
            active && personal.home.is_none(),
        ));
    }
    let first_connection = rows.len();
    for c in clients(home) {
        if !subscriptions || only_connections(home, c) {
            let mut row = Row::save(
                c.product_name(),
                DefaultEdit::Home { client: Some(c) },
                active && personal.home == Some(c),
            );
            if subscriptions && rows.len() == first_connection {
                row.group = Some("API or cloud");
            }
            rows.push(row);
        }
    }
    rows
}

fn main_options(home: &Home) -> Vec<Row> {
    let p = &home.choices.personal;
    let clients = clients(home);
    let mut rows = Vec::new();
    if subscription_options(home)
        || clients.len() > 1
        || p.home.is_some_and(|c| !clients.contains(&c))
        || matches!(
            home.choices.default.target,
            Target::Mission | Target::Model(Family::Local)
        )
    {
        // [prompt.default] Automatic chooses a client before using its model preference.
        let value = match home.choices.default.target {
            Target::Mission => "Mission".into(),
            Target::Model(Family::Local) => "Local".into(),
            _ if subscription_options(home)
                && !p.home.is_some_and(|c| only_connections(home, c)) =>
            {
                order_label(p.subscription_order())
            }
            _ if let Some(c) = p.home => c.product_name().to_owned(),
            _ => client(home).map_or_else(
                || "Automatic".into(),
                |c| format!("Automatic · {}", c.name()),
            ),
        };
        rows.push(Row::open(Page::Home, &value));
    }
    for c in clients {
        rows.push(Row::open(Page::Client(c), &summary(home, c)));
    }
    if !picker::restricted(home) {
        let enabled = home
            .choices
            .paid_fallback
            .as_ref()
            .is_some_and(|s| s.enabled);
        rows.push(Row::open(
            Page::Paid,
            if enabled { "On · OpenCode" } else { "Off" },
        ));
        if let Some(settings) = &home.choices.paid_fallback {
            rows.push(Row::open(
                Page::Weekly,
                settings.weekly.as_deref().unwrap_or("No limit"),
            ));
        }
    }
    if home
        .models
        .iter()
        .any(|r| r.client != Client::OpenCode && !r.models.is_empty())
    {
        if let Some(row) = &home.settings.quality {
            rows.push(Row::open(Page::Effort, row.value.label()));
        }
        let first = rows.len();
        for f in Family::ALL {
            let effort = p
                .efforts
                .iter()
                .find(|(family, _)| *family == f)
                .map(|(_, e)| e.name());
            let ultra = p.ultra.contains(&f);
            if effort.is_some() || ultra {
                let label = format!(
                    "Reset {} · {}{}",
                    f.name(),
                    effort.unwrap_or_default(),
                    if ultra { " Ultra" } else { "" }
                );
                rows.push(Row::save(
                    label,
                    DefaultEdit::ResetEffort { family: f },
                    false,
                ));
            }
        }
        if let Some(row) = rows.get_mut(first) {
            row.group = Some("Saved effort · reset to follow the default");
        }
    }
    rows
}

#[derive(Debug, Default)]
pub(crate) struct Menu {
    page: Page,
    selected: Option<String>,
    review: Option<Review>,
    usd: Option<Box<Field>>,
}

impl Menu {
    pub(super) fn editing(&self) -> bool {
        self.usd.is_some() && self.review.is_none()
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        let Some(field) = self.usd.as_mut() else {
            return false;
        };
        // A paste during review starts another edit. Neither the old
        // approval nor the paste should fall through to the draft.
        if self.review.take().is_some() {
            field.select_all();
        }
        if !field.paste(text) {
            field.set("");
        }
        true
    }

    pub(super) fn field(&mut self) -> Option<&mut Field> {
        if self.review.is_some() {
            return None;
        }
        self.usd.as_deref_mut()
    }

    fn rows(&self, home: &Home) -> Vec<Row> {
        match self.page {
            Page::Main => main_options(home),
            Page::Client(c) => client_options(home, c),
            Page::Home => home_options(home),
            Page::Paid | Page::Weekly => {
                let Some(seen) = home
                    .choices
                    .paid_fallback
                    .as_ref()
                    .filter(|_| !picker::restricted(home))
                else {
                    return Vec::new();
                };
                if self.page == Page::Paid {
                    return [false, true]
                        .into_iter()
                        .map(|enabled| {
                            let label = if enabled {
                                format!("On · {} in OpenCode", PaidFallback::MODEL)
                            } else {
                                "Off · Wait for a subscription".into()
                            };
                            Row::save(
                                label,
                                DefaultEdit::PaidFallback {
                                    seen: seen.clone(),
                                    enabled,
                                },
                                seen.enabled == enabled,
                            )
                        })
                        .collect();
                }
                // [screen.select] Keep an invalid paste in the editor. Never
                // put arbitrary text into a tap target or price confirmation.
                let amount = self
                    .usd
                    .as_ref()
                    .and_then(|f| vapor_core::choice::weekly_usd(f.text()));
                vec![Row::save(
                    amount.map_or_else(
                        || "Review weekly limit".into(),
                        |a| format!("Review ${a} per week"),
                    ),
                    DefaultEdit::WeeklyAllowance {
                        seen: seen.clone(),
                        amount: amount.unwrap_or_default().into(),
                    },
                    false,
                )]
            }
            Page::Effort => Quality::ALL
                .into_iter()
                .map(|q| {
                    Row::save(
                        format!("{} · {}", q.label(), q.says()),
                        DefaultEdit::Effort { quality: q },
                        home.settings.quality.as_ref().is_some_and(|r| r.value == q),
                    )
                })
                .collect(),
        }
    }

    fn index(&self, rows: &[Row]) -> Option<usize> {
        if self.page == Page::Weekly {
            return (!rows.is_empty()).then_some(0);
        }
        if let Some(key) = &self.selected {
            return rows.iter().position(|r| r.key == *key);
        }
        rows.iter().position(|r| r.on).or(Some(0))
    }

    pub(crate) fn title(&self) -> &'static str {
        match (&self.review, self.page) {
            (Some(_), Page::Paid | Page::Weekly) | (None, _) => self.page.title(),
            _ => "Save default",
        }
    }

    pub(crate) fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        if let Some(review) = &self.review {
            return review.foot(cx);
        }
        let rows = self.rows(home);
        let Some(row) = self.index(&rows).and_then(|i| rows.get(i)) else {
            return Foot::default();
        };
        let action = match &row.action {
            _ if row.on => "keep",
            Action::Open(_) => "open",
            Action::Save(DefaultEdit::ResetEffort { .. }) => "reset",
            Action::Save(edit) if Review::needed(edit) => "review",
            Action::Save(_) => "save",
        };
        Foot {
            left: vec![Token::new(
                Tone::Dim,
                if self.page == Page::Weekly {
                    "Type USD"
                } else {
                    "↑↓ choose"
                },
            )],
            right: crate::settings::enter(action, action, cx)
                .into_iter()
                .map(|token| token.tap(row.key.clone()))
                .collect(),
        }
    }

    pub(crate) fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        if let Some(review) = &self.review {
            return review.lines(cx);
        }
        let rows = self.rows(home);
        let index = self.index(&rows);
        let mut out = Vec::new();
        let p = &home.choices.personal;
        for why in p.error.iter().chain(p.problems.values()) {
            out.extend(lines(why, Tone::Caution, cx));
        }
        if rows.is_empty() && matches!(self.page, Page::Paid | Page::Weekly) {
            out.extend(lines("Paid fallback needs OpenRouter. Run vapor opencode login in your terminal, then return here.", Tone::Dim, cx));
            return out;
        } else if rows.is_empty() {
            out.extend(lines(
                "No choices are available. Press Esc to go back.",
                Tone::Dim,
                cx,
            ));
        } else if index.is_none() {
            out.extend(lines(
                "That choice changed. Use ↑↓ to choose again.",
                Tone::Caution,
                cx,
            ));
        }
        if let Some(field) = &self.usd {
            let suggested = field.text() == SUGGESTED_WEEKLY_USD
                && home
                    .choices
                    .paid_fallback
                    .as_ref()
                    .is_some_and(|s| s.weekly.is_none());
            let label = if suggested {
                "Suggested limit in USD"
            } else {
                "Weekly amount in USD"
            };
            out.extend(lines(label, Tone::Dim, cx));
            out.extend(field.lines_in("weekly", "Enter an amount", cx));
            out.extend(lines("All Vapor use of OpenRouter on this computer counts. The limit resets Monday at 00:00 UTC.", Tone::Dim, cx));
        }
        if self.page == Page::Paid {
            out.extend(lines("When Codex, Claude Code, Antigravity, and any Grok logins are full, Home asks before sending your prompt. Running personal sessions can continue automatically in OpenCode. OpenRouter charges count toward your weekly limit.", Tone::Dim, cx));
        }
        if self.page == Page::Home {
            out.extend(lines(
                if subscription_options(home) {
                    "Home skips clients you haven't set up. At a limit, Vapor tries another login of the same client before switching clients."
                } else {
                    "Choose the client for an empty prompt. Saving a model keeps this choice."
                },
                Tone::Dim,
                cx,
            ));
        }
        if let Page::Client(c) = self.page
            && paid(home, c).is_some()
            && p.error.is_none()
            && !p.problems.contains_key(&c)
            && rows
                .iter()
                .any(|r| matches!(r.action, Action::Save(DefaultEdit::Model { .. })))
            && let Some(family) = saved(home, c).or_else(|| automatic(home, c))
        {
            let title = family.name();
            let ready = picker::room(Target::Model(family), home) == vapor_proto::home::Room::Ready;
            let hint = if ready {
                format!("Use --subscription for one start with {title}.")
            } else {
                format!("{title} unavailable. Choose another model in Home for one session.")
            };
            out.extend(lines(
                &hint,
                if ready { Tone::Dim } else { Tone::Caution },
                cx,
            ));
        }
        for (i, row) in rows.into_iter().enumerate() {
            if let Some(group) = row.group {
                out.extend(lines(group, Tone::Dim, cx));
            }
            let start = out.len();
            let mark = if matches!(self.page, Page::Main | Page::Weekly) {
                ""
            } else if row.on {
                "(•) "
            } else {
                "( ) "
            };
            for (line, text) in row.text.lines().enumerate() {
                let prefix = if line == 0 { mark } else { "    " };
                let text = format!("{prefix}{text}");
                for (part, join) in flow(&text, cx.width.into(), 4) {
                    let tone = if line > 0 {
                        Tone::Dim
                    } else if row.on {
                        Tone::Good
                    } else {
                        Tone::Text
                    };
                    out.push(Line {
                        marked: cx.focused && Some(i) == index && out.len() == start,
                        tap: Some(Tap(row.key.clone())),
                        join,
                        ..Line::new(&row.key, vec![Piece::new(tone, part)])
                    });
                }
            }
            out.extend(picker::thumb(cx));
        }
        if self.page == Page::Main {
            if home.models.iter().any(|row| row.client != Client::OpenCode) {
                out.extend(lines(
                    "You can also edit [defaults] in Vapor's config.toml.",
                    Tone::Dim,
                    cx,
                ));
            }
            if !home.choices.connections.is_empty() {
                out.extend(lines("Each connection supplies its own model. Press Tab on Home to choose one for a session.", Tone::Dim, cx));
            }
        } else if self.page == Page::Effort {
            out.extend(lines("Each model keeps its saved effort.", Tone::Dim, cx));
        }
        out
    }

    fn back(&mut self) {
        self.usd = None;
        self.selected = Some(self.page.title().into());
        self.page = Page::Main;
    }

    /// None takes the caller back to Settings.
    pub(crate) fn input(&mut self, home: &Home, code: Code, tap: Option<&str>) -> Option<Did> {
        if let Some(review) = self.review.take() {
            if code == Code::Enter && tap.is_none_or(|key| key == ACCEPT) {
                return Some(match review.confirm(home) {
                    Ok(edit) => self.send(home, edit),
                    Err(why) => Did::And(Then::Say(why)),
                });
            }
            if code != Code::Esc && tap != Some(CANCEL) {
                self.review = Some(review);
            }
            return Some(Did::Done);
        }
        let rows = self.rows(home);
        let at = self.index(&rows);
        let to = match code {
            Code::Esc | Code::Left => {
                if self.page == Page::Main {
                    return None;
                }
                self.back();
                return Some(Did::Done);
            }
            Code::Home | Code::PageUp => 0,
            Code::End | Code::PageDown => rows.len().saturating_sub(1),
            Code::Up => at.unwrap_or(0).saturating_sub(1),
            Code::Down => at.map_or(0, |i| i + 1),
            Code::Enter | Code::Char(' ') | Code::Right => {
                let index = tap.map_or(at, |key| rows.iter().position(|r| r.key == key));
                let Some(row) = index.and_then(|i| rows.into_iter().nth(i)) else {
                    return Some(Did::Done);
                };
                self.selected = Some(row.key);
                match row.action {
                    Action::Open(page) => {
                        self.page = page;
                        self.selected = None;
                        if page == Page::Weekly {
                            let mut field = Field::one_line();
                            let initial = home
                                .choices
                                .paid_fallback
                                .as_ref()
                                .and_then(|s| s.weekly.as_deref())
                                .unwrap_or(SUGGESTED_WEEKLY_USD);
                            field.set(initial.trim_start_matches('$'));
                            field.select_all();
                            self.usd = Some(Box::new(field));
                        }
                    }
                    Action::Save(_) if code == Code::Right => {}
                    Action::Save(_) if row.on => self.back(),
                    Action::Save(DefaultEdit::WeeklyAllowance { ref amount, .. })
                        if vapor_core::choice::weekly_usd(amount).is_none() =>
                    {
                        return Some(Did::And(Then::Say(
                            "Enter a positive USD amount with up to two decimal places.".into(),
                        )));
                    }
                    Action::Save(edit) if Review::needed(&edit) => {
                        self.review = Some(Review::new(home, edit))
                    }
                    Action::Save(edit) => return Some(self.send(home, edit)),
                }
                return Some(Did::Done);
            }
            _ => return Some(Did::Pass),
        };
        if let Some(row) = rows.get(to).or(rows.last()) {
            self.selected = Some(row.key.clone());
        }
        Some(Did::Done)
    }

    fn send(&mut self, home: &Home, edit: DefaultEdit) -> Did {
        if self.page != Page::Main {
            self.back();
        } else {
            self.selected = None;
        }
        Did::And(Then::Ask(request(home, edit)))
    }
}

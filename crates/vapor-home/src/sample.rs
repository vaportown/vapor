// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A made-up day, for the `look` example and for tests. Nothing in it is real.

use std::sync::LazyLock;
use vapor_core::codes::codes;
use vapor_proto::home::{
    Answer, Change, Changed, Changing, Chapter, Choice, Client, ClientUse, Cost, Curve, Effort,
    FIVE_HOURS, Family, Group, Home, Live, LogKind, LogLine, Login, LoginState, Mission,
    MissionFuel, MissionState, Model, ModelRow, Need, NeedKind, Now, Outlook, Place, PullState,
    Recent, Reply, Rex, Role, Room, Secs, Session, SessionState, Target, Window,
};
use vapor_proto::missions::{
    EntryKind, MissionActivity, MissionReport, ObjectiveStep, ObjectiveSummary,
};
use vapor_proto::settings::{Quality, QualityRow, Row, Setting, Settings};

/// Thursday, 24 December 2026, 3:20pm UTC.
pub const NOW: Secs = MIDNIGHT + 15 * HOUR + 20 * MINUTE;
const MIDNIGHT: Secs = 1_798_070_400;
const MINUTE: Secs = 60;
const HOUR: Secs = 60 * MINUTE;
const DAY: Secs = 24 * HOUR;

/// Days after this Thursday, at this hour.
const fn on(day: Secs, hour: Secs) -> Secs {
    MIDNIGHT + day * DAY + hour * HOUR
}

/// Everything at once: four questions, twelve sessions, five missions beside two archived ones,
/// and eight logins.
pub fn busy() -> Home {
    let (sessions, chapters) = sessions();
    let missions = missions();
    Home {
        version: 1,
        rex: Rex::Connected,
        groups: [
            ("vapor", "Vapor"),
            ("api", "api"),
            ("site", "site"),
            ("m", "Missions"),
        ]
        .into_iter()
        .map(|(id, name)| Group {
            id: id.into(),
            name: name.into(),
            ours: matches!(id, "vapor" | "m"),
        })
        .collect(),
        sessions,
        chapters,
        needs: needs(),
        missions,
        recent: recent(),
        live: live(),
        recently_closed: 12,
        ..quiet()
    }
}

/// Ten conversations above eighteen missions, each sharing a column with
/// another card. Long updates should use the space the metadata leaves.
pub fn packed() -> Home {
    let mut home = busy();
    home.needs.clear();
    home.live.clear();
    home.recent.clear();
    home.chapters.clear();
    home.recently_closed = 0;
    let mut left = 10;
    home.sessions.retain_mut(|session| {
        if session.mission.is_some() {
            return true;
        }
        if left == 0 {
            return false;
        }
        session.updated = NOW - left * MINUTE;
        left -= 1;
        session.state = SessionState::Working;
        session.archive_revision = None;
        true
    });
    home.sessions[0].title = "Keep two upload workers from writing the same part twice".into();
    let reset_reports = |mission: &mut Mission| {
        mission.brief = format!("{}.", mission.title);
        mission.summary = Default::default();
        mission.log.clear();
    };
    home.missions[0].title = "Check every draft release on the supported platforms".into();
    home.missions[0].status = "The Linux tests passed. Two workers are checking macOS.".into();
    reset_reports(&mut home.missions[0]);
    for language in [
        "Dutch",
        "Polish",
        "Greek",
        "Danish",
        "German",
        "Finnish",
        "Romanian",
        "Italian",
        "Portuguese",
        "Swedish",
        "Japanese",
        "Turkish",
        "Norwegian",
    ] {
        let mut mission = home.missions[2].clone();
        mission.id = format!("guide-{language}");
        mission.chat = None;
        mission.title = format!("Review the latest installation guide in {language}");
        mission.status = "The new commands match the examples.".into();
        mission.every = None;
        reset_reports(&mut mission);
        home.missions.push(mission);
    }
    home
}

/// The busy day of somebody with nine logins: four on one client, two of them empty, three on
/// another, and two on one that allows a single sign-in at a time.
pub fn nine() -> Home {
    use Client::{Antigravity, Claude, Codex};
    use LoginState::{Empty, Parked, Ready, SignedOut};
    let mut home = with_logins([
        (Claude, "alex", Ready, 21, (4, 23), (38, 100), 120, 4),
        (Claude, "kim", Ready, 100, (4, 13), (100, 0), 0, 0),
        (Claude, "sam", Empty, 0, (2, 8), (100, 0), 0, 0),
        (Claude, "lee", Empty, 0, (3, 7), (100, 0), 0, 0),
        (Codex, "ana", Ready, 80, (3, 5), (12, 80), 40, 2),
        (Codex, "ben", Ready, 64, (5, 10), (92, 230), 10, 1),
        (Codex, "joe", SignedOut, 88, (5, 22), (100, 0), 0, 0),
        (Antigravity, "mia", Ready, 96, (2, 19), (90, 130), 4, 1),
        (Antigravity, "noa", Parked, 87, (6, 9), (100, 0), 0, 0),
    ]);
    let usage = &mut home.usage;
    usage.clients[0].outlook = Outlook::Depleted {
        at: on(0, 22),
        resets: Some(on(2, 8)),
        to_claim: 0,
    };
    usage.clients[2].left = Some(96);
    // The curve never reaches the bottom: mia's login resets with most of its week left.
    usage.outlook = Outlook::Spare {
        percent: 12,
        expires: on(2, 19),
        several: false,
    };
    home
}

/// An evening on which all logins of one client are empty until Monday, and the others do the
/// work.
pub fn evening() -> Home {
    use Client::{Antigravity, Claude, Codex};
    use LoginState::{Empty, Ready};
    let mut home = with_logins([
        (Codex, "ana", Ready, 23, (3, 5), (48, 80), 10, 2),
        (Codex, "ben", Ready, 30, (5, 10), (92, 230), 0, 0),
        (Codex, "joe", Ready, 17, (5, 22), (70, 130), 20, 1),
        (Antigravity, "mia", Ready, 94, (6, 19), (100, 0), 0, 0),
        (Claude, "alex", Empty, 0, (4, 13), (100, 0), 0, 0),
        (Claude, "kim", Empty, 0, (4, 13), (100, 0), 0, 0),
        (Claude, "sam", Empty, 0, (4, 13), (100, 0), 0, 0),
    ]);
    let depleted = |at| Outlook::Depleted {
        at,
        resets: Some(on(3, 5)),
        to_claim: 0,
    };
    let usage = &mut home.usage;
    usage.outlook = depleted(on(1, 6));
    // The work of the empty ones goes there first.
    usage.clients[0].outlook = depleted(on(0, 22));
    usage.clients[0].next = Some("codex-ben".into());
    usage.clients[1].outlook = Outlook::Depleted {
        at: on(1, 6),
        resets: Some(on(6, 19)),
        to_claim: 0,
    };
    usage.clients[2].next = None;
    usage.clients[2].outlook = Outlook::Empty {
        resets: Some(on(4, 13)),
        to_claim: 0,
    };
    home
}

/// Eleven logins that share a lot of work. More of them run out than reset over the next days.
pub fn eleven() -> Home {
    use Client::{Antigravity, Claude, Codex};
    use LoginState::{Empty, Parked, Ready};
    let mut home = with_logins([
        (Claude, "alex", Ready, 62, (3, 11), (71, 150), 14, 9),
        (Claude, "kim", Ready, 38, (5, 16), (44, 95), 21, 6),
        (Claude, "sam", Ready, 9, (4, 23), (80, 210), 11, 2),
        (Claude, "lee", Ready, 100, (6, 13), (100, 0), 0, 0),
        (Claude, "max", Empty, 0, (1, 19), (100, 0), 0, 0),
        (Claude, "zoe", Empty, 0, (3, 7), (100, 0), 0, 0),
        (Codex, "ana", Ready, 80, (4, 5), (61, 140), 8, 12),
        (Codex, "ben", Ready, 47, (2, 10), (92, 230), 4, 1),
        (Codex, "joe", Ready, 71, (5, 22), (100, 0), 0, 0),
        (Antigravity, "mia", Ready, 96, (6, 19), (90, 130), 4, 1),
        (Antigravity, "noa", Parked, 87, (6, 9), (100, 0), 0, 0),
    ]);
    let usage = &mut home.usage;
    usage.clients[0].outlook = Outlook::Depleted {
        at: on(2, 22),
        resets: Some(on(3, 7)),
        to_claim: 0,
    };
    usage.clients[0].next = Some("claude-lee".into());
    usage.clients[1].outlook = Outlook::Spare {
        percent: 31,
        expires: on(4, 5),
        several: false,
    };
    usage.clients[1].next = Some("codex-joe".into());
    usage.clients[2].left = Some(96);
    usage.outlook = Outlook::Depleted {
        at: on(3, 3),
        resets: Some(on(3, 7)),
        to_claim: 0,
    };
    usage.curve = Some(all_at(&usage.logins, 12));
    home
}

/// The same logins an hour after Vapor began to read them. No speed is known, and no forecast.
pub fn too_soon() -> Home {
    let mut home = eleven();
    let usage = &mut home.usage;
    usage.curve = None;
    usage.outlook = Outlook::TooSoon { left: 53 };
    for client in &mut usage.clients {
        let left = client.left.unwrap_or_default();
        client.outlook = Outlook::TooSoon { left };
    }
    for login in &mut usage.logins {
        (login.speed, login.usual_speed) = (None, None);
        for curve in [&mut login.week, &mut login.day].into_iter().flatten() {
            curve.ahead.clear();
        }
    }
    home
}

/// The busy day on these logins, each named by an address.
fn with_logins(rows: impl IntoIterator<Item = Made>) -> Home {
    let mut home = busy();
    let logins = made(rows).into_iter().map(|login| Login {
        name: format!(
            "{}@example.com",
            login.id.rsplit('-').next().unwrap_or_default()
        ),
        ..login
    });
    let usage = &mut home.usage;
    usage.logins = with_codes(logins.collect());
    usage.clients = clients(&usage.logins);
    usage.curve = Some(all_of(&usage.logins));
    for session in &mut home.sessions {
        let on = home
            .usage
            .logins
            .iter()
            .find(|of| of.client == session.client);
        session.login = on.map(|login| login.id.clone());
    }
    home
}

/// What goes on in the sessions of the busy day while someone looks at them.
fn live() -> Vec<Now> {
    let steps = |name: &str, done, of| Live::Steps {
        name: name.into(),
        done,
        of,
    };
    let pull = |number, state, passed, checks| Live::Pull {
        repo: None,
        number,
        state,
        passed,
        checks,
    };
    let doing = |words: &str| Live::Doing(words.into());
    [
        (
            "s0",
            vec![
                steps("flaky-upload", 4, 8),
                doing("Editing upload_test.rs"),
                Live::Beside(3),
            ],
        ),
        (
            "s2",
            vec![
                pull(418, PullState::Checking, 2, 7),
                doing("Running cargo test -p api"),
                Live::Beside(12),
            ],
        ),
        ("s3", vec![doing("Reading three pages of the docs")]),
        (
            "s4",
            vec![doing("Comparing how both draw a route"), Live::Beside(2)],
        ),
        ("s5", vec![pull(402, PullState::Merged, 7, 7)]),
        (
            "s7",
            vec![
                steps("split-billing", 11, 40),
                steps("review", 1, 3),
                Live::Beside(4),
            ],
        ),
        ("s8", vec![Live::Changing(Changing::Compacting)]),
        (
            "s10",
            vec![
                pull(421, PullState::Ready, 7, 7),
                doing("Measuring a cold start"),
            ],
        ),
        ("s11", vec![doing("Editing pricing.css")]),
    ]
    .into_iter()
    .map(|(id, live)| Now {
        id: id.into(),
        live,
    })
    .collect()
}

/// The busy day with this many sessions in Rex, each with what it did last.
pub fn many(count: usize) -> Home {
    let mut home = busy();
    let own = |session: &&Session| {
        session.mission.is_none() && matches!(session.place, Place::Rex { .. })
    };
    let own: Vec<Session> = home.sessions.iter().filter(own).cloned().collect();
    for (n, from) in (own.len()..count).zip(own.iter().cycle()) {
        let id = format!("more-{n}");
        if let Some(recent) = home.recent(&from.id).cloned() {
            home.recent.push(Recent {
                session: id.clone(),
                ..recent
            });
        }
        let live = home.live(&from.id).to_vec();
        home.live.push(Now {
            id: id.clone(),
            live,
        });
        let state = match from.state {
            SessionState::NeedsYou => SessionState::Working,
            state => state,
        };
        home.sessions.push(Session {
            id,
            state,
            ..from.clone()
        });
    }
    home
}

/// A quiet morning: one session works, one is done, and `closed` others ended the days before.
pub fn morning(closed: usize) -> Home {
    let mut home = busy();
    let own = |session: &&Session| session.mission.is_none();
    let all: Vec<Session> = home.sessions.iter().filter(own).cloned().collect();
    let closed = (0..closed).zip(all.iter().cycle());
    let closed = closed.map(|(n, from)| Session {
        id: format!("closed-{n}"),
        state: SessionState::Closed,
        archive_revision: None,
        place: Place::Nowhere,
        updated: NOW - 9 * HOUR * (n as Secs + 1),
        ..from.clone()
    });
    home.sessions = vec![all[0].clone(), all[5].clone()];
    home.sessions.extend(closed);
    home.needs.clear();
    let rests = |mission: &Mission| mission.state != MissionState::Working;
    home.missions.retain(rests);
    home
}

/// The busy day as it can be, too: titles, answers, and requests that don't fit, sessions that
/// have said nothing yet, and letters that take two cells.
pub fn rough() -> Home {
    let mut home = busy();
    let records = serde_json::from_str(include_str!("sample/rough.json"));
    home.recent = records.expect("the file has this shape");
    if let Some(quality) = &mut home.settings.quality {
        quality.saved = Some("Opus high".into());
    }
    home.choices.default.effort = Some(Effort::High);
    let changes = [
        (
            "s0",
            "Find out why the nightly export of the customer list stops after the first thousand \
             rows, and add a test that covers more than one page",
            "",
        ),
        (
            "s1",
            "アップロードのテストが時々失敗する原因を調べて直す",
            "再試行がロックの解放より先に始まるため、二つのジョブが同じ部分を書き込む。",
        ),
        ("s2", "Rotate the signing keys", ""),
        ("s6", "🚀 Ship it 👩‍🚀 🇯🇵", "👍"),
        (
            "s7",
            "crates/billing/src/migration/steps/copy_invoices_and_line_items.rs:1184:17",
            "",
        ),
    ];
    for (id, title, summary) in changes {
        for session in home.sessions.iter_mut().filter(|session| session.id == id) {
            (session.title, session.summary) = (title.into(), summary.into());
        }
        let mut needs = home.needs.iter_mut();
        if let Some(need) = needs.find(|need| need.session.as_deref() == Some(id)) {
            need.from = title.into();
        }
    }
    let requests = [
        (
            "s1",
            include_str!("sample/rotate-keys.txt").trim_end(),
            "The script makes a new key for staging, copies its public half to every machine, \
             and waits until all of them know it. The old key stays valid for 24 hours.",
        ),
        (
            "s2",
            "docker run --rm --read-only -v \"$PWD/config/keys:/keys:ro\" -v \"$PWD/out:/out\" \
             --env ENV=staging --env KEEP_OLD_FOR=24h registry.example.com/ops/rotate-keys:2.4 \
             rotate --input /keys/current.pem --output /out/next.pem --algorithm ed25519 \
             --notify \"https://hooks.example.com/ops?channel=keys&env=staging\" \
             && ./scripts/check-keys.sh --env staging --expect next --timeout 300 \
             | tee \"out/rotate-$(date +%F).log\"",
            "The container makes the new key, and a second script waits until every machine \
             knows it. The old key stays valid for 24 hours.",
        ),
    ];
    let answers = home.needs[0].reply.clone();
    for (id, text, why) in requests {
        let mut needs = home.needs.iter_mut();
        if let Some(need) = needs.find(|need| need.session.as_deref() == Some(id)) {
            (need.kind, need.reply) = (NeedKind::Permission, answers.clone());
            (need.text, need.detail) = (text.into(), Some(why.into()));
        }
    }
    for session in home
        .sessions
        .iter_mut()
        .filter(|session| session.id == "s9")
    {
        let until = Some(NOW + 40 * MINUTE);
        session.state = SessionState::WaitingForUsage { until };
    }
    // Two missions with long titles, and one that nobody counted yet.
    home.missions[4].title = "整理所有翻译文件 🚀 and keep them together with the pages, the \
                              letters, and the pictures that people see"
        .into();
    home.missions[1].title = "Move billing, invoices, and refunds to a service of their own \
                              without a minute of rest for anybody who pays"
        .into();
    home.missions[4].fuel = None;
    home.groups[0].name = "customer-export-and-nightly-reports-for-every-region".into();
    home.groups[1].name = "開発".into();
    home
}

/// One short session for looking at an answer in the terminal and menu bar.
pub fn markdown() -> Home {
    let day = rough();
    let mut session = day.session("s5").unwrap().clone();
    session.title = "Release".into();
    session.summary = "Drafted **release notes** for `2.4` with nine fixes.".into();
    let mut recent = day.recent("s5").unwrap().clone();
    for moment in &mut recent.moments {
        moment.text = moment.text.replace(
            "https://example.com/vapor/pull/",
            "https://github.com/demo/vapor/pull/",
        );
    }
    Home {
        sessions: vec![session],
        recent: vec![recent],
        ..quiet()
    }
}

/// A day on which nothing runs and there is usage to spare.
pub fn quiet() -> Home {
    // Most tests begin with this day, and its usage curves take a while to work out.
    static QUIET: LazyLock<Home> = LazyLock::new(quiet_day);
    QUIET.clone()
}

/// A Grok Build login with a weekly limit and access to Grok 5 Beta.
pub fn grok() -> Home {
    let mut home = quiet();
    let mut rows = made([(
        Client::Grok,
        "A",
        LoginState::Ready,
        78,
        (5, 13),
        (100, 0),
        0,
        0,
    )]);
    rows[0].windows.truncate(1);
    home.usage.logins.extend(rows);
    home.usage.logins = with_codes(home.usage.logins);
    home.usage.clients = clients(&home.usage.logins);
    home.usage.curve = Some(all_of(&home.usage.logins));
    home.models = models(true);
    home.choices.default.target = Target::Model(Family::Grok);
    home.choices.default.effort = Some(Effort::High);
    home
}

fn quiet_day() -> Home {
    let mut home = Home::empty();
    home.version = 1;
    home.rex = Rex::Connected;
    home.usage.logins = logins();
    home.usage.clients = clients(&home.usage.logins);
    home.usage.curve = Some(all_of(&home.usage.logins));
    home.usage.outlook = Outlook::Depleted {
        at: on(2, 22),
        resets: Some(on(3, 5)),
        to_claim: 0,
    };
    home.models = models(false);
    home.settings = settings();
    home.choices.default.target = Target::Model(Family::Opus);
    home.choices.personal.order = Some(
        vapor_proto::home::SubscriptionOrder::default().prefer(vapor_proto::ProviderKind::Claude),
    );
    home.choices.default.folder = Some("/src/api".into());
    home.choices.folders = vec!["/src/api".into(), "/src/site".into()];
    home.choices.recent = [
        (Family::Sol, Effort::Xhigh),
        (Family::Fable, Effort::Max),
        (Family::Terra, Effort::Low),
    ]
    .into_iter()
    .map(|(family, effort)| Choice {
        openrouter_model: None,
        target: Target::Model(family),
        effort: Some(effort),
        ultra: false,
        folder: None,
        login: None,
    })
    .collect();
    home
}

/// Vapor was installed a moment ago.
pub fn first_run() -> Home {
    Home {
        version: 1,
        rex: Rex::Connected,
        ..Home::empty()
    }
}

/// Two Codex deployments, a Claude gateway, and a Google Cloud project without logins.
pub fn connections() -> Home {
    use vapor_proto::connection::{Selection, Source};
    let mut home = first_run();
    home.choices.folders = vec!["/src/api".into(), "/src/site".into()];
    home.choices.connections = [
        ("payments", Source::CodexProvider, "code-eu", "Payments"),
        ("tools", Source::CodexApi, "dev-model", "Tools"),
        ("reports", Source::ClaudeGateway, "analysis", "Data team"),
        ("search", Source::AgyAdc, "search-pro", "Research"),
    ]
    .into_iter()
    .map(|(id, source, model, payer)| Selection {
        id: id.into(),
        revision: "a".repeat(64),
        model: model.into(),
        payer: payer.into(),
        source,
    })
    .collect();
    home
}

/// The person kept the suggested choices.
fn settings() -> Settings {
    let on = |setting| Row {
        setting,
        on: !matches!(
            setting,
            Setting::QuestionHints | Setting::LocalSummaries | Setting::CloseFinished
        ),
        note: None,
        fixed: None,
    };
    Settings {
        confirmed: true,
        rows: Setting::ALL.map(on).into(),
        quality: Some(QualityRow {
            value: Quality::Best,
            fixed: None,
            best: "Opus max, Astra persistent, Neon xhigh".into(),
            balanced: "Opus, Astra, and Neon at medium".into(),
            saved: None,
            note: None,
        }),
        local_model: None,
    }
}

/// The first login is there, and nobody has seen the list of what Vapor does by itself.
pub fn defaults() -> Home {
    let mut home = quiet();
    home.settings.confirmed = false;
    home
}

/// The busy day of somebody who turned a few things off, and whose service was started without
/// one more.
pub fn careful() -> Home {
    let mut home = busy();
    if let Some(quality) = &mut home.settings.quality {
        quality.value = Quality::Balanced;
    }
    home.choices.quality = Quality::Balanced;
    home.choices.default.effort = Some(Effort::Medium);
    for row in &mut home.settings.rows {
        match row.setting {
            Setting::ClaimResets => {
                let why = "VAPOR_AUTO_CLAIM_RESET turns this off in the Vapor service.";
                (row.on, row.fixed) = (false, Some(why.into()));
            }
            Setting::SwitchLogins => row.on = false,
            _ => {}
        }
    }
    home
}

fn sessions() -> (Vec<Session>, Vec<Chapter>) {
    use Family::{Astra, Fable, Neon, Opus, Sol, Sonnet, Terra};
    use SessionState::{Closed, Done, NeedsYou, Working};
    let rows = [
        (
            "Fix the flaky upload test",
            (Opus, Effort::High, Working, "vapor", 0, 2),
            "Found the race: the retry starts before the lock is released.",
        ),
        (
            "Rotate the signing keys",
            (Sol, Effort::High, NeedsYou, "vapor", 1, 4),
            "Wants to run ./scripts/rotate-keys.sh --env staging --dry-run",
        ),
        (
            "Add rate limits to the public API",
            (Opus, Effort::High, NeedsYou, "vapor", 2, 3),
            "Asks which store should hold the counters.",
        ),
        (
            "Name the new settings page",
            (Sonnet, Effort::High, NeedsYou, "vapor", 3, 2),
            "Asks what the page should be called.",
        ),
        (
            "Compare the two map libraries",
            (Neon, Effort::High, NeedsYou, "vapor", 4, 1),
            "Signed out. The comparison table is half done.",
        ),
        (
            "Draft the 2.4 release notes",
            (Sonnet, Effort::High, Done, "vapor", 5, 14),
            "Lists the new upload lock and nine fixes.",
        ),
        (
            "Trim the install script",
            (Terra, Effort::Low, Done, "vapor", 6, 62),
            "Removed two checks that the package does itself.",
        ),
        (
            "Split billing into its own service",
            (Fable, Effort::Max, Working, "api", 0, 1),
            "Moving the invoices table. Two of four steps are done.",
        ),
        (
            "Write the billing migration",
            (Opus, Effort::Xhigh, Working, "api", 0, 3),
            "Checks the row counts before it drops the old columns.",
        ),
        (
            "Port the search filters",
            (Astra, Effort::High, Working, "api", 1, 5),
            "Filters pass. Sorting is next.",
        ),
        (
            "Cut the cold start time",
            (Sol, Effort::Xhigh, Working, "api", 2, 6),
            "Measured 410 ms. Trying a smaller image.",
        ),
        (
            "Fix the pricing table on phones",
            (Sonnet, Effort::High, Done, "site", 0, 130),
            "The columns wrap below 400 pixels.",
        ),
        (
            "Check the backup job",
            (Opus, Effort::Medium, Working, "", 0, 9),
            "Reads last night's log.",
        ),
        (
            "Make uploads resumable",
            (Opus, Effort::High, Closed, "", 1, 30_000),
            "Uploads carry on after the connection drops.",
        ),
        (
            "Try the new date picker",
            (Terra, Effort::Medium, Closed, "", 2, 34_000),
            "It has no week numbers, so the old one stays.",
        ),
    ];
    let mut sessions: Vec<Session> = rows
        .into_iter()
        .enumerate()
        .map(
            |(i, (title, (family, effort, state, group, tab, minutes), summary))| {
                let place = match (group, state) {
                    ("", Closed) => Place::Nowhere,
                    ("", _) => Place::Elsewhere,
                    (group, _) => Place::Rex {
                        group: group.into(),
                        tab: format!("{group}-{tab}"),
                        order: i as u32,
                    },
                };
                let updated = NOW - minutes * MINUTE;
                Session {
                    id: format!("s{i}"),
                    title: title.into(),
                    client: family.client(),
                    family: Some(family),
                    effort: Some(effort),
                    folder: format!("/src/{}", if group.is_empty() { "ops" } else { group }),
                    state,
                    place,
                    started: updated - 2 * HOUR,
                    updated,
                    summary: summary.into(),
                    mission: None,
                    role: None,
                    login: Some(login(family.client()).into()),
                    launch: None,
                    cut_off: false,
                    turn_end: None,
                    summary_at: None,
                    uses_current_settings: false,
                    archive_revision: (state == Done && !group.is_empty()).then_some(i as u64),
                    // The one that has most to do.
                    ultra: effort == Effort::Max,
                    repository: None,
                    branch: match (i, state) {
                        (_, Closed) => None,
                        (0, _) => Some("fix-upload-lock".into()),
                        (1, _) => Some("rotate-keys".into()),
                        _ => Some("main".into()),
                    },
                }
            },
        )
        .collect();
    for (i, mission) in missions().iter().enumerate() {
        let chat = mission.chat.iter().map(|id| (id, Role::Chat));
        let workers = mission.workers.iter().map(|id| (id, Role::Worker));
        for (id, role) in chat.chain(workers) {
            let working = mission.state == MissionState::Working && role == Role::Worker;
            let (title, summary) = match id.as_str() {
                "m0-w0" => (
                    "Fix the resize test",
                    "It waits for a size that never comes.",
                ),
                "m0-w1" => (
                    "Fix the scroll test",
                    "It fails only after the resize test.",
                ),
                "m1-w0" => (
                    "Switch the reads to the new tables",
                    "Two of five places read the new tables.",
                ),
                "m4-w0" => ("Translate the French pages", "Twelve of thirty are done."),
                _ => (&*mission.title, &*mission.status),
            };
            sessions.push(Session {
                id: id.clone(),
                title: title.into(),
                client: Client::Claude,
                family: Some(Opus),
                effort: Some(Effort::High),
                folder: mission.folder.clone(),
                state: if working { Working } else { Done },
                place: Place::Rex {
                    group: "m".into(),
                    tab: format!("m-{i}"),
                    order: i as u32,
                },
                started: mission.updated - DAY,
                updated: mission.updated,
                summary: summary.into(),
                mission: Some(mission.id.clone()),
                role: Some(role),
                login: Some(login(Client::Claude).into()),
                launch: None,
                cut_off: false,
                turn_end: None,
                summary_at: None,
                uses_current_settings: false,
                archive_revision: None,
                ultra: false,
                repository: None,
                branch: Some("main".into()),
            });
        }
    }
    let chapter = |session: &str, number: u32, title: &str, summary: &str| Chapter {
        session: session.into(),
        number,
        title: title.into(),
        summary: summary.into(),
        at: NOW - 2 * HOUR + Secs::from(number) * 20 * MINUTE,
    };
    let chapters = vec![
        chapter(
            "s0",
            1,
            "Set up the branch",
            "Tests pass on a fresh checkout.",
        ),
        chapter(
            "s0",
            2,
            "Read the queue code",
            "One worker owns the lock, two can retry.",
        ),
        chapter(
            "s0",
            3,
            "Reproduce it",
            "Fails 3 times in 50 with two uploads.",
        ),
        chapter(
            "s0",
            4,
            "Fix the race",
            "The retry starts before the lock is released.",
        ),
        chapter(
            "s5",
            1,
            "Read the last notes",
            "Short sentences, one line for each fix.",
        ),
        chapter("s5", 2, "Collect the fixes", "Notes the new upload lock."),
        chapter("s13", 5, "Locking", "One writer for each file."),
    ];
    (sessions, chapters)
}

/// What the sessions of the busy day did last.
fn recent() -> Vec<Recent> {
    serde_json::from_str(include_str!("sample/recent.json")).expect("the file has this shape")
}

fn answers(answers: &[(&str, &str)]) -> Vec<Answer> {
    answers
        .iter()
        .map(|(id, label)| Answer {
            id: (*id).into(),
            label: (*label).into(),
            covers: None,
            opens: false,
        })
        .collect()
}

const REPORT_COUNTS: &str = "2 unassigned, 2 verified";

/// A finished report with two findings left for later work.
pub fn mission_report() -> Home {
    use vapor_proto::home::FindingLine;
    let mut home = quiet();
    let mut mission = missions().remove(0);
    mission.title = "Review upload retries".into();
    mission.brief = "Check whether a longer delay prevents duplicate uploads.".into();
    mission.log.clear();
    mission.summary = Default::default();
    mission.updated = NOW;
    mission.state = MissionState::Done;
    mission.next_check = None;
    mission.auto_stop = Some(Default::default());
    mission.chat = None;
    mission.workers.clear();
    mission.status = "Kept the retry limit. A longer wait can send the same file twice. [Report](file:///work/reports/uploads.md)".into();
    mission.findings = [
        format!("Current findings · {REPORT_COUNTS}"),
        "Unassigned · P2 Duplicate uploads".into(),
        "Unassigned · P2 Missing retry receipts".into(),
        "Open chat to plan repairs for unassigned findings.".into(),
        format!("Details · vapor mission show {}", mission.id),
    ]
    .into_iter()
    .map(|text| FindingLine {
        repair_status: None,
        text,
        mission: None,
    })
    .collect();
    home.missions.push(mission);
    home
}

/// An older daemon asks whether to archive the mission.
pub fn mission_result() -> Home {
    use vapor_core::missions::stop::{ARCHIVE, COMPLETION_TITLE, KEEP_RESULT};
    let mut home = mission_report();
    let mission = &home.missions[0];
    home.needs.push(Need {
        decision: None,
        id: "report".into(),
        from: mission.title.clone(),
        kind: NeedKind::MissionResult,
        mission: Some(mission.id.clone()),
        session: None,
        client: None,
        text: format!(
            "{COMPLETION_TITLE}\nFindings at completion · {REPORT_COUNTS}\n{}",
            mission.status
        ),
        detail: Some(mission.findings[0].text.clone()),
        held: None,
        care: false,
        unchecked: false,
        failed: false,
        reply: Reply::One {
            answers: answers(&[("0", ARCHIVE), ("1", KEEP_RESULT)]),
        },
        since: NOW,
        until: None,
        seen: "1".into(),
    });
    home
}

fn needs() -> Vec<Need> {
    let rows = [
        (
            "s1",
            NeedKind::Permission,
            "Run ./scripts/rotate-keys.sh --env staging --dry-run",
            Reply::One {
                answers: answers(&[("allow_once", "Allow once"), ("reject_once", "Reject")]),
            },
        ),
        (
            "s2",
            NeedKind::Question,
            "Which store should hold the counters?",
            Reply::One {
                answers: answers(&[
                    ("0", "Redis"),
                    ("1", "Postgres"),
                    ("2", "In memory"),
                    ("other", "Other…"),
                ]),
            },
        ),
        (
            "s3",
            NeedKind::Question,
            "What should the page be called?",
            Reply::Text,
        ),
        (
            "s4",
            NeedKind::SignIn,
            "Signed out. Sign in to continue.",
            Reply::Pane,
        ),
    ];
    let (sessions, _) = sessions();
    rows.into_iter()
        .filter_map(|(id, kind, text, reply)| {
            let session = sessions.iter().find(|s| s.id == id)?;
            Some(Need {
                decision: None,
                id: format!("need-{id}"),
                kind,
                from: session.title.clone(),
                client: Some(session.client),
                session: Some(id.into()),
                mission: None,
                text: text.into(),
                detail: None,
                held: None,
                care: false,
                unchecked: false,
                failed: false,
                reply,
                since: session.updated,
                until: None,
                seen: "1".into(),
            })
        })
        .collect()
}

fn missions() -> Vec<Mission> {
    let rows = [
        (
            "Keep the test suite green",
            MissionState::Working,
            "One worker is fixing two screen tests.",
            4,
            2,
            ("/src/api", "api", 412, 1_940),
        ),
        (
            "Move billing to its own service",
            MissionState::Working,
            "The tables are copied. Reads move next.",
            11,
            1,
            ("/src/api", "api", 118, 118),
        ),
        (
            "Answer new issues each morning",
            MissionState::Resting,
            "Six answered today, none left.",
            380,
            0,
            ("/src/site", "sit", 46, 610),
        ),
        (
            "Update the packages every week",
            MissionState::Resting,
            "Eleven updates merged on Monday.",
            4_300,
            0,
            ("/src/vapor", "vap", 276, 2_310),
        ),
        (
            "Translate the help pages",
            MissionState::WaitingForUsage {
                until: Some(on(3, 5)),
            },
            "Spanish is done. French waits for usage.",
            95,
            1,
            ("/src/site", "sit", 64, 64),
        ),
        (
            "Write the upgrade guide",
            MissionState::Archived,
            "The guide is online.",
            9 * 24 * 60,
            0,
            ("/src/site", "sit", 0, 340),
        ),
        (
            "Remove the old login page",
            MissionState::Archived,
            "The page and its tests are gone.",
            30 * 24 * 60,
            0,
            ("/src/api", "api", 0, 75),
        ),
    ];
    let mut missions: Vec<_> = rows
        .into_iter()
        .enumerate()
        .map(|(i, (title, state, status, minutes, workers, costs))| {
            let updated = NOW - minutes * MINUTE;
            let (folder, code, week, all) = costs;
            let archived = state == MissionState::Archived;
            Mission {
                id: format!("m{i}"),
                title: title.into(),
                brief: format!("{title}. Ask before you change anything that customers see."),
                folder: folder.into(),
                state,
                status: status.into(),
                next_check: match state {
                    MissionState::Archived => None,
                    MissionState::Resting => Some(on(1, 9)),
                    _ => Some(NOW + 20 * MINUTE),
                },
                chat: (!archived).then(|| format!("m{i}-chat")),
                workers: (0..workers).map(|w| format!("m{i}-w{w}")).collect(),
                waiting: Vec::new(),
                findings: Vec::new(),
                log: if i == 1 {
                    billing()
                } else {
                    let first = format!("{title}.");
                    vec![
                        entry(updated, LogKind::Result, "Manager", status),
                        entry(updated - 2 * DAY, LogKind::Brief, "You", &first),
                    ]
                },
                updated,
                code: code.into(),
                fuel: Some(MissionFuel {
                    week,
                    all,
                    ..MissionFuel::default()
                }),
                limit: None,
                models: Vec::new(),
                every: None,
                checks: None,
                auto_stop: None,
                failed: false,
                summary: Default::default(),
                report_pause: None,
            }
        })
        .collect();
    missions[1].models = vec![Family::Opus, Family::Sol];
    let suite = &mut missions[0];
    suite.summary.objectives = Some(ObjectiveSummary {
        done: 4,
        remaining: 2,
        waiting: 1,
        uncertain: 0,
        step: Some(ObjectiveStep {
            key: "screen".into(),
            evidence: "The layout passed at 60 and 80 columns.".into(),
            next: "Rerun the two screen tests at 40 columns.".into(),
            unchanged: 0,
            changed_at: suite.updated,
        }),
    });
    // A morning run finished before the next manager turn.
    let issues = &mut missions[2];
    issues.every = Some(DAY);
    issues.summary.activity = Some(MissionActivity::Scheduled);
    issues.summary.latest = Some(MissionReport {
        seq: 4,
        by: "w1".into(),
        kind: EntryKind::Result,
        at: issues.updated,
        text: issues.status.clone(),
    });
    issues.status = "Six issues need a reply this morning.".into();
    issues.summary.earlier = Some(MissionReport {
        seq: 3,
        by: "w1".into(),
        kind: EntryKind::Problem,
        at: issues.updated - 5 * MINUTE,
        text: "See log entry 3.".into(),
    });
    issues.log[0].by = "w1".into();
    issues.log.insert(
        1,
        entry(
            issues.updated - 5 * MINUTE,
            LogKind::Problem,
            "w1",
            "The first check timed out.",
        ),
    );
    issues.log.insert(
        2,
        entry(
            issues.updated - 15 * MINUTE,
            LogKind::Result,
            "Manager",
            &issues.status,
        ),
    );
    // This one is close to its limit.
    let packages = &mut missions[3];
    (packages.every, packages.limit) = (Some(7 * DAY), Some(300));
    packages.next_check = Some(on(4, 9));
    missions
}

fn entry(at: Secs, kind: LogKind, by: &str, text: &str) -> LogLine {
    LogLine {
        at,
        kind,
        by: by.into(),
        text: text.into(),
    }
}

/// What happened in the billing mission so far, newest first.
fn billing() -> Vec<LogLine> {
    let ago = |minutes: Secs| NOW - minutes * MINUTE;
    vec![
        entry(
            ago(11),
            LogKind::Result,
            "Manager",
            "The tables are copied. Reads move next.",
        ),
        entry(
            ago(60),
            LogKind::Decision,
            "Manager",
            "Started a worker for the reads. The writes wait until every read is moved.",
        ),
        entry(
            ago(92),
            LogKind::Result,
            "Copy the tables",
            "Copied three tables. All counts match.",
        ),
        entry(
            ago(255),
            LogKind::Answer,
            "You",
            "Yes, keep the old table names.",
        ),
        entry(
            ago(268),
            LogKind::Message,
            "Manager",
            "May the new tables keep the old names?",
        ),
        entry(
            ago(48 * 60 + 20),
            LogKind::Brief,
            "You",
            "Move billing to its own service.",
        ),
    ]
}

/// The login that the sessions of this client run on.
fn login(client: Client) -> &'static str {
    match client {
        Client::Claude => "claude-b",
        Client::Codex => "codex-a",
        Client::Antigravity => "antigravity-a",
        Client::Grok => "grok-a",
        Client::OpenCode => "opencode",
    }
}

const fn plan(client: Client) -> Option<&'static str> {
    match client {
        Client::Claude => Some("Max 20x"),
        Client::Codex => Some("Pro"),
        Client::Antigravity => Some("Google AI Ultra"),
        Client::Grok => Some("Pro"),
        Client::OpenCode => None,
    }
}

/// What is left of the week, and its reset. The same for the five hours, with the minutes until
/// then. Then the speed, and how many sessions there are.
type Made = (
    Client,
    &'static str,
    LoginState,
    u8,
    (u64, u64),
    (u8, u64),
    u32,
    u32,
);

fn logins() -> Vec<Login> {
    use Client::{Antigravity, Claude, Codex};
    use LoginState::{Empty, Parked, Ready, SignedOut};
    let rows = [
        (Codex, "A", Ready, 59, (3, 5), (48, 80), 40, 4),
        (Codex, "B", Ready, 39, (3, 10), (92, 230), 10, 1),
        (Codex, "C", SignedOut, 88, (3, 10), (100, 0), 0, 0),
        (Codex, "D", Empty, 0, (3, 13), (100, 0), 0, 0),
        (Claude, "B", Ready, 43, (4, 13), (62, 100), 30, 5),
        (Claude, "A", Ready, 71, (4, 19), (88, 160), 4, 1),
        (Claude, "C", Empty, 0, (5, 23), (100, 0), 0, 0),
        (Antigravity, "A", Parked, 87, (6, 9), (100, 0), 0, 0),
    ];
    with_codes(made(rows))
}

fn made(rows: impl IntoIterator<Item = Made>) -> Vec<Login> {
    use LoginState::{Parked, SignedOut};
    let rows = rows.into_iter();
    let logins = rows.map(|(client, name, state, left, week, five, speed, sessions)| {
        let window = |name: &str, left, resets, only| Window {
            name: name.into(),
            left,
            resets,
            only,
            families: Vec::new(),
            short: false,
            speed: None,
            usual_speed: None,
            curve: None,
        };
        let resets = on(week.0, week.1);
        let soon = Some(NOW + five.1 * MINUTE).filter(|at| *at > NOW);
        let mut windows = vec![
            window("Week", left, Some(resets), None),
            window(FIVE_HOURS, five.0, soon, None),
        ];
        let id = format!("{}-{name}", client.name()).to_lowercase();
        let used_most = id == "claude-b";
        if used_most {
            windows.push(window("Fable week", 0, Some(resets), Some(Family::Fable)));
        }
        let works = !matches!(state, SignedOut | Parked);
        let speed = Some(speed).filter(|speed| *speed > 0);
        Login {
            id,
            client,
            name: format!("{} {name}", client.name()),
            code: String::new(),
            plan: plan(client).map(Into::into),
            antigravity: (client == Client::Antigravity).then_some(
                vapor_proto::home::AntigravityLogin {
                    slot: Some(if state == Parked {
                        vapor_proto::ExclusiveSlotState::Parked
                    } else {
                        vapor_proto::ExclusiveSlotState::Active
                    }),
                    default: false,
                },
            ),
            state,
            windows,
            speed,
            expiring: None,
            same_login_as: Vec::new(),
            usual_speed: speed.map(|s| s / 2),
            sessions,
            agents: Some(sessions),
            read: Some(NOW - 2 * MINUTE),
            trouble: None,
            to_claim: used_most.into(),
            claim_by: used_most.then(|| on(10, 9)),
            claims_itself: used_most,
            sign_in_expires: used_most.then(|| on(5, 15)),
            uses: None,
            by_name: false,
            changed: used_most.then(|| Change {
                what: Changed::SignedIn,
                by: None,
                at: on(0, 0) - 2 * DAY,
            }),
            week: Some(week_of(left, resets, speed.unwrap_or(0), works)),
            day: soon.map(|resets| day_of(five.0, resets)),
        }
    });
    logins.collect()
}

/// What each client's logins have together, summed as the daemon does it.
fn clients(logins: &[Login]) -> Vec<ClientUse> {
    let runs_out = |at, resets| Outlook::Depleted {
        at,
        resets: Some(resets),
        to_claim: 0,
    };
    let together = |logins: &[Login]| {
        let usable = logins.iter().filter(|l| l.state != LoginState::SignedOut);
        let left: Vec<_> = usable.map(|l| u32::from(l.windows[0].left)).collect();
        let takes_over = logins
            .iter()
            .find(|l| l.sessions == 0 || l.speed < Some(20));
        ClientUse {
            client: logins[0].client,
            outlook: match logins[0].client {
                Client::Claude => runs_out(on(2, 22), on(4, 13)),
                Client::Codex => runs_out(on(2, 11), on(3, 5)),
                _ => Outlook::Spare {
                    percent: 87,
                    expires: on(6, 9),
                    several: false,
                },
            },
            left: Some((left.iter().sum::<u32>() / left.len() as u32) as u8),
            next: takes_over.map(|login| login.id.clone()),
        }
    };
    let groups = logins.chunk_by(|a, b| a.client == b.client);
    groups.map(together).collect()
}

/// Gives each login the code that the daemon would give it.
fn with_codes(mut logins: Vec<Login>) -> Vec<Login> {
    let all = logins.clone();
    let codes = codes(
        all.iter()
            .map(|l| (l.client, l.id.as_str(), l.name.as_str())),
    );
    for login in &mut logins {
        login.code = codes[login.id.as_str()].clone();
    }
    logins
}

/// A week that someone uses by day: what was left over the last five days, and what the speed
/// leaves of it until the next reset.
fn week_of(left: u8, resets: Secs, speed: u32, works: bool) -> Curve {
    const BACK: Secs = 120;
    let left = u64::from(left) * 10;
    let work = |from: Secs, to: Secs| -> u64 {
        let hours = (from..to).step_by(HOUR as usize);
        hours
            .map(|at| if at % DAY < 9 * HOUR { 1 } else { 20 })
            .sum()
    };
    let (from, last) = (NOW - BACK * HOUR, resets - 7 * DAY);
    // An empty login has been empty for a day.
    let end = if left == 0 { NOW - DAY } else { NOW };
    let past = (0..=BACK).map(|hour| {
        let at = from + hour * HOUR;
        let (since, until, high, low) = if at < last {
            (from, last, 600, 150)
        } else {
            (last, end, 1_000, left)
        };
        let used = work(since, at.min(until)) * (high - low) / work(since, until).max(1);
        (high - used) as u16
    });
    let ahead = (1..=104).scan(left, |rest, hour| {
        let speed = if hour <= 5 { speed } else { speed / 2 };
        let over = NOW + hour * HOUR >= resets;
        let before = NOW + (hour - 1) * HOUR >= resets;
        *rest = if over {
            1_000
        } else {
            rest.saturating_sub(speed.into())
        };
        (!before).then_some(*rest as u16)
    });
    Curve {
        refills: Vec::new(),
        read: NOW,
        step: HOUR,
        past: past.collect(),
        ahead: ahead.filter(|_| works).collect(),
    }
}

/// The five hours over the last day. They start over every five hours, and at night hardly
/// anything is used.
fn day_of(left: u8, resets: Secs) -> Curve {
    const STEP: Secs = HOUR / 4;
    const LONG: Secs = 5 * HOUR;
    let used = 1_000 - u64::from(left) * 10;
    let start = resets - LONG;
    let left = |at: Secs| match at.checked_sub(start) {
        Some(_) if at >= resets => 1_000,
        Some(since) => 1_000_u64.saturating_sub(used * since / (NOW - start)) as u16,
        None => {
            let since = (LONG - (start - at) % LONG) % LONG;
            let most = if (at - since) % DAY < 7 * HOUR {
                20
            } else {
                550
            };
            (1_000 - most * since / LONG) as u16
        }
    };
    let ahead = (1..=24).map(|n| NOW + n * STEP);
    let ahead = ahead.take_while(|at| *at < resets + STEP);
    Curve {
        refills: Vec::new(),
        read: NOW,
        step: STEP,
        past: (0..=96).rev().map(|n| left(NOW - n * STEP)).collect(),
        ahead: ahead.map(left).collect(),
    }
}

/// All logins together. They are empty when the forecast says so, and each reset adds one.
fn all_of(logins: &[Login]) -> Curve {
    all_at(logins, 8)
}

/// The same when the logins lose this many tenths of a percent an hour.
fn all_at(logins: &[Login], speed: u16) -> Curve {
    let usable = logins.iter().filter(|l| l.state != LoginState::SignedOut);
    let weeks: Vec<_> = usable
        .filter_map(|login| Some((login.week.as_ref()?, login.windows[0].resets?)))
        .collect();
    let count = weeks.len() as u16;
    let mean = |hour: usize| weeks.iter().map(|(week, _)| week.past[hour] / count).sum();
    let past: Vec<u16> = (0..=120).map(mean).collect();
    let ahead = (1..=104).scan(past[120], |rest, hour| {
        let at = NOW + hour * HOUR;
        let full = weeks
            .iter()
            .filter(|(_, resets)| (at - HOUR..at).contains(resets));
        *rest = rest.saturating_sub(speed) + full.count() as u16 * (1_000 / count);
        Some(*rest)
    });
    Curve {
        refills: Vec::new(),
        read: NOW,
        step: HOUR,
        ahead: ahead.collect(),
        past,
    }
}

/// OpenCode with the names that it has for its models, and one that runs on this computer.
pub fn name_models(home: &mut Home) {
    let row = home
        .models
        .iter_mut()
        .find(|r| r.client == Client::OpenCode);
    let Some(ModelRow { models, .. }) = row else {
        return;
    };
    let mut local = models[0].clone();
    (local.family, local.cost) = (Family::Local, Some(Cost::Local));
    models.push(local);
    for model in models {
        let name = match model.family {
            Family::Kimi => "Kimi K3.1 Pro",
            Family::Glm => "GLM 5.4",
            Family::Mistral => "Mistral 5 Flash",
            Family::OpenRouter => "Search OpenRouter",
            _ => "Qwen4 35B",
        };
        model.name = Some(name.into());
    }
}

fn models(grok: bool) -> Vec<ModelRow> {
    use Effort::{High, Low, Max, Medium, Persistent, Ultra, Xhigh};
    let release = |family| match family {
        Family::Opus => Some("claude-opus-5-6".to_owned()),
        Family::Astra => Some("gpt-6.3-astra".to_owned()),
        Family::Grok => Some(vapor_core::mission_routing::GROK_5_BETA.to_owned()),
        _ => None,
    };
    let order = |family: Family| {
        let logins: &[&str] = match family.client() {
            Client::Claude if family == Family::Fable => &["claude-a"],
            Client::Claude => &["claude-b", "claude-a"],
            Client::Codex => &["codex-a", "codex-b"],
            Client::Grok => &["grok-a"],
            Client::Antigravity | Client::OpenCode => &[],
        };
        logins.iter().map(|id| (*id).to_owned()).collect()
    };
    Client::ALL
        .into_iter()
        .filter(|client| grok || *client != Client::Grok)
        .map(|client| ModelRow {
            client,
            models: Family::ALL
                .into_iter()
                .filter(|f| f.client() == client && !matches!(f, Family::Local | Family::DeepSeek))
                .map(|family| Model {
                    family,
                    name: None,
                    cost: None,
                    release: release(family),
                    newest: None,
                    by_effort: Vec::new(),
                    order: order(family),
                    efforts: match (client, family) {
                        (Client::OpenCode, _) => Vec::new(),
                        (Client::Grok, _) => vec![Low, Medium, High, Max],
                        (_, Family::Astra) => {
                            vec![Low, Medium, High, Xhigh, Persistent, Max, Ultra]
                        }
                        (_, Family::Carbon) => vec![Low, Medium, High],
                        (Client::Antigravity, _) => vec![Low, Medium, High, Xhigh],
                        _ => vec![Low, Medium, High, Xhigh, Max, Ultra],
                    },
                    room: if client == Client::Antigravity {
                        Room::UsedUp {
                            until: Some(on(0, 18)),
                        }
                    } else {
                        Room::Ready
                    },
                })
                .collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_busy_day_has_the_counts_of_the_drawings() {
        let home = busy();
        let own: Vec<_> = home
            .sessions
            .iter()
            .filter(|s| s.mission.is_none() && matches!(s.place, Place::Rex { .. }))
            .collect();
        let count = |state| own.iter().filter(|s| s.state == state).count();
        assert_eq!(count(SessionState::NeedsYou), 4);
        assert_eq!(count(SessionState::Done), 3);
        assert_eq!(count(SessionState::Working), 5);
        assert_eq!(home.needs.len(), 4);
        let archived = |m: &&Mission| m.state == MissionState::Archived;
        let archived = home.missions.iter().filter(archived).count();
        assert_eq!((home.missions.len() - archived, archived), (5, 2));
        for need in &home.needs {
            assert!(home.session(need.session.as_ref().unwrap()).is_some());
        }
        for session in own {
            assert!(home.recent(&session.id).is_some(), "{}", session.title);
        }
        assert_eq!(first_run().usage.outlook, Outlook::NotSetUp);
        let more = many(40);
        assert_eq!(more.sessions.len(), home.sessions.len() + 40 - 12);
        assert_eq!(more.recent.len(), home.recent.len() + 40 - 12);
        let morning = morning(41).sessions;
        let open = morning.iter().filter(|s| s.state != SessionState::Closed);
        assert_eq!((morning.len(), open.count()), (43, 2));
    }
}

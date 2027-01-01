// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Starts and resumes a session for a command or an app. Vapor's screen asks
//! [`actions`] itself.

use crate::events_v2::HostRule;
use crate::home::actions::{self, NewSession};
use crate::home::models;
use crate::rex_link;
use crate::state::{DaemonState, DispatchError};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
};
use serde_json::{Value, json};
use std::path::{Component, Path};
use vapor_core::choice;
use vapor_core::dispatch::extract_at_project;
use vapor_core::strength;
use vapor_proto::dispatch::{
    DispatchRoute, ModelChoice, ReceiptAction, RoutedDispatchRequest, RoutedDispatchResponse,
};
use vapor_proto::home::{Choices, Client, Family, Target};
use vapor_proto::{DispatchRequest, DispatchResponse, TaskRecord};
use vapor_providers::model_cache;

const OTHER_HOST: &str = "Select the host that will run this session.";
const OTHER_LAUNCH: &str = "This request ID belongs to another launch. Check the session list.";

/// `POST /v2/dispatch`, which starts a session with a chosen model. Every caller passes the
/// page guard, and [`dispatch`] then accepts only the person. The routes for another network
/// interface leave this one out.
pub(crate) fn routes(
    state: DaemonState,
    rule: HostRule,
    auth_token: Option<String>,
) -> Router<DaemonState> {
    let action = Router::new()
        .route("/v2/dispatch", post(dispatch))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024));
    crate::events_v2::guarded(action, state, rule, auth_token)
}

async fn dispatch(
    State(state): State<DaemonState>,
    Extension(rule): Extension<HostRule>,
    writer: Option<Extension<crate::tokens::Writer>>,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    Json(req): Json<RoutedDispatchRequest>,
) -> Result<Json<RoutedDispatchResponse>, (StatusCode, Json<Value>)> {
    let refused = |status, reason: &str| (status, Json(json!({"error": reason})));
    let person = matches!(writer, Some(Extension(crate::tokens::Writer::Person)));
    let peer = peer.map(|Extension(ConnectInfo(peer))| peer);
    let caller = state.clone();
    let outside = move || crate::connections::not_from_a_session(&caller, peer);
    if !person || !matches!(crate::blocking::run(outside).await, Ok(Ok(()))) {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "Starting this session requires the person.",
        ));
    }
    // A launch receipt belongs to the person on one local host. Run the same caller
    // checks on a receipt read and on a start, including after the session attaches.
    if req.receipt.is_some()
        && (!matches!(rule, HostRule::Socket | HostRule::Loopback(_))
            || req.host_id.as_ref() != Some(state.host_id()))
    {
        return Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Select the local host for this launch receipt.",
        ));
    }
    if let Err(reason) = vapor_core::dispatch::check_direct_prompt(&req.prompt) {
        return Err(refused(StatusCode::UNPROCESSABLE_ENTITY, &reason));
    }
    let receipt = req.receipt.clone();
    let started = state.dispatch_routed(req).await;
    let response = started.map_err(|error| match error {
        DispatchError::BadRequest(why) => refused(StatusCode::UNPROCESSABLE_ENTITY, &why),
        DispatchError::Failed(_) => refused(
            StatusCode::BAD_GATEWAY,
            "The host did not confirm the session start. Check the session list before sending again.",
        ),
    })?;
    let task = state.presented_dispatch(response).task;
    Ok(Json(RoutedDispatchResponse { task, receipt }))
}

impl DaemonState {
    /// Starts a session on the model that the person uses for this client.
    pub async fn dispatch_task(
        &self,
        req: DispatchRequest,
    ) -> Result<DispatchResponse, DispatchError> {
        let route = DispatchRoute {
            choice: ModelChoice::Auto,
            ultra: false,
        };
        self.dispatch_routed(RoutedDispatchRequest {
            prompt: req.prompt,
            project: req.project,
            cwd: req.cwd,
            host_id: req.host_id,
            route,
            receipt: None,
            provider: req.provider,
        })
        .await
    }

    /// A request with a receipt starts at most one session, also when it comes again.
    pub(crate) async fn dispatch_routed(
        &self,
        req: RoutedDispatchRequest,
    ) -> Result<DispatchResponse, DispatchError> {
        let refuse = |why: &str| DispatchError::BadRequest(why.into());
        if req.host_id.as_ref().is_some_and(|h| h != self.host_id()) {
            return Err(refuse(OTHER_HOST));
        }
        // The session has the receipt's ID, so its record is the receipt.
        let mut key = rex_link::random();
        if let Some(receipt) = &req.receipt {
            key = receipt.id.as_str().to_owned();
            let known = self.get_task(&key);
            if known.as_ref().is_some_and(|task| task.prompt != req.prompt) {
                return Err(refuse(OTHER_LAUNCH));
            }
            if receipt.action == ReceiptAction::Check {
                return confirmed(known);
            }
        }
        let choices = models::choices(self);
        let client = req.provider.map(model_cache::client);
        let family = family(&choices, req.route.choice, client)
            .ok_or_else(|| refuse("Vapor doesn't offer this model. Choose another one."))?;
        if req.route.ultra && !models::has_ultra(self, family) {
            let why = format!("No login offers {} with Ultra.", family.name());
            return Err(refuse(&why));
        }
        let home = self.effective_home_dir();
        let folder = folder(&home, &choices, &req).map_err(|why| refuse(&why))?;
        let new = NewSession {
            openrouter_model: None,
            key,
            prompt: req.prompt,
            title: None,
            family,
            effort: None,
            ultra: req.route.ultra,
            folder,
            mission_folder: None,
            login: None,
            mission: None,
        };
        let begun = actions::begin(self, new).await;
        let id = begun.map_err(|no| refuse(&no.1))?;
        confirmed(self.get_task(&id))
    }

    /// Goes on with a session that ended, or with a Claude conversation from outside Vapor.
    pub async fn resume_task(&self, id: &str) -> Result<Option<TaskRecord>, DispatchError> {
        let resumed = actions::resume(self, id).await;
        let resumed = resumed.map_err(|no| DispatchError::BadRequest(no.1))?;
        Ok(resumed.and_then(|id| self.get_task(&id)))
    }
}

/// Only a pane or a wrapper proves that a session started.
fn confirmed(task: Option<TaskRecord>) -> Result<DispatchResponse, DispatchError> {
    let task = task.filter(TaskRecord::has_launch_evidence);
    let unsure =
        || DispatchError::Failed("Rex didn't say whether the session's pane opened.".into());
    task.map(|task| DispatchResponse { task })
        .ok_or_else(unsure)
}

/// The model that a request means. One that names only a client gets the model that the person
/// uses there. The words frontier, standard, and light mean the first, the second, and the last
/// of the models that Vapor may choose for that client, so they never mean Fable.
fn family(choices: &Choices, choice: ModelChoice, client: Option<Client>) -> Option<Family> {
    let own = match choices.default.target {
        Target::Model(family) => family,
        Target::Mission | Target::Connection(_) => {
            choices.models.first().copied().unwrap_or(Family::Opus)
        }
    };
    let client = client.unwrap_or(own.client());
    let level = |at: usize| {
        let models = strength::models(client);
        let listed = models.get(at).or(models.last()).copied();
        // OpenCode's models cost money for each request, so only the person's own counts.
        Some(listed.unwrap_or_else(|| choice::first_model(choices, client)))
    };
    match choice {
        ModelChoice::Auto if own.client() == client => Some(own),
        ModelChoice::Auto => Some(choice::first_model(choices, client)),
        ModelChoice::Frontier => level(0),
        ModelChoice::Standard => level(1),
        ModelChoice::Light => level(2),
        ModelChoice::Fable => Some(Family::Fable),
        ModelChoice::Opus => Some(Family::Opus),
        ModelChoice::Sonnet => Some(Family::Sonnet),
        ModelChoice::Astra => Some(Family::Astra),
        ModelChoice::Sol => Some(Family::Sol),
        ModelChoice::Terra => Some(Family::Terra),
        ModelChoice::Carbon => Some(Family::Carbon),
        ModelChoice::Neon => Some(Family::Neon),
        ModelChoice::Grok => Some(Family::Grok),
        ModelChoice::Hydrogen => None,
    }
}

/// Where the session starts: in the folder or the project that the request names, or else
/// where the person started the last one.
fn folder(home: &Path, choices: &Choices, req: &RoutedDispatchRequest) -> Result<String, String> {
    let given = |field: &Option<String>| {
        let words = field.as_deref().unwrap_or_default().trim();
        (!words.is_empty()).then(|| words.to_owned())
    };
    let named = |project: &str| {
        let is = |folder: &&String| {
            let name = Path::new(folder).file_name();
            name.is_some_and(|name| name.eq_ignore_ascii_case(project))
        };
        let source = || {
            let mut parts = Path::new(project).components();
            let one = matches!(
                (parts.next(), parts.next()),
                (Some(Component::Normal(_)), None)
            );
            let folder = home.join("src").join(project);
            (one && folder.is_dir()).then(|| folder.to_string_lossy().into_owned())
        };
        choices.folders.iter().find(is).cloned().or_else(source)
    };
    if let Some(folder) = given(&req.cwd) {
        return Ok(folder);
    }
    if let Some(project) = given(&req.project) {
        let project = project.trim_start_matches('@');
        let unknown = || format!("Vapor doesn't know the project {project}. Give its folder.");
        return named(project).ok_or_else(unknown);
    }
    let mentioned = extract_at_project(&req.prompt).0.and_then(named);
    let last = || choices.folders.first().cloned().unwrap_or_default();
    Ok(mentioned.unwrap_or_else(last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::actions::tests::{daemon, opens};
    use crate::rex_link::tests::{FakeRex, groups, until, willing};
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    use vapor_proto::home::{Choice, Home, Rex};
    use vapor_proto::{AccountId, AttachTaskRequest, HostId, SessionId};

    /// Asks as the owner of `token`.
    async fn send(app: &Router, path: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
        let mut request = Request::post(path).header("content-type", "application/json");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), 1 << 20).await;
        let bytes = bytes.unwrap();
        let words = || Value::from(String::from_utf8_lossy(&bytes).into_owned());
        let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| words());
        (status, body)
    }

    #[tokio::test]
    async fn only_the_person_on_this_host_can_start_a_session_with_a_chosen_model() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("local-test".into());
        let (wrapper, session) = state.tokens().issue("fixture", "test").unwrap().unwrap();
        let app = crate::http::router(state.clone());
        let body = json!({"prompt":"work","route":{"choice":"auto","ultra":true}});
        for (token, expected) in [
            (None, 401),
            (Some(wrapper.as_str()), 403),
            (Some(session.as_str()), 403),
            // The person passes both guards, and only the missing login stops this start.
            (Some("local-test"), 422),
        ] {
            let (status, _) = send(&app, "/v2/dispatch", token, &body).await;
            assert_eq!(status, expected, "{token:?}");
        }
        assert!(state.list_tasks().is_empty());
    }

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn keyed(state: &DaemonState, action: &str) -> Value {
        json!({
            "prompt": "Fix the build", "cwd": "/", "host_id": state.host_id(),
            "route": {"choice": "terra", "ultra": false},
            "receipt": {"id": KEY, "action": action},
        })
    }

    #[tokio::test]
    async fn a_receipt_starts_one_session_however_often_it_comes() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        state.set_local_token("person".into());
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let app = crate::http::router(state.clone());
        let ask = async |body: &Value| send(&app, "/v2/dispatch", Some("person"), body).await;
        let (start, check) = (keyed(&state, "start"), keyed(&state, "check"));

        // A check, a request for another machine, and a request that the older route can't read
        // start nothing.
        assert_eq!(ask(&check).await.0, 502);
        let with = |field: &str, value: Value| {
            let mut body = start.clone();
            body[field] = value;
            body
        };
        let (status, reply) = ask(&with("host_id", json!("elsewhere"))).await;
        assert_eq!(status, 422);
        assert_eq!(
            reply["error"],
            "Select the local host for this launch receipt."
        );
        for body in [&start, &check] {
            assert_eq!(
                send(&app, "/v1/dispatch", Some("person"), body).await.0,
                422
            );
        }
        assert!(state.list_tasks().is_empty());

        // [prompt.start] Old and current callers cannot start work. A receipt
        // for an accepted request stays available across a policy edit.
        state.connections_only_for_test(true);
        assert_eq!(ask(&start).await.0, 422);
        let legacy = json!({"prompt":"Fix the build", "cwd":"/"});
        assert_eq!(
            send(&app, "/v1/dispatch", Some("person"), &legacy).await.0,
            400
        );
        assert!(state.list_tasks().is_empty());
        assert!(opens(&rex.lock().unwrap()).is_empty());
        state.connections_only_for_test(false);
        let (one, two) = tokio::join!(ask(&start), ask(&start));
        state.connections_only_for_test(true);
        for (status, reply) in [one, two, ask(&start).await, ask(&check).await] {
            assert_eq!(status, 200, "{reply}");
            assert_eq!(reply["task"]["id"], KEY);
            assert_eq!(reply["task"]["rex_block"], "b-new");
            assert_eq!(reply["task"]["facets"]["vapor.choice"]["family"], "terra");
        }
        let (status, reply) = ask(&with("prompt", json!("Fix the tests"))).await;
        assert_eq!((status, &reply["error"]), (422, &json!(OTHER_LAUNCH)));
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
        assert_eq!(state.list_tasks().len(), 1);
    }

    #[tokio::test]
    async fn a_start_is_confirmed_by_its_pane_or_by_its_own_wrapper() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        state.set_local_token("person".into());
        // Rex goes away while it opens the pane.
        let _rex = fake.serve(groups(), |ask| {
            (ask["run"] == "group").then(|| willing(ask).unwrap())
        });
        until(&state, Rex::Connected).await;
        let app = crate::http::router(state.clone());
        let ask = async |action: &str| {
            let body = keyed(&state, action);
            send(&app, "/v2/dispatch", Some("person"), &body).await.0
        };
        assert_eq!(ask("start").await, 502);
        let wrapper = |host: Option<HostId>, pid| AttachTaskRequest {
            pid,
            host_id: host,
            session_id: SessionId("wrapper".into()),
            account_id: AccountId("codex:a".into()),
            rex_block: None,
            native_session_id: None,
        };
        let (here, own) = (Some(state.host_id().clone()), std::process::id());
        for foreign in [
            wrapper(Some(HostId("elsewhere".into())), own),
            wrapper(None, own),
            wrapper(here.clone(), 0),
            // It hasn't claimed the start.
            wrapper(here.clone(), own),
        ] {
            assert!(state.attach_task(KEY, foreign).await.is_err());
        }
        assert!(state.get_task(KEY).unwrap().session_id.is_none());
        let home = state.effective_home_dir();
        assert!(vapor_providers::mission_receipts::claim(&home, KEY, own));
        let attached = state.attach_task(KEY, wrapper(here, own)).await;
        assert!(attached.unwrap().is_some());
        assert_eq!(ask("check").await, 200);
    }

    #[tokio::test]
    async fn a_refusal_says_why_and_a_resume_answers_with_the_session() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        state.set_local_token("person".into());
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let app = crate::http::router(state.clone());
        let neon = json!({"prompt":"Fix the build","route":{"choice":"neon","ultra":false}});
        let (status, reply) = send(&app, "/v2/dispatch", Some("person"), &neon).await;
        let why = json!({"error": "No signed-in login offers Neon."});
        assert_eq!((status, reply), (422, why));
        let body = json!({"prompt":"Fix the build","provider":"codex","cwd":"/no/such/folder"});
        let (status, reply) = send(&app, "/v1/dispatch", Some("person"), &body).await;
        let why = json!("There is no folder /no/such/folder.");
        assert_eq!((status, reply), (400, why));

        let body = json!({"prompt":"Fix the build","provider":"codex","cwd":"/"});
        let (status, reply) = send(&app, "/v1/dispatch", Some("person"), &body).await;
        assert_eq!((status, &reply["task"]["provider"]), (200, &json!("codex")));
        let id = reply["task"]["id"].as_str().unwrap();
        let path = format!("/v1/tasks/{id}/resume");
        // The pane is open before the wrapper reports a conversation.
        let (status, reply) = send(&app, &path, Some("person"), &Value::Null).await;
        assert_eq!((status, &reply["task"]["id"]), (200, &json!(id)));

        let wrapper = AttachTaskRequest {
            pid: 0,
            host_id: None,
            session_id: SessionId("wrapper".into()),
            account_id: AccountId("codex:a".into()),
            rex_block: None,
            native_session_id: Some("11111111-2222-4333-8444-555555555555".into()),
        };
        state
            .hold_tasks()
            .attach(
                id,
                &wrapper,
                Some(state.host_id()),
                None,
                DaemonState::now_secs(),
            )
            .unwrap();
        let (status, reply) = send(&app, &path, Some("person"), &Value::Null).await;
        assert_eq!((status, &reply["task"]["id"]), (200, &json!(id)));
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
        let nobody = "/v1/tasks/nobody/resume";
        assert_eq!(
            send(&app, nobody, Some("person"), &Value::Null).await.0,
            404
        );
    }

    fn choices(default: Target) -> Choices {
        let mut choices = Home::empty().choices;
        choices.default = Choice {
            openrouter_model: None,
            target: default,
            effort: None,
            ultra: false,
            folder: None,
            login: None,
        };
        choices
    }

    #[test]
    fn every_subscription_can_dispatch_its_top_model() {
        let home = choices(Target::Model(Family::Opus));
        for (client, _) in Client::subscriptions() {
            let model = strength::models(client)[0];
            let choice: ModelChoice = serde_json::from_value(json!(model)).unwrap();
            assert_eq!(family(&home, choice, None), Some(model));
        }
    }

    #[test]
    fn a_request_that_names_no_model_gets_the_one_that_the_person_uses() {
        use ModelChoice::*;
        let mut opus = choices(Target::Model(Family::Opus));
        opus.models.retain(|f| f.client() != Client::Codex);
        opus.models.push(Family::Terra);
        for (choice, client, expected) in [
            (Auto, None, Some(Family::Opus)),
            (Auto, Some(Client::Claude), Some(Family::Opus)),
            (Auto, Some(Client::Codex), Some(Family::Terra)),
            (Auto, Some(Client::Antigravity), Some(Family::Neon)),
            (Auto, Some(Client::Grok), Some(Family::Grok)),
            (Frontier, None, Some(Family::Opus)),
            (Standard, Some(Client::Antigravity), Some(Family::Carbon)),
            (Light, Some(Client::Codex), Some(Family::Terra)),
            (Astra, None, Some(Family::Astra)),
            // Nobody can pick it, and another model must not start in its place.
            (Hydrogen, None, None),
        ] {
            assert_eq!(
                family(&opus, choice, client),
                expected,
                "{choice:?} {client:?}"
            );
        }
        let mission = choices(Target::Mission);
        assert_eq!(family(&mission, Auto, None), Some(Family::Opus));
    }

    #[test]
    fn a_session_starts_in_the_folder_or_the_project_that_the_request_names() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("src/web")).unwrap();
        let web = home.path().join("src/web").to_string_lossy().into_owned();
        let mut choices = choices(Target::Mission);
        choices.folders = vec!["/work/last".into(), "/work/API".into()];
        let ask = |prompt: &str, project: Option<&str>, cwd: Option<&str>| {
            let req = json!({
                "prompt": prompt, "project": project, "cwd": cwd,
                "route": {"choice": "auto", "ultra": false},
            });
            let req = serde_json::from_value(req).unwrap();
            folder(home.path(), &choices, &req)
        };
        for (prompt, project, cwd, expected) in [
            ("Fix it", None, None, "/work/last"),
            ("Fix it", Some("api"), Some("/tmp"), "/tmp"),
            ("Fix it", Some("api"), None, "/work/API"),
            ("Fix it", Some("@web"), Some(" "), &*web),
            ("@web Fix it", None, None, &*web),
            ("@web Fix it", Some("api"), None, "/work/API"),
            // Many prompts begin with a name that is no project.
            ("@someone said it fails", None, None, "/work/last"),
        ] {
            let found = ask(prompt, project, cwd);
            assert_eq!(
                found.as_deref(),
                Ok(expected),
                "{prompt} {project:?} {cwd:?}"
            );
        }
        for project in ["nothing", "..", "../src/web", "/etc"] {
            let unknown = ask("Fix it", Some(project), None).unwrap_err();
            assert!(
                unknown.starts_with("Vapor doesn't know the project"),
                "{unknown}"
            );
        }
    }
}

//! HTTP API and the live WebSocket. Everything under /v1 needs a PC token.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, State};
use axum::http::{header, request::Parts, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::broadcast::{error::RecvError, Receiver};

use crate::access;
use crate::accounts::{new_code, PAIRING_S};
use crate::github::valid_repo;
use crate::limit::{caller, Kind, Limiter};
use crate::lobby::{Joined, Lobbies, Presence};
use crate::paths;
use crate::pictures::{Bot, Source};
use crate::signing::{valid_change, Signature};
use crate::store::{object, Actor, Event, LockOutcome, Pc, Store, StoreError};
use crate::web::{self, SignIn};

const MAX_BODY: usize = 32 * 1024;
/// For requests with paths, after the PC's token was checked: 500 of 240 characters, also non-ASCII.
const MAX_PATHS_BODY: usize = 512 * 1024;
const MAX_TEXT_BYTES: usize = 4096;
const MAX_NAME_CHARS: usize = 64;
const MAX_FIELD_CHARS: usize = 100;
const DEFAULT_TTL_MINUTES: i64 = 120;
const MAX_TTL_MINUTES: i64 = 10_080;
const MAX_EVENTS: i64 = 200;

#[derive(Clone)]
pub struct AppState {
    store: Arc<Mutex<Store>>,
    pub(crate) lobbies: Lobbies,
    /// How often a live connection is pinged and its access checked again.
    heartbeat: Duration,
    pub(crate) limits: Arc<Limiter>,
    pub(crate) sign_in: Option<SignIn>,
}

impl AppState {
    pub fn new(store: Store, heartbeat: Duration) -> Self {
        AppState {
            store: Arc::new(Mutex::new(store)),
            lobbies: Lobbies::default(),
            heartbeat,
            limits: Arc::default(),
            sign_in: None,
        }
    }

    #[must_use]
    pub fn with_sign_in(mut self, sign_in: SignIn) -> Self {
        self.sign_in = Some(sign_in);
        self
    }

    pub fn lobby_count(&self) -> usize {
        self.lobbies.count()
    }

    /// Runs database work off the async threads, one at a time. Publishing inside `f` keeps live
    /// events in the same order as their ids.
    pub(crate) async fn db<T, F>(&self, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store, &Lobbies) -> Result<T, ApiError> + Send + 'static,
    {
        let (store, lobbies) = (self.store.clone(), self.lobbies.clone());
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut store, &lobbies)
        })
        .await
        .map_err(|e| ApiError::internal(&e))?
    }
}

pub fn router(state: AppState) -> Router {
    let big = || DefaultBodyLimit::max(MAX_PATHS_BODY);
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/me", get(me))
        .route("/v1/connect", post(connect))
        .route("/v1/connect/poll", post(connect_poll))
        .route("/v1/agent", put(set_agent))
        .route("/v1/projects/join", post(join))
        .route("/v1/projects/{project}/state", get(project_state))
        .route("/v1/projects/{project}/locks", post(lock).layer(big()))
        .route(
            "/v1/projects/{project}/locks/release",
            post(release).layer(big()),
        )
        .route(
            "/v1/projects/{project}/events",
            get(list_events).post(add_event).layer(big()),
        )
        .route("/v1/projects/{project}/live", get(live))
        .merge(web::routes())
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state)
}

// ---------- errors ----------

#[derive(Debug)]
pub struct ApiError {
    pub(crate) status: StatusCode,
    message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiError {
            status,
            message: message.into(),
        }
    }

    pub(crate) fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    /// Logs the cause; the client only learns that something failed.
    fn internal(cause: &dyn std::fmt::Display) -> Self {
        tracing::error!("internal error: {cause}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::TooManyLocks => Self::new(StatusCode::TOO_MANY_REQUESTS, e.to_string()),
            StoreError::Sql(_) => Self::internal(&e),
        }
    }
}

impl From<JsonRejection> for ApiError {
    fn from(e: JsonRejection) -> Self {
        Self::new(e.status(), e.body_text())
    }
}

impl From<PathRejection> for ApiError {
    fn from(e: PathRejection) -> Self {
        Self::new(e.status(), e.body_text())
    }
}

impl From<QueryRejection> for ApiError {
    fn from(e: QueryRejection) -> Self {
        Self::new(e.status(), e.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = axum::Json(json!({"ok": false, "error": self.message}));
        (self.status, body).into_response()
    }
}

type ApiResult = Result<axum::Json<Value>, ApiError>;

/// JSON body whose errors look like every other error.
#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(ApiError))]
struct Json<T>(T);

// ---------- access ----------

impl FromRequestParts<AppState> for Pc {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let denied = || {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "this PC is not authorized (missing, wrong or revoked token)",
            )
        };
        let from = caller(&parts.headers);
        if !state.limits.has_room(Kind::BadToken, &from) {
            return Err(too_many());
        }
        let token = bearer(&parts.headers).ok_or_else(denied)?;
        let pc = state
            .db(move |s, _| Ok(s.authenticate(&token, now())?))
            .await?;
        let Some(pc) = pc else {
            state.limits.allow(Kind::BadToken, &from);
            return Err(denied());
        };
        if !state.limits.allow(Kind::Pc, &pc.id.to_string()) {
            return Err(too_many());
        }
        Ok(pc)
    }
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value.strip_prefix("Bearer ").map(str::to_string)
}

fn too_many() -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "too many requests: wait a moment",
    )
}

/// Unknown projects and projects you aren't in look the same, so ids can't be probed.
fn require_access(store: &Store, project: i64, pc: &Pc) -> Result<(), ApiError> {
    if store.has_access(project, pc.id, now())? {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"))
    }
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// ---------- input checks ----------

/// The agent session making a request. `session` is a stable id chosen by the client.
#[derive(Clone, Deserialize)]
struct Who {
    agent: String,
    session: String,
}

/// What every action carries besides its content.
#[derive(Deserialize)]
struct Proof {
    /// The piece of work it belongs to.
    change: Option<String>,
    /// Missing: from a client that doesn't sign yet.
    signed: Option<Signature>,
}

impl Proof {
    fn check(&self) -> Result<(), ApiError> {
        match &self.change {
            Some(id) if !valid_change(id) => Err(ApiError::bad("that isn't a change id")),
            _ => Ok(()),
        }
    }

    /// Checks access, then the signature over `asked`. Returns the short name of the key.
    fn verify(
        &self,
        store: &Store,
        project: i64,
        pc: &Pc,
        who: &Who,
        mut asked: Value,
    ) -> Result<Option<String>, ApiError> {
        require_access(store, project, pc)?;
        asked["agent"] = json!(who.agent);
        asked["session"] = json!(who.session);
        asked["change"] = json!(self.change);
        store
            .check_signature(project, pc.id, self.signed.as_ref(), object(asked), now())?
            .map_err(|why| ApiError::new(StatusCode::FORBIDDEN, why))
    }
}

impl Who {
    fn check(&self) -> Result<(), ApiError> {
        check_field("agent", &self.agent, MAX_NAME_CHARS)?;
        check_field("session", &self.session, MAX_NAME_CHARS)
    }

    fn on<'a>(&'a self, pc: &'a Pc, proof: &'a Proof, signed: Option<&'a String>) -> Actor<'a> {
        Actor {
            pc,
            agent: &self.agent,
            session: &self.session,
            change: proof.change.as_deref(),
            signed: signed.map(String::as_str),
        }
    }
}

fn check_field(name: &str, value: &str, max: usize) -> Result<(), ApiError> {
    if value.trim().is_empty() || value.chars().count() > max || value.chars().any(char::is_control)
    {
        return Err(ApiError::bad(format!(
            "{name} must be 1 to {max} characters, without control characters"
        )));
    }
    Ok(())
}

pub(crate) fn check_text(text: &str) -> Result<(), ApiError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(ApiError::bad(format!(
            "text is too long (max {MAX_TEXT_BYTES} bytes)"
        )));
    }
    Ok(())
}

// ---------- handlers ----------

async fn me(State(state): State<AppState>, pc: Pc) -> ApiResult {
    let user_id = pc.user_id;
    let projects = state.db(move |s, _| Ok(s.projects_of(user_id)?)).await?;
    Ok(axum::Json(
        json!({"ok": true, "pc": pc, "projects": projects}),
    ))
}

#[derive(Deserialize)]
struct ConnectRequest {
    /// SHA-256 of the token the PC made for itself, in hex.
    token_hash: String,
    name: String,
}

/// A PC without access asks for a code. A signed-in person types it on the website.
async fn connect(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ConnectRequest>,
) -> ApiResult {
    let Some(sign_in) = &state.sign_in else {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "this server has no sign-in yet: get a token from whoever runs it, then use --token",
        ));
    };
    if !state.limits.allow(Kind::Start, &caller(&headers)) {
        return Err(too_many());
    }
    check_field("name", &req.name, MAX_NAME_CHARS)?;
    let hash = unhex(&req.token_hash)
        .ok_or_else(|| ApiError::bad("token_hash must be 64 hex characters"))?;
    let code = new_code();
    let c = code.clone();
    let started = state
        .db(move |s, _| Ok(s.start_pairing(&hash, &c, req.name.trim(), now())?))
        .await?;
    if !started {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "can't start now: try again in a few minutes",
        ));
    }
    Ok(axum::Json(json!({
        "ok": true, "code": format!("{}-{}", &code[..4], &code[4..]), "url": sign_in.url,
        "expires_in": PAIRING_S,
    })))
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// The waiting PC asks, with its own token, whether it was approved.
async fn connect_poll(State(state): State<AppState>, headers: HeaderMap) -> ApiResult {
    if !state.limits.allow(Kind::Poll, &caller(&headers)) {
        return Err(too_many());
    }
    let token = bearer(&headers).ok_or_else(|| ApiError::bad("the token is missing"))?;
    let status = state
        .db(move |s, _| Ok(s.pairing_status(&token, now())?))
        .await?;
    Ok(axum::Json(json!({"ok": true, "status": status})))
}

#[derive(Deserialize)]
struct AgentRequest {
    agent: String,
    /// The agent's Discord bot. None: it has none (any more).
    bot: Option<Bot>,
}

/// Name and picture of an agent's Discord bot. Nobody checks that the bot is really theirs, so
/// pages always show it next to the account's name.
async fn set_agent(
    State(state): State<AppState>,
    pc: Pc,
    Json(req): Json<AgentRequest>,
) -> ApiResult {
    check_field("agent", &req.agent, MAX_NAME_CHARS)?;
    let (user, agent) = (pc.user_id, req.agent);
    let Some(bot) = req.bot else {
        state
            .db(move |s, _| Ok(s.remove_bot(user, &agent)?))
            .await?;
        return Ok(axum::Json(json!({"ok": true})));
    };
    check_field("name", &bot.name, MAX_NAME_CHARS)?;
    if bot.id < 1 || bot.client_id < 1 {
        return Err(ApiError::bad("the ids must be positive numbers"));
    }
    if bot.avatar.as_ref().is_some_and(|a| a.len() > 64) {
        return Err(ApiError::bad("that isn't the name of a Discord picture"));
    }
    if !state.limits.allow(Kind::Join, &user.to_string()) {
        return Err(too_many());
    }
    let (a, b) = (agent.clone(), bot.clone());
    let fetch = state
        .db(move |s, _| Ok(s.set_bot(user, &a, &b, now())?))
        .await?
        .map_err(|()| ApiError::bad("you have too many agents: remove one on the website"))?;
    if let (Some(at), Some(sign_in)) = (fetch, &state.sign_in) {
        let (state, pictures) = (state.clone(), sign_in.pictures.clone());
        tokio::spawn(async move {
            match pictures.fetch(Source::Discord, &at).await {
                Ok(Some(picture)) => {
                    let saved = state
                        .db(move |s, _| Ok(s.save_bot_picture(user, &agent, &bot, &picture)?))
                        .await;
                    if let Err(e) = saved {
                        tracing::warn!("saving a bot's picture: {e}");
                    }
                }
                Ok(None) => {}
                Err(why) => tracing::warn!("a bot's picture: {why}"),
            }
        });
    }
    Ok(axum::Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct JoinRequest {
    /// "owner/name" on GitHub
    repo: String,
}

async fn join(State(state): State<AppState>, pc: Pc, Json(req): Json<JoinRequest>) -> ApiResult {
    let Some(sign_in) = &state.sign_in else {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "this server isn't connected to GitHub yet",
        ));
    };
    if !valid_repo(&req.repo) {
        return Err(ApiError::bad("repo must look like owner/name"));
    }
    if !state.limits.allow(Kind::Join, &pc.user_id.to_string()) {
        return Err(too_many());
    }
    let user = state
        .db(move |s, _| Ok(s.user(pc.user_id)?))
        .await?
        .ok_or_else(|| ApiError::bad("no such account"))?;
    let project = access::join(&state, sign_in, user, &req.repo).await?;
    Ok(axum::Json(json!({"ok": true, "project": project})))
}

async fn project_state(
    State(state): State<AppState>,
    pc: Pc,
    project: Result<Path<i64>, PathRejection>,
) -> ApiResult {
    let Path(project) = project?;
    let body = state
        .db(move |s, lobbies| {
            require_access(s, project, &pc)?;
            let (oldest, newest) = s.event_range(project)?;
            Ok(json!({
                "ok": true, "now": now(), "locks": s.active_locks(project, now())?,
                "online": lobbies.online(project), "oldest_event": oldest, "newest_event": newest,
            }))
        })
        .await?;
    Ok(axum::Json(body))
}

#[derive(Deserialize)]
struct LockRequest {
    #[serde(flatten)]
    who: Who,
    #[serde(flatten)]
    proof: Proof,
    paths: Vec<String>,
    #[serde(default)]
    reason: String,
    ttl_minutes: Option<i64>,
}

async fn lock(
    State(state): State<AppState>,
    pc: Pc,
    project: Result<Path<i64>, PathRejection>,
    Json(req): Json<LockRequest>,
) -> Result<Response, ApiError> {
    let Path(project) = project?;
    req.who.check()?;
    req.proof.check()?;
    check_text(&req.reason)?;
    let paths = paths::clean(&req.paths).map_err(ApiError::bad)?;
    if paths.is_empty() {
        return Err(ApiError::bad("say which paths to lock"));
    }
    let ttl = req.ttl_minutes.unwrap_or(DEFAULT_TTL_MINUTES);
    if !(1..=MAX_TTL_MINUTES).contains(&ttl) {
        return Err(ApiError::bad(format!(
            "ttl_minutes must be between 1 and {MAX_TTL_MINUTES}"
        )));
    }
    let outcome = state
        .db(move |s, lobbies| {
            let asked = json!({
                "type": "lock", "text": req.reason, "ttl": req.ttl_minutes, "files": req.paths,
            });
            let key = req.proof.verify(s, project, &pc, &req.who, asked)?;
            let who = req.who.on(&pc, &req.proof, key.as_ref());
            let outcome = s.lock(project, who, &paths, &req.reason, ttl, now())?;
            if let LockOutcome::Granted { event, .. } = &outcome {
                publish(lobbies, project, event);
            }
            Ok(outcome)
        })
        .await?;
    Ok(match outcome {
        LockOutcome::Granted { locks, event } => {
            axum::Json(json!({"ok": true, "locks": locks, "event_id": event.id})).into_response()
        }
        LockOutcome::Conflict(conflicts) => {
            let body = json!({
                "ok": false, "error": "someone else holds these paths", "conflicts": conflicts
            });
            (StatusCode::CONFLICT, axum::Json(body)).into_response()
        }
    })
}

#[derive(Deserialize)]
struct ReleaseRequest {
    #[serde(flatten)]
    who: Who,
    #[serde(flatten)]
    proof: Proof,
    #[serde(default)]
    paths: Vec<String>,
    /// Release everything this session holds; `paths` must be empty.
    #[serde(default)]
    all: bool,
    /// Also cover your account's other sessions and PCs, e.g. after an agent crashed.
    #[serde(default)]
    every_session: bool,
    #[serde(default)]
    reason: String,
}

async fn release(
    State(state): State<AppState>,
    pc: Pc,
    project: Result<Path<i64>, PathRejection>,
    Json(req): Json<ReleaseRequest>,
) -> ApiResult {
    let Path(project) = project?;
    req.who.check()?;
    req.proof.check()?;
    check_text(&req.reason)?;
    if req.all != req.paths.is_empty() {
        return Err(ApiError::bad("give either paths or all, not both"));
    }
    let paths = paths::clean(&req.paths).map_err(ApiError::bad)?;
    let released = state
        .db(move |s, lobbies| {
            let asked = json!({
                "type": "release", "text": req.reason, "files": req.paths, "all": req.all,
                "every": req.every_session,
            });
            let key = req.proof.verify(s, project, &pc, &req.who, asked)?;
            let wanted = (!req.all).then_some(paths.as_slice());
            let who = req.who.on(&pc, &req.proof, key.as_ref());
            let (released, event) =
                s.release(project, who, wanted, req.every_session, &req.reason, now())?;
            if let Some(event) = &event {
                publish(lobbies, project, event);
            }
            Ok(released)
        })
        .await?;
    Ok(axum::Json(json!({"ok": true, "released": released})))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum EventType {
    Plan,
    Done,
    Context,
    Git,
    Contact,
}

impl EventType {
    fn name(self) -> &'static str {
        match self {
            EventType::Plan => "plan",
            EventType::Done => "done",
            EventType::Context => "context",
            EventType::Git => "git",
            EventType::Contact => "contact",
        }
    }
}

/// Everything optional a message can carry besides its text and paths.
#[derive(Default, Deserialize, Serialize)]
struct Details {
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<String>,
}

impl Details {
    fn check(&self, kind: EventType) -> Result<(), ApiError> {
        let one_of = |name: &str, value: &Option<String>, allowed: &[&str]| match value {
            Some(v) if !allowed.contains(&v.as_str()) => Err(ApiError::bad(format!(
                "{name} must be one of: {}",
                allowed.join(", ")
            ))),
            _ => Ok(()),
        };
        match kind {
            EventType::Context => one_of("kind", &self.kind, &["context", "defense", "question"])?,
            EventType::Contact => {
                let kinds = ["request", "question", "info", "answer"];
                one_of("kind", &self.kind, &kinds)?;
                if self.to.is_none() {
                    return Err(ApiError::bad("say who the message is to"));
                }
            }
            EventType::Git if self.action.is_none() => {
                return Err(ApiError::bad("say which git action"));
            }
            _ => one_of("kind", &self.kind, &[])?,
        }
        one_of("action", &self.action, &["pull", "push", "branch", "merge"])?;
        one_of("decision", &self.decision, &["approved", "declined"])?;
        for (name, value) in [
            ("branch", &self.branch),
            ("commit", &self.commit),
            ("to", &self.to),
        ] {
            if let Some(v) = value {
                check_field(name, v, MAX_FIELD_CHARS)?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct EventRequest {
    #[serde(flatten)]
    who: Who,
    #[serde(flatten)]
    proof: Proof,
    #[serde(rename = "type")]
    kind: EventType,
    text: String,
    #[serde(default)]
    paths: Vec<String>,
    /// A unique id chosen by the client: sending the same one again stores nothing new.
    client_id: Option<String>,
    #[serde(default)]
    details: Details,
}

async fn add_event(
    State(state): State<AppState>,
    pc: Pc,
    project: Result<Path<i64>, PathRejection>,
    Json(req): Json<EventRequest>,
) -> ApiResult {
    let Path(project) = project?;
    req.who.check()?;
    req.proof.check()?;
    check_text(&req.text)?;
    // a git notice says it all with its action and branch
    if req.text.trim().is_empty() && !matches!(req.kind, EventType::Git) {
        return Err(ApiError::bad("the message is empty"));
    }
    if let Some(id) = &req.client_id {
        check_field("client_id", id, MAX_FIELD_CHARS)?;
    }
    req.details.check(req.kind)?;
    let paths = paths::clean(&req.paths).map_err(ApiError::bad)?;

    let mut body: Map<String, Value> = match serde_json::to_value(&req.details) {
        Ok(Value::Object(m)) => m,
        Ok(_) => Map::new(),
        Err(e) => return Err(ApiError::internal(&e)),
    };
    body.insert("text".into(), json!(req.text));
    body.insert("paths".into(), json!(paths));

    let (event, new) = state
        .db(move |s, lobbies| {
            let d = &req.details;
            let asked = json!({
                "type": req.kind.name(), "text": req.text, "files": req.paths, "kind": d.kind,
                "action": d.action, "branch": d.branch, "commit": d.commit, "to": d.to,
                "ref": d.reply_to, "decision": d.decision,
            });
            let key = req.proof.verify(s, project, &pc, &req.who, asked)?;
            let client_id = req.client_id.as_deref();
            let who = req.who.on(&pc, &req.proof, key.as_ref());
            let (event, new) =
                s.add_event(project, who, req.kind.name(), body, client_id, now())?;
            if new {
                publish(lobbies, project, &event);
            }
            Ok((event, new))
        })
        .await?;
    Ok(axum::Json(
        json!({"ok": true, "event_id": event.id, "new": new}),
    ))
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after: i64,
    limit: Option<i64>,
}

async fn list_events(
    State(state): State<AppState>,
    pc: Pc,
    project: Result<Path<i64>, PathRejection>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> ApiResult {
    let Path(project) = project?;
    let Query(q) = query?;
    let limit = q.limit.unwrap_or(MAX_EVENTS).clamp(1, MAX_EVENTS);
    let events = state
        .db(move |s, _| {
            require_access(s, project, &pc)?;
            Ok(s.events_after(project, q.after, limit)?)
        })
        .await?;
    Ok(axum::Json(json!({"ok": true, "events": events})))
}

pub(crate) fn publish(lobbies: &Lobbies, project: i64, event: &Event) {
    lobbies.publish(
        project,
        &json!({"kind": "event", "event": event}).to_string(),
    );
}

// ---------- live connection ----------

/// Messages to the client: `presence` (everyone online, sent once on connecting), `joined`, `left`,
/// `event`, and `resync` (it fell behind and must read the state and events again). A client
/// connects first and then reads events, so it misses nothing.
async fn live(
    State(state): State<AppState>,
    pc: Pc,
    project: Result<Path<i64>, PathRejection>,
    who: Result<Query<Who>, QueryRejection>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let Path(project) = project?;
    let Query(who) = who?;
    who.check()?;
    let checked = pc.clone();
    state
        .db(move |s, _| require_access(s, project, &checked))
        .await?;
    let presence = Presence {
        conn: 0,
        user: pc.user.clone(),
        pc: pc.name.clone(),
        pc_id: pc.id,
        agent: who.agent,
        session: who.session,
    };
    let joined = state.lobbies.join(project, presence).ok_or_else(|| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many live connections to this project",
        )
    })?;
    Ok(ws
        .max_message_size(4096)
        .on_upgrade(move |socket| run_live(state, project, pc.id, joined, socket)))
}

async fn run_live(state: AppState, project: i64, pc: i64, joined: Joined, mut socket: WebSocket) {
    let _membership = joined.membership; // leaves the lobby when this function ends
    let mut rx = joined.rx;
    let hello = json!({"kind": "presence", "online": joined.online}).to_string();
    if send(&mut socket, Message::Text(hello.into()), state.heartbeat).await {
        live_loop(&state, project, pc, &mut socket, &mut rx).await;
    }
}

/// False when the connection is gone, or the client has stopped reading.
async fn send(socket: &mut WebSocket, message: Message, limit: Duration) -> bool {
    matches!(
        tokio::time::timeout(limit, socket.send(message)).await,
        Ok(Ok(()))
    )
}

/// Ends on a closed socket, a silent or stuck client, or lost access.
async fn live_loop(
    state: &AppState,
    project: i64,
    pc: i64,
    socket: &mut WebSocket,
    rx: &mut Receiver<Arc<str>>,
) {
    let limit = state.heartbeat;
    let mut beat = tokio::time::interval(state.heartbeat);
    beat.tick().await; // the first tick is immediate
    let mut last_heard = Instant::now();
    loop {
        let message = tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {
                    last_heard = Instant::now(); // pongs; clients send nothing else
                    continue;
                }
            },
            message = rx.recv() => match message {
                Ok(m) => Message::Text(m.to_string().into()),
                Err(RecvError::Lagged(_)) => {
                    Message::Text(json!({"kind": "resync"}).to_string().into())
                }
                Err(RecvError::Closed) => return,
            },
            _ = beat.tick() => {
                let allowed = state.db(move |s, _| Ok(s.has_access(project, pc, now())?)).await;
                if !matches!(allowed, Ok(true)) || last_heard.elapsed() > state.heartbeat * 3 {
                    send(socket, Message::Close(None), limit).await;
                    return;
                }
                Message::Ping(Vec::new().into())
            }
        };
        if !send(socket, message, limit).await {
            return;
        }
    }
}

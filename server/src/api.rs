//! HTTP API and the live WebSocket. Everything under /v1 needs a PC token.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, State};
use axum::http::{header, request::Parts, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::broadcast::{error::RecvError, Receiver};

use crate::lobby::{Joined, Lobbies, Presence};
use crate::paths;
use crate::store::{Actor, Event, LockOutcome, Pc, Store, StoreError};

const MAX_BODY: usize = 512 * 1024; // 500 paths of 240 characters, with room for non-ASCII
const MAX_TEXT_BYTES: usize = 4096;
const MAX_NAME_CHARS: usize = 64;
const MAX_FIELD_CHARS: usize = 100;
const DEFAULT_TTL_MINUTES: i64 = 120;
const MAX_TTL_MINUTES: i64 = 10_080;
const MAX_EVENTS: i64 = 200;

#[derive(Clone)]
pub struct AppState {
    store: Arc<Mutex<Store>>,
    lobbies: Lobbies,
    /// How often a live connection is pinged and its access checked again.
    heartbeat: Duration,
}

impl AppState {
    pub fn new(store: Store, heartbeat: Duration) -> Self {
        AppState {
            store: Arc::new(Mutex::new(store)),
            lobbies: Lobbies::default(),
            heartbeat,
        }
    }

    pub fn lobby_count(&self) -> usize {
        self.lobbies.count()
    }

    /// Runs database work off the async threads, one at a time. Publishing inside `f` keeps live
    /// events in the same order as their ids.
    async fn db<T, F>(&self, f: F) -> Result<T, ApiError>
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
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/me", get(me))
        .route("/v1/projects/{project}/state", get(project_state))
        .route("/v1/projects/{project}/locks", post(lock))
        .route("/v1/projects/{project}/locks/release", post(release))
        .route(
            "/v1/projects/{project}/events",
            get(list_events).post(add_event),
        )
        .route("/v1/projects/{project}/live", get(live))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state)
}

// ---------- errors ----------

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiError {
            status,
            message: message.into(),
        }
    }

    fn bad(message: impl Into<String>) -> Self {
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
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(denied)?
            .to_string();
        state
            .db(move |s, _| Ok(s.authenticate(&token, now())?))
            .await?
            .ok_or_else(denied)
    }
}

/// Unknown projects and projects you aren't in look the same, so ids can't be probed.
fn require_access(store: &Store, project: i64, pc: &Pc) -> Result<(), ApiError> {
    if store.has_access(project, pc.id)? {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "no such project"))
    }
}

fn now() -> i64 {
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

impl Who {
    fn check(&self) -> Result<(), ApiError> {
        check_field("agent", &self.agent, MAX_NAME_CHARS)?;
        check_field("session", &self.session, MAX_NAME_CHARS)
    }

    fn on<'a>(&'a self, pc: &'a Pc) -> Actor<'a> {
        Actor {
            pc,
            agent: &self.agent,
            session: &self.session,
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

fn check_text(text: &str) -> Result<(), ApiError> {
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
            require_access(s, project, &pc)?;
            let who = req.who.on(&pc);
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
    check_text(&req.reason)?;
    if req.all != req.paths.is_empty() {
        return Err(ApiError::bad("give either paths or all, not both"));
    }
    let paths = paths::clean(&req.paths).map_err(ApiError::bad)?;
    let released = state
        .db(move |s, lobbies| {
            require_access(s, project, &pc)?;
            let wanted = (!req.all).then_some(paths.as_slice());
            let who = req.who.on(&pc);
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
    check_text(&req.text)?;
    if req.text.trim().is_empty() {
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
            require_access(s, project, &pc)?;
            let client_id = req.client_id.as_deref();
            let who = req.who.on(&pc);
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

fn publish(lobbies: &Lobbies, project: i64, event: &Event) {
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
                let allowed = state.db(move |s, _| Ok(s.has_access(project, pc)?)).await;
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

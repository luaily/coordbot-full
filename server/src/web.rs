//! The website's frame, the public page, signing in with GitHub, and approving a PC.
//! The signed-in pages are in `dashboard.rs`.
//!
//! Every change is a POST that must come from our own page (Origin) with the session's form key.

use std::sync::{Arc, LazyLock};

use axum::extract::{Form, FromRequestParts, Query, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::accounts::{clean_code, User, SESSION_S};
use crate::api::{now, ApiError, AppState};
use crate::dashboard;
use crate::github::GitHub;
use crate::limit::{caller, Kind};
use crate::store::{hex, random_hex};

/// Set when the server has a GitHub App. `url` is the address people open, without a final slash.
#[derive(Clone)]
pub struct SignIn {
    pub github: Arc<GitHub>,
    pub url: String,
    /// GitHub accounts whose repositories may use this server. "*" allows all.
    pub owners: Vec<String>,
}

impl SignIn {
    pub fn serves(&self, full_name: &str) -> bool {
        let owner = full_name.split('/').next().unwrap_or_default();
        self.owners
            .iter()
            .any(|o| o == "*" || o.eq_ignore_ascii_case(owner))
    }

    fn callback(&self) -> String {
        format!("{}/callback", self.url)
    }

    /// Browsers refuse `__Host-` cookies that other sites or subdomains try to set.
    fn cookie(&self, name: &str) -> String {
        if self.url.starts_with("https://") {
            format!("__Host-{name}")
        } else {
            name.to_string()
        }
    }

    pub(crate) fn set_cookie(&self, name: &str, value: &str, seconds: i64) -> HeaderValue {
        let secure = if self.url.starts_with("https://") {
            "; Secure"
        } else {
            ""
        };
        let name = self.cookie(name);
        format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}")
            .parse()
            .expect("cookies are plain ASCII")
    }

    fn read_cookie(&self, headers: &HeaderMap, name: &str) -> Option<String> {
        let name = self.cookie(name);
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|c| c.trim().split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.to_string())
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(home))
        .route("/about", get(about))
        .route("/style.css", get(style))
        .route("/app.js", get(script))
        .route("/logo.svg", get(logo))
        .route("/roboto.woff2", get(roboto))
        .route("/roboto-mono.woff2", get(roboto_mono))
        .route("/login", get(login))
        .route("/callback", get(callback))
        .route("/logout", post(logout))
        .route("/connect", post(connect))
        .route("/connect/approve", post(approve))
        .route("/connect/refuse", post(refuse))
        .merge(dashboard::routes())
}

/// Where people get the source of the running version, as the AGPL asks of a network service.
/// Whoever runs a changed version points `repository` in Cargo.toml at their own.
pub const SOURCE: &str = env!("CARGO_PKG_REPOSITORY");

// ---------- pages ----------

pub(crate) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const LOGO: &str = r##"<svg viewBox="0 0 32 32" aria-hidden="true"><path fill="none" stroke="#ff4800" stroke-width="3" d="M7 13V7h6M19 7h6v6M25 19v6h-6M13 25H7v-6"/><path fill="#fff" d="M12 12h8v8h-8z"/></svg>"##;

/// Changes when a file does, so browsers can keep the old one for long.
static VERSION: LazyLock<String> = LazyLock::new(|| {
    let mut all = Sha256::new();
    all.update(include_str!("../web/style.css"));
    all.update(include_str!("../web/app.js"));
    hex(&all.finalize())[..12].to_string()
});

/// The signed-in pages in the menu.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Projects,
    Pcs,
    Account,
    None,
}

pub(crate) fn page(
    status: StatusCode,
    who: Option<&Signed>,
    tab: Tab,
    title: &str,
    body: &str,
) -> Response {
    let menu = if who.is_some() {
        [
            ("/", "Projects", Tab::Projects),
            ("/pcs", "PCs", Tab::Pcs),
            ("/account", "Account", Tab::Account),
        ]
        .map(|(to, name, t)| {
            let here = if t == tab {
                r#" aria-current="page""#
            } else {
                ""
            };
            format!(r#"<a href="{to}"{here}>{name}</a>"#)
        })
        .concat()
    } else {
        format!(r#"<a href="{SOURCE}">Source</a><a class="button" href="/login">Sign in</a>"#)
    };
    let class = if who.is_some() { "private" } else { "public" };
    let version = &*VERSION;
    let html = format!(
        r##"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{title}</title>
<meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="#000000">
<link rel="icon" href="/logo.svg"><link rel="preload" href="/roboto.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/style.css?v={version}"><script src="/app.js?v={version}" defer></script></head>
<body class="{class}"><header class="top"><div class="wrap"><a class="logo" href="/" aria-label="coordbot, start page">{LOGO}<span>coordbot</span></a>
<nav class="nav" aria-label="Main">{menu}</nav></div></header><main>{body}</main>
<footer class="foot wrap"><div class="panel"><span class="logo">{LOGO}<span>coordbot</span></span>
<p>Keeps AI coding agents that share a repository from overwriting each other.</p>
<p class="small dim">Copyright 2026 luaily and contributors. Free software under the GNU AGPL, version 3 or later, without any warranty.</p></div>
<nav aria-label="More"><div><h2>coordbot</h2><ul><li><a href="/about">What it does</a></li><li><a href="/about#setup">Set it up</a></li></ul></div>
<div><h2>Source</h2><ul><li><a href="{SOURCE}">This server and its client</a></li><li><a href="https://github.com/luaily/ClaudeCoordbot">coordbot minimal</a></li>
<li><a href="https://www.gnu.org/licenses/agpl-3.0.html">AGPLv3 license</a></li></ul></div></nav></footer></body></html>"##,
        title = esc(title),
    );
    (status, headers(), Html(html)).into_response()
}

fn headers() -> [(header::HeaderName, &'static str); 6] {
    [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; font-src 'self'; \
             img-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
        ),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // not "no-referrer": browsers would then hide the Origin that `Signed::check` needs
        (header::REFERRER_POLICY, "same-origin"),
        (header::CACHE_CONTROL, "no-store"),
        (header::STRICT_TRANSPORT_SECURITY, "max-age=31536000"),
    ]
}

pub(crate) fn message(
    status: StatusCode,
    who: Option<&Signed>,
    title: &str,
    text: &str,
) -> Response {
    let body = format!(
        r#"<div class="wrap app"><div class="narrow"><h1>{}</h1><p>{}</p>
<div class="buttons"><a class="button dark" href="/">Back to the start page</a></div></div></div>"#,
        esc(title),
        esc(text)
    );
    page(status, who, Tab::None, title, &body)
}

/// An error as a page instead of JSON.
pub(crate) struct PageError(
    pub(crate) StatusCode,
    pub(crate) &'static str,
    pub(crate) String,
);

impl IntoResponse for PageError {
    fn into_response(self) -> Response {
        message(self.0, None, self.1, &self.2)
    }
}

impl From<ApiError> for PageError {
    fn from(e: ApiError) -> Self {
        PageError(e.status, "That didn't work", e.to_string())
    }
}

pub(crate) type Page = Result<Response, PageError>;

pub(crate) fn too_many() -> PageError {
    let text = "Wait a few minutes, then try again.".to_string();
    PageError(StatusCode::TOO_MANY_REQUESTS, "Too many tries", text)
}

pub(crate) fn sign_in_of(state: &AppState) -> Result<&SignIn, PageError> {
    state.sign_in.as_ref().ok_or_else(|| {
        let text = "This server has no GitHub App set up yet.".to_string();
        PageError(StatusCode::NOT_FOUND, "Sign-in is off", text)
    })
}

// ---------- who is asking ----------

/// A signed-in browser.
pub(crate) struct Signed {
    pub(crate) user: User,
    token: String,
}

impl Signed {
    /// Only our own pages know this, so another site can't send a form in the person's name.
    fn form_key(&self) -> String {
        hex(&Sha256::digest(format!("form:{}", self.token)))
    }

    pub(crate) fn key_field(&self) -> String {
        format!(
            r#"<input type="hidden" name="key" value="{}">"#,
            self.form_key()
        )
    }

    async fn find(state: &AppState, headers: &HeaderMap) -> Result<Option<Signed>, ApiError> {
        let cookie = state
            .sign_in
            .as_ref()
            .and_then(|s| s.read_cookie(headers, "session"));
        let Some(token) = cookie else {
            return Ok(None);
        };
        let t = token.clone();
        let user = state.db(move |s, _| Ok(s.session_user(&t, now())?)).await?;
        Ok(user.map(|user| Signed { user, token }))
    }

    pub(crate) fn check(&self, key: &str) -> Result<(), PageError> {
        if key == self.form_key() {
            return Ok(());
        }
        let text = "Go back to the start page and try again.".to_string();
        Err(PageError(
            StatusCode::FORBIDDEN,
            "This form is out of date",
            text,
        ))
    }
}

/// For pages to look at: anyone signed out is sent to the public page.
pub(crate) struct Viewer(pub(crate) Signed);

impl FromRequestParts<AppState> for Viewer {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        match Signed::find(state, &parts.headers).await {
            Ok(Some(me)) => Ok(Viewer(me)),
            Ok(None) => Err(Redirect::to("/").into_response()),
            Err(e) => Err(PageError::from(e).into_response()),
        }
    }
}

/// For forms: signed in, and sent from our own page.
impl FromRequestParts<AppState> for Signed {
    type Rejection = PageError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, PageError> {
        let ours = &sign_in_of(state)?.url;
        let origin = parts.headers.get(header::ORIGIN);
        if origin.and_then(|v| v.to_str().ok()) != Some(ours.as_str()) {
            let text = "This request didn't come from this site.".to_string();
            return Err(PageError(StatusCode::FORBIDDEN, "Refused", text));
        }
        Signed::find(state, &parts.headers).await?.ok_or_else(|| {
            let text = "Go to the start page and sign in again.".to_string();
            PageError(StatusCode::UNAUTHORIZED, "You are signed out", text)
        })
    }
}

// ---------- handlers ----------

fn asset(kind: &'static str, content: impl IntoResponse) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "public, max-age=604800"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (headers, content).into_response()
}

async fn style() -> Response {
    asset("text/css", include_str!("../web/style.css"))
}

async fn script() -> Response {
    asset("text/javascript", include_str!("../web/app.js"))
}

async fn logo() -> Response {
    asset("image/svg+xml", include_str!("../web/logo.svg"))
}

async fn roboto() -> Response {
    asset("font/woff2", include_bytes!("../web/roboto.woff2"))
}

async fn roboto_mono() -> Response {
    asset("font/woff2", include_bytes!("../web/roboto-mono.woff2"))
}

async fn home(State(state): State<AppState>, headers: HeaderMap) -> Page {
    match Signed::find(&state, &headers).await? {
        Some(me) => dashboard::projects(&state, &me).await,
        None => Ok(public(&state, None)),
    }
}

async fn about(State(state): State<AppState>, headers: HeaderMap) -> Page {
    let me = Signed::find(&state, &headers).await?;
    Ok(public(&state, me.as_ref()))
}

fn public(state: &AppState, who: Option<&Signed>) -> Response {
    let url = state.sign_in.as_ref().map(|s| s.url.as_str());
    let (start, label) = match who {
        Some(_) => ("/", "Open your projects"),
        None => ("/login", "Sign in with GitHub"),
    };
    let body = include_str!("../web/landing.html")
        .replace("{source}", SOURCE)
        .replace("{url}", &esc(url.unwrap_or("https://your-server")))
        .replace("{start}", start)
        .replace("{start_label}", label);
    let title = "coordbot: one file, one agent";
    page(StatusCode::OK, who, Tab::None, title, &body)
}

pub(crate) fn ago(t: i64) -> String {
    let s = (now() - t).max(0);
    if s < 90 {
        "just now".into()
    } else {
        format!("{} ago", span(s))
    }
}

/// A length of time in its biggest unit: "3 hours".
pub(crate) fn span(seconds: i64) -> String {
    let (n, unit) = match seconds.max(60) {
        s @ ..=5399 => (s / 60, "minute"),
        s @ 5400..=172_799 => (s / 3600, "hour"),
        s => (s / 86400, "day"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// Sends the browser to GitHub. The cookie ties the answer to this browser.
async fn login(State(state): State<AppState>, headers: HeaderMap) -> Page {
    let sign_in = sign_in_of(&state)?;
    if !state.limits.allow(Kind::Start, &caller(&headers)) {
        return Err(too_many());
    }
    let (secret, verifier) = (random_hex(), random_hex());
    let to = sign_in
        .github
        .authorize_url(&sign_in.callback(), &secret, &verifier);
    let cookie = sign_in.set_cookie("login", &format!("{secret}.{verifier}"), 600);
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to(&to)).into_response())
}

#[derive(Deserialize)]
struct Callback {
    code: Option<String>,
    state: Option<String>,
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Page {
    let sign_in = sign_in_of(&state)?;
    if !state.limits.allow(Kind::Start, &caller(&headers)) {
        return Err(too_many());
    }
    let again = |text: &str| {
        let title = "You are not signed in";
        PageError(StatusCode::BAD_REQUEST, title, text.to_string())
    };
    let cookie = sign_in.read_cookie(&headers, "login").unwrap_or_default();
    let (secret, verifier) = cookie.split_once('.').unwrap_or_default();
    if secret.is_empty() || q.state.as_deref() != Some(secret) {
        return Err(again(
            "The sign-in took too long or was started in another browser. Try again.",
        ));
    }
    let Some(code) = q.code else {
        return Err(again("Sign-in was cancelled on GitHub."));
    };
    let who = sign_in
        .github
        .who(&code, verifier, &sign_in.callback())
        .await
        .map_err(ApiError::from)?;
    let Some((github_id, name)) = who else {
        return Err(again(
            "GitHub didn't accept the sign-in any more. Try again.",
        ));
    };
    let token = random_hex();
    let t = token.clone();
    state
        .db(move |s, _| {
            let user = s.sign_in(github_id, &name, now())?;
            Ok(s.start_session(user, &t, now())?)
        })
        .await?;
    let mut res = Redirect::to("/").into_response();
    for cookie in [
        sign_in.set_cookie("login", "", 0),
        sign_in.set_cookie("session", &token, SESSION_S),
    ] {
        res.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(res)
}

#[derive(Deserialize)]
struct KeyForm {
    key: String,
}

async fn logout(State(state): State<AppState>, me: Signed, Form(f): Form<KeyForm>) -> Page {
    me.check(&f.key)?;
    let token = me.token;
    state.db(move |s, _| Ok(s.end_session(&token)?)).await?;
    let cookie = sign_in_of(&state)?.set_cookie("session", "", 0);
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response())
}

#[derive(Deserialize)]
struct CodeForm {
    key: String,
    code: String,
}

/// Shows which PC is asking, before anything is approved.
async fn connect(State(state): State<AppState>, me: Signed, Form(f): Form<CodeForm>) -> Page {
    me.check(&f.key)?;
    if !state.limits.allow(Kind::Code, &me.user.id.to_string()) {
        return Err(too_many());
    }
    let code = clean_code(&f.code);
    let c = code.clone();
    let Some(pc) = state.db(move |s, _| Ok(s.pairing(&c, now())?)).await? else {
        return Ok(no_such_code(&me));
    };
    let body = format!(
        r#"<div class="wrap app"><div class="narrow"><h1>Connect "{}"?</h1><p>It asked {}. It will act as @{} in every project you can push to.</p>
<p class="note">Only continue if you ran <code>coordbot connect</code> yourself, on this PC, just now.
If someone sent you this code, refuse it.</p>
<div class="buttons"><form method="post" action="/connect/approve">{key}<input type="hidden" name="code" value="{code}">
<button class="button">Connect this PC</button></form>
<form method="post" action="/connect/refuse">{key}<input type="hidden" name="code" value="{code}">
<button class="button dark">Refuse</button></form></div></div></div>"#,
        esc(&pc.name),
        ago(pc.created_at),
        esc(&me.user.login),
        key = me.key_field(),
    );
    Ok(page(
        StatusCode::OK,
        Some(&me),
        Tab::Pcs,
        "Connect a PC",
        &body,
    ))
}

fn no_such_code(me: &Signed) -> Response {
    let text = "Check it against the terminal. Codes work once, for 10 minutes.";
    message(
        StatusCode::NOT_FOUND,
        Some(me),
        "That code isn't valid",
        text,
    )
}

async fn approve(State(state): State<AppState>, me: Signed, Form(f): Form<CodeForm>) -> Page {
    me.check(&f.key)?;
    if !state.limits.allow(Kind::Code, &me.user.id.to_string()) {
        return Err(too_many());
    }
    let (code, user) = (clean_code(&f.code), me.user.id);
    let name = state
        .db(move |s, _| Ok(s.approve_pairing(&code, user, now())?))
        .await?;
    Ok(name.map_or_else(
        || no_such_code(&me),
        |name| {
            let title = format!("\"{name}\" is connected");
            let text = "You can close this page and go back to the terminal.";
            message(StatusCode::OK, Some(&me), &title, text)
        },
    ))
}

async fn refuse(State(state): State<AppState>, me: Signed, Form(f): Form<CodeForm>) -> Page {
    me.check(&f.key)?;
    if !state.limits.allow(Kind::Code, &me.user.id.to_string()) {
        return Err(too_many());
    }
    let code = clean_code(&f.code);
    state.db(move |s, _| Ok(s.refuse_pairing(&code)?)).await?;
    let text = "That PC has no access to your account.";
    Ok(message(StatusCode::OK, Some(&me), "Refused", text))
}

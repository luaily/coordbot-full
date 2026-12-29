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
use crate::discord::{Discord, DiscordUser};
use crate::docs;
use crate::github::GitHub;
use crate::limit::{caller, Kind};
use crate::pictures::{discord_at, Face, Pictures, Source};
use crate::store::{hex, random_hex, Store, StoreError};

/// Set when the server has a GitHub App. `url` is the address people open, without a final slash.
#[derive(Clone)]
pub struct SignIn {
    pub github: Arc<GitHub>,
    /// The second way to sign in, if it is set up.
    pub discord: Option<Arc<Discord>>,
    pub pictures: Arc<Pictures>,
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

    fn discord_callback(&self) -> String {
        format!("{}/callback/discord", self.url)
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
        .route("/guide", get(guide))
        .route("/minimal", get(minimal))
        .route("/minimal/guide", get(minimal_guide))
        .route("/style.css", get(style))
        .route("/app.js", get(script))
        .route("/logo.svg", get(logo))
        .route("/roboto.woff2", get(roboto))
        .route("/roboto-mono.woff2", get(roboto_mono))
        .route("/login", get(login))
        .route("/callback", get(callback))
        .route("/login/discord", get(login_discord))
        .route("/account/discord/link", get(link_discord))
        .route("/account/discord/unlink", post(unlink_discord))
        .route("/callback/discord", get(discord_callback))
        .route("/logout", post(logout))
        .route("/connect", post(connect))
        .route("/connect/approve", post(approve))
        .route("/connect/refuse", post(refuse))
        .merge(docs::routes())
        .merge(dashboard::routes())
}

/// Where people get the source of the running version, as the AGPL asks of a network service.
/// Whoever runs a changed version points `repository` in Cargo.toml at their own.
pub const SOURCE: &str = env!("CARGO_PKG_REPOSITORY");

/// coordbot minimal: the version without a server.
const MINIMAL_SOURCE: &str = "https://github.com/luaily/ClaudeCoordbot";

/// Which coordbot a public page is about. It picks the page's colours and links.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Version {
    Full,
    Minimal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Doc {
    Home,
    Guide,
}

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

const LOGO: &str = r##"<svg viewBox="0 0 32 32" aria-hidden="true"><path class="mark" fill="none" stroke="#ff4800" stroke-width="3" d="M7 13V7h6M19 7h6v6M25 19v6h-6M13 25H7v-6"/><path fill="#fff" d="M12 12h8v8h-8z"/></svg>"##;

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
    Docs,
    None,
}

pub(crate) fn page(
    status: StatusCode,
    who: Option<&Signed>,
    tab: Tab,
    title: &str,
    body: &str,
) -> Response {
    frame(status, who, tab, Version::Full, title, body)
}

pub(crate) fn frame(
    status: StatusCode,
    who: Option<&Signed>,
    tab: Tab,
    of: Version,
    title: &str,
    body: &str,
) -> Response {
    let here = if tab == Tab::Docs {
        r#" class="here""#
    } else {
        ""
    };
    let menu = if who.is_some() {
        [
            ("/", "Projects", Tab::Projects),
            ("/pcs", "PCs", Tab::Pcs),
            ("/account", "Account", Tab::Account),
            ("/docs", "Docs", Tab::Docs),
        ]
        .map(|(to, name, t)| {
            let here = match t == tab {
                true if t == Tab::Docs => here, // the list of pages marks the exact one
                true => r#" aria-current="page""#,
                false => "",
            };
            format!(r#"<a href="{to}"{here}>{name}</a>"#)
        })
        .concat()
    } else if of == Version::Minimal {
        // minimal has no accounts, so there is nothing to sign in to
        format!(
            r#"<a href="/minimal/docs"{here}>Docs</a><a href="{MINIMAL_SOURCE}">Source</a><a class="button" href="/minimal/guide">Set it up</a>"#
        )
    } else {
        format!(
            r#"<a href="/docs"{here}>Docs</a><a href="{SOURCE}">Source</a><a class="button" href="/login">Sign in</a>"#
        )
    };
    let mut class = String::from(if who.is_some() { "private" } else { "public" });
    let (colour, about, setup, docs, other) = match of {
        Version::Full => (
            "#000000",
            "/about",
            "/guide",
            "/docs",
            r#"<a href="/minimal">coordbot minimal</a>"#,
        ),
        Version::Minimal => {
            class.push_str(" minimal");
            (
                "#2a2a2a",
                "/minimal",
                "/minimal/guide",
                "/minimal/docs",
                r#"<a href="/about">coordbot full</a>"#,
            )
        }
    };
    let version = &*VERSION;
    let html = format!(
        r##"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{title}</title>
<meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="{colour}">
<link rel="icon" href="/logo.svg"><link rel="preload" href="/roboto.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/style.css?v={version}"><script src="/app.js?v={version}" defer></script></head>
<body class="{class}"><header class="top"><div class="wrap"><a class="logo" href="/" aria-label="coordbot, start page">{LOGO}<span>coordbot</span></a>
<nav class="nav" aria-label="Main">{menu}</nav></div></header><main>{body}</main>
<footer class="foot wrap"><div class="panel"><span class="logo">{LOGO}<span>coordbot</span></span>
<p>Keeps AI coding agents that share a repository from overwriting each other.</p>
<p class="small dim">Copyright 2026 luaily and contributors. Free software under the GNU AGPL, version 3 or later, without any warranty.</p></div>
<nav aria-label="More"><div><h2>coordbot</h2><ul><li><a href="{about}">What it does</a></li><li><a href="{setup}">Set it up</a></li><li><a href="{docs}">Documentation</a></li><li><a href="/docs/self-hosting">Host your own server</a></li><li>{other}</li></ul></div>
<div><h2>Source</h2><ul><li><a href="{SOURCE}">This server and its client</a></li><li><a href="{MINIMAL_SOURCE}">Source of coordbot minimal</a></li>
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

    pub(crate) async fn find(
        state: &AppState,
        headers: &HeaderMap,
    ) -> Result<Option<Signed>, ApiError> {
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
        None => Ok(public(&state, None, Version::Full, Doc::Home)),
    }
}

async fn about(State(state): State<AppState>, headers: HeaderMap) -> Page {
    shown(state, headers, Version::Full, Doc::Home).await
}

async fn guide(State(state): State<AppState>, headers: HeaderMap) -> Page {
    shown(state, headers, Version::Full, Doc::Guide).await
}

async fn minimal(State(state): State<AppState>, headers: HeaderMap) -> Page {
    shown(state, headers, Version::Minimal, Doc::Home).await
}

async fn minimal_guide(State(state): State<AppState>, headers: HeaderMap) -> Page {
    shown(state, headers, Version::Minimal, Doc::Guide).await
}

async fn shown(state: AppState, headers: HeaderMap, of: Version, doc: Doc) -> Page {
    let me = Signed::find(&state, &headers).await?;
    Ok(public(&state, me.as_ref(), of, doc))
}

/// The links between the two versions: the same kind of page for the other one.
fn switch(signed_in: bool, of: Version, doc: Doc) -> String {
    let full = match doc {
        Doc::Guide => "/guide",
        // signed in, "/" is the dashboard
        Doc::Home if signed_in => "/about",
        Doc::Home => "/",
    };
    let minimal = match doc {
        Doc::Home => "/minimal",
        Doc::Guide => "/minimal/guide",
    };
    let links = [
        (full, "Full", "own server", Version::Full),
        (minimal, "Minimal", "Discord", Version::Minimal),
    ]
    .map(|(to, name, how, v)| {
        let here = if v == of {
            r#" aria-current="page""#
        } else {
            ""
        };
        format!(r#"<a href="{to}"{here}>{name} <small>{how}</small></a>"#)
    })
    .concat();
    format!(r#"<div class="switch"><nav class="versions" aria-label="Version">{links}</nav></div>"#)
}

/// The prompt people give their AI agent: a button to copy it, and the text itself.
/// The script copies what the page shows, so the two can't differ.
fn prompt_box(prompt: &str) -> String {
    format!(
        r#"<div class="prompt"><div class="buttons"><button class="button" type="button" data-copy="setup-prompt" hidden>Copy the setup prompt</button></div>
<p class="small" role="status"></p><p class="small dim">Paste it to your AI coding agent (like Claude Code) in your project’s folder, and it walks you through the setup.</p>
<details><summary>Read the setup prompt</summary><pre id="setup-prompt">{}</pre></details></div>"#,
        esc(prompt.trim_end())
    )
}

fn public(state: &AppState, who: Option<&Signed>, of: Version, doc: Doc) -> Response {
    let sign_in = state.sign_in.as_ref();
    let url = sign_in.map_or("https://your-server", |s| s.url.as_str());
    let install = sign_in.map_or_else(
        || format!("{url}/docs/self-hosting#register-a-github-app"),
        |s| s.github.install_url(),
    );
    let (start, label) = match who {
        Some(_) => ("/", "Open your projects"),
        None => ("/login", "Sign in with GitHub"),
    };
    let (template, prompt, title) = match (of, doc) {
        (Version::Full, Doc::Home) => (
            include_str!("../web/landing.html"),
            include_str!("../web/prompt-full.txt"),
            "coordbot: one file, one agent",
        ),
        (Version::Full, Doc::Guide) => (
            include_str!("../web/guide.html"),
            include_str!("../web/prompt-full.txt"),
            "Set up coordbot full",
        ),
        (Version::Minimal, Doc::Home) => (
            include_str!("../web/landing-minimal.html"),
            include_str!("../web/prompt-minimal.txt"),
            "coordbot minimal: one file, one agent",
        ),
        (Version::Minimal, Doc::Guide) => (
            include_str!("../web/guide-minimal.html"),
            include_str!("../web/prompt-minimal.txt"),
            "Set up coordbot minimal",
        ),
    };
    let prompt = prompt
        .replace("{source}", SOURCE)
        .replace("{url}", url)
        .replace("{install}", &install);
    let body = template
        .replace("{switch}", &switch(who.is_some(), of, doc))
        .replace("{plan}", include_str!("../web/plan.html"))
        .replace("{source}", SOURCE)
        .replace("{url}", &esc(url))
        .replace("{install}", &esc(&install))
        .replace("{start}", start)
        .replace("{start_label}", label)
        .replace(
            "{discord}",
            if who.is_none() && sign_in.is_some_and(|s| s.discord.is_some()) {
                r#"<p class="small also">Linked your Discord before? <a href="/login/discord">Sign in with Discord</a></p>"#
            } else {
                ""
            },
        )
        .replace("{prompt}", &prompt_box(&prompt));
    frame(StatusCode::OK, who, Tab::None, of, title, &body)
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
    let Some(who) = who else {
        return Err(again(
            "GitHub didn't accept the sign-in any more. Try again.",
        ));
    };
    let (user, face) = state
        .db(move |s, _| {
            let user = s.sign_in(who.id, &who.login, now())?;
            let face = s.note_face(user, Source::GitHub, who.email_hash, now())?;
            Ok((user, face))
        })
        .await?;
    look_up(&state, sign_in, face);
    signed_in(&state, sign_in, user, "login").await
}

/// Starts a session and drops the cookie that led here.
async fn signed_in(state: &AppState, sign_in: &SignIn, user: i64, used: &str) -> Page {
    let token = random_hex();
    let t = token.clone();
    state
        .db(move |s, _| Ok(s.start_session(user, &t, now())?))
        .await?;
    let mut res = Redirect::to("/").into_response();
    for cookie in [
        sign_in.set_cookie(used, "", 0),
        sign_in.set_cookie("session", &token, SESSION_S),
    ] {
        res.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(res)
}

/// Fetches a picture without keeping anybody waiting for it.
pub(crate) fn look_up(state: &AppState, sign_in: &SignIn, face: Option<Face>) {
    let Some(face) = face else { return };
    let (state, pictures) = (state.clone(), sign_in.pictures.clone());
    tokio::spawn(async move {
        match pictures.fetch(face.source, &face.at).await {
            Ok(new) => {
                let saved = state
                    .db(move |s, _| Ok(s.save_face(&face, new.as_ref())?))
                    .await;
                if let Err(e) = saved {
                    tracing::warn!("saving a picture: {e}");
                }
            }
            Err(why) => tracing::warn!("a picture: {why}"), // keep the old one
        }
    });
}

// ---------- Discord ----------

fn note_discord(s: &Store, user: i64, who: &DiscordUser) -> Result<Option<Face>, StoreError> {
    let at = who.avatar.as_deref().and_then(|a| discord_at(who.id, a));
    s.note_face(user, Source::Discord, at, now())
}

/// `purpose` comes back in the cookie: "login", or the account that wants to link.
fn to_discord(state: &AppState, headers: &HeaderMap, purpose: &str) -> Page {
    let sign_in = sign_in_of(state)?;
    let Some(discord) = &sign_in.discord else {
        let text = "This server only has sign-in with GitHub.".to_string();
        return Err(PageError(StatusCode::NOT_FOUND, "Discord is off", text));
    };
    if !state.limits.allow(Kind::Start, &caller(headers)) {
        return Err(too_many());
    }
    let (secret, verifier) = (random_hex(), random_hex());
    let to = discord.authorize_url(&sign_in.discord_callback(), &secret, &verifier);
    let cookie = sign_in.set_cookie("discord", &format!("{secret}.{verifier}.{purpose}"), 600);
    Ok(([(header::SET_COOKIE, cookie)], Redirect::to(&to)).into_response())
}

async fn login_discord(State(state): State<AppState>, headers: HeaderMap) -> Page {
    to_discord(&state, &headers, "login")
}

/// A link and not a form: browsers don't let our forms lead to another site.
async fn link_discord(
    State(state): State<AppState>,
    Viewer(me): Viewer,
    headers: HeaderMap,
) -> Page {
    to_discord(&state, &headers, &me.user.id.to_string())
}

async fn unlink_discord(State(state): State<AppState>, me: Signed, Form(f): Form<KeyForm>) -> Page {
    me.check(&f.key)?;
    let user = me.user.id;
    state.db(move |s, _| Ok(s.unlink_discord(user)?)).await?;
    Ok(Redirect::to("/account").into_response())
}

async fn discord_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Page {
    let sign_in = sign_in_of(&state)?;
    if !state.limits.allow(Kind::Start, &caller(&headers)) {
        return Err(too_many());
    }
    let sorry = |status: StatusCode, text: &str| {
        PageError(status, "That didn't work with Discord", text.to_string())
    };
    let cookie = sign_in.read_cookie(&headers, "discord").unwrap_or_default();
    let mut parts = cookie.splitn(3, '.');
    let mut part = || parts.next().unwrap_or_default();
    let (secret, verifier, purpose) = (part(), part(), part());
    let discord = match &sign_in.discord {
        Some(discord) if !secret.is_empty() && q.state.as_deref() == Some(secret) => discord,
        _ => {
            let text = "It took too long or was started in another browser. Try again.";
            return Err(sorry(StatusCode::BAD_REQUEST, text));
        }
    };
    let Some(code) = q.code else {
        return Err(sorry(
            StatusCode::BAD_REQUEST,
            "It was cancelled on Discord.",
        ));
    };
    let who = discord
        .who(&code, verifier, &sign_in.discord_callback())
        .await
        .map_err(|why| {
            tracing::warn!("Discord: {why}");
            let text = "Discord didn't give a usable answer. Try again in a moment.";
            sorry(StatusCode::BAD_GATEWAY, text)
        })?;
    let Some(who) = who else {
        let text = "Discord didn't accept it any more. Try again.";
        return Err(sorry(StatusCode::BAD_REQUEST, text));
    };
    if purpose == "login" {
        let found = state
            .db(move |s, _| {
                let Some(user) = s.sign_in_with_discord(&who)? else {
                    return Ok(None);
                };
                Ok(Some((user, note_discord(s, user, &who)?)))
            })
            .await?;
        let Some((user, face)) = found else {
            let text = "No account here is linked to that Discord account. Sign in with GitHub \
                        first, then link Discord on your account page.";
            return Err(sorry(StatusCode::NOT_FOUND, text));
        };
        look_up(&state, sign_in, face);
        return signed_in(&state, sign_in, user, "discord").await;
    }
    // Linking: still the same person in this browser as when it started.
    let me = Signed::find(&state, &headers).await?;
    let Some(me) = me.filter(|me| me.user.id.to_string() == purpose) else {
        let text = "You were signed out meanwhile. Sign in with GitHub and try again.";
        return Err(sorry(StatusCode::UNAUTHORIZED, text));
    };
    let user = me.user.id;
    let linked = state
        .db(move |s, _| {
            if !s.link_discord(user, &who, now())? {
                return Ok(None);
            }
            Ok(Some(note_discord(s, user, &who)?))
        })
        .await?;
    let Some(face) = linked else {
        let text = "That Discord account is already linked to another account here.";
        return Err(sorry(StatusCode::CONFLICT, text));
    };
    look_up(&state, sign_in, face);
    let gone = sign_in.set_cookie("discord", "", 0);
    Ok(([(header::SET_COOKIE, gone)], Redirect::to("/account")).into_response())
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

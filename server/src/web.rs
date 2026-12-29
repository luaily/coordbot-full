//! The pages a person sees: sign in with GitHub, approve a PC, see and revoke PCs.
//!
//! Every change is a POST that must come from our own page (Origin) with the session's form key.

use std::fmt::Write as _;
use std::sync::Arc;

use axum::extract::{Form, FromRequestParts, Query, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::accounts::{clean_code, User, SESSION_S};
use crate::api::{now, ApiError, AppState};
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

    fn set_cookie(&self, name: &str, value: &str, seconds: i64) -> HeaderValue {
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
        .route("/style.css", get(style))
        .route("/login", get(login))
        .route("/callback", get(callback))
        .route("/logout", post(logout))
        .route("/connect", post(connect))
        .route("/connect/approve", post(approve))
        .route("/connect/refuse", post(refuse))
        .route("/pcs/revoke", post(revoke))
}

// ---------- pages ----------

fn esc(s: &str) -> String {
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

fn page(status: StatusCode, who: Option<&Signed>, body: &str) -> Response {
    let account = who.map_or(String::new(), |s| {
        format!(
            r#"<form method="post" action="/logout" class="row">{}<span class="dim">@{}</span>
<button class="quiet">Sign out</button></form>"#,
            s.key_field(),
            esc(&s.user.login)
        )
    });
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>coordbot</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<link rel="stylesheet" href="/style.css"></head><body><main>
<header><strong>coordbot</strong>{account}</header>{body}</main></body></html>"#
    );
    (status, headers(), Html(html)).into_response()
}

fn headers() -> [(header::HeaderName, &'static str); 6] {
    [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
        ),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // not "no-referrer": browsers would then hide the Origin that `Signed::check` needs
        (header::REFERRER_POLICY, "same-origin"),
        (header::CACHE_CONTROL, "no-store"),
        (header::STRICT_TRANSPORT_SECURITY, "max-age=31536000"),
    ]
}

fn message(status: StatusCode, who: Option<&Signed>, title: &str, text: &str) -> Response {
    let body = format!(
        r#"<h1>{}</h1><p>{}</p><p><a href="/">Back to the start page</a></p>"#,
        esc(title),
        esc(text)
    );
    page(status, who, &body)
}

/// An error as a page instead of JSON.
struct PageError(StatusCode, &'static str, String);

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

type Page = Result<Response, PageError>;

fn too_many() -> PageError {
    let text = "Wait a few minutes, then try again.".to_string();
    PageError(StatusCode::TOO_MANY_REQUESTS, "Too many tries", text)
}

fn sign_in_of(state: &AppState) -> Result<&SignIn, PageError> {
    state.sign_in.as_ref().ok_or_else(|| {
        let text = "This server has no GitHub App set up yet.".to_string();
        PageError(StatusCode::NOT_FOUND, "Sign-in is off", text)
    })
}

// ---------- who is asking ----------

/// A signed-in browser.
struct Signed {
    user: User,
    token: String,
}

impl Signed {
    /// Only our own pages know this, so another site can't send a form in the person's name.
    fn form_key(&self) -> String {
        hex(&Sha256::digest(format!("form:{}", self.token)))
    }

    fn key_field(&self) -> String {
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

    fn check(&self, key: &str) -> Result<(), PageError> {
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

async fn style() -> impl IntoResponse {
    let kind = [
        (header::CONTENT_TYPE, "text/css"),
        (header::CACHE_CONTROL, "max-age=3600"),
    ];
    (kind, include_str!("style.css"))
}

async fn home(State(state): State<AppState>, headers: HeaderMap) -> Page {
    let gh = &sign_in_of(&state)?.github;
    let Some(me) = Signed::find(&state, &headers).await? else {
        let body = r#"<h1>Keep your team's AI agents out of each other's way</h1>
<p>Sign in to connect a PC or to see the ones you connected.</p>
<p><a class="button" href="/login">Sign in with GitHub</a></p>
<p class="dim">coordbot learns your GitHub name and which repositories using coordbot you can push to.
It can't read your code.</p>"#;
        return Ok(page(StatusCode::OK, None, body));
    };
    let user = me.user.id;
    let (pcs, projects) = state
        .db(move |s, _| Ok((s.pcs_of(user)?, s.projects_of(user)?)))
        .await?;
    let key = me.key_field();
    let mut body = format!(
        r#"<h1>Connect a PC</h1>
<p>Run <code>coordbot connect</code> on it, then type the code it shows.</p>
<form method="post" action="/connect">{key}<label for="code">Code</label><div class="row">
<input id="code" name="code" required maxlength="12" autocomplete="off" spellcheck="false" placeholder="XXXX-XXXX">
<button>Continue</button></div></form><h2>Your PCs</h2>"#
    );
    if pcs.is_empty() {
        body.push_str(r#"<p class="dim">None yet.</p>"#);
    } else {
        body.push_str("<ul>");
        for pc in pcs {
            let used = pc
                .last_used_at
                .map_or("never used".into(), |t| format!("last used {}", ago(t)));
            let _ = write!(
                body,
                r#"<li><span>{}<small>connected {}, {used}</small></span>
<form method="post" action="/pcs/revoke">{key}<input type="hidden" name="pc" value="{}">
<button class="quiet bad" aria-label="Revoke {}">Revoke</button></form></li>"#,
                esc(&pc.name),
                ago(pc.created_at),
                pc.id,
                esc(&pc.name)
            );
        }
        body.push_str("</ul>");
    }
    body.push_str("<h2>Your projects</h2>");
    if projects.is_empty() {
        body.push_str(
            r#"<p class="dim">None yet. Run <code>coordbot connect</code> inside a project folder.</p>"#,
        );
    } else {
        body.push_str("<ul>");
        for p in projects {
            let _ = write!(
                body,
                "<li>{}</li>",
                esc(p["name"].as_str().unwrap_or_default())
            );
        }
        body.push_str("</ul>");
    }
    let _ = write!(
        body,
        r#"<p><a href="{}">Add coordbot to a repository on GitHub</a></p>"#,
        esc(&gh.install_url())
    );
    Ok(page(StatusCode::OK, Some(&me), &body))
}

fn ago(t: i64) -> String {
    let s = (now() - t).max(0);
    let (n, unit) = match s {
        0..=89 => return "just now".into(),
        90..=5399 => (s / 60, "minute"),
        5400..=172_799 => (s / 3600, "hour"),
        _ => (s / 86400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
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
        r#"<h1>Connect "{}"?</h1><p>It asked {}. It will act as @{} in every project you can push to.</p>
<p class="note">Only continue if you ran <code>coordbot connect</code> yourself, on this PC, just now.
If someone sent you this code, refuse it.</p>
<div class="row"><form method="post" action="/connect/approve">{key}<input type="hidden" name="code" value="{code}">
<button>Connect this PC</button></form>
<form method="post" action="/connect/refuse">{key}<input type="hidden" name="code" value="{code}">
<button class="quiet">Refuse</button></form></div>"#,
        esc(&pc.name),
        ago(pc.created_at),
        esc(&me.user.login),
        key = me.key_field(),
    );
    Ok(page(StatusCode::OK, Some(&me), &body))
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

#[derive(Deserialize)]
struct RevokeForm {
    key: String,
    pc: i64,
}

async fn revoke(State(state): State<AppState>, me: Signed, Form(f): Form<RevokeForm>) -> Page {
    me.check(&f.key)?;
    let user = me.user.id;
    state
        .db(move |s, _| Ok(s.revoke_own_pc(user, f.pc, now())?))
        .await?;
    Ok(Redirect::to("/").into_response())
}

//! Sign-in, connecting a PC and repository access, against a stand-in for GitHub that checks our
//! signatures and keys the way GitHub does.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode as Code};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use coordbot_server::access::keep_checking;
use coordbot_server::api::{router, AppState};
use coordbot_server::discord::Discord;
use coordbot_server::github::{GitHub, Settings};
use coordbot_server::pictures::{email_hash, Pictures};
use coordbot_server::store::{new_token, Limits, Store};
use coordbot_server::web::SignIn;
use jsonwebtoken::{decode, Algorithm, DecodingKey, Validation};
use reqwest::{redirect::Policy, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// ---------- the stand-in ----------

struct Hub {
    key: DecodingKey,
    /// who is signed in at GitHub in the browser
    browser: (i64, String),
    names: HashMap<String, i64>,
    /// (repository, user id) -> permission
    perms: HashMap<(i64, i64), &'static str>,
    repo_name: String,
    installed: bool,
    down: bool,
    challenge: String,
    calls: usize,
    /// who is signed in at Discord in the browser: (id, name)
    discord: (&'static str, &'static str),
    /// what GitHub knows of the address: the public one, and all of them if we may ask
    email: Option<&'static str>,
    emails: Option<Value>,
    /// email hash (Gravatar) or "id/avatar.png" (Discord) -> picture
    pictures: HashMap<String, Vec<u8>>,
}

type Shared = Arc<Mutex<Hub>>;

const REPO: i64 = 4242;

fn bearer(h: &HeaderMap) -> String {
    let v = h.get("authorization").and_then(|v| v.to_str().ok());
    v.unwrap_or_default().trim_start_matches("Bearer ").into()
}

fn is_app(hub: &Hub, h: &HeaderMap) -> bool {
    let mut v = Validation::new(Algorithm::RS256);
    v.set_issuer(&["Iv1.test"]);
    decode::<Value>(&bearer(h), &hub.key, &v)
        .is_ok_and(|t| t.claims["exp"].as_i64() <= t.claims["iat"].as_i64().map(|i| i + 660))
}

fn no(code: Code) -> Response {
    (code, Json(json!({"message": "no"}))).into_response()
}

async fn authorize(
    State(hub): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Redirect {
    assert_eq!(q["client_id"], "Iv1.test");
    assert_eq!(q["code_challenge_method"], "S256");
    hub.lock().unwrap().challenge = q["code_challenge"].clone();
    Redirect::to(&format!(
        "{}?code=good&state={}",
        q["redirect_uri"], q["state"]
    ))
}

async fn token(State(hub): State<Shared>, Form(f): Form<HashMap<String, String>>) -> Json<Value> {
    let hub = hub.lock().unwrap();
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&f["code_verifier"]));
    if f["client_secret"] != "s3cret" {
        return Json(json!({"error": "incorrect_client_credentials"}));
    }
    if f["code"] != "good" || challenge != hub.challenge {
        return Json(json!({"error": "bad_verification_code"}));
    }
    Json(json!({"access_token": "ghu_x", "token_type": "bearer"}))
}

async fn user(State(hub): State<Shared>, h: HeaderMap) -> Response {
    let hub = hub.lock().unwrap();
    if bearer(&h) != "ghu_x" {
        return no(Code::UNAUTHORIZED);
    }
    Json(json!({"id": hub.browser.0, "login": hub.browser.1, "email": hub.email})).into_response()
}

async fn emails(State(hub): State<Shared>, h: HeaderMap) -> Response {
    let hub = hub.lock().unwrap();
    match &hub.emails {
        Some(all) if bearer(&h) == "ghu_x" => Json(all.clone()).into_response(),
        _ => no(Code::FORBIDDEN),
    }
}

async fn user_by_id(State(hub): State<Shared>, Path(id): Path<i64>) -> Response {
    let hub = hub.lock().unwrap();
    match hub.names.iter().find(|(_, v)| **v == id) {
        Some((login, _)) => Json(json!({"id": id, "login": login})).into_response(),
        None => no(Code::NOT_FOUND),
    }
}

async fn installation(
    State(hub): State<Shared>,
    Path((owner, name)): Path<(String, String)>,
    h: HeaderMap,
) -> Response {
    let hub = hub.lock().unwrap();
    if !is_app(&hub, &h) {
        return no(Code::UNAUTHORIZED);
    }
    if !hub.installed || format!("{owner}/{name}") != hub.repo_name {
        return no(Code::NOT_FOUND);
    }
    Json(json!({"id": 9, "suspended_at": null})).into_response()
}

async fn access_tokens(
    State(hub): State<Shared>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    hub.calls += 1;
    if hub.down {
        return no(Code::BAD_GATEWAY);
    }
    if !is_app(&hub, &h) {
        return no(Code::UNAUTHORIZED);
    }
    if !hub.installed {
        return no(Code::NOT_FOUND);
    }
    assert_eq!(body["permissions"], json!({"metadata": "read"}));
    let mut answer = json!({"token": "ghs_x"});
    if body["repository_ids"] == json!([REPO]) {
        answer["repositories"] = json!([{"id": REPO, "full_name": hub.repo_name}]);
    }
    (Code::CREATED, Json(answer)).into_response()
}

async fn repo(State(hub): State<Shared>, h: HeaderMap) -> Response {
    let hub = hub.lock().unwrap();
    if bearer(&h) != "ghs_x" {
        return no(Code::UNAUTHORIZED);
    }
    Json(json!({"id": REPO, "full_name": hub.repo_name})).into_response()
}

async fn permission(
    State(hub): State<Shared>,
    Path((_, _, login)): Path<(String, String, String)>,
    h: HeaderMap,
) -> Response {
    let hub = hub.lock().unwrap();
    if bearer(&h) != "ghs_x" {
        return no(Code::UNAUTHORIZED);
    }
    let Some(id) = hub.names.get(&login) else {
        return no(Code::NOT_FOUND);
    };
    // everyone can read a public repository
    let p = hub.perms.get(&(REPO, *id)).copied().unwrap_or("read");
    Json(json!({"permission": p, "user": {"id": id, "login": login}})).into_response()
}

async fn discord_authorize(
    State(hub): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Redirect {
    assert_eq!((&*q["client_id"], &*q["scope"]), ("77", "identify"));
    hub.lock().unwrap().challenge = q["code_challenge"].clone();
    let (to, state) = (&q["redirect_uri"], &q["state"]);
    Redirect::to(&format!("{to}?code=dgood&state={state}"))
}

async fn discord_token(
    State(hub): State<Shared>,
    Form(f): Form<HashMap<String, String>>,
) -> Response {
    let hub = hub.lock().unwrap();
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(&f["code_verifier"]));
    if f["client_secret"] != "d1scord" || f["code"] != "dgood" || challenge != hub.challenge {
        return (Code::BAD_REQUEST, Json(json!({"error": "invalid_grant"}))).into_response();
    }
    Json(json!({"access_token": "dtoken"})).into_response()
}

async fn discord_me(State(hub): State<Shared>, h: HeaderMap) -> Response {
    if bearer(&h) != "dtoken" {
        return no(Code::UNAUTHORIZED);
    }
    let (id, name) = hub.lock().unwrap().discord;
    Json(json!({"id": id, "username": name, "avatar": "a_1f"})).into_response()
}

async fn gravatar(State(hub): State<Shared>, Path(hash): Path<String>) -> Response {
    match hub.lock().unwrap().pictures.get(&hash) {
        Some(bytes) => bytes.clone().into_response(),
        None => no(Code::NOT_FOUND),
    }
}

async fn discord_picture(
    State(hub): State<Shared>,
    Path((id, file)): Path<(String, String)>,
) -> Response {
    match hub.lock().unwrap().pictures.get(&format!("{id}/{file}")) {
        Some(bytes) => bytes.clone().into_response(),
        None => no(Code::NOT_FOUND),
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// A throwaway key in the same format as GitHub's download: (private, public).
fn make_key() -> (Vec<u8>, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let (key, public) = (dir.path().join("k"), dir.path().join("p"));
    let ssl = |args: &[&str]| {
        let out = Command::new("openssl").args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let (k, p) = (key.to_str().unwrap(), public.to_str().unwrap());
    ssl(&["genrsa", "-traditional", "-out", k, "2048"]);
    ssl(&["rsa", "-in", k, "-pubout", "-out", p]);
    (std::fs::read(key).unwrap(), std::fs::read(public).unwrap())
}

// ---------- our side ----------

struct World {
    url: String,
    hub: Shared,
    state: AppState,
    github: Arc<GitHub>,
    admin: Store,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

async fn world() -> World {
    world_for("Team").await
}

async fn world_for(owner: &str) -> World {
    let (private, public) = make_key();
    let hub: Shared = Arc::new(Mutex::new(Hub {
        key: DecodingKey::from_rsa_pem(&public).unwrap(),
        browser: (1, "alice".into()),
        names: [("alice", 1), ("bob", 2), ("mallory", 3)]
            .map(|(n, i)| (n.to_string(), i))
            .into(),
        perms: [((REPO, 1), "admin"), ((REPO, 2), "write")].into(),
        repo_name: "team/app".into(),
        installed: true,
        down: false,
        challenge: String::new(),
        calls: 0,
        discord: ("900719925474099312", "ali<b>ce"),
        email: None,
        emails: None,
        pictures: HashMap::new(),
    }));
    let fake = serve(
        Router::new()
            .route("/login/oauth/authorize", get(authorize))
            .route("/login/oauth/access_token", post(token))
            .route("/user", get(user))
            .route("/user/emails", get(emails))
            .route("/user/{id}", get(user_by_id))
            .route("/repos/{owner}/{name}/installation", get(installation))
            .route("/repos/{owner}/{name}", get(repo))
            .route(
                "/repos/{owner}/{name}/collaborators/{login}/permission",
                get(permission),
            )
            .route("/app/installations/{id}/access_tokens", post(access_tokens))
            .route("/oauth2/authorize", get(discord_authorize))
            .route("/api/v10/oauth2/token", post(discord_token))
            .route("/api/v10/users/@me", get(discord_me))
            .route("/avatar/{hash}", get(gravatar))
            .route("/avatars/{id}/{file}", get(discord_picture))
            .with_state(hub.clone()),
    )
    .await;
    let github = Arc::new(
        GitHub::new(Settings {
            client_id: "Iv1.test".into(),
            client_secret: "s3cret".into(),
            private_key: private,
            app_slug: "coordbot-test".into(),
            web: fake.clone(),
            api: fake.clone(),
        })
        .unwrap(),
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let store = Store::open(&path, Limits::default()).unwrap();
    // the server must know its own address, so bind first
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let state = AppState::new(store, Duration::from_millis(200)).with_sign_in(SignIn {
        github: github.clone(),
        discord: Some(Arc::new(
            Discord::new("77".into(), "d1scord".into(), fake.clone()).unwrap(),
        )),
        pictures: Arc::new(Pictures::new(fake.clone(), fake).unwrap()),
        url: url.clone(),
        owners: vec![owner.into()],
    });
    let app = router(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    World {
        url,
        hub,
        state,
        github,
        admin: Store::open(&path, Limits::default()).unwrap(),
        http: reqwest::Client::new(),
        _dir: dir,
    }
}

/// A person's browser. Follows redirects and keeps cookies by hand, so tests can look at them.
struct Browser<'a> {
    w: &'a World,
    http: reqwest::Client,
    cookies: HashMap<String, String>,
}

impl<'a> Browser<'a> {
    fn new(w: &'a World) -> Self {
        let http = reqwest::Client::builder().redirect(Policy::none());
        Browser {
            w,
            http: http.build().unwrap(),
            cookies: HashMap::new(),
        }
    }

    async fn send(&mut self, req: reqwest::RequestBuilder) -> (StatusCode, String, String) {
        let cookies: Vec<_> = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let res = req.header("cookie", cookies.join("; ")).send();
        let res = res.await.unwrap();
        for c in res.headers().get_all("set-cookie") {
            let c = c.to_str().unwrap();
            assert!(c.contains("HttpOnly") && c.contains("SameSite=Lax"), "{c}");
            let (k, v) = c.split(';').next().unwrap().split_once('=').unwrap();
            self.cookies.insert(k.into(), v.into());
        }
        let to = res.headers().get("location").map(|v| v.to_str().unwrap());
        let to = to.unwrap_or_default().to_string();
        (res.status(), to, res.text().await.unwrap())
    }

    async fn get(&mut self, path: &str) -> (StatusCode, String, String) {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            format!("{}{path}", self.w.url)
        };
        self.send(self.http.get(url)).await
    }

    async fn post(&mut self, path: &str, form: &[(&str, &str)]) -> (StatusCode, String) {
        let req = self.http.post(format!("{}{path}", self.w.url)).form(form);
        let (status, _, body) = self.send(req.header("origin", &self.w.url)).await;
        (status, body)
    }

    async fn sign_in(w: &'a World, id: i64, login: &str) -> Browser<'a> {
        w.hub.lock().unwrap().browser = (id, login.into());
        let mut b = Browser::new(w);
        let (_, github, _) = b.get("/login").await;
        let (_, back, _) = b.get(&github).await;
        let (status, home, body) = b.get(&back).await;
        assert_eq!(
            (status, home.as_str()),
            (StatusCode::SEE_OTHER, "/"),
            "{body}"
        );
        b
    }

    async fn key(&mut self) -> String {
        let (_, _, body) = self.get("/").await;
        let at = body.find("name=\"key\" value=\"").expect("signed in") + 18;
        body[at..at + 64].to_string()
    }
}

impl World {
    async fn call(&self, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let req = self.http.post(format!("{}{path}", self.url));
        let res = req.bearer_auth(token).json(&body).send().await.unwrap();
        (res.status(), res.json().await.unwrap())
    }

    /// What `coordbot connect` does: (token, code).
    async fn ask(&self, name: &str) -> (String, String) {
        let token = new_token();
        let hash: String = Sha256::digest(&token)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let body = json!({"token_hash": hash, "name": name});
        let (status, answer) = self.call("/v1/connect", "", body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        (token, answer["code"].as_str().unwrap().to_string())
    }

    async fn status(&self, token: &str) -> Value {
        let (_, v) = self.call("/v1/connect/poll", token, json!({})).await;
        v["status"].clone()
    }

    async fn connected(&self, id: i64, login: &str) -> String {
        let mut b = Browser::sign_in(self, id, login).await;
        let (token, code) = self.ask("laptop").await;
        let key = b.key().await;
        let form = [("key", key.as_str()), ("code", code.as_str())];
        assert_eq!(b.post("/connect/approve", &form).await.0, StatusCode::OK);
        token
    }

    async fn join(&self, token: &str) -> (StatusCode, Value) {
        let body = json!({"repo": "team/app"});
        self.call("/v1/projects/join", token, body).await
    }

    async fn can_use(&self, token: &str, project: i64) -> bool {
        let url = format!("{}/v1/projects/{project}/state", self.url);
        let res = self.http.get(url).bearer_auth(token).send().await.unwrap();
        res.status().is_success()
    }

    /// Runs the hourly check now, until `done`.
    async fn recheck(&self, project: i64, done: impl Fn() -> bool) {
        self.admin.check_again_at(project, 0).unwrap();
        let every = Duration::from_millis(20);
        let job = tokio::spawn(keep_checking(
            self.state.clone(),
            self.github.clone(),
            every,
        ));
        for _ in 0..200 {
            if done() {
                break;
            }
            // again each time: an earlier, aborted check may still write its own next time
            self.admin.check_again_at(project, 0).unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(done(), "the check did nothing");
        job.abort();
    }
}

// ---------- tests ----------

#[tokio::test]
async fn sign_in_and_connect_a_pc() {
    let w = world().await;
    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let (token, code) = w.ask("Ali's <b>laptop</b>").await;
    assert_eq!(w.status(&token).await, "pending");
    assert_eq!(w.join(&token).await.0, StatusCode::UNAUTHORIZED);

    let key = b.key().await;
    let typed = code.to_lowercase();
    let form = [("key", key.as_str()), ("code", typed.as_str())];
    let (status, page) = b.post("/connect", &form).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("Ali&#39;s &lt;b&gt;laptop&lt;/b&gt;") && page.contains("@alice"));
    assert_eq!(
        w.status(&token).await,
        "pending",
        "looking approves nothing"
    );
    assert_eq!(b.post("/connect/approve", &form).await.0, StatusCode::OK);
    assert_eq!(w.status(&token).await, "approved");
    assert_eq!(b.post("/connect", &form).await.0, StatusCode::NOT_FOUND);

    let (status, project) = w.join(&token).await;
    assert_eq!(status, StatusCode::OK, "{project}");
    assert_eq!(project["project"]["name"], "team/app");
    let id = project["project"]["id"].as_i64().unwrap();
    assert!(w.can_use(&token, id).await);

    let (_, _, home) = b.get("/").await;
    assert!(home.contains(&format!("/projects/{id}\"")));
    assert!(home.contains("/apps/coordbot-test/installations/new"));
    let (_, _, home) = b.get("/pcs").await;
    let at = home.find("name=\"pc\" value=\"").unwrap() + 17;
    let pc = home[at..].split('"').next().unwrap().to_string();
    let (status, _) = b.post("/pcs/revoke", &[("key", &key), ("pc", &pc)]).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(!w.can_use(&token, id).await);
    assert_eq!(w.status(&token).await, "expired");
}

#[tokio::test]
async fn refused_code_gives_no_access() {
    let w = world().await;
    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let (token, code) = w.ask("someone else's").await;
    let key = b.key().await;
    b.post("/connect/refuse", &[("key", &key), ("code", &code)])
        .await;
    assert_eq!(w.status(&token).await, "expired");
}

#[tokio::test]
async fn forms_from_elsewhere_are_refused() {
    let w = world().await;
    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let (token, code) = w.ask("laptop").await;
    let key = b.key().await;
    let url = format!("{}/connect/approve", w.url);
    let good = [("key", key.as_str()), ("code", code.as_str())];
    for origin in [None, Some("https://evil.example"), Some("null")] {
        let mut req = b.http.post(&url).form(&good);
        if let Some(o) = origin {
            req = req.header("origin", o);
        }
        assert_eq!(b.send(req).await.0, StatusCode::FORBIDDEN);
    }
    let bad = [("key", "x"), ("code", code.as_str())];
    let (status, _) = b.post("/connect/approve", &bad).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut stranger = Browser::new(&w);
    let (status, _) = stranger.post("/connect/approve", &good).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(w.status(&token).await, "pending");
}

#[tokio::test]
async fn sign_in_is_tied_to_the_browser_that_started_it() {
    let w = world().await;
    let mut attacker = Browser::new(&w);
    let (_, github, _) = attacker.get("/login").await;
    let (_, back, _) = attacker.get(&github).await;
    let mut victim = Browser::new(&w);
    assert_eq!(victim.get(&back).await.0, StatusCode::BAD_REQUEST);
    victim.get("/login").await;
    assert_eq!(victim.get(&back).await.0, StatusCode::BAD_REQUEST);
    assert!(!victim.cookies.contains_key("session"));

    let state = back.split("state=").nth(1).unwrap();
    let used = format!("/callback?code=stale&state={state}");
    assert_eq!(attacker.get(&used).await.0, StatusCode::BAD_REQUEST);
    let cancelled = format!("/callback?error=access_denied&state={state}");
    assert_eq!(attacker.get(&cancelled).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn signing_out_ends_the_session_on_the_server() {
    let w = world().await;
    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let old = b.cookies.clone();
    let key = b.key().await;
    b.post("/logout", &[("key", &key)]).await;
    b.cookies = old;
    let (_, _, home) = b.get("/").await;
    assert!(home.contains("Sign in with GitHub"));
}

#[tokio::test]
async fn only_people_who_can_push_join() {
    let w = world().await;
    let mallory = w.connected(3, "mallory").await;
    let bob = w.connected(2, "bob").await;
    let (status, no_push) = w.join(&mallory).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = w.join(&bob).await; // can push, but only an administrator creates it
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["error"].as_str().unwrap().contains("administrators"));

    let alice = w.connected(1, "alice").await;
    let (_, body) = w.join(&alice).await;
    let id = body["project"]["id"].as_i64().unwrap();
    assert_eq!(w.join(&bob).await.1["project"]["id"], id);
    assert!(w.can_use(&bob, id).await && !w.can_use(&mallory, id).await);
    assert_eq!(w.join(&mallory).await.0, StatusCode::FORBIDDEN);

    // not installed looks the same as no access
    w.hub.lock().unwrap().installed = false;
    assert_eq!(w.join(&mallory).await.1, no_push);
    let bad = json!({"repo": "team/../user"});
    let (status, _) = w.call("/v1/projects/join", &alice, bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn only_listed_owners_repositories() {
    for (owner, status) in [
        ("someone", StatusCode::FORBIDDEN),
        ("*", StatusCode::OK),
        ("team", StatusCode::OK),
    ] {
        let w = world_for(owner).await;
        let alice = w.connected(1, "alice").await;
        assert_eq!(w.join(&alice).await.0, status, "{owner}");
    }
}

#[tokio::test]
async fn access_follows_github() {
    let w = world().await;
    let (alice, bob) = (w.connected(1, "alice").await, w.connected(2, "bob").await);
    let id = w.join(&alice).await.1["project"]["id"].as_i64().unwrap();
    w.join(&bob).await;
    let has = |login: &str| {
        let all = w.admin.members_of(id).unwrap();
        all.iter().any(|u| u.login == login)
    };

    // renames of a person and of the repository change nothing
    {
        let mut hub = w.hub.lock().unwrap();
        hub.names.remove("bob");
        hub.names.insert("bobby".into(), 2);
        hub.names.insert("bob".into(), 99); // someone else takes the old name
        hub.repo_name = "team/renamed".into();
    }
    w.recheck(id, || has("bobby")).await;
    assert!(w.can_use(&bob, id).await);
    let user = w.admin.members_of(id).unwrap()[0].id;
    assert_eq!(
        w.admin.projects_of(user).unwrap()[0]["name"],
        "team/renamed"
    );

    // an outage removes nobody
    let before = {
        let mut hub = w.hub.lock().unwrap();
        hub.down = true;
        hub.perms.remove(&(REPO, 2));
        hub.calls
    };
    w.recheck(id, || w.hub.lock().unwrap().calls > before).await;
    assert!(has("bobby"));

    // losing push access does, even though the repository is still readable
    w.hub.lock().unwrap().down = false;
    w.recheck(id, || !has("bobby")).await;
    assert!(!w.can_use(&bob, id).await && w.can_use(&alice, id).await);

    // and so does uninstalling the App
    w.hub.lock().unwrap().installed = false;
    w.recheck(id, || !has("alice")).await;
    assert!(!w.can_use(&alice, id).await);
}

#[tokio::test]
async fn guessing_is_limited() {
    let w = world().await;
    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let (_, code) = w.ask("laptop").await;
    let key = b.key().await;
    for _ in 0..10 {
        let form = [("key", key.as_str()), ("code", "BBBB-BBBB")];
        assert_eq!(b.post("/connect", &form).await.0, StatusCode::NOT_FOUND);
    }
    let form = [("key", key.as_str()), ("code", code.as_str())];
    let (status, _) = b.post("/connect", &form).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    let mut last = StatusCode::OK;
    for _ in 0..40 {
        last = w.join("cbpc_wrong").await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

// ---------- the dashboard ----------

async fn say(w: &World, token: &str, project: i64, body: Value) -> i64 {
    let path = format!("/v1/projects/{project}/events");
    let (status, answer) = w.call(&path, token, body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    answer["event_id"].as_i64().unwrap()
}

async fn take(w: &World, token: &str, project: i64, agent: &str, path: &str, reason: &str) {
    let body = json!({"agent": agent, "session": "main", "paths": [path], "reason": reason});
    let url = format!("/v1/projects/{project}/locks");
    assert_eq!(w.call(&url, token, body).await.0, StatusCode::OK);
}

/// (alice's token, bob's token, project)
async fn team(w: &World) -> (String, String, i64) {
    let (alice, bob) = (w.connected(1, "alice").await, w.connected(2, "bob").await);
    let id = w.join(&alice).await.1["project"]["id"].as_i64().unwrap();
    assert_eq!(w.join(&bob).await.0, StatusCode::OK);
    (alice, bob, id)
}

#[tokio::test]
async fn outsiders_see_no_project() {
    let w = world().await;
    let (alice, _, id) = team(&w).await;
    take(&w, &alice, id, "ally", "src/secret.rs", "").await;
    let page = format!("/projects/{id}");
    let (stamp, missing) = (format!("{page}/stamp"), "/projects/999".to_string());

    let mut nobody = Browser::new(&w);
    for path in [&page, &stamp, "/pcs", "/account", "/account/export"] {
        let (status, to, body) = nobody.get(path).await;
        assert_eq!((status, to.as_str()), (StatusCode::SEE_OTHER, "/"));
        assert!(!body.contains("secret"));
    }
    let mut mallory = Browser::sign_in(&w, 3, "mallory").await;
    let (_, _, home) = mallory.get("/").await;
    assert!(!home.contains(&page) && home.contains("Start your first project"));
    let (status, _, no) = mallory.get(&page).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(mallory.get(&missing).await.2, no, "they look the same");
    assert_eq!(mallory.get(&stamp).await.0, StatusCode::NOT_FOUND);
    let key = mallory.key().await;
    for (what, field) in [("release", ("lock", "1")), ("answer", ("to", "1"))] {
        let form = [("key", key.as_str()), field, ("text", "x")];
        let (status, _) = mallory.post(&format!("{page}/{what}"), &form).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    assert!(alice.get(&page).await.2.contains("src/secret.rs"));

    // GitHub hasn't confirmed anything for a day
    let long_ago = Some(1000);
    let user = w.admin.members_of(id).unwrap()[0].id;
    let mut store = Store::open(&w._dir.path().join("t.db"), Limits::default()).unwrap();
    store.set_access(id, user, long_ago).unwrap();
    assert_eq!(alice.get(&page).await.0, StatusCode::NOT_FOUND);
    assert!(!alice.get("/").await.2.contains(&page));
}

#[tokio::test]
async fn text_from_agents_stays_text() {
    let w = world().await;
    let (alice, bob, id) = team(&w).await;
    let bad = "<script>alert(1)</script>\"'><img src=x>";
    take(&w, &bob, id, bad, "src/<b>.rs", bad).await;
    let details = json!({"kind": "request", "to": "alice", "branch": bad, "commit": bad});
    let body = json!({"agent": bad, "session": "main", "type": "contact", "text": bad,
                      "paths": ["<i>x</i>"], "details": details});
    say(&w, &bob, id, body).await;
    let body = json!({"agent": bad, "session": "main", "type": "git", "text": bad,
                      "details": {"action": "push", "branch": "<u>"}});
    say(&w, &alice, id, body).await;

    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let (_, _, page) = b.get(&format!("/projects/{id}")).await;
    assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    let log = page.split("id=\"log\"").nth(1).unwrap();
    assert!(
        log.contains("run by bob"),
        "an agent's name alone could be anybody's"
    );
    for tag in ["<script>alert", "<img src=x", "<i>", "<u>", "<b>.rs"] {
        assert!(!page.contains(tag), "{tag}");
    }
    let res = w.http.get(&w.url).send().await.unwrap();
    let policy = res.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'") && !policy.contains("unsafe"));
}

#[tokio::test]
async fn activity_shows_the_change_and_who_signed() {
    let w = world().await;
    let (alice, _, id) = team(&w).await;
    let change = "cb-7k2m9qx";
    let lock = json!({"agent": "ally", "session": "main", "paths": ["roof.rs"], "change": change});
    let url = format!("/v1/projects/{id}/locks");
    assert_eq!(w.call(&url, &alice, lock).await.0, StatusCode::OK);
    let body = json!({"agent": "ally", "session": "main", "type": "plan", "text": "unrelated"});
    say(&w, &alice, id, body).await;
    let bad = json!({"agent": "ally", "session": "main", "type": "plan", "text": "x",
                     "change": "<b>"});
    let events = format!("/v1/projects/{id}/events");
    let (status, _) = w.call(&events, &alice, bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let forged = json!({"agent": "ally", "session": "main", "type": "plan", "text": "x",
        "signed": {"key": "ed25519:AAAA", "sig": "AAAA", "id": "1", "ts": 1}});
    let (status, _) = w.call(&events, &alice, forged).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let page = format!("/projects/{id}");
    let (_, _, now) = b.get(&page).await;
    assert_eq!(
        now.matches(change).count(),
        4,
        "link and text, for the lock and in the log"
    );
    assert!(now.contains("unrelated") && now.contains("Not signed"));
    let key = b.key().await;
    b.post(&format!("{page}/release"), &[("key", &key)]).await;
    let (_, _, one) = b.get(&format!("{page}?change={change}")).await;
    assert!(one.contains("released on the website") && one.contains("From the website"));
    assert!(!one.contains("unrelated"));
    let (_, _, none) = b.get(&format!("{page}?change=%3Cscript%3E")).await;
    assert!(none.contains("Nothing has happened") && !none.contains("<script>"));
}

#[tokio::test]
async fn only_authorized_pcs_send_a_lot() {
    let w = world().await;
    let (alice, _, id) = team(&w).await;
    let big = "x".repeat(100 * 1024);
    let body = json!({"token_hash": big, "name": "pc"});
    let url = format!("{}/v1/connect", w.url);
    let res = w.http.post(url).json(&body).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 413);
    let paths: Vec<String> = (0..500)
        .map(|i| format!("{i}/{}", "é".repeat(200)))
        .collect();
    let body = json!({"agent": "ally", "session": "main", "paths": paths});
    let url = format!("{}/v1/projects/{id}/locks", w.url);
    let req = w.http.post(url).bearer_auth(&alice).json(&body);
    assert_eq!(req.send().await.unwrap().status().as_u16(), 200);
}

#[tokio::test]
async fn release_and_answer_from_the_website() {
    let w = world().await;
    let (alice, bob, id) = team(&w).await;
    take(&w, &alice, id, "ally", "src/a.rs", "mine").await;
    take(&w, &bob, id, "bobby", "src/b.rs", "his").await;
    let locks = w.admin.active_locks(id, 0).unwrap();
    let (page, release) = (format!("/projects/{id}"), format!("/projects/{id}/release"));

    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let key = b.key().await;
    let old = b.get(&format!("{page}/stamp")).await.2;
    let his = locks[1].id.to_string();
    b.post(&release, &[("key", &key), ("lock", &his)]).await;
    assert_eq!(w.admin.active_locks(id, 0).unwrap().len(), 2);
    let (status, _) = b.post(&release, &[("key", "x")]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    b.post(&release, &[("key", &key)]).await;
    let left = w.admin.active_locks(id, 0).unwrap();
    assert_eq!((left.len(), left[0].path.as_str()), (1, "src/b.rs"));
    assert_ne!(b.get(&format!("{page}/stamp")).await.2, old);

    let body = json!({"agent": "bobby", "session": "main", "type": "contact",
        "text": "may I have a.rs?", "details": {"kind": "request", "to": "Ally"}});
    let asked = say(&w, &bob, id, body).await;
    assert!(b.get("/").await.2.contains("1 message to answer"));
    assert!(b.get(&page).await.2.contains("may I have a.rs?"));
    let (answer, to) = (format!("{page}/answer"), asked.to_string());
    let form = |decision| [("key", key.as_str()), ("to", to.as_str()), decision];
    let (status, _) = b.post(&answer, &form(("decision", "maybe"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let approve = form(("decision", "approved"));
    assert_eq!(b.post(&answer, &approve).await.0, StatusCode::SEE_OTHER);
    assert_eq!(b.post(&answer, &approve).await.0, StatusCode::NOT_FOUND);
    assert!(!b.get("/").await.2.contains("to answer"));

    // what bob's agent gets
    let url = format!("{}/v1/projects/{id}/events?after={asked}", w.url);
    let got = w.http.get(url).bearer_auth(&bob).send().await.unwrap();
    let got: Value = got.json().await.unwrap();
    let e = &got["events"][0];
    assert_eq!((&e["type"], &e["to"]), (&json!("contact"), &json!("bobby")));
    assert_eq!(
        (&e["user"], &e["agent"]),
        (&json!("alice"), &json!("alice"))
    );
    assert_eq!(
        (&e["kind"], &e["decision"]),
        (&json!("answer"), &json!("approved"))
    );
    assert_eq!(
        (&e["reply_to"], &e["text"]),
        (&json!(asked), &json!("Approved."))
    );
    assert!(!b.get("/pcs").await.2.contains("website"));
}

#[tokio::test]
async fn export_and_delete() {
    let w = world().await;
    let (alice, bob, id) = team(&w).await;
    take(&w, &alice, id, "ally", "src/a.rs", "alice's reason").await;
    take(&w, &bob, id, "bobby", "src/b.rs", "bob's reason").await;
    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let key = b.key().await;
    let (_, _, data) = b.get("/account/export").await;
    assert!(data.contains("alice's reason") && !data.contains("bob's reason"));
    assert!(!data.contains("token"));

    let wrong = [("key", key.as_str()), ("name", "bob")];
    assert_eq!(
        b.post("/account/delete", &wrong).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(w.can_use(&alice, id).await);
    let right = [("key", key.as_str()), ("name", "@Alice")];
    assert_eq!(b.post("/account/delete", &right).await.0, StatusCode::OK);
    assert!(!w.can_use(&alice, id).await && w.can_use(&bob, id).await);
    assert!(b.get("/").await.2.contains("Sign in with GitHub"));
    let mut bob = Browser::sign_in(&w, 2, "bob").await;
    let (_, _, page) = bob.get(&format!("/projects/{id}")).await;
    assert!(page.contains("src/b.rs") && !page.contains("src/a.rs"));
}

#[tokio::test]
async fn older_activity_has_its_own_page() {
    let w = world().await;
    let (alice, _, id) = team(&w).await;
    for i in 0..45 {
        let body = json!({"agent": "ally", "session": "main", "type": "plan", "text": format!("step-{i}.")});
        say(&w, &alice, id, body).await;
    }
    let mut b = Browser::sign_in(&w, 1, "alice").await;
    let (_, _, page) = b.get(&format!("/projects/{id}")).await;
    assert!(page.contains("step-44.") && page.contains("step-5.") && !page.contains("step-4."));
    let at = page.find("?before=").unwrap();
    let older = page[at..].split('"').next().unwrap();
    let (_, _, page) = b.get(&format!("/projects/{id}{older}")).await;
    assert!(page.contains("step-4.") && page.contains("step-0.") && !page.contains("step-5."));
    assert!(!page.contains("Show earlier"));
}

#[tokio::test]
async fn both_versions_have_a_page_and_a_guide() {
    let w = world().await;
    let mut nobody = Browser::new(&w);
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    // signed in, "/" is the dashboard, so the full page is at /about
    for (b, home) in [(&mut nobody, "/"), (&mut alice, "/about")] {
        let mut prompts = Vec::new();
        for (path, minimal) in [
            (home, false),
            ("/guide", false),
            ("/minimal", true),
            ("/minimal/guide", true),
        ] {
            let (status, _, page) = b.get(path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            let current = format!(r#"<a href="{path}" aria-current="page">"#);
            assert!(page.contains(&current), "{path}");
            assert_eq!(page.matches("aria-current").count(), 1, "{path}");
            let body = page.split("<body class=\"").nth(1).unwrap();
            let class = body.split('"').next().unwrap();
            assert_eq!(class.ends_with(" minimal"), minimal, "{path}");
            assert!(page.contains(r#"data-copy="setup-prompt" hidden"#));
            let prompt = page.split(r#"<pre id="setup-prompt">"#).nth(1).unwrap();
            prompts.push(prompt.split("</pre>").next().unwrap().to_string());
            let left = ["{switch}", "{plan}", "{url}", "{source}", "{install}"];
            assert!(!left.iter().any(|l| page.contains(l)), "{path}");
        }
        // a page and its guide copy the same prompt
        assert_eq!(prompts[0], prompts[1]);
        assert_eq!(prompts[2], prompts[3]);
        assert!(prompts[0].contains(&format!("coordbot connect {}", w.url)));
        assert!(prompts[0].contains("/apps/coordbot-test/installations/new"));
        assert!(prompts[2].contains("coordbot setup") && !prompts[2].contains("coordbot connect"));
    }
}

#[tokio::test]
async fn both_versions_have_documentation() {
    let w = world().await;
    let mut nobody = Browser::new(&w);
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    for b in [&mut nobody, &mut alice] {
        for (path, says) in [
            ("/docs", "coordbot full documentation"),
            ("/docs/self-hosting", "Host your own server"),
            ("/docs/quickstart", "Install the GitHub App"),
            ("/minimal/docs", "coordbot minimal documentation"),
            ("/minimal/docs/quickstart", "Create your bot"),
        ] {
            let (status, _, page) = b.get(path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(page.contains(says), "{path}");
            assert!(page.contains(&format!(r#"<a href="{path}" aria-current="page">"#)));
        }
        for path in [
            "/docs/nothing",
            "/docs/README",
            "/minimal/docs/self-hosting",
        ] {
            assert_eq!(b.get(path).await.0, StatusCode::NOT_FOUND, "{path}");
        }
    }
}

impl Browser<'_> {
    /// Goes to Discord and back. Returns where that ended and the page.
    async fn discord(&mut self, start: &str) -> (StatusCode, String, String) {
        let (_, there, _) = self.get(start).await;
        assert!(there.contains("/oauth2/authorize"), "{there}");
        let (_, back, _) = self.get(&there).await;
        self.get(&back).await
    }
}

#[tokio::test]
async fn discord_is_a_second_way_in() {
    let w = world().await;
    // Discord alone opens nothing
    let mut b = Browser::new(&w);
    let (status, _, page) = b.discord("/login/discord").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(page.contains("Sign in with GitHub") && !b.cookies.contains_key("session"));
    // linking needs somebody signed in
    let (status, to, _) = b.get("/account/discord/link").await;
    assert_eq!((status, to.as_str()), (StatusCode::SEE_OTHER, "/"));

    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    let (status, to, _) = alice.discord("/account/discord/link").await;
    assert_eq!((status, to.as_str()), (StatusCode::SEE_OTHER, "/account"));
    let (_, _, page) = alice.get("/account").await;
    assert!(page.contains("ali&lt;b&gt;ce") && page.contains("Unlink Discord"));
    let (_, _, data) = alice.get("/account/export").await;
    assert!(data.contains("900719925474099312"));

    // now it signs her in
    let (status, to, _) = b.discord("/login/discord").await;
    assert_eq!((status, to.as_str()), (StatusCode::SEE_OTHER, "/"));
    let (_, _, page) = b.get("/account").await;
    assert!(page.contains("alice"));

    // the same Discord account can't be linked twice
    let mut bob = Browser::sign_in(&w, 2, "bob").await;
    let (status, _, _) = bob.discord("/account/discord/link").await;
    assert_eq!(status, StatusCode::CONFLICT);

    // unlinked: Discord opens nothing again
    let key = alice.key().await;
    alice
        .post("/account/discord/unlink", &[("key", &key)])
        .await;
    let (status, _, _) = Browser::new(&w).discord("/login/discord").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_discord_answer_belongs_to_the_browser_and_person_that_asked() {
    let w = world().await;
    let mut bob = Browser::sign_in(&w, 2, "bob").await;
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    let (_, there, _) = alice.get("/account/discord/link").await;
    let (_, back, _) = alice.get(&there).await;
    // somebody else opens the link
    let (status, _, _) = bob.get(&back).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // another person signed in to this browser meanwhile
    let session = bob.cookies["session"].clone();
    alice.cookies.insert("session".into(), session);
    let (status, _, _) = alice.get(&back).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(w.admin.discord_of(1).unwrap().is_none());
    assert!(w.admin.discord_of(2).unwrap().is_none());
}

#[tokio::test]
async fn pictures_come_from_gravatar_through_us() {
    let w = world().await;
    let png = b"\x89PNG\r\n\x1a\npixels".to_vec();
    let hash = |email: &str| email_hash(email).unwrap();
    let have = [
        (hash("alice@example.com"), png.clone()),
        (hash("evil@example.com"), b"<svg onload=x>".to_vec()),
    ];
    w.hub.lock().unwrap().pictures = have.into();
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    let mut bob = Browser::sign_in(&w, 2, "bob").await;
    let key = alice.key().await;
    let (_, _, drawn) = alice.get("/people/alice/picture").await;
    assert!(drawn.starts_with("<svg") && drawn.contains(">A</text>"));

    for (email, expect) in [
        ("nobody", StatusCode::BAD_REQUEST),
        ("nobody@example.com", StatusCode::NOT_FOUND),
        ("evil@example.com", StatusCode::BAD_GATEWAY),
        ("Alice@Example.com ", StatusCode::SEE_OTHER),
    ] {
        let form = [("key", key.as_str()), ("email", email)];
        assert_eq!(alice.post("/account/picture", &form).await.0, expect);
    }
    let (_, _, own) = alice.get("/people/alice/picture").await;
    assert!(own.contains("pixels"));
    // the address itself is nowhere
    let (_, _, data) = alice.get("/account/export").await;
    assert!(data.contains(&hash("alice@example.com")) && !data.contains("xample.com"));

    // only people in the same project get it, and nobody signed out
    let (_, _, seen) = bob.get("/people/alice/picture").await;
    assert!(seen.starts_with("<svg"));
    let project = w.admin.add_project("p", 1).unwrap();
    for name in ["alice", "bob"] {
        let user = w.admin.add_user(name, 1).unwrap();
        w.admin.add_member(project, user).unwrap();
    }
    let (_, _, seen) = bob.get("/people/alice/picture").await;
    assert!(seen.contains("pixels"));
    let (status, _, _) = Browser::new(&w).get("/people/alice/picture").await;
    assert_eq!(status, StatusCode::SEE_OTHER);

    let form = [("key", key.as_str()), ("show", "initial")];
    alice.post("/account/picture", &form).await;
    let (_, _, gone) = alice.get("/people/alice/picture").await;
    assert!(gone.starts_with("<svg"));
}

fn png(text: &str) -> Vec<u8> {
    [b"\x89PNG\r\n\x1a\n", text.as_bytes()].concat()
}

impl Browser<'_> {
    /// Pictures are fetched after the answer, so this waits a moment for the right one.
    async fn sees(&mut self, path: &str, text: &str) {
        let mut last = String::new();
        for _ in 0..100 {
            last = self.get(path).await.2;
            if last.contains(text) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{path} never showed {text}: {last}");
    }
}

#[tokio::test]
async fn a_picture_comes_from_github_then_discord() {
    let w = world().await;
    let hash = |email: &str| email_hash(email).unwrap();
    let path = "/people/alice/picture";
    {
        let mut hub = w.hub.lock().unwrap();
        hub.pictures = [
            (hash("main@example.com"), png("main")),
            (hash("public@example.com"), png("public")),
            (hash("typed@example.com"), png("typed")),
            ("900719925474099312/a_1f.png".into(), png("discord")),
        ]
        .into();
    }
    // GitHub tells no address: the initial, then Discord
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    alice.sees(path, ">A</text>").await;
    alice.discord("/account/discord/link").await;
    alice.sees(path, "discord").await;

    // the main address, if we may ask for it. An unconfirmed one is not theirs yet.
    let list = |verified| {
        json!([{"email": "other@example.com", "primary": false, "verified": true},
               {"email": "main@example.com", "primary": true, "verified": verified}])
    };
    w.hub.lock().unwrap().emails = Some(list(false));
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    alice.sees(path, "discord").await;
    w.hub.lock().unwrap().emails = Some(list(true));
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    alice.sees(path, "main").await;
    w.hub.lock().unwrap().email = Some("public@example.com");
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    alice.sees(path, "public").await;

    // what she chooses wins, and signing in again doesn't undo it
    let key = alice.key().await;
    let form = [("key", key.as_str()), ("email", "typed@example.com")];
    alice.post("/account/picture", &form).await;
    alice.sees(path, "typed").await;
    let form = [("key", key.as_str()), ("show", "initial")];
    alice.post("/account/picture", &form).await;
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    alice.discord("/account/discord/link").await;
    alice.sees(path, ">A</text>").await;
    let key = alice.key().await;
    for (show, expect) in [
        ("discord", "discord"),
        ("github", "public"),
        ("typed", "typed"),
    ] {
        let form = [("key", key.as_str()), ("show", show)];
        alice.post("/account/picture", &form).await;
        alice.sees(path, expect).await;
        let own = format!("/account/picture/{show}");
        let (_, _, page) = alice.get("/account").await;
        assert!(page.matches("In use").count() == 1 && page.matches(&own).count() == 2);
        alice.sees(&own, expect).await;
    }
    // the address is forgotten: back to the usual order
    let form = [("key", key.as_str()), ("show", "forget")];
    alice.post("/account/picture", &form).await;
    alice.sees(path, "public").await;
    // unlinking Discord while its picture is picked
    let form = [("key", key.as_str()), ("show", "discord")];
    alice.post("/account/picture", &form).await;

    // unlinked: nothing of Discord stays
    alice
        .post("/account/discord/unlink", &[("key", &key)])
        .await;
    alice.sees(path, "public").await;
    let (_, _, data) = alice.get("/account/export").await;
    assert!(!data.contains("a_1f") && !data.contains("example.com"));
}

#[tokio::test]
async fn agents_have_the_picture_of_their_bot() {
    let w = world().await;
    let (alice_pc, bob_pc, project) = team(&w).await;
    let put = |token: &str, body: Value| {
        let req = w.http.put(format!("{}/v1/agent", w.url)).bearer_auth(token);
        async move { req.json(&body).send().await.unwrap().status() }
    };
    w.hub.lock().unwrap().pictures = [
        ("555/aa.png".to_string(), png("first")),
        ("555/bb.png".to_string(), png("second")),
    ]
    .into();
    let bot = |avatar: Option<&str>| {
        json!({"agent": "ally", "bot": {"id": 555, "client_id": 556, "name": "Ally <Bot>",
                                         "avatar": avatar}})
    };
    let path = "/people/alice/agents/ally/picture";
    let mut alice = Browser::sign_in(&w, 1, "alice").await;
    let mut bob = Browser::sign_in(&w, 2, "bob").await;
    let mut mallory = Browser::sign_in(&w, 3, "mallory").await;
    bob.sees(path, ">A</text>").await; // no bot: the person's
    assert_eq!(put(&alice_pc, bot(Some("aa"))).await, StatusCode::OK);
    bob.sees(path, "first").await;
    assert_eq!(put(&alice_pc, bot(Some("bb"))).await, StatusCode::OK);
    bob.sees(path, "second").await;
    mallory.sees(path, "<svg").await;

    take(&w, &alice_pc, project, "ally", "src", "x").await;
    let (_, _, page) = bob.get(&format!("/projects/{project}")).await;
    assert!(page.contains(path));
    let (_, _, page) = alice.get("/account").await;
    assert!(page.contains("Ally &lt;Bot&gt;") && page.contains("556"));
    let (_, _, data) = alice.get("/account/export").await;
    assert!(data.contains("Ally <Bot>"));

    // an address can't be smuggled in, and what makes no sense is refused
    assert_eq!(put(&alice_pc, bot(Some("../x"))).await, StatusCode::OK);
    alice.sees(path, "<svg").await;
    for (key, bad) in [
        ("id", json!(0)),
        ("name", json!("a\nb")),
        ("name", json!("")),
    ] {
        let mut body = bot(None);
        body["bot"][key] = bad;
        assert_eq!(put(&alice_pc, body).await, StatusCode::BAD_REQUEST);
    }

    // everyone changes only their own
    assert_eq!(put(&alice_pc, bot(Some("aa"))).await, StatusCode::OK);
    let gone = json!({"agent": "ally", "bot": null});
    assert_eq!(put(&bob_pc, gone.clone()).await, StatusCode::OK);
    let key = bob.key().await;
    let form = [("key", key.as_str()), ("agent", "ally")];
    bob.post("/account/agent/remove", &form).await;
    alice.sees(path, "first").await;
    assert_eq!(put(&alice_pc, gone).await, StatusCode::OK);
    alice.sees(path, "<svg").await;
}

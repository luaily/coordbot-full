//! The real server on a random port, driven over HTTP and WebSocket.

use std::time::Duration;

use coordbot_server::api::{router, AppState};
use coordbot_server::store::{new_token, Limits, Store};
use futures_util::StreamExt;
use reqwest::StatusCode;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Server {
    addr: String,
    state: AppState,
    /// A second connection to the same database, as the command line uses.
    admin: Store,
    project: i64,
    alice: String,
    bob: String,
    bob_pc: i64,
    mallory: String,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

/// Alice and Bob share a project. Mallory has an account but isn't in it.
async fn start() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let admin = Store::open(&path, Limits::default()).unwrap();
    let project = admin.add_project("demo", 1).unwrap();
    let add = |login: &str, member: bool| {
        let user = admin.add_user(login, 1).unwrap();
        if member {
            admin.add_member(project, user).unwrap();
        }
        let token = new_token();
        let pc = admin.add_pc(user, "laptop", &token, 1).unwrap();
        (token, pc)
    };
    let (alice, _) = add("alice", true);
    let (bob, bob_pc) = add("bob", true);
    let (mallory, _) = add("mallory", false);

    let store = Store::open(&path, Limits::default()).unwrap();
    let state = AppState::new(store, Duration::from_millis(200));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let app = router(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server {
        addr,
        state,
        admin,
        project,
        alice,
        bob,
        bob_pc,
        mallory,
        http: reqwest::Client::new(),
        _dir: dir,
    }
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("http://{}/v1/projects/{}/{path}", self.addr, self.project)
    }

    async fn post(&self, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let req = self
            .http
            .post(self.url(path))
            .bearer_auth(token)
            .json(&body);
        let res = req.send().await.unwrap();
        (res.status(), res.json().await.unwrap())
    }

    async fn get(&self, token: &str, path: &str) -> (StatusCode, Value) {
        let req = self.http.get(self.url(path)).bearer_auth(token);
        let res = req.send().await.unwrap();
        (res.status(), res.json().await.unwrap())
    }

    async fn lock(&self, token: &str, paths: &[&str]) -> (StatusCode, Value) {
        let body = json!({"agent": "a", "session": "s", "paths": paths, "reason": "work"});
        self.post(token, "locks", body).await
    }

    async fn connect(&self, token: &str, agent: &str) -> Socket {
        let url = format!("{}?agent={agent}&session=s", self.url("live")).replace("http", "ws");
        let mut req = url.into_client_request().unwrap();
        let auth = format!("Bearer {token}").parse().unwrap();
        req.headers_mut().insert("authorization", auth);
        tokio_tungstenite::connect_async(req).await.unwrap().0
    }
}

/// The next JSON message, skipping pings. None when the server closed the connection.
async fn next(ws: &mut Socket) -> Option<Value> {
    let read = async {
        loop {
            match ws.next().await? {
                Ok(Message::Text(t)) => return serde_json::from_str(t.as_str()).ok(),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("no live message within 5 s")
}

#[tokio::test]
async fn only_members_with_a_valid_token_get_in() {
    let s = start().await;
    let (status, body) = s.get("wrong", "state").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["ok"], false);
    let bare = s.http.get(s.url("state")).send().await.unwrap();
    assert_eq!(bare.status(), StatusCode::UNAUTHORIZED);

    for path in ["state", "events"] {
        assert_eq!(s.get(&s.mallory, path).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(s.lock(&s.mallory, &["a"]).await.0, StatusCode::NOT_FOUND);
    let body = json!({"agent": "a", "session": "s", "all": true});
    let (status, _) = s.post(&s.mallory, "locks/release", body).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = json!({"agent": "a", "session": "s", "type": "plan", "text": "x"});
    let (status, _) = s.post(&s.mallory, "events", body).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = s.get(&s.alice, "state").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["locks"], json!([]));
}

#[tokio::test]
async fn lock_conflict_and_release() {
    let s = start().await;
    assert_eq!(s.lock(&s.alice, &["src"]).await.0, StatusCode::OK);
    let (status, body) = s.lock(&s.bob, &["docs", "./src/a.py"]).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["conflicts"][0]["user"], "alice");
    assert_eq!(body["conflicts"][0]["path"], "src");

    let body = json!({"agent": "a", "session": "s", "all": true});
    let (_, body) = s.post(&s.alice, "locks/release", body).await;
    assert_eq!(body["released"], json!(["src"]));
    assert_eq!(s.lock(&s.bob, &["src/a.py"]).await.0, StatusCode::OK);
}

#[tokio::test]
async fn simultaneous_locks_have_one_winner() {
    let s = start().await;
    for round in 0..20 {
        let path = format!("file{round}");
        let paths = [path.as_str()];
        let (a, b) = tokio::join!(s.lock(&s.alice, &paths), s.lock(&s.bob, &paths));
        let mut got = [a.0, b.0];
        got.sort();
        assert_eq!(got, [StatusCode::OK, StatusCode::CONFLICT]);
    }
}

#[tokio::test]
async fn bad_input_is_refused_as_json() {
    let s = start().await;
    let who = |extra: Value| {
        let mut v = json!({"agent": "a", "session": "s"});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    for (path, body) in [
        ("locks", who(json!({"paths": []}))),
        ("locks", who(json!({"paths": ["../x"]}))),
        ("locks", who(json!({"paths": ["a"], "ttl_minutes": 0}))),
        (
            "locks",
            who(json!({"paths": ["a"], "reason": "x".repeat(5000)})),
        ),
        (
            "locks",
            json!({"agent": "", "session": "s", "paths": ["a"]}),
        ),
        ("locks/release", who(json!({}))),
        ("locks/release", who(json!({"all": true, "paths": ["a"]}))),
        ("events", who(json!({"type": "plan", "text": " "}))),
        ("events", who(json!({"type": "lock", "text": "fake lock"}))),
        ("events", who(json!({"type": "git", "text": "no action"}))),
        (
            "events",
            who(json!({"type": "contact", "text": "no recipient"})),
        ),
    ] {
        let (status, reply) = s.post(&s.alice, path, body.clone()).await;
        assert!(status.is_client_error(), "{path} accepted {body}");
        assert!(reply["error"].is_string());
    }
    let (_, body) = s.get(&s.alice, "events").await;
    assert_eq!(body["events"], json!([]));
}

#[tokio::test]
async fn live_events_reach_the_lobby_once_and_in_order() {
    let s = start().await;
    let mut ws = s.connect(&s.bob, "bob-agent").await;
    let hello = next(&mut ws).await.unwrap();
    assert_eq!(hello["kind"], "presence");
    assert_eq!(hello["online"][0]["agent"], "bob-agent");

    s.lock(&s.alice, &["src"]).await;
    let msg = json!({
        "agent": "a", "session": "s", "type": "contact", "text": "can I have src?",
        "client_id": "c-1", "details": {"to": "bob-agent", "kind": "request"}
    });
    let (_, first) = s.post(&s.alice, "events", msg.clone()).await;
    let (_, again) = s.post(&s.alice, "events", msg).await;
    assert_eq!(
        (&first["new"], &again["new"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(first["event_id"], again["event_id"]);
    let body = json!({"agent": "a", "session": "s", "all": true});
    s.post(&s.alice, "locks/release", body).await;

    let mut live = Vec::new();
    for _ in 0..3 {
        let m = next(&mut ws).await.unwrap();
        assert_eq!(m["kind"], "event");
        live.push(m["event"].clone());
    }
    let types: Vec<_> = live.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["lock", "contact", "release"]);
    assert_eq!(live[1]["to"], "bob-agent");
    // what was sent live is exactly what is stored
    let (_, stored) = s.get(&s.bob, "events?after=0").await;
    assert_eq!(stored["events"], json!(live));
    let after = format!("events?after={}", live[1]["id"]);
    let (_, rest) = s.get(&s.bob, &after).await;
    assert_eq!(rest["events"], json!([live[2]]));
}

#[tokio::test]
async fn lobby_closes_when_the_last_one_leaves() {
    let s = start().await;
    let mut alice = s.connect(&s.alice, "one").await;
    let hello = next(&mut alice).await.unwrap();
    assert_eq!(hello["online"].as_array().unwrap().len(), 1);
    let mut bob = s.connect(&s.bob, "two").await;
    let hello = next(&mut bob).await.unwrap();
    assert_eq!(hello["online"].as_array().unwrap().len(), 2);
    let joined = next(&mut alice).await.unwrap();
    assert_eq!(
        (&joined["kind"], &joined["who"]["agent"]),
        (&json!("joined"), &json!("two"))
    );
    assert_eq!(s.state.lobby_count(), 1);
    drop(bob);
    let left = next(&mut alice).await.unwrap();
    assert_eq!(left, json!({"kind": "left", "conn": joined["who"]["conn"]}));
    alice.close(None).await.unwrap();
    for _ in 0..50 {
        if s.state.lobby_count() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the lobby is still open");
}

#[tokio::test]
async fn revoking_a_pc_closes_its_live_connection() {
    let s = start().await;
    let mut ws = s.connect(&s.bob, "bob-agent").await;
    next(&mut ws).await.unwrap();
    assert!(s.admin.revoke_pc(s.bob_pc, 2).unwrap());
    assert!(next(&mut ws).await.is_none(), "still connected");
    assert_eq!(s.get(&s.bob, "state").await.0, StatusCode::UNAUTHORIZED);
}

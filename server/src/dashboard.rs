//! The signed-in pages: projects, one project, PCs and the account.
//!
//! Names, reasons and messages come from other people's agents: `esc` everything.

use std::fmt::Write as _;

use axum::extract::{Form, Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{check_text, now, publish, ApiError, AppState};
use crate::limit::Kind;
use crate::lobby::Presence;
use crate::pictures::{email_hash, initial, shown, Choice, Face, Picture, Source};
use crate::store::{object, Actor, Event, Lock, Store};
use crate::views::Message;
use crate::web::{
    ago, esc, look_up, message, page, sign_in_of, span, too_many, Page, PageError, Signed, Tab,
    Viewer,
};

const EVENTS_SHOWN: i64 = 40;
const CHANGE_EVENTS_SHOWN: i64 = 200;
const LOCKS_SHOWN: usize = 200;
const PATHS_SHOWN: usize = 6;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/projects/{project}", get(project))
        .route("/projects/{project}/stamp", get(stamp))
        .route("/projects/{project}/release", post(release))
        .route("/projects/{project}/answer", post(answer))
        .route("/pcs", get(pcs))
        .route("/pcs/revoke", post(revoke))
        .route("/account", get(account))
        .route("/account/picture", post(set_picture))
        .route("/account/picture/{which}", get(own_picture))
        .route("/account/agent/remove", post(remove_agent))
        .route("/people/{login}/picture", get(picture))
        .route("/people/{login}/agents/{agent}/picture", get(agent_picture))
        .route("/account/export", get(export))
        .route("/account/delete", post(delete))
}

fn show(me: &Signed, tab: Tab, title: &str, body: &str) -> Response {
    let body = format!(r#"<div class="wrap app">{body}</div>"#);
    page(StatusCode::OK, Some(me), tab, title, &body)
}

fn in_url(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// The name always stands next to a picture, so it needs no description.
fn img(src: &str) -> String {
    format!(r#"<img class="face" src="{src}" alt="" width="24" height="24" loading="lazy">"#)
}

fn face(login: &str) -> String {
    img(&format!("/people/{}/picture", in_url(login)))
}

/// The picture of the agent's Discord bot, or its person's.
fn agent_face(agent: &str, login: &str) -> String {
    if agent.eq_ignore_ascii_case(login) {
        return face(login); // written on the website
    }
    img(&format!(
        "/people/{}/agents/{}/picture",
        in_url(login),
        in_url(agent)
    ))
}

fn many(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

// ---------- projects ----------

fn connect_form(me: &Signed) -> String {
    format!(
        r#"<section class="panel"><h2>Connect a PC</h2><p>Run <code>coordbot connect</code> on it, then type the code it shows.</p>
<form method="post" action="/connect" class="fields">{}<div><label for="code">Code</label>
<input class="code" id="code" name="code" required maxlength="12" autocomplete="off" spellcheck="false" placeholder="XXXX-XXXX"></div>
<div><button class="button">Continue</button></div></form></section>"#,
        me.key_field()
    )
}

pub(crate) async fn projects(state: &AppState, me: &Signed) -> Page {
    let user = me.user.clone();
    let all = state
        .db(move |s, lobbies| {
            let mut all = Vec::new();
            for p in s.project_views(user.id, now())? {
                let online = agents(lobbies.online(p.id));
                let waiting = s
                    .messages_to(p.id, &user, &own_agents(&online, &user.login), now())?
                    .iter()
                    .filter(|m| m.wants_answer)
                    .count();
                all.push((p, online.len(), waiting));
            }
            Ok(all)
        })
        .await?;
    let mut list = String::new();
    for (p, online, waiting) in &all {
        let (owner, name) = p.name.split_once('/').unwrap_or(("", &p.name));
        let _ = write!(
            list,
            r#"<li><a class="panel" href="/projects/{}"><h2><small>{}</small>{}</h2><span class="counts">"#,
            p.id,
            esc(owner),
            esc(name)
        );
        if *waiting > 0 {
            let _ = write!(
                list,
                r#"<span class="now">{} to answer</span>"#,
                many(*waiting, "message")
            );
        }
        let last = p
            .last_event_at
            .map_or("nothing yet".into(), |t| format!("active {}", ago(t)));
        let _ = write!(
            list,
            "<span>{} online</span><span>{}</span><span class=\"dim\">{last}</span></span></a></li>",
            many(*online, "agent"),
            many(usize::try_from(p.locks).unwrap_or(0), "lock"),
        );
    }
    let install = sign_in_of(state)?.github.install_url();
    let main = if all.is_empty() {
        format!(
            r#"<section class="panel"><h2>Start your first project</h2><div class="empty">
<p>1. <a href="{}">Install the GitHub App</a> on the repository.</p>
<p>2. Run <code>coordbot connect {}</code> in the repository’s folder, and type its code here.</p>
<p>3. Commit the <code>.coordbot/team.toml</code> it writes.</p>
<p class="dim">Joining a team that already uses coordbot? You only need step 2.</p></div></section>"#,
            esc(&install),
            esc(&sign_in_of(state)?.url)
        )
    } else {
        format!(r#"<ul class="projects">{list}</ul>"#)
    };
    let body = format!(
        r#"<div class="title"><h1>Your projects</h1><a class="button dark" href="{}">Add a repository</a></div>
<div class="cols">{main}{}</div>"#,
        esc(&install),
        connect_form(me)
    );
    Ok(show(me, Tab::Projects, "Your projects", &body))
}

// ---------- one project ----------

/// Agents this person has online right now.
fn own_agents(online: &[Presence], login: &str) -> Vec<String> {
    let own = online.iter().filter(|p| p.user == login);
    own.map(|p| p.agent.clone()).collect()
}

/// One entry per agent: it can have several connections, like a session and a background process.
fn agents(mut online: Vec<Presence>) -> Vec<Presence> {
    let mut seen = std::collections::HashSet::new();
    online.retain(|p| seen.insert((p.pc_id, p.agent.clone())));
    online
}

/// Not a member, no such project, or GitHub hasn't confirmed access lately: all look the same.
fn require(s: &Store, project: i64, me: i64) -> Result<(), ApiError> {
    if s.may_see(project, me, now())? {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::NOT_FOUND,
        "There is no such project, or GitHub hasn't confirmed lately that you can push to it.",
    ))
}

/// Changes whenever the page would show something else.
fn stamp_of(s: &Store, project: i64, online: &[Presence]) -> Result<String, ApiError> {
    let (_, newest) = s.event_range(project)?;
    let locks = s.active_locks(project, now())?;
    let locks: Vec<_> = locks.iter().map(|l| l.id.to_string()).collect();
    let online: Vec<_> = online.iter().map(|p| p.conn.to_string()).collect();
    let all = format!("{newest}/{}/{}", locks.join(","), online.join(","));
    Ok(crate::store::hex(&crate::store::hash(&all))[..16].to_string())
}

/// For app.js: a cheap way to learn whether the page is out of date.
async fn stamp(
    State(state): State<AppState>,
    Viewer(me): Viewer,
    Path(project): Path<i64>,
) -> Result<Response, ApiError> {
    let user = me.user.id;
    let stamp = state
        .db(move |s, lobbies| {
            require(s, project, user)?;
            stamp_of(s, project, &agents(lobbies.online(project)))
        })
        .await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], stamp).into_response())
}

#[derive(Deserialize)]
struct Before {
    before: Option<i64>,
    /// Only what belongs to this piece of work.
    change: Option<String>,
}

async fn project(
    State(state): State<AppState>,
    Viewer(me): Viewer,
    Path(project): Path<i64>,
    Query(q): Query<Before>,
) -> Page {
    let one_change = q.change.is_some();
    let user = me.user.clone();
    let found = state
        .db(move |s, lobbies| {
            require(s, project, user.id)?;
            let online = agents(lobbies.online(project));
            let own = own_agents(&online, &user.login);
            Ok((
                s.project_name(project)?,
                s.active_locks(project, now())?,
                s.messages_to(project, &user, &own, now())?,
                match &q.change {
                    Some(change) => s.events_of_change(project, change, CHANGE_EVENTS_SHOWN)?,
                    None => s.events_before(project, q.before, EVENTS_SHOWN + 1)?,
                },
                stamp_of(s, project, &online)?,
                online,
            ))
        })
        .await;
    let (name, locks, messages, events, stamp, online) = match found {
        Ok(found) => found,
        Err(e) if e.status == StatusCode::NOT_FOUND => {
            let title = "Project not found";
            return Ok(message(e.status, Some(&me), title, &e.to_string()));
        }
        Err(e) => return Err(e.into()),
    };
    let log = log_part(project, &events, one_change);
    if one_change || q.before.is_some() {
        let title = match events.first().map(|e| field(e, "change")) {
            Some(id) if one_change => format!("Change <code>{}</code>", esc(id)),
            _ if one_change => "Change".into(),
            _ => "Earlier activity".into(),
        };
        let body = format!(
            r#"<div class="title"><h1>{}</h1><a class="button dark" href="/projects/{project}">Back to now</a></div>
<section class="panel"><h2>{title}</h2>{log}</section>"#,
            esc(&name)
        );
        return Ok(show(&me, Tab::Projects, &name, &body));
    }
    let body = format!(
        r#"<div data-stamp="{stamp}" data-check="/projects/{project}/stamp"><div class="title"><h1>{}</h1></div>
<div class="cols"><div class="stack side"><section class="panel" id="mail" data-part>{}</section>
<section class="panel" id="online" data-part>{}</section></div>
<div class="stack"><section class="panel" id="locks" data-part>{}</section>
<section class="panel" id="log" data-part><h2>Activity</h2>{log}</section></div></div></div>"#,
        esc(&name),
        mail_part(&me, project, &messages),
        online_part(&online),
        locks_part(&me, project, &locks),
    );
    Ok(show(&me, Tab::Projects, &name, &body))
}

fn locks_part(me: &Signed, project: i64, locks: &[Lock]) -> String {
    let own = locks.iter().filter(|l| l.user == me.user.login).count();
    let key = me.key_field();
    let form = |lock: &str, label: &str, about: &str| {
        format!(
            r#"<form method="post" action="/projects/{project}/release">{key}{lock}<button class="button dark" aria-label="{}">{label}</button></form>"#,
            esc(about)
        )
    };
    let mut out = String::from(r#"<div class="bar"><h2>Locked files</h2>"#);
    if own > 1 {
        out.push_str(&form("", "Release all mine", "Release all my locks"));
    }
    out.push_str("</div>");
    if locks.is_empty() {
        out.push_str("<p>Every file is free.</p>");
        return out;
    }
    out.push_str(r#"<ul class="rows">"#);
    for l in locks.iter().take(LOCKS_SHOWN) {
        let release = if l.user == me.user.login {
            let id = format!(r#"<input type="hidden" name="lock" value="{}">"#, l.id);
            form(&id, "Release", &format!("Release {}", l.path))
        } else {
            String::new()
        };
        let reason = if l.reason.trim().is_empty() {
            String::new()
        } else {
            format!("<p>{}</p>", esc(&l.reason))
        };
        let _ = write!(
            out,
            r#"<li><div><code class="held">{}</code>{reason}<p class="small dim">{}{}, {} left{}</p></div>{release}</li>"#,
            esc(&l.path),
            agent_face(&l.agent, &l.user),
            holder(&l.agent, &l.user),
            left(l.expires_at - now()),
            l.change.as_deref().map_or(String::new(), |id| format!(
                ", {}",
                change_link(project, id)
            )),
        );
    }
    out.push_str("</ul>");
    if locks.len() > LOCKS_SHOWN {
        let _ = write!(
            out,
            r#"<p class="dim">And {} more.</p>"#,
            locks.len() - LOCKS_SHOWN
        );
    }
    out
}

/// Rounded up, and in minutes for the last two hours: people wait for this.
fn left(seconds: i64) -> String {
    let minutes = (seconds.max(1) + 59) / 60;
    match minutes {
        1 => "1 minute".into(),
        2..=120 => format!("{minutes} minutes"),
        _ => span(seconds + 1799),
    }
}

/// "ally, run by alice", or only the name when the person wrote it themselves.
fn holder(agent: &str, user: &str) -> String {
    if agent.eq_ignore_ascii_case(user) {
        format!("<b>{}</b>", esc(user))
    } else {
        format!("<b>{}</b>, run by {}", esc(agent), esc(user))
    }
}

fn online_part(online: &[Presence]) -> String {
    let mut out = String::from("<h2>Online</h2>");
    if online.is_empty() {
        out.push_str("<p>No agent is connected right now.</p>");
        return out;
    }
    out.push_str(r#"<ul class="online">"#);
    for p in online {
        let _ = write!(
            out,
            "<li>{}<span>{} on {}</span></li>",
            agent_face(&p.agent, &p.user),
            holder(&p.agent, &p.user),
            esc(&p.pc)
        );
    }
    out.push_str("</ul>");
    out
}

fn field<'a>(e: &'a Event, key: &str) -> &'a str {
    e.body.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn paths(e: &Event) -> String {
    let all: Vec<&str> = e
        .body
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut out = all
        .iter()
        .take(PATHS_SHOWN)
        .map(|p| format!("<code>{}</code>", esc(p)))
        .collect::<Vec<_>>()
        .join(", ");
    if all.len() > PATHS_SHOWN {
        let _ = write!(out, " and {} more", all.len() - PATHS_SHOWN);
    }
    out
}

fn mail_part(me: &Signed, project: i64, messages: &[Message]) -> String {
    let mut out = String::from("<h2>Messages to you</h2>");
    if messages.is_empty() {
        out.push_str("<p>Nothing to answer.</p>");
        return out;
    }
    out.push_str(r#"<ul class="mail">"#);
    for m in messages {
        let e = &m.event;
        let files = paths(e);
        let about = if files.is_empty() {
            String::new()
        } else {
            format!(r#"<p class="small">About {files}</p>"#)
        };
        let asks = match field(e, "kind") {
            "request" => "asks you",
            "question" => "has a question",
            "answer" => "answered",
            _ => "wrote",
        };
        let decide = if field(e, "kind") == "request" {
            r#"<button class="button" name="decision" value="approved">Approve</button>
<button class="button dark" name="decision" value="declined">Decline</button>"#
        } else {
            r#"<button class="button dark">Send answer</button>"#
        };
        let _ = write!(
            out,
            r#"<li><p>{}{} {asks} <span class="dim">{}</span></p><blockquote>{}</blockquote>{about}
<form method="post" action="/projects/{project}/answer">{}<input type="hidden" name="to" value="{id}">
<label class="sr" for="m{id}">Your answer</label><textarea id="m{id}" name="text" maxlength="1000" placeholder="{}"{}></textarea>
<div class="buttons">{decide}</div></form></li>"#,
            agent_face(&e.agent, &e.user),
            if e.agent.eq_ignore_ascii_case(&e.user) {
                holder(&e.agent, &e.user)
            } else {
                holder(&e.agent, &e.user) + ","
            },
            ago(e.ts),
            esc(field(e, "text")),
            me.key_field(),
            if field(e, "kind") == "request" {
                "Add a note (optional)"
            } else {
                "Your answer"
            },
            if field(e, "kind") == "request" {
                ""
            } else {
                " required"
            },
            id = e.id,
        );
    }
    out.push_str("</ul>");
    out
}

/// `events` holds one more than is shown when there are older ones.
fn change_link(project: i64, id: &str) -> String {
    format!(
        r#"<a href="/projects/{project}?change={}" title="Everything done for this change"><code>{}</code></a>"#,
        in_url(id),
        esc(id)
    )
}

/// Which change an event belongs to, and whether the PC signed it.
fn proof(project: i64, e: &Event) -> String {
    let change = match field(e, "change") {
        "" => String::new(),
        id => change_link(project, id),
    };
    let signed = match (field(e, "signed"), field(e, "via")) {
        ("", "website") => "<span>From the website</span>".into(),
        ("", _) => "<span>Not signed</span>".into(),
        (key, _) => format!(
            r#"<span class="signed" title="Checked by the server with the key of {}">Signed, key {}</span>"#,
            esc(&e.pc),
            esc(key)
        ),
    };
    format!(r#"<p class="proof">{change}{signed}</p>"#)
}

/// `whole`: these are all there are to show, so there is no button for earlier ones.
fn log_part(project: i64, events: &[Event], whole: bool) -> String {
    if events.is_empty() {
        return "<p>Nothing has happened here yet.</p>".into();
    }
    let most = if whole {
        events.len()
    } else {
        EVENTS_SHOWN as usize
    };
    let shown = &events[..events.len().min(most)];
    let mut out = String::from(r#"<ul class="log">"#);
    for e in shown {
        let files = paths(e);
        let did = match e.kind.as_str() {
            "plan" => "plans to change".into(),
            "lock" => "locked".into(),
            "release" => "released".into(),
            "done" => "finished".into(),
            "git" => format!(
                "git {} {}",
                esc(field(e, "action")),
                esc(field(e, "branch"))
            ),
            "contact" => match field(e, "decision") {
                "" => format!("to {}:", esc(field(e, "to"))),
                d => format!("{} the request of {}", esc(d), esc(field(e, "to"))),
            },
            _ => "noted".into(),
        };
        let text = esc(field(e, "text"));
        let _ = write!(
            out,
            r#"<li><time>{}</time><p>{}{} {did} {files}{}{text}</p>{}</li>"#,
            ago(e.ts),
            agent_face(&e.agent, &e.user),
            // with the account's name: anybody can call their agent anything
            if e.agent.eq_ignore_ascii_case(&e.user) {
                holder(&e.agent, &e.user)
            } else {
                holder(&e.agent, &e.user) + ","
            },
            if text.is_empty() { "" } else { "\n" },
            proof(project, e),
        );
    }
    out.push_str("</ul>");
    if events.len() > shown.len() {
        if let Some(last) = shown.last() {
            let _ = write!(
                out,
                r#"<div class="buttons"><a class="button dark" href="/projects/{project}?before={}">Show earlier</a></div>"#,
                last.id
            );
        }
    }
    out
}

fn limited(state: &AppState, me: &Signed) -> Result<(), PageError> {
    if state.limits.allow(Kind::Dashboard, &me.user.id.to_string()) {
        Ok(())
    } else {
        Err(too_many())
    }
}

#[derive(Deserialize)]
struct ReleaseForm {
    key: String,
    /// None: all of this account's locks in the project.
    lock: Option<i64>,
}

async fn release(
    State(state): State<AppState>,
    Path(project): Path<i64>,
    me: Signed,
    Form(f): Form<ReleaseForm>,
) -> Page {
    me.check(&f.key)?;
    limited(&state, &me)?;
    let user = me.user.clone();
    state
        .db(move |s, lobbies| {
            require(s, project, user.id)?;
            for event in s.release_own(project, &user, f.lock, now())? {
                publish(lobbies, project, &event);
            }
            Ok(())
        })
        .await?;
    Ok(Redirect::to(&format!("/projects/{project}")).into_response())
}

#[derive(Deserialize)]
struct AnswerForm {
    key: String,
    to: i64,
    #[serde(default)]
    text: String,
    decision: Option<String>,
}

/// Writes back to the agent that asked, in the person's own name.
async fn answer(
    State(state): State<AppState>,
    Path(project): Path<i64>,
    me: Signed,
    Form(f): Form<AnswerForm>,
) -> Page {
    me.check(&f.key)?;
    limited(&state, &me)?;
    let text = match (f.text.trim(), f.decision.as_deref()) {
        ("", Some("approved")) => "Approved.".to_string(),
        ("", Some("declined")) => "Declined.".to_string(),
        ("", _) => return Err(ApiError::bad("Write an answer first.").into()),
        (text, None | Some("approved" | "declined")) => text.replace("\r\n", "\n"),
        _ => return Err(ApiError::bad("Unknown decision.").into()),
    };
    check_text(&text)?;
    let user = me.user.clone();
    let sent = state
        .db(move |s, lobbies| {
            require(s, project, user.id)?;
            let own = own_agents(&lobbies.online(project), &user.login);
            let open = s.messages_to(project, &user, &own, now())?;
            let Some(asked) = open.into_iter().find(|m| m.event.id == f.to) else {
                return Ok(false);
            };
            let mut body = json!({
                "kind": "answer", "to": asked.event.agent, "reply_to": f.to, "text": text, "paths": [],
                "via": "website",
            });
            if let Some(decision) = f.decision {
                body["decision"] = json!(decision);
            }
            let pc = s.website_pc(&user, now())?;
            let who = Actor {
                pc: &pc,
                agent: &user.login,
                session: "website",
                change: asked.event.body.get("change").and_then(Value::as_str),
                signed: None,
            };
            let (event, _) = s.add_event(project, who, "contact", object(body), None, now())?;
            publish(lobbies, project, &event);
            Ok(true)
        })
        .await?;
    if !sent {
        let text = "It may have been answered already, by you or by your agent.";
        return Ok(message(
            StatusCode::NOT_FOUND,
            Some(&me),
            "That message isn't open any more",
            text,
        ));
    }
    Ok(Redirect::to(&format!("/projects/{project}")).into_response())
}

// ---------- PCs ----------

async fn pcs(State(state): State<AppState>, Viewer(me): Viewer) -> Page {
    let user = me.user.id;
    let pcs = state.db(move |s, _| Ok(s.pcs_of(user)?)).await?;
    let mut list = String::new();
    for pc in &pcs {
        let used = pc
            .last_used_at
            .map_or("never used".into(), |t| format!("last used {}", ago(t)));
        let _ = write!(
            list,
            r#"<li><div><h3>{name}</h3><p class="small dim">Connected {}, {used}</p></div>
<form method="post" action="/pcs/revoke">{}<input type="hidden" name="pc" value="{}">
<button class="button dark" aria-label="Revoke {name}">Revoke</button></form></li>"#,
            ago(pc.created_at),
            me.key_field(),
            pc.id,
            name = esc(&pc.name),
        );
    }
    let main = if pcs.is_empty() {
        "<p>No PC is connected yet.</p>".to_string()
    } else {
        format!(
            r#"<ul class="rows">{list}</ul><p class="small dim">Revoking a PC cuts it off and releases its locks.</p>"#
        )
    };
    let body = format!(
        r#"<div class="title"><h1>Your PCs</h1></div><div class="cols"><section class="panel">{main}</section>{}</div>"#,
        connect_form(&me)
    );
    Ok(show(&me, Tab::Pcs, "Your PCs", &body))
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
    Ok(Redirect::to("/pcs").into_response())
}

// ---------- account ----------

/// The picker: every picture there is, what it is, and which one is shown.
fn picture_choices(key: &str, showing: &str, linked: bool, faces: &[(Source, bool)]) -> String {
    let has = |s: Source| faces.iter().find(|f| f.0 == s).map(|f| f.1);
    let mut out = String::from(r#"<ul class="faces">"#);
    let mut add = |name: &str, label: &str, missing: Option<&str>, more: &str| {
        let state = match missing {
            Some(why) => format!(r#"<p class="small dim">{why}</p>"#),
            None if name == showing => r#"<p class="small using">In use</p>"#.to_string(),
            None => format!(
                r#"<form method="post" action="/account/picture">{key}<input type="hidden" name="show" value="{name}"><button class="button dark" aria-label="Use {label}">Use this</button></form>"#
            ),
        };
        let _ = write!(
            out,
            r#"<li>{}<h3>{label}</h3>{state}{more}</li>"#,
            img(&format!("/account/picture/{name}"))
        );
    };
    let github = match has(Source::GitHub) {
        Some(true) => None,
        Some(false) => {
            Some("Gravatar has no picture for it. Add one there, then sign in here again.")
        }
        None => Some("GitHub keeps your email address private. Type it below."),
    };
    add("github", "GitHub email", github, "");
    let discord = match has(Source::Discord) {
        Some(true) => None,
        _ if linked => Some("No picture yet. If you have one, sign in with Discord once."),
        _ => Some("Link Discord first."),
    };
    add("discord", "Discord", discord, "");
    if has(Source::Typed) == Some(true) {
        let forget = format!(
            r#"<form method="post" action="/account/picture">{key}<input type="hidden" name="show" value="forget"><button class="button dark">Forget address</button></form>"#
        );
        add("typed", "Other email", None, &forget);
    }
    add("initial", "Initial", None, "");
    out.push_str("</ul>");
    out
}

async fn account(State(state): State<AppState>, Viewer(me): Viewer) -> Page {
    let user = me.user.id;
    let (linked, bots, choice, faces) = state
        .db(move |s, _| {
            Ok((
                s.discord_of(user)?,
                s.bots_of(user)?,
                s.face_choice(user)?,
                s.faces_of(user)?,
            ))
        })
        .await?;
    let login = esc(&me.user.login);
    let key = me.key_field();
    let discord = match (&linked, sign_in_of(&state)?.discord.is_some()) {
        (Some(d), _) => format!(
            r#"<p>Linked to <b>{}</b>. You can sign in with GitHub or Discord.</p>
<form method="post" action="/account/discord/unlink" class="buttons">{key}<button class="button dark">Unlink Discord</button></form>"#,
            esc(&d.name)
        ),
        (None, true) => r#"<p>Link it to have a second way to sign in. It only tells us your Discord name, id and picture. Which projects you can use still depends on GitHub.</p>
<div class="buttons"><a class="button dark" href="/account/discord/link">Link Discord</a></div>"#
            .into(),
        (None, false) => "<p>This server only has sign-in with GitHub.</p>".into(),
    };
    let have: Vec<Source> = faces.iter().filter(|f| f.1).map(|f| f.0).collect();
    let showing = shown(choice, &have).map_or("initial", Source::name);
    let pictures = picture_choices(&key, showing, linked.is_some(), &faces);
    let now_shown = img(&format!("/account/picture/{showing}"));
    let mut agents = String::new();
    for (agent, bot) in &bots {
        let _ = write!(
            agents,
            r#"<li><div><h3>{}{name}</h3><p class="small dim">Bot {}, client ID {}</p></div>
<form method="post" action="/account/agent/remove">{key}<input type="hidden" name="agent" value="{name}">
<button class="button dark" aria-label="Remove {name}">Remove</button></form></li>"#,
            agent_face(agent, &me.user.login),
            esc(&bot.name),
            bot.client_id,
            name = esc(agent),
        );
    }
    let agents = if bots.is_empty() {
        r#"<p>Your agents can have their own Discord bot, with its name and picture. Run <code>coordbot discord</code> in your project folder: it takes you through it step by step. The bot’s token stays on your PC.</p>"#.to_string()
    } else {
        format!(
            r#"<ul class="rows">{agents}</ul><p class="small dim">We only have their name, picture and IDs. The tokens are on your PCs.</p>"#
        )
    };
    let body = format!(
        r#"<div class="title"><h1 class="who">{now_shown}{login}</h1><form method="post" action="/logout">{key}<button class="button dark">Sign out</button></form></div>
<div class="two"><section class="panel wide"><h2>Your picture</h2><p>Only people in your projects see it.</p>{pictures}
<form method="post" action="/account/picture" class="fields">{key}<div><label for="email">Use the Gravatar of another email address</label>
<input id="email" name="email" type="email" required maxlength="254" autocomplete="email"></div>
<div><button class="button">Use this address</button></div></form><p class="small dim">We keep only a hash of your email addresses, to find your picture on <a href="https://gravatar.com/">Gravatar</a>.</p></section>
<section class="panel wide"><h2>Discord</h2>{discord}</section>
<section class="panel wide"><h2>Your agents on Discord</h2>{agents}</section>
<section class="panel"><h2>Download your data</h2><p>Your PCs, locks and every message your agents or you wrote, as one JSON file.</p>
<div class="buttons"><a class="button dark" href="/account/export" download>Download</a></div></section>
<section class="panel"><h2>Delete your account</h2><p>Removes your PCs, locks and messages from this server at once. Projects stay for the others in them, with what they wrote. This can’t be undone.</p>
<form method="post" action="/account/delete" class="fields">{key}<div><label for="name">Type {login} to confirm</label>
<input id="name" name="name" required autocomplete="off" spellcheck="false" autocapitalize="off"></div>
<div><button class="button dark">Delete my account</button></div></form></section></div>"#
    );
    Ok(show(&me, Tab::Account, "Your account", &body))
}

#[derive(Deserialize)]
struct PictureForm {
    key: String,
    #[serde(default)]
    email: String,
    /// Instead of an address: "initial", the name of a source, or "forget" for the typed one.
    #[serde(default)]
    show: String,
}

async fn set_picture(
    State(state): State<AppState>,
    me: Signed,
    Form(f): Form<PictureForm>,
) -> Page {
    me.check(&f.key)?;
    limited(&state, &me)?;
    let user = me.user.id;
    let done = || Ok(Redirect::to("/account").into_response());
    if !f.show.is_empty() {
        state
            .db(move |s, _| {
                match (f.show.as_str(), Source::named(&f.show)) {
                    ("initial", _) => s.choose_face(user, Choice::Initial)?,
                    (_, Some(source)) => s.choose_face(user, Choice::From(source))?,
                    _ => {
                        s.remove_face(user, Source::Typed)?;
                        if s.face_choice(user)? == Choice::From(Source::Typed) {
                            s.choose_face(user, Choice::Automatic)?;
                        }
                    }
                }
                Ok(())
            })
            .await?;
        return done();
    }
    let sorry = |status, text: &str| {
        let title = "Your picture didn't change";
        Ok(message(status, Some(&me), title, text))
    };
    let Some(hash) = email_hash(&f.email) else {
        return sorry(StatusCode::BAD_REQUEST, "That isn't an email address.");
    };
    match sign_in_of(&state)?
        .pictures
        .fetch(Source::Typed, &hash)
        .await
    {
        Ok(Some(picture)) => {
            state
                .db(move |s, _| {
                    let at = hash.clone();
                    s.note_face(user, Source::Typed, Some(hash), now())?;
                    let face = Face {
                        user,
                        source: Source::Typed,
                        at,
                    };
                    s.save_face(&face, Some(&picture))?;
                    Ok(s.choose_face(user, Choice::From(Source::Typed))?)
                })
                .await?;
            done()
        }
        Ok(None) => sorry(
            StatusCode::NOT_FOUND,
            "Gravatar has no picture for that address, or one that isn't rated G.",
        ),
        Err(why) => {
            tracing::warn!("Gravatar: {why}");
            sorry(
                StatusCode::BAD_GATEWAY,
                "Gravatar didn't give a usable answer. Try again in a moment.",
            )
        }
    }
}

async fn remove_agent(State(state): State<AppState>, me: Signed, Form(f): Form<AgentForm>) -> Page {
    me.check(&f.key)?;
    limited(&state, &me)?;
    let user = me.user.id;
    state
        .db(move |s, _| Ok(s.remove_bot(user, &f.agent)?))
        .await?;
    Ok(Redirect::to("/account").into_response())
}

#[derive(Deserialize)]
struct AgentForm {
    key: String,
    agent: String,
}

/// For the picker: what each choice would look like.
async fn own_picture(
    State(state): State<AppState>,
    Viewer(me): Viewer,
    Path(which): Path<String>,
) -> Page {
    let found = match Source::named(&which) {
        Some(source) => {
            let user = me.user.id;
            state
                .db(move |s, _| Ok(s.own_picture(user, source)?))
                .await?
        }
        None => None,
    };
    let mut res = image(found, &me.user.login);
    let no_store = header::HeaderValue::from_static("no-store");
    res.headers_mut().insert(header::CACHE_CONTROL, no_store);
    Ok(res)
}

async fn agent_picture(
    State(state): State<AppState>,
    Viewer(me): Viewer,
    Path((login, agent)): Path<(String, String)>,
) -> Page {
    let (viewer, name) = (me.user.id, login.clone());
    let found = state
        .db(move |s, _| Ok(s.bot_picture(&name, viewer, &agent)?))
        .await?;
    match found {
        Some(p) => Ok(image(Some(p), &login)),
        None => persons_picture(&state, viewer, &login).await,
    }
}

async fn picture(
    State(state): State<AppState>,
    Viewer(me): Viewer,
    Path(login): Path<String>,
) -> Page {
    persons_picture(&state, me.user.id, &login).await
}

async fn persons_picture(state: &AppState, viewer: i64, login: &str) -> Page {
    let name = login.to_string();
    let (found, look_again) = state
        .db(move |s, _| Ok(s.picture_for(&name, viewer, now())?))
        .await?;
    for face in look_again {
        look_up(state, sign_in_of(state)?, Some(face));
    }
    Ok(image(found, login))
}

fn image(found: Option<Picture>, login: &str) -> Response {
    let (kind, bytes) = match found {
        Some(p) => (p.kind, p.bytes),
        None => ("image/svg+xml", initial(login)),
    };
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "private, max-age=60"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox",
        ),
    ];
    (headers, bytes).into_response()
}

async fn export(State(state): State<AppState>, Viewer(me): Viewer) -> Page {
    limited(&state, &me)?;
    let user = me.user.clone();
    let all = state.db(move |s, _| Ok(s.export(&user, now())?)).await?;
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"coordbot-data.json\"",
        ),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    Ok((headers, format!("{all:#}")).into_response())
}

#[derive(Deserialize)]
struct DeleteForm {
    key: String,
    name: String,
}

async fn delete(State(state): State<AppState>, me: Signed, Form(f): Form<DeleteForm>) -> Page {
    me.check(&f.key)?;
    limited(&state, &me)?;
    let typed = f.name.trim().trim_start_matches('@');
    if !typed.eq_ignore_ascii_case(&me.user.login) {
        return Ok(message(
            StatusCode::BAD_REQUEST,
            Some(&me),
            "Nothing was deleted",
            "The name you typed doesn't match your account.",
        ));
    }
    let user = me.user.id;
    state.db(move |s, _| Ok(s.delete_account(user)?)).await?;
    let text =
        "Your PCs, locks and messages are gone from this server. To also withdraw its access, \
                remove coordbot in your GitHub settings.";
    let mut res = message(StatusCode::OK, None, "Your account is deleted", text);
    let gone = sign_in_of(&state)?.set_cookie("session", "", 0);
    res.headers_mut().append(header::SET_COOKIE, gone);
    Ok(res)
}

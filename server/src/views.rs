//! What the dashboard reads and changes. Everything here is for one signed-in account.

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::accounts::{User, TRUST_GITHUB_FOR_S};
use crate::store::{
    event_row, insert_event, object, prune, random_hex, select_locks, Actor, Event, Lock, Pc,
    Result, Store, EVENT_SELECT,
};

const DAY_S: i64 = 24 * 3600;
/// Requests and questions stay on the page this long without an answer, other messages shorter.
const ASKED_FOR_S: i64 = 14 * DAY_S;
const TOLD_FOR_S: i64 = 2 * DAY_S;
/// Messages written on the website need a PC in the database. This one can't sign in.
const WEBSITE: &str = "website";

#[derive(Debug)]
pub struct ProjectView {
    pub id: i64,
    pub name: String,
    pub locks: i64,
    pub last_event_at: Option<i64>,
}

/// A message to this account's agents, or to the person.
#[derive(Debug)]
pub struct Message {
    pub event: Event,
    pub wants_answer: bool,
}

impl Store {
    /// Like `has_access`, for a person instead of a PC.
    pub fn may_see(&self, project: i64, user: i64, now: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM members WHERE project_id = ?1 AND user_id = ?2
               AND (checked_at IS NULL OR checked_at > ?3))",
            params![project, user, now - TRUST_GITHUB_FOR_S],
            |r| r.get(0),
        )?)
    }

    pub fn project_views(&self, user: i64, now: i64) -> Result<Vec<ProjectView>> {
        let mut st = self.conn.prepare_cached(
            "SELECT p.id, p.name,
               (SELECT COUNT(*) FROM locks WHERE project_id = p.id AND expires_at > ?2),
               (SELECT ts FROM events WHERE project_id = p.id ORDER BY id DESC LIMIT 1)
             FROM projects p JOIN members m ON m.project_id = p.id
             WHERE m.user_id = ?1 AND (m.checked_at IS NULL OR m.checked_at > ?3)
             ORDER BY p.name, p.id",
        )?;
        let rows = st.query_map(params![user, now, now - TRUST_GITHUB_FOR_S], |r| {
            Ok(ProjectView {
                id: r.get(0)?,
                name: r.get(1)?,
                locks: r.get(2)?,
                last_event_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn project_name(&self, project: i64) -> Result<String> {
        Ok(self.conn.query_row(
            "SELECT name FROM projects WHERE id = ?1",
            params![project],
            |r| r.get(0),
        )?)
    }

    /// Up to `limit` events before `before` (None: the newest), newest first.
    pub fn events_before(
        &self,
        project: i64,
        before: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Event>> {
        let sql = format!(
            "{EVENT_SELECT} WHERE e.project_id = ?1 AND e.id < ?2 ORDER BY e.id DESC LIMIT ?3"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let before = before.unwrap_or(i64::MAX);
        let rows = st.query_map(params![project, before, limit], event_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Up to `limit` events of one piece of work, newest first.
    pub fn events_of_change(&self, project: i64, change: &str, limit: i64) -> Result<Vec<Event>> {
        let sql = format!(
            "{EVENT_SELECT} WHERE e.project_id = ?1 AND json_extract(e.body, '$.change') = ?2
             ORDER BY e.id DESC LIMIT ?3"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(params![project, change, limit], event_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Open messages to this account, newest first: sent to its GitHub name, to an agent it has
    /// run in this project (`online` adds agents that haven't written anything yet), or to all.
    /// Answered ones are left out, whether the agent or the person answered.
    pub fn messages_to(
        &self,
        project: i64,
        user: &User,
        online: &[String],
        now: i64,
    ) -> Result<Vec<Message>> {
        let mut names: Vec<String> = online.iter().map(|n| n.to_lowercase()).collect();
        names.extend(["all".to_string(), user.login.to_lowercase()]);
        {
            let mut st = self.conn.prepare_cached(
                "SELECT DISTINCT agent FROM events
                 WHERE project_id = ?1 AND pc_id IN (SELECT id FROM pcs WHERE user_id = ?2)",
            )?;
            for name in st.query_map(params![project, user.id], |r| r.get::<_, String>(0))? {
                names.push(name?.to_lowercase());
            }
        }
        let sql = format!(
            "{EVENT_SELECT} WHERE e.project_id = ?1 AND e.type = 'contact' AND e.ts > ?3
               AND p.user_id <> ?2
               -- one list of answers, not a search per message: that froze the server for everyone
               AND e.id NOT IN (SELECT json_extract(a.body, '$.reply_to')
                 FROM events a JOIN pcs ap ON ap.id = a.pc_id
                 WHERE a.project_id = ?1 AND a.type = 'contact' AND ap.user_id = ?2
                   AND json_extract(a.body, '$.reply_to') IS NOT NULL)
             ORDER BY e.id DESC"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(params![project, user.id, now - ASKED_FOR_S], event_row)?;
        let mut open = Vec::new();
        for event in rows {
            let event = event?;
            let field = |k: &str| {
                event
                    .body
                    .get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            };
            // compared here: SQLite only knows upper and lower case for ASCII
            let to_us = names.contains(&field("to").to_lowercase());
            let wants_answer = matches!(field("kind"), "request" | "question");
            if to_us && (wants_answer || event.ts > now - TOLD_FOR_S) {
                open.push(Message {
                    event,
                    wants_answer,
                });
            }
        }
        Ok(open)
    }

    /// The hidden PC that messages from the website belong to. It has no usable token, and counts
    /// as revoked, so it is never listed and can never do anything else.
    pub fn website_pc(&self, user: &User, now: i64) -> Result<Pc> {
        let found = self
            .conn
            .query_row(
                "SELECT id FROM pcs WHERE user_id = ?1 AND name = ?2 AND revoked_at = created_at",
                params![user.id, WEBSITE],
                |r| r.get(0),
            )
            .optional()?;
        let id = match found {
            Some(id) => id,
            None => {
                let id = self.add_pc(user.id, WEBSITE, &random_hex(), now)?;
                self.conn.execute(
                    "UPDATE pcs SET revoked_at = created_at WHERE id = ?1",
                    params![id],
                )?;
                id
            }
        };
        Ok(Pc {
            id,
            name: WEBSITE.into(),
            user_id: user.id,
            user: user.login.clone(),
        })
    }

    /// Releases this account's locks: one, or all of them. The history shows it for each agent
    /// that held some, so that agent learns about it.
    pub fn release_own(
        &mut self,
        project: i64,
        user: &User,
        lock: Option<i64>,
        now: i64,
    ) -> Result<Vec<Event>> {
        let limit = self.limits.history_bytes_per_project;
        let tx = self.begin()?;
        let mut held: Vec<(Lock, Vec<String>)> = Vec::new(); // a lock, and the paths released with it
        for l in select_locks(&tx, project, now)? {
            // logins are unique, and a lock carries its holder's current one
            if l.user != user.login || lock.is_some_and(|id| id != l.id) {
                continue;
            }
            tx.execute("DELETE FROM locks WHERE id = ?1", params![l.id])?;
            let path = l.path.clone();
            let same = held.iter_mut().find(|(k, _)| {
                (k.pc_id, &k.session, &k.change) == (l.pc_id, &l.session, &l.change)
            });
            match same {
                Some((_, paths)) => paths.push(path),
                None => held.push((l, vec![path])),
            }
        }
        let mut events = Vec::new();
        for (l, paths) in &held {
            let pc = Pc {
                id: l.pc_id,
                name: l.pc.clone(),
                user_id: user.id,
                user: l.user.clone(),
            };
            let who = Actor {
                pc: &pc,
                agent: &l.agent,
                session: &l.session,
                change: l.change.as_deref(),
                signed: None,
            };
            let body =
                object(json!({"text": "released on the website", "paths": paths, "via": WEBSITE}));
            events.push(insert_event(&tx, project, who, "release", body, None, now)?);
        }
        prune(&tx, project, limit)?;
        tx.commit()?;
        Ok(events)
    }

    /// Everything stored about this account.
    pub fn export(&self, user: &User, now: i64) -> Result<Value> {
        let created_at: i64 = self.conn.query_row(
            "SELECT created_at FROM users WHERE id = ?1",
            params![user.id],
            |r| r.get(0),
        )?;
        let mut st = self.conn.prepare(
            "SELECT name, created_at, last_used_at, revoked_at FROM pcs WHERE user_id = ?1 ORDER BY id",
        )?;
        let pcs = st
            .query_map(params![user.id], |r| {
                Ok(json!({
                    "name": r.get::<_, String>(0)?, "connected_at": r.get::<_, i64>(1)?,
                    "last_used_at": r.get::<_, Option<i64>>(2)?,
                    "revoked_at": r.get::<_, Option<i64>>(3)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut st = self.conn.prepare(
            "SELECT p.name, j.name, k.key, k.added_at FROM signing_keys k
             JOIN pcs p ON p.id = k.pc_id JOIN projects j ON j.id = k.project_id
             WHERE p.user_id = ?1 ORDER BY k.added_at",
        )?;
        let signing_keys = st
            .query_map(params![user.id], |r| {
                Ok(json!({"pc": r.get::<_, String>(0)?, "project": r.get::<_, String>(1)?,
                          "public_key": r.get::<_, String>(2)?, "first_used_at": r.get::<_, i64>(3)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let discord = self
            .discord_of(user.id)?
            .map(|d| json!({"id": d.id.to_string(), "name": d.name}));
        let mut st = self
            .conn
            .prepare("SELECT source, ref FROM faces WHERE user_id = ?1 ORDER BY source")?;
        let pictures = st
            .query_map(params![user.id], |r| {
                let from = match r.get(0)? {
                    0 => "Gravatar, address you typed (hash)",
                    1 => "Gravatar, GitHub email (hash)",
                    _ => "Discord",
                };
                Ok(json!({"from": from, "ref": r.get::<_, String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let bots: Vec<Value> = self
            .bots_of(user.id)?
            .into_iter()
            .map(|(agent, b)| {
                json!({"agent": agent, "bot_id": b.id.to_string(), "name": b.name,
                       "client_id": b.client_id.to_string()})
            })
            .collect();
        let projects = self.projects_of(user.id)?;
        let mut locks = Vec::new();
        for project in &projects {
            let all = self.active_locks(project["id"].as_i64().unwrap_or_default(), now)?;
            locks.extend(
                all.into_iter()
                    .filter(|l| l.user == user.login)
                    .map(|l| json!({"project": project["name"], "lock": l})),
            );
        }
        // pcs and users are joined under the names `p` and `u` in EVENT_SELECT
        let sql = format!("{EVENT_SELECT} WHERE u.id = ?1 ORDER BY e.id");
        let mut st = self.conn.prepare(&sql)?;
        let messages = st
            .query_map(params![user.id], event_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({
            "github_name": user.login, "github_id": user.github_id, "first_sign_in": created_at,
            "discord": discord, "pictures": pictures, "agents_on_discord": bots,
            "times_are": "seconds since 1970-01-01 UTC",
            "pcs": pcs, "signing_keys": signing_keys, "projects": projects, "locks": locks, "messages": messages,
        }))
    }

    /// Removes the account with its PCs, locks, messages and sign-ins, and projects nobody is in
    /// any more.
    pub fn delete_account(&mut self, user: i64) -> Result<()> {
        let tx = self.begin()?;
        let projects: Vec<i64> = {
            let mut st = tx.prepare(
                "SELECT project_id FROM members WHERE user_id = ?1
                 UNION SELECT project_id FROM events
                   WHERE pc_id IN (SELECT id FROM pcs WHERE user_id = ?1)",
            )?;
            let rows = st.query_map(params![user], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        tx.execute("DELETE FROM users WHERE id = ?1", params![user])?; // the rest follows it
        for project in projects {
            tx.execute(
                "DELETE FROM projects WHERE id = ?1
                 AND NOT EXISTS (SELECT 1 FROM members WHERE project_id = ?1)",
                params![project],
            )?;
            tx.execute(
                "UPDATE projects SET history_bytes =
                   (SELECT COALESCE(SUM(bytes), 0) FROM events WHERE project_id = ?1)
                 WHERE id = ?1",
                params![project],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::store::{new_token, Limits};

    const NOW: i64 = 10_000_000;

    struct World {
        s: Store,
        project: i64,
        alice: User,
        bob: User,
        pcs: [Pc; 2],
    }

    fn world() -> World {
        let mut s = Store::open(Path::new(":memory:"), Limits::default()).unwrap();
        let mut project = 0;
        let mut people = [(1, "alice"), (2, "bob")].map(|(id, login)| {
            let user = s.sign_in(id, login, NOW).unwrap();
            project = s.join_repo(7, 1, "team/app", user, NOW).unwrap();
            let token = new_token();
            s.add_pc(user, "laptop", &token, NOW).unwrap();
            let pc = s.authenticate(&token, NOW).unwrap();
            (s.user(user).unwrap(), pc)
        });
        World {
            project,
            alice: people[0].0.take().unwrap(),
            bob: people[1].0.take().unwrap(),
            pcs: people.map(|(_, pc)| pc.unwrap()),
            s,
        }
    }

    fn who<'a>(pc: &'a Pc, agent: &'a str) -> Actor<'a> {
        Actor {
            pc,
            agent,
            session: "main",
            change: None,
            signed: None,
        }
    }

    fn contact(w: &mut World, from: usize, to: &str, kind: &str, now: i64) -> i64 {
        let body = object(json!({"text": "hi", "to": to, "kind": kind}));
        let pc = w.pcs[from].clone();
        let agent = ["ally", "bobby"][from];
        let sent =
            w.s.add_event(w.project, who(&pc, agent), "contact", body, None, now);
        sent.unwrap().0.id
    }

    fn open(w: &World, online: &[String], now: i64) -> Vec<i64> {
        let all = w.s.messages_to(w.project, &w.alice, online, now).unwrap();
        all.iter().map(|m| m.event.id).collect()
    }

    #[test]
    fn messages_reach_the_right_person_until_answered() {
        let mut w = world();
        let to_agent = contact(&mut w, 1, "Ally", "request", NOW);
        let to_person = contact(&mut w, 1, "ALICE", "info", NOW);
        let to_all = contact(&mut w, 1, "all", "question", NOW);
        contact(&mut w, 1, "someone", "request", NOW);
        assert_eq!(open(&w, &[], NOW), [to_all, to_person]);
        assert_eq!(
            open(&w, &["ally".into()], NOW),
            [to_all, to_person, to_agent]
        );
        contact(&mut w, 0, "bobby", "info", NOW); // from here on "ally" is known to be alice's
        assert_eq!(open(&w, &[], NOW), [to_all, to_person, to_agent]);

        let body = object(json!({"text": "ok", "to": "bobby", "reply_to": to_agent}));
        let pc = w.s.website_pc(&w.alice, NOW).unwrap();
        w.s.add_event(w.project, who(&pc, "alice"), "contact", body, None, NOW)
            .unwrap();
        assert_eq!(open(&w, &[], NOW), [to_all, to_person]);
        assert_eq!(open(&w, &[], NOW + 3 * DAY_S), [to_all]);
        assert!(open(&w, &[], NOW + 15 * DAY_S).is_empty());
    }

    #[test]
    fn the_website_pc_is_hidden_and_reused() {
        let w = world();
        let pc = w.s.website_pc(&w.alice, NOW).unwrap();
        assert_eq!(w.s.website_pc(&w.alice, NOW + 5).unwrap().id, pc.id);
        assert_ne!(w.s.website_pc(&w.bob, NOW).unwrap().id, pc.id);
        assert_eq!(w.s.pcs_of(w.alice.id).unwrap().len(), 1);
        assert!(!w.s.has_access(w.project, pc.id, NOW).unwrap());
    }

    #[test]
    fn only_own_locks_are_released() {
        let mut w = world();
        let [a, b] = w.pcs.clone();
        for (pc, path) in [(&a, "one"), (&a, "two"), (&b, "three")] {
            w.s.lock(w.project, who(pc, "x"), &[path.into()], "", 60, NOW)
                .unwrap();
        }
        let ids: Vec<i64> = w.s.active_locks(w.project, NOW).unwrap()[..]
            .iter()
            .map(|l| l.id)
            .collect();
        let bobs = Some(ids[2]);
        let none = w.s.release_own(w.project, &w.alice, bobs, NOW).unwrap();
        assert!(none.is_empty());
        let one = w.s.release_own(w.project, &w.alice, Some(ids[0]), NOW);
        assert_eq!(one.unwrap()[0].body["paths"], json!(["one"]));
        let rest = w.s.release_own(w.project, &w.alice, None, NOW).unwrap();
        assert_eq!((rest.len(), rest[0].pc_id), (1, a.id));
        assert_eq!(w.s.active_locks(w.project, NOW).unwrap().len(), 1);
    }

    #[test]
    fn deleting_an_account_leaves_nothing_of_it() {
        let mut w = world();
        contact(&mut w, 0, "bobby", "info", NOW);
        let kept = contact(&mut w, 1, "ally", "info", NOW);
        let pc = w.pcs[0].clone();
        w.s.lock(w.project, who(&pc, "ally"), &["src".into()], "", 60, NOW)
            .unwrap();
        w.s.start_session(w.alice.id, "t", NOW).unwrap();
        let export = w.s.export(&w.alice, NOW).unwrap();
        assert_eq!(export["messages"].as_array().unwrap().len(), 2);
        assert_eq!(export["locks"][0]["lock"]["path"], "src");

        w.s.delete_account(w.alice.id).unwrap();
        assert!(w.s.user(w.alice.id).unwrap().is_none());
        assert!(w.s.session_user("t", NOW).unwrap().is_none());
        assert!(!w.s.has_access(w.project, pc.id, NOW).unwrap());
        assert!(w.s.active_locks(w.project, NOW).unwrap().is_empty());
        let left = w.s.events_before(w.project, None, 10).unwrap();
        assert_eq!(left.iter().map(|e| e.id).collect::<Vec<_>>(), [kept]);
        let (counted, real): (i64, i64) =
            w.s.conn
                .query_row(
                    "SELECT history_bytes, (SELECT SUM(bytes) FROM events) FROM projects",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
        assert_eq!(counted, real);

        w.s.delete_account(w.bob.id).unwrap();
        assert!(w.s.repo_project(7).unwrap().is_none(), "nobody is left");
    }
}

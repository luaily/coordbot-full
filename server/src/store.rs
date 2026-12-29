//! SQLite storage. Every lock decision happens here, inside one transaction.
//! Times are unix seconds, passed in by the caller so tests control the clock.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::paths;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS users (
  id INTEGER PRIMARY KEY, login TEXT NOT NULL UNIQUE COLLATE NOCASE, created_at INTEGER NOT NULL,
  github_id INTEGER UNIQUE);
CREATE TABLE IF NOT EXISTS pcs (
  id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL, token_hash BLOB NOT NULL UNIQUE, created_at INTEGER NOT NULL,
  last_used_at INTEGER, revoked_at INTEGER);
CREATE TABLE IF NOT EXISTS projects (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, created_at INTEGER NOT NULL,
  history_bytes INTEGER NOT NULL DEFAULT 0,
  repo_id INTEGER UNIQUE, installation_id INTEGER, next_check_at INTEGER);
CREATE TABLE IF NOT EXISTS members (
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  checked_at INTEGER, -- when GitHub last confirmed push access; NULL for test members
  PRIMARY KEY (project_id, user_id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS web_sessions (
  token_hash BLOB PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  expires_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS discord_links (
  user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  discord_id INTEGER NOT NULL UNIQUE, name TEXT NOT NULL, linked_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS faces ( -- profile pictures: see pictures.rs
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  source INTEGER NOT NULL, ref TEXT NOT NULL, image BLOB, checked_at INTEGER NOT NULL,
  PRIMARY KEY (user_id, source));
CREATE TABLE IF NOT EXISTS face_choices ( -- a source, or 3 for the initial; no row: automatic
  user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE, choice INTEGER NOT NULL);
-- the initial used to be a typed address that is empty
INSERT OR IGNORE INTO face_choices SELECT user_id, 3 FROM faces WHERE source = 0 AND ref = '';
DELETE FROM faces WHERE source = 0 AND ref = '';
CREATE TABLE IF NOT EXISTS agent_bots ( -- an agent's own Discord bot; its token never comes here
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  agent TEXT NOT NULL COLLATE NOCASE, bot_id INTEGER NOT NULL, client_id INTEGER NOT NULL,
  name TEXT NOT NULL, avatar TEXT, image BLOB, updated_at INTEGER NOT NULL,
  PRIMARY KEY (user_id, agent));
CREATE TABLE IF NOT EXISTS pairings (
  token_hash BLOB PRIMARY KEY, code TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS locks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  pc_id INTEGER NOT NULL REFERENCES pcs(id) ON DELETE CASCADE,
  session TEXT NOT NULL, agent TEXT NOT NULL, path TEXT NOT NULL, reason TEXT NOT NULL,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, change TEXT,
  UNIQUE (project_id, path));
CREATE TABLE IF NOT EXISTS signing_keys ( -- public halves only: see signing.rs
  pc_id INTEGER NOT NULL REFERENCES pcs(id) ON DELETE CASCADE,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  key TEXT NOT NULL, added_at INTEGER NOT NULL, PRIMARY KEY (pc_id, project_id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS used_signatures (
  hash BLOB PRIMARY KEY, used_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS used_signatures_by_time ON used_signatures (used_at);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  pc_id INTEGER NOT NULL REFERENCES pcs(id) ON DELETE CASCADE,
  agent TEXT NOT NULL, session TEXT NOT NULL, type TEXT NOT NULL, body TEXT NOT NULL, bytes INTEGER NOT NULL,
  client_id TEXT, ts INTEGER NOT NULL,
  UNIQUE (pc_id, project_id, client_id));
CREATE INDEX IF NOT EXISTS events_by_project ON events (project_id, id);
";

const ROW_OVERHEAD: i64 = 100; // rough cost of an event besides its body
const LAST_USED_EVERY_S: i64 = 60;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub history_bytes_per_project: i64,
    pub locks_per_project: i64,
    /// No new projects once the database is this big.
    pub database_bytes: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            history_bytes_per_project: 5 * 1024 * 1024,
            locks_per_project: 5000,
            database_bytes: 1024 * 1024 * 1024, // with a week of backups: 8 GB
        }
    }
}

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    TooManyLocks,
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sql(e) => write!(f, "database error: {e}"),
            StoreError::TooManyLocks => write!(f, "this project has too many active locks"),
        }
    }
}

impl std::error::Error for StoreError {}

pub type Result<T> = std::result::Result<T, StoreError>;

/// An authorized PC and the account it belongs to.
#[derive(Clone, Debug, Serialize)]
pub struct Pc {
    pub id: i64,
    pub name: String,
    #[serde(skip)]
    pub user_id: i64,
    pub user: String,
}

/// Who is acting: one agent session on one PC.
#[derive(Clone, Copy)]
pub struct Actor<'a> {
    pub pc: &'a Pc,
    pub agent: &'a str,
    pub session: &'a str,
    /// The piece of work this belongs to, and the short name of the key that signed it.
    pub change: Option<&'a str>,
    pub signed: Option<&'a str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Lock {
    pub id: i64,
    pub path: String,
    pub reason: String,
    pub user: String,
    pub pc: String,
    pub pc_id: i64,
    pub agent: String,
    pub session: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub change: Option<String>,
}

impl Lock {
    fn held_by(&self, who: Actor<'_>) -> bool {
        self.pc_id == who.pc.id && self.session == who.session
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub user: String,
    pub pc: String,
    pub pc_id: i64,
    pub agent: String,
    pub session: String,
    pub ts: i64,
    #[serde(flatten)]
    pub body: Map<String, Value>,
}

#[derive(Debug)]
pub enum LockOutcome {
    Granted { locks: Vec<Lock>, event: Event },
    Conflict(Vec<Lock>),
}

pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) limits: Limits,
}

impl Store {
    pub fn open(path: &Path, limits: Limits) -> Result<Store> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;",
        )?;
        conn.execute_batch(SCHEMA)?;
        let has_change: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('locks') WHERE name = 'change')",
            [],
            |r| r.get(0),
        )?;
        if !has_change {
            conn.execute_batch("ALTER TABLE locks ADD COLUMN change TEXT")?;
        }
        Ok(Store { conn, limits })
    }

    // ---------- accounts and PCs ----------

    pub fn add_user(&self, login: &str, now: i64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO users (login, created_at) VALUES (?1, ?2) ON CONFLICT (login) DO NOTHING",
            params![login, now],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM users WHERE login = ?1",
            params![login],
            |r| r.get(0),
        )?)
    }

    /// Stores only the token's hash. The caller shows the token once.
    pub fn add_pc(&self, user_id: i64, name: &str, token: &str, now: i64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO pcs (user_id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![user_id, name, hash(token), now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// True if the PC existed and was not revoked before.
    pub fn revoke_pc(&self, pc_id: i64, now: i64) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE pcs SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
            params![pc_id, now],
        )?;
        self.conn
            .execute("DELETE FROM locks WHERE pc_id = ?1", params![pc_id])?;
        Ok(n > 0)
    }

    pub fn authenticate(&self, token: &str, now: i64) -> Result<Option<Pc>> {
        let pc = self
            .conn
            .query_row(
                "SELECT p.id, p.name, u.id, u.login FROM pcs p JOIN users u ON u.id = p.user_id
                 WHERE p.token_hash = ?1 AND p.revoked_at IS NULL",
                params![hash(token)],
                |r| {
                    Ok(Pc {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        user_id: r.get(2)?,
                        user: r.get(3)?,
                    })
                },
            )
            .optional()?;
        if let Some(pc) = &pc {
            self.conn.execute(
                "UPDATE pcs SET last_used_at = ?2
                 WHERE id = ?1 AND (last_used_at IS NULL OR last_used_at <= ?2 - ?3)",
                params![pc.id, now, LAST_USED_EVERY_S],
            )?;
        }
        Ok(pc)
    }

    // ---------- projects ----------

    pub fn add_project(&self, name: &str, now: i64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO projects (name, created_at) VALUES (?1, ?2)",
            params![name, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn add_member(&self, project: i64, user_id: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO members (project_id, user_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![project, user_id],
        )?;
        Ok(())
    }

    /// The PC is still authorized and its account is still in the project. Without a recent answer
    /// from GitHub about push access, the answer is no.
    pub fn has_access(&self, project: i64, pc_id: i64, now: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pcs p JOIN members m ON m.user_id = p.user_id
             WHERE p.id = ?2 AND p.revoked_at IS NULL AND m.project_id = ?1
               AND (m.checked_at IS NULL OR m.checked_at > ?3))",
            params![project, pc_id, now - crate::accounts::TRUST_GITHUB_FOR_S],
            |r| r.get(0),
        )?)
    }

    pub fn projects_of(&self, user_id: i64) -> Result<Vec<Value>> {
        let mut st = self.conn.prepare_cached(
            "SELECT p.id, p.name FROM projects p JOIN members m ON m.project_id = p.id
             WHERE m.user_id = ?1 ORDER BY p.name, p.id",
        )?;
        let rows = st.query_map(params![user_id], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?}))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---------- locks ----------

    pub fn active_locks(&self, project: i64, now: i64) -> Result<Vec<Lock>> {
        select_locks(&self.conn, project, now)
    }

    /// Grants every path or none. Locking a path you already hold renews it.
    pub fn lock(
        &mut self,
        project: i64,
        who: Actor<'_>,
        paths: &[String],
        reason: &str,
        ttl_minutes: i64,
        now: i64,
    ) -> Result<LockOutcome> {
        let limits = self.limits;
        let tx = self.begin()?;
        tx.execute(
            "DELETE FROM locks WHERE project_id = ?1 AND expires_at <= ?2",
            params![project, now],
        )?;
        let active = select_locks(&tx, project, now)?;
        let conflicts: Vec<Lock> = active
            .iter()
            .filter(|l| !l.held_by(who) && paths.iter().any(|p| paths::overlaps(p, &l.path)))
            .cloned()
            .collect();
        if !conflicts.is_empty() {
            return Ok(LockOutcome::Conflict(conflicts)); // dropping tx rolls back
        }
        let kept = active.iter().filter(|l| !paths.contains(&l.path)).count();
        if (kept + paths.len()) as i64 > limits.locks_per_project {
            return Err(StoreError::TooManyLocks);
        }
        let expires_at = now + ttl_minutes * 60;
        for path in paths {
            // Only our own lock can already be on this exact path: anyone else's is a conflict above.
            tx.execute(
                "INSERT INTO locks
                   (project_id, pc_id, session, agent, path, reason, created_at, expires_at, change)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (project_id, path) DO UPDATE SET
                   agent = excluded.agent, reason = excluded.reason, expires_at = excluded.expires_at,
                   change = excluded.change",
                params![
                    project, who.pc.id, who.session, who.agent, path, reason, now, expires_at, who.change
                ],
            )?;
        }
        let locks = select_locks(&tx, project, now)?
            .into_iter()
            .filter(|l| paths.contains(&l.path))
            .collect();
        let body = object(json!({
            "text": reason, "paths": paths, "ttl_minutes": ttl_minutes, "expires_at": expires_at
        }));
        let event = insert_event(&tx, project, who, "lock", body, None, now)?;
        prune(&tx, project, limits.history_bytes_per_project)?;
        tx.commit()?;
        Ok(LockOutcome::Granted { locks, event })
    }

    /// Releases the caller's locks under `paths`, or all of them when `paths` is None.
    /// `every_session` also covers this account's other PCs and sessions (a crashed agent).
    pub fn release(
        &mut self,
        project: i64,
        who: Actor<'_>,
        paths: Option<&[String]>,
        every_session: bool,
        reason: &str,
        now: i64,
    ) -> Result<(Vec<String>, Option<Event>)> {
        let limits = self.limits;
        let tx = self.begin()?;
        let mut released = Vec::new();
        for l in select_locks(&tx, project, now)? {
            let ours = l.held_by(who) || (every_session && l.user == who.pc.user);
            let wanted =
                paths.is_none_or(|ps| ps.iter().any(|p| paths::release_covers(p, &l.path)));
            if ours && wanted {
                tx.execute("DELETE FROM locks WHERE id = ?1", params![l.id])?;
                released.push(l.path);
            }
        }
        if released.is_empty() {
            return Ok((released, None));
        }
        let body = object(json!({"text": reason, "paths": released}));
        let event = insert_event(&tx, project, who, "release", body, None, now)?;
        prune(&tx, project, limits.history_bytes_per_project)?;
        tx.commit()?;
        Ok((released, Some(event)))
    }

    // ---------- history ----------

    /// Adds a message. A repeated `client_id` from the same PC returns the first one and `false`,
    /// so a client can safely resend its offline queue.
    pub fn add_event(
        &mut self,
        project: i64,
        who: Actor<'_>,
        kind: &str,
        body: Map<String, Value>,
        client_id: Option<&str>,
        now: i64,
    ) -> Result<(Event, bool)> {
        let limits = self.limits;
        let tx = self.begin()?;
        if let Some(client_id) = client_id {
            let sql = format!(
                "{EVENT_SELECT} WHERE e.pc_id = ?1 AND e.client_id = ?2 AND e.project_id = ?3"
            );
            let seen = tx
                .query_row(&sql, params![who.pc.id, client_id, project], event_row)
                .optional()?;
            if let Some(event) = seen {
                return Ok((event, false));
            }
        }
        let event = insert_event(&tx, project, who, kind, body, client_id, now)?;
        prune(&tx, project, limits.history_bytes_per_project)?;
        tx.commit()?;
        Ok((event, true))
    }

    /// Up to `limit` events after `after`, oldest first.
    pub fn events_after(&self, project: i64, after: i64, limit: i64) -> Result<Vec<Event>> {
        let sql =
            format!("{EVENT_SELECT} WHERE e.project_id = ?1 AND e.id > ?2 ORDER BY e.id LIMIT ?3");
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(params![project, after, limit], event_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// (oldest kept, newest) event ids; 0 and 0 when there is no history.
    pub fn event_range(&self, project: i64) -> Result<(i64, i64)> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MIN(id), 0), COALESCE(MAX(id), 0) FROM events WHERE project_id = ?1",
            params![project],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub(crate) fn begin(&mut self) -> Result<Transaction<'_>> {
        // Immediate: take the write lock before reading, so nothing changes between check and grant.
        Ok(self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

pub(crate) const EVENT_SELECT: &str =
    "SELECT e.id, e.type, u.login, p.name, p.id, e.agent, e.session, e.ts, e.body
  FROM events e JOIN pcs p ON p.id = e.pc_id JOIN users u ON u.id = p.user_id";

pub(crate) fn event_row(r: &Row<'_>) -> rusqlite::Result<Event> {
    let body: String = r.get(8)?;
    Ok(Event {
        id: r.get(0)?,
        kind: r.get(1)?,
        user: r.get(2)?,
        pc: r.get(3)?,
        pc_id: r.get(4)?,
        agent: r.get(5)?,
        session: r.get(6)?,
        ts: r.get(7)?,
        body: serde_json::from_str(&body).unwrap_or_default(),
    })
}

pub(crate) fn select_locks(conn: &Connection, project: i64, now: i64) -> Result<Vec<Lock>> {
    let mut st = conn.prepare_cached(
        "SELECT l.id, l.path, l.reason, u.login, p.name, p.id, l.agent, l.session,
                l.created_at, l.expires_at, l.change
         FROM locks l JOIN pcs p ON p.id = l.pc_id JOIN users u ON u.id = p.user_id
         WHERE l.project_id = ?1 AND l.expires_at > ?2 ORDER BY l.id",
    )?;
    let rows = st.query_map(params![project, now], |r| {
        Ok(Lock {
            id: r.get(0)?,
            path: r.get(1)?,
            reason: r.get(2)?,
            user: r.get(3)?,
            pc: r.get(4)?,
            pc_id: r.get(5)?,
            agent: r.get(6)?,
            session: r.get(7)?,
            created_at: r.get(8)?,
            expires_at: r.get(9)?,
            change: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn insert_event(
    tx: &Transaction<'_>,
    project: i64,
    who: Actor<'_>,
    kind: &str,
    mut body: Map<String, Value>,
    client_id: Option<&str>,
    now: i64,
) -> Result<Event> {
    for (key, value) in [("change", who.change), ("signed", who.signed)] {
        if let Some(value) = value {
            body.insert(key.into(), json!(value));
        }
    }
    let text = Value::Object(body.clone()).to_string();
    let bytes = text.len() as i64 + ROW_OVERHEAD;
    tx.execute(
        "INSERT INTO events (project_id, pc_id, agent, session, type, body, bytes, client_id, ts)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            project,
            who.pc.id,
            who.agent,
            who.session,
            kind,
            text,
            bytes,
            client_id,
            now
        ],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "UPDATE projects SET history_bytes = history_bytes + ?2 WHERE id = ?1",
        params![project, bytes],
    )?;
    Ok(Event {
        id,
        kind: kind.to_string(),
        user: who.pc.user.clone(),
        pc: who.pc.name.clone(),
        pc_id: who.pc.id,
        agent: who.agent.to_string(),
        session: who.session.to_string(),
        ts: now,
        body,
    })
}

/// Over the limit, drops the oldest history down to 90% of it. Active locks are never touched.
pub(crate) fn prune(tx: &Transaction<'_>, project: i64, limit: i64) -> Result<()> {
    let used: i64 = tx.query_row(
        "SELECT history_bytes FROM projects WHERE id = ?1",
        params![project],
        |r| r.get(0),
    )?;
    if used <= limit {
        return Ok(());
    }
    let excess = used - limit / 10 * 9;
    let (mut freed, mut last) = (0_i64, 0_i64);
    {
        let mut st =
            tx.prepare("SELECT id, bytes FROM events WHERE project_id = ?1 ORDER BY id")?;
        let mut rows = st.query(params![project])?;
        while freed < excess {
            let Some(r) = rows.next()? else { break };
            last = r.get(0)?;
            freed += r.get::<_, i64>(1)?;
        }
    }
    tx.execute(
        "DELETE FROM events WHERE project_id = ?1 AND id <= ?2",
        params![project, last],
    )?;
    tx.execute(
        "UPDATE projects SET history_bytes = history_bytes - ?2 WHERE id = ?1",
        params![project, freed],
    )?;
    Ok(())
}

pub(crate) fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// A random PC token: 256 bits, so a plain hash of it is enough to store.
pub fn new_token() -> String {
    format!("cbpc_{}", random_hex())
}

/// 256 random bits.
pub fn random_hex() -> String {
    let mut raw = [0_u8; 32];
    getrandom::fill(&mut raw).expect("the system random source failed");
    hex(&raw)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000;

    struct World {
        store: Store,
        project: i64,
        alice: Pc,
        bob: Pc,
        _dir: tempfile::TempDir,
    }

    fn world(limits: Limits) -> World {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.db"), limits).unwrap();
        let project = store.add_project("demo", NOW).unwrap();
        let mut pcs = ["alice", "bob"].map(|login| {
            let user = store.add_user(login, NOW).unwrap();
            store.add_member(project, user).unwrap();
            let token = new_token();
            store.add_pc(user, "laptop", &token, NOW).unwrap();
            store.authenticate(&token, NOW).unwrap()
        });
        World {
            alice: pcs[0].take().unwrap(),
            bob: pcs[1].take().unwrap(),
            store,
            project,
            _dir: dir,
        }
    }

    fn at<'a>(pc: &'a Pc, session: &'a str) -> Actor<'a> {
        Actor {
            pc,
            agent: "agent",
            session,
            change: None,
            signed: None,
        }
    }

    fn strings(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    fn granted(w: &mut World, pc: &Pc, session: &str, paths: &[&str], now: i64) -> bool {
        let out = w
            .store
            .lock(w.project, at(pc, session), &strings(paths), "why", 60, now)
            .unwrap();
        matches!(out, LockOutcome::Granted { .. })
    }

    fn active(w: &World, now: i64) -> Vec<String> {
        let locks = w.store.active_locks(w.project, now).unwrap();
        locks.into_iter().map(|l| l.path).collect()
    }

    #[test]
    fn grants_all_or_nothing() {
        let mut w = world(Limits::default());
        let (alice, bob) = (w.alice.clone(), w.bob.clone());
        assert!(granted(&mut w, &alice, "s", &["src"], NOW));
        assert!(!granted(&mut w, &bob, "s", &["docs", "src/a"], NOW));
        assert_eq!(active(&w, NOW), ["src"]);
        assert!(granted(&mut w, &bob, "s", &["docs"], NOW));
    }

    #[test]
    fn two_sessions_on_one_pc_conflict() {
        let mut w = world(Limits::default());
        let alice = w.alice.clone();
        assert!(granted(&mut w, &alice, "one", &["a"], NOW));
        assert!(!granted(&mut w, &alice, "two", &["a"], NOW));
    }

    #[test]
    fn renewing_extends_and_expiry_frees() {
        let mut w = world(Limits::default());
        let (alice, bob) = (w.alice.clone(), w.bob.clone());
        assert!(granted(&mut w, &alice, "s", &["a"], NOW));
        assert!(granted(&mut w, &alice, "s", &["a"], NOW + 1800));
        assert_eq!(active(&w, NOW + 3601), ["a"]);
        assert!(!granted(&mut w, &bob, "s", &["a"], NOW + 5399));
        assert!(granted(&mut w, &bob, "s", &["a"], NOW + 5400));
    }

    #[test]
    fn release_rules() {
        let mut w = world(Limits::default());
        let (p, alice, bob) = (w.project, w.alice.clone(), w.bob.clone());
        granted(&mut w, &alice, "s", &["src/a", "src/b", "docs"], NOW);
        let src = strings(&["src"]);
        // someone else, even with every_session, releases nothing
        let (got, ev) = w
            .store
            .release(p, at(&bob, "s"), None, true, "", NOW)
            .unwrap();
        assert!(got.is_empty() && ev.is_none());
        // a folder frees what is inside it
        let (got, _) = w
            .store
            .release(p, at(&alice, "s"), Some(&src), false, "", NOW)
            .unwrap();
        assert_eq!(got, ["src/a", "src/b"]);
        // another session needs every_session
        let (got, _) = w
            .store
            .release(p, at(&alice, "new"), None, false, "", NOW)
            .unwrap();
        assert!(got.is_empty());
        let (got, _) = w
            .store
            .release(p, at(&alice, "new"), None, true, "", NOW)
            .unwrap();
        assert_eq!(got, ["docs"]);
    }

    #[test]
    fn resent_message_is_stored_once() {
        let mut w = world(Limits::default());
        let (p, alice) = (w.project, w.alice.clone());
        let body = object(json!({"text": "hi"}));
        let mut add = |b: &Map<String, Value>| {
            w.store
                .add_event(p, at(&alice, "s"), "plan", b.clone(), Some("c1"), NOW)
                .unwrap()
        };
        let (first, new) = add(&body);
        let (second, new_again) = add(&body);
        assert!(new && !new_again);
        assert_eq!(first.id, second.id);
        assert_eq!(w.store.events_after(p, 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn old_history_is_pruned_but_locks_stay() {
        let mut w = world(Limits {
            history_bytes_per_project: 5000,
            ..Limits::default()
        });
        let (p, alice) = (w.project, w.alice.clone());
        granted(&mut w, &alice, "s", &["a"], NOW);
        for i in 0..100 {
            let body = object(json!({"text": format!("message {i}")}));
            w.store
                .add_event(p, at(&alice, "s"), "plan", body, None, NOW)
                .unwrap();
        }
        let events = w.store.events_after(p, 0, 1000).unwrap();
        assert!(events.len() < 100);
        assert_eq!(events.last().unwrap().body["text"], "message 99");
        assert_eq!(active(&w, NOW), ["a"]);
        let (counted, real): (i64, i64) = w
            .store
            .conn
            .query_row(
                "SELECT history_bytes, (SELECT SUM(bytes) FROM events) FROM projects",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(counted, real);
        assert!(real <= 5000);
    }

    #[test]
    fn lock_limit_refuses_without_side_effects() {
        let mut w = world(Limits {
            locks_per_project: 2,
            ..Limits::default()
        });
        let (p, alice) = (w.project, w.alice.clone());
        assert!(granted(&mut w, &alice, "s", &["a", "b"], NOW));
        assert!(granted(&mut w, &alice, "s", &["a"], NOW), "a renewal fits");
        let out = w
            .store
            .lock(p, at(&alice, "s"), &strings(&["c"]), "", 60, NOW);
        assert!(matches!(out, Err(StoreError::TooManyLocks)));
        assert_eq!(active(&w, NOW), ["a", "b"]);
    }

    #[test]
    fn a_database_from_before_change_ids_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let open = || Store::open(&path, Limits::default()).unwrap();
        open()
            .conn
            .execute_batch("ALTER TABLE locks DROP COLUMN change")
            .unwrap();
        for _ in 0..2 {
            assert!(open().active_locks(1, NOW).unwrap().is_empty());
        }
    }

    #[test]
    fn revoked_pc_loses_access() {
        let w = world(Limits::default());
        let token = new_token();
        let id = w
            .store
            .add_pc(w.alice.user_id, "desktop", &token, NOW)
            .unwrap();
        assert!(w.store.authenticate(&token, NOW).unwrap().is_some());
        assert!(w.store.has_access(w.project, id, NOW).unwrap());
        assert!(w.store.revoke_pc(id, NOW).unwrap());
        assert!(!w.store.revoke_pc(id, NOW).unwrap());
        assert!(w.store.authenticate(&token, NOW).unwrap().is_none());
        assert!(!w.store.has_access(w.project, id, NOW).unwrap());
        assert!(w.store.authenticate("nonsense", NOW).unwrap().is_none());
    }
}

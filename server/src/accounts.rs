//! Accounts, browser sessions, approving a PC, and who may use which repository's project.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::discord::DiscordUser;
use crate::pictures::Source;
use crate::store::{hash, Result, Store};

/// Access lapses when GitHub hasn't confirmed it for this long.
pub const TRUST_GITHUB_FOR_S: i64 = 24 * 3600;
pub const PAIRING_S: i64 = 600;
pub const SESSION_S: i64 = 7 * 24 * 3600;
const MAX_PAIRINGS: i64 = 1000;
const MAX_PCS: i64 = 50;
const CODE_LETTERS: &[u8; 20] = b"BCDFGHJKLMNPQRSTVWXZ"; // no vowels, no digits: easy to read aloud

#[derive(Clone, Debug)]
pub struct User {
    pub id: i64,
    pub login: String,
    /// None for test accounts.
    pub github_id: Option<i64>,
}

#[derive(Debug)]
pub struct Pairing {
    pub name: String,
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PairingStatus {
    Pending,
    Approved,
    /// Refused, too late, or never started.
    Expired,
}

#[derive(Debug)]
pub struct PcInfo {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

#[derive(Debug)]
pub struct RepoProject {
    pub id: i64,
    pub name: String,
    pub repo_id: i64,
    pub installation_id: i64,
}

/// Eight letters, 34 bits. Enough for ten minutes when guesses are rate limited.
pub fn new_code() -> String {
    let mut code = String::with_capacity(8);
    while code.len() < 8 {
        let mut raw = [0_u8; 16];
        getrandom::fill(&mut raw).expect("the system random source failed");
        for b in raw.iter().filter(|b| **b < 240) {
            if code.len() < 8 {
                code.push(CODE_LETTERS[usize::from(b % 20)] as char);
            }
        }
    }
    code
}

/// What a person typed: any case, with or without the dash.
pub fn clean_code(typed: &str) -> String {
    typed
        .chars()
        .filter(char::is_ascii_alphabetic)
        .take(9)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

impl Store {
    // ---------- people ----------

    /// The account of a GitHub user. The numeric id decides who it is: names can change hands.
    pub fn sign_in(&mut self, github_id: i64, login: &str, now: i64) -> Result<i64> {
        let tx = self.begin()?;
        // Someone else used this name before (or it is a test account): it must not become theirs.
        tx.execute(
            "UPDATE users SET login = 'former#' || id
             WHERE login = ?1 AND github_id IS NOT ?2",
            params![login, github_id],
        )?;
        tx.execute(
            "INSERT INTO users (login, github_id, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (github_id) DO UPDATE SET login = excluded.login",
            params![login, github_id, now],
        )?;
        let id = tx.query_row(
            "SELECT id FROM users WHERE github_id = ?1",
            params![github_id],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn user(&self, id: i64) -> Result<Option<User>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, login, github_id FROM users WHERE id = ?1",
                params![id],
                |r| {
                    Ok(User {
                        id: r.get(0)?,
                        login: r.get(1)?,
                        github_id: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    // ---------- Discord, linked to an account ----------

    /// False: that Discord account already belongs to somebody else here.
    pub fn link_discord(&self, user: i64, discord: &DiscordUser, now: i64) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT INTO discord_links (user_id, discord_id, name, linked_at)
             SELECT ?1, ?2, ?3, ?4
             WHERE NOT EXISTS (SELECT 1 FROM discord_links WHERE discord_id = ?2 AND user_id <> ?1)
             ON CONFLICT (user_id) DO UPDATE SET discord_id = excluded.discord_id,
               name = excluded.name, linked_at = excluded.linked_at",
            params![user, discord.id, discord.name, now],
        )?;
        Ok(n > 0)
    }

    pub fn unlink_discord(&self, user: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM discord_links WHERE user_id = ?1",
            params![user],
        )?;
        self.remove_face(user, Source::Discord)
    }

    pub fn discord_of(&self, user: i64) -> Result<Option<DiscordUser>> {
        Ok(self
            .conn
            .query_row(
                "SELECT discord_id, name FROM discord_links WHERE user_id = ?1",
                params![user],
                |r| {
                    Ok(DiscordUser {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        avatar: None, // only kept as a picture
                    })
                },
            )
            .optional()?)
    }

    /// The account this Discord user linked. None: nobody did.
    pub fn sign_in_with_discord(&self, discord: &DiscordUser) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "UPDATE discord_links SET name = ?2 WHERE discord_id = ?1 RETURNING user_id",
                params![discord.id, discord.name],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn start_session(&self, user_id: i64, token: &str, now: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM web_sessions WHERE expires_at <= ?1",
            params![now],
        )?;
        self.conn.execute(
            "INSERT INTO web_sessions (token_hash, user_id, expires_at) VALUES (?1, ?2, ?3)",
            params![hash(token), user_id, now + SESSION_S],
        )?;
        Ok(())
    }

    pub fn session_user(&self, token: &str, now: i64) -> Result<Option<User>> {
        let id: Option<i64> = self
            .conn
            .query_row(
                "SELECT user_id FROM web_sessions WHERE token_hash = ?1 AND expires_at > ?2",
                params![hash(token), now],
                |r| r.get(0),
            )
            .optional()?;
        id.map_or(Ok(None), |id| self.user(id))
    }

    pub fn end_session(&self, token: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM web_sessions WHERE token_hash = ?1",
            params![hash(token)],
        )?;
        Ok(())
    }

    // ---------- connecting a PC ----------

    /// A PC asks to be approved. It keeps its token and sends only the hash. False: try later.
    pub fn start_pairing(&self, token: &[u8], code: &str, name: &str, now: i64) -> Result<bool> {
        self.conn
            .execute("DELETE FROM pairings WHERE expires_at <= ?1", params![now])?;
        let n = self.conn.execute(
            "INSERT INTO pairings (token_hash, code, name, created_at, expires_at)
             SELECT ?1, ?2, ?3, ?4, ?4 + ?5
             WHERE (SELECT COUNT(*) FROM pairings) < ?6
               AND NOT EXISTS (SELECT 1 FROM pcs WHERE token_hash = ?1)
             ON CONFLICT DO NOTHING",
            params![token, code, name, now, PAIRING_S, MAX_PAIRINGS],
        )?;
        Ok(n > 0)
    }

    pub fn pairing(&self, code: &str, now: i64) -> Result<Option<Pairing>> {
        Ok(self
            .conn
            .query_row(
                "SELECT name, created_at FROM pairings WHERE code = ?1 AND expires_at > ?2",
                params![code, now],
                |r| {
                    Ok(Pairing {
                        name: r.get(0)?,
                        created_at: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// The PC joins this account and the code is used up. None: no such code, or too many PCs.
    pub fn approve_pairing(&mut self, code: &str, user: i64, now: i64) -> Result<Option<String>> {
        let tx = self.begin()?;
        let n = tx.execute(
            "INSERT INTO pcs (user_id, name, token_hash, created_at)
             SELECT ?2, name, token_hash, ?3 FROM pairings WHERE code = ?1 AND expires_at > ?3
               AND (SELECT COUNT(*) FROM pcs WHERE user_id = ?2 AND revoked_at IS NULL) < ?4",
            params![code, user, now, MAX_PCS],
        )?;
        if n == 0 {
            return Ok(None);
        }
        let name = tx.query_row(
            "DELETE FROM pairings WHERE code = ?1 RETURNING name",
            params![code],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(Some(name))
    }

    pub fn refuse_pairing(&self, code: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM pairings WHERE code = ?1", params![code])?;
        Ok(())
    }

    pub fn pairing_status(&self, token: &str, now: i64) -> Result<PairingStatus> {
        if self.authenticate(token, now)?.is_some() {
            return Ok(PairingStatus::Approved);
        }
        let waiting: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pairings WHERE token_hash = ?1 AND expires_at > ?2)",
            params![hash(token), now],
            |r| r.get(0),
        )?;
        Ok(if waiting {
            PairingStatus::Pending
        } else {
            PairingStatus::Expired
        })
    }

    pub fn pcs_of(&self, user: i64) -> Result<Vec<PcInfo>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, name, created_at, last_used_at FROM pcs
             WHERE user_id = ?1 AND revoked_at IS NULL ORDER BY id",
        )?;
        let rows = st.query_map(params![user], |r| {
            Ok(PcInfo {
                id: r.get(0)?,
                name: r.get(1)?,
                created_at: r.get(2)?,
                last_used_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Revokes a PC only if it belongs to `user`.
    pub fn revoke_own_pc(&self, user: i64, pc_id: i64, now: i64) -> Result<bool> {
        let own = self.pcs_of(user)?.iter().any(|pc| pc.id == pc_id);
        Ok(own && self.revoke_pc(pc_id, now)?)
    }

    // ---------- repositories ----------

    pub fn repo_project(&self, repo_id: i64) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM projects WHERE repo_id = ?1",
                params![repo_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn is_full(&self) -> Result<bool> {
        let used: i64 = self.conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
            [],
            |r| r.get(0),
        )?;
        Ok(used >= self.limits.database_bytes)
    }

    /// The repository's project, created if needed. GitHub has just confirmed `user` can push.
    pub fn join_repo(
        &mut self,
        repo_id: i64,
        installation_id: i64,
        name: &str,
        user: i64,
        now: i64,
    ) -> Result<i64> {
        let tx = self.begin()?;
        tx.execute(
            "INSERT INTO projects (name, created_at, repo_id, installation_id, next_check_at)
             VALUES (?1, ?2, ?3, ?4, ?2) ON CONFLICT (repo_id) DO UPDATE
             SET name = excluded.name, installation_id = excluded.installation_id",
            params![name, now, repo_id, installation_id],
        )?;
        let project = tx.query_row(
            "SELECT id FROM projects WHERE repo_id = ?1",
            params![repo_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO members (project_id, user_id, checked_at) VALUES (?1, ?2, ?3)
             ON CONFLICT DO UPDATE SET checked_at = excluded.checked_at",
            params![project, user, now],
        )?;
        tx.commit()?;
        Ok(project)
    }

    /// Projects whose access list is due for a check with GitHub.
    pub fn projects_to_check(&self, now: i64, limit: i64) -> Result<Vec<RepoProject>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, name, repo_id, installation_id FROM projects
             WHERE repo_id IS NOT NULL AND next_check_at <= ?1
               AND EXISTS (SELECT 1 FROM members WHERE project_id = projects.id)
             ORDER BY next_check_at LIMIT ?2",
        )?;
        let rows = st.query_map(params![now, limit], |r| {
            Ok(RepoProject {
                id: r.get(0)?,
                name: r.get(1)?,
                repo_id: r.get(2)?,
                installation_id: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn members_of(&self, project: i64) -> Result<Vec<User>> {
        let mut st = self.conn.prepare_cached(
            "SELECT u.id, u.login, u.github_id FROM members m JOIN users u ON u.id = m.user_id
             WHERE m.project_id = ?1 AND m.checked_at IS NOT NULL",
        )?;
        let rows = st.query_map(params![project], |r| {
            Ok(User {
                id: r.get(0)?,
                login: r.get(1)?,
                github_id: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// GitHub confirmed (`now`) or denied (None) that `user` can push.
    pub fn set_access(&mut self, project: i64, user: i64, confirmed: Option<i64>) -> Result<()> {
        let tx = self.begin()?;
        if let Some(now) = confirmed {
            tx.execute(
                "UPDATE members SET checked_at = ?3 WHERE project_id = ?1 AND user_id = ?2",
                params![project, user, now],
            )?;
        } else {
            tx.execute(
                "DELETE FROM members WHERE project_id = ?1 AND user_id = ?2",
                params![project, user],
            )?;
            tx.execute(
                "DELETE FROM locks WHERE project_id = ?1
                 AND pc_id IN (SELECT id FROM pcs WHERE user_id = ?2)",
                params![project, user],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn check_again_at(&self, project: i64, at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET next_check_at = ?2 WHERE id = ?1",
            params![project, at],
        )?;
        Ok(())
    }

    /// A repository's current name and installation.
    pub fn update_repo(&self, project: i64, name: &str, installation_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET name = ?2, installation_id = ?3 WHERE id = ?1",
            params![project, name, installation_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{new_token, Actor, Limits};
    use std::path::Path;

    const NOW: i64 = 1_000_000;

    fn store() -> Store {
        Store::open(Path::new(":memory:"), Limits::default()).unwrap()
    }

    #[test]
    fn a_reused_name_does_not_take_over_the_account() {
        let mut s = store();
        let test_account = s.add_user("alice", NOW).unwrap();
        let alice = s.sign_in(1, "alice", NOW).unwrap();
        assert_ne!(alice, test_account);
        let newcomer = s.sign_in(2, "Alice", NOW).unwrap(); // the first one renamed, this one took the name
        assert_ne!(newcomer, alice);
        assert_eq!(s.sign_in(1, "alice2", NOW).unwrap(), alice);
        assert_eq!(s.user(alice).unwrap().unwrap().login, "alice2");
        assert_eq!(s.user(newcomer).unwrap().unwrap().login, "Alice");
    }

    #[test]
    fn sessions_end() {
        let mut s = store();
        let u = s.sign_in(1, "alice", NOW).unwrap();
        s.start_session(u, "t1", NOW).unwrap();
        assert!(s.session_user("t1", NOW + SESSION_S - 1).unwrap().is_some());
        assert!(s.session_user("t1", NOW + SESSION_S).unwrap().is_none());
        assert!(s.session_user("t2", NOW).unwrap().is_none());
        s.end_session("t1").unwrap();
        assert!(s.session_user("t1", NOW).unwrap().is_none());
    }

    #[test]
    fn a_code_works_once_and_expires() {
        let mut s = store();
        let u = s.sign_in(1, "alice", NOW).unwrap();
        let (a, b) = (new_token(), new_token());
        assert!(s.start_pairing(&hash(&a), "AAAA", "one", NOW).unwrap());
        assert!(s.start_pairing(&hash(&b), "BBBB", "two", NOW).unwrap());
        assert_eq!(s.pairing_status(&a, NOW).unwrap(), PairingStatus::Pending);
        assert!(s.authenticate(&a, NOW).unwrap().is_none());
        assert_eq!(s.approve_pairing("AAAA", u, NOW).unwrap().unwrap(), "one");
        assert_eq!(s.pairing_status(&a, NOW).unwrap(), PairingStatus::Approved);
        assert!(s.approve_pairing("AAAA", u, NOW).unwrap().is_none());
        let late = NOW + PAIRING_S;
        assert!(s.approve_pairing("BBBB", u, late).unwrap().is_none());
        assert_eq!(s.pairing_status(&b, late).unwrap(), PairingStatus::Expired);
        // a known PC's token can't be started again
        assert!(!s.start_pairing(&hash(&a), "CCCC", "x", NOW).unwrap());
    }

    #[test]
    fn only_your_own_pc_can_be_revoked() {
        let mut s = store();
        let alice = s.sign_in(1, "alice", NOW).unwrap();
        let bob = s.sign_in(2, "bob", NOW).unwrap();
        let pc = s.add_pc(alice, "laptop", &new_token(), NOW).unwrap();
        assert!(!s.revoke_own_pc(bob, pc, NOW).unwrap());
        assert!(s.revoke_own_pc(alice, pc, NOW).unwrap());
        assert!(s.pcs_of(alice).unwrap().is_empty());
    }

    #[test]
    fn access_lapses_without_github_and_ends_when_denied() {
        let mut s = store();
        let u = s.sign_in(1, "alice", NOW).unwrap();
        let token = new_token();
        let id = s.add_pc(u, "laptop", &token, NOW).unwrap();
        let p = s.join_repo(77, 5, "o/r", u, NOW).unwrap();
        assert_eq!(s.join_repo(77, 5, "o/renamed", u, NOW).unwrap(), p);
        assert!(s.has_access(p, id, NOW).unwrap());
        assert!(!s.has_access(p, id, NOW + TRUST_GITHUB_FOR_S).unwrap());
        s.set_access(p, u, Some(NOW + 100)).unwrap();
        assert!(s.has_access(p, id, NOW + TRUST_GITHUB_FOR_S).unwrap());

        let pc = s.authenticate(&token, NOW).unwrap().unwrap();
        let who = Actor {
            pc: &pc,
            agent: "a",
            session: "s",
            change: None,
            signed: None,
        };
        s.lock(p, who, &["src".into()], "", 60, NOW).unwrap();
        s.set_access(p, u, None).unwrap();
        assert!(!s.has_access(p, id, NOW).unwrap());
        assert!(s.active_locks(p, NOW).unwrap().is_empty());
    }

    #[test]
    fn codes() {
        let code = new_code();
        assert_eq!(code.len(), 8);
        assert_ne!(code, new_code());
        let typed = format!(" {}-{} ", code[..4].to_lowercase(), &code[4..]);
        assert_eq!(clean_code(&typed), code);
    }
}

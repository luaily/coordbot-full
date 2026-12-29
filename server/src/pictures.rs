//! Pictures of people and of their agents.
//!
//! A person's picture is the first of these that exists: the Gravatar of an address they typed, the
//! Gravatar of their GitHub email address, their Discord picture, their initial. An agent shows the
//! picture of its Discord bot, or else its person's.
//!
//! The server fetches and serves them, so nobody who looks at a page contacts Gravatar or Discord.
//! Of an email address only the hash that Gravatar works with is kept.

use std::time::Duration;

use reqwest::{redirect, StatusCode};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::store::{hex, Result, Store};

const MAX_BYTES: usize = 200 * 1024;
/// A changed Gravatar shows up here after at most this long.
const FRESH_FOR_S: i64 = 24 * 3600;
const MAX_BOTS: i64 = 20;

/// Lower wins. The number is what the database holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Typed = 0,
    GitHub = 1,
    Discord = 2,
}

/// Where one picture is: a Gravatar hash, or "id/avatar" on Discord.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Face {
    pub user: i64,
    pub source: Source,
    pub at: String,
}

pub struct Pictures {
    http: reqwest::Client,
    gravatar: String,
    discord: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub kind: &'static str,
    pub bytes: Vec<u8>,
}

/// An agent's Discord bot, as the agent's PC describes it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Bot {
    pub id: i64,
    pub client_id: i64,
    pub name: String,
    pub avatar: Option<String>,
}

/// The name Gravatar knows an email address by. None: not an address.
pub fn email_hash(email: &str) -> Option<String> {
    let email = email.trim().to_lowercase();
    let (name, host) = email.split_once('@')?;
    let fine = !name.is_empty() && host.contains('.') && email.len() <= 254;
    (fine && !email.contains(char::is_whitespace)).then(|| hex(&Sha256::digest(email.as_bytes())))
}

/// Where Discord has a picture. None: that can't be the name of one.
pub fn discord_at(id: i64, avatar: &str) -> Option<String> {
    let fine = id > 0
        && (1..=64).contains(&avatar.len())
        && avatar
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    fine.then(|| format!("{id}/{avatar}"))
}

/// Goes by the content, not by what the sender calls it. Only plain images: SVG can hold scripts.
fn kind_of(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

fn picture_of(bytes: Option<Vec<u8>>) -> Option<Picture> {
    let bytes = bytes?;
    let kind = kind_of(&bytes)?;
    Some(Picture { kind, bytes })
}

impl Pictures {
    pub fn new(gravatar: String, discord: String) -> std::result::Result<Pictures, reqwest::Error> {
        let http = reqwest::Client::builder()
            .user_agent("coordbot-server")
            .timeout(Duration::from_secs(8))
            .redirect(redirect::Policy::none())
            .build()?;
        Ok(Pictures {
            http,
            gravatar,
            discord,
        })
    }

    /// None: there is no picture there, or (Gravatar) none that fits for everyone.
    pub async fn fetch(
        &self,
        source: Source,
        at: &str,
    ) -> std::result::Result<Option<Picture>, String> {
        let url = match source {
            Source::Discord => format!("{}/avatars/{at}.png?size=128", self.discord),
            _ => format!("{}/avatar/{at}?s=160&d=404&r=g", self.gravatar),
        };
        let fail = |e: reqwest::Error| e.without_url().to_string();
        let mut res = self.http.get(url).send().await.map_err(fail)?;
        match res.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Ok(None),
            other => return Err(format!("status {other}")),
        }
        let mut bytes = Vec::new();
        while let Some(part) = res.chunk().await.map_err(fail)? {
            if bytes.len() + part.len() > MAX_BYTES {
                return Err("the picture is too big".into());
            }
            bytes.extend_from_slice(&part);
        }
        let kind = kind_of(&bytes).ok_or("that isn't a picture")?;
        Ok(Some(Picture { kind, bytes }))
    }
}

/// Shown when somebody has no picture.
pub fn initial(login: &str) -> Vec<u8> {
    let letter = login
        .chars()
        .find(char::is_ascii_alphanumeric)
        .map_or('?', |c| c.to_ascii_uppercase());
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 160"><path fill="#1b1b1b" d="M0 0h160v160H0z"/><path fill="none" stroke="#4a4a4a" stroke-width="2" d="M80 0v160M0 80h160"/><circle cx="80" cy="80" r="50" fill="#1b1b1b" stroke="#8a8a8a" stroke-width="3"/><text x="80" y="101" text-anchor="middle" fill="#fff" font-family="Roboto,Helvetica,Arial,sans-serif" font-size="60">{letter}</text></svg>"##
    )
    .into_bytes()
}

/// Only for the person themselves (?2) and people who share a project with them. Needs `u`.
const MAY_SEE: &str = "(u.id = ?2 OR EXISTS (
   SELECT 1 FROM members a JOIN members b ON a.project_id = b.project_id
   WHERE a.user_id = u.id AND b.user_id = ?2))";

impl Store {
    /// Notes where a person's picture is now. Returns what to fetch, if that changed.
    pub fn note_face(
        &self,
        user: i64,
        source: Source,
        at: Option<String>,
        now: i64,
    ) -> Result<Option<Face>> {
        let Some(at) = at else {
            self.remove_face(user, source)?;
            return Ok(None);
        };
        let n = self.conn.execute(
            "INSERT INTO faces (user_id, source, ref, checked_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (user_id, source) DO UPDATE
               SET ref = excluded.ref, image = NULL, checked_at = excluded.checked_at
               WHERE ref <> excluded.ref",
            params![user, source as i64, at, now],
        )?;
        Ok((n > 0).then_some(Face { user, source, at }))
    }

    /// Ignored if the picture is somewhere else meanwhile.
    pub fn save_face(&self, face: &Face, picture: Option<&Picture>) -> Result<()> {
        self.conn.execute(
            "UPDATE faces SET image = ?4 WHERE user_id = ?1 AND source = ?2 AND ref = ?3",
            params![
                face.user,
                face.source as i64,
                face.at,
                picture.map(|p| &p.bytes)
            ],
        )?;
        Ok(())
    }

    /// For `Typed` this also ends `hide_face`.
    pub fn remove_face(&self, user: i64, source: Source) -> Result<()> {
        self.conn.execute(
            "DELETE FROM faces WHERE user_id = ?1 AND source = ?2",
            params![user, source as i64],
        )?;
        Ok(())
    }

    /// The person wants their initial: an empty address that wins over the other sources.
    pub fn hide_face(&self, user: i64, now: i64) -> Result<()> {
        self.note_face(user, Source::Typed, Some(String::new()), now)?;
        Ok(())
    }

    /// What the person chose: a typed address (its hash), "" for no picture, None for automatic.
    pub fn chosen_face(&self, user: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT ref FROM faces WHERE user_id = ?1 AND source = 0",
                params![user],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// `login`'s picture, if `viewer` may see it. The second value says where to look again; each
    /// place comes up at most once a day.
    pub fn picture_for(
        &self,
        login: &str,
        viewer: i64,
        now: i64,
    ) -> Result<(Option<Picture>, Vec<Face>)> {
        let sql = format!(
            "SELECT f.user_id, f.source, f.ref, f.image, f.checked_at
             FROM faces f JOIN users u ON u.id = f.user_id
             WHERE u.login = ?1 AND {MAY_SEE} ORDER BY f.source"
        );
        let mut st = self.conn.prepare(&sql)?;
        let mut rows = st.query(params![login, viewer])?;
        let (mut found, mut again) = (None, Vec::new());
        while let Some(r) = rows.next()? {
            let at: String = r.get(2)?;
            if at.is_empty() {
                return Ok((None, Vec::new()));
            }
            let source = match r.get(1)? {
                0 => Source::Typed,
                1 => Source::GitHub,
                _ => Source::Discord,
            };
            let picture = picture_of(r.get(3)?);
            // A new Discord picture has a new address, which only comes with the next sign-in.
            let settled = source == Source::Discord && picture.is_some();
            if !settled && r.get::<_, i64>(4)? <= now - FRESH_FOR_S {
                again.push(Face {
                    user: r.get(0)?,
                    source,
                    at,
                });
            }
            found = found.or(picture);
        }
        for face in &again {
            self.conn.execute(
                "UPDATE faces SET checked_at = ?3 WHERE user_id = ?1 AND source = ?2",
                params![face.user, face.source as i64, now],
            )?;
        }
        Ok((found, again))
    }

    // ---------- the agents' Discord bots ----------

    /// Returns where to fetch the bot's picture, if we don't have it. The inner Err: too many bots.
    pub fn set_bot(
        &self,
        user: i64,
        agent: &str,
        bot: &Bot,
        now: i64,
    ) -> Result<std::result::Result<Option<String>, ()>> {
        let others: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM agent_bots WHERE user_id = ?1 AND agent <> ?2",
            params![user, agent],
            |r| r.get(0),
        )?;
        if others >= MAX_BOTS {
            return Ok(Err(()));
        }
        let have: bool = self.conn.query_row(
            "INSERT INTO agent_bots (user_id, agent, bot_id, client_id, name, avatar, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (user_id, agent) DO UPDATE SET
               image = CASE WHEN bot_id = excluded.bot_id AND avatar IS excluded.avatar
                       THEN image END,
               agent = excluded.agent, bot_id = excluded.bot_id, client_id = excluded.client_id,
               name = excluded.name, avatar = excluded.avatar, updated_at = excluded.updated_at
             RETURNING image IS NOT NULL",
            params![
                user,
                agent,
                bot.id,
                bot.client_id,
                bot.name,
                bot.avatar,
                now
            ],
            |r| r.get(0),
        )?;
        let at = bot.avatar.as_deref().and_then(|a| discord_at(bot.id, a));
        Ok(Ok(at.filter(|_| !have)))
    }

    /// Ignored if the agent has another bot or picture meanwhile.
    pub fn save_bot_picture(
        &self,
        user: i64,
        agent: &str,
        bot: &Bot,
        picture: &Picture,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE agent_bots SET image = ?5
             WHERE user_id = ?1 AND agent = ?2 AND bot_id = ?3 AND avatar IS ?4",
            params![user, agent, bot.id, bot.avatar, picture.bytes],
        )?;
        Ok(())
    }

    pub fn remove_bot(&self, user: i64, agent: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM agent_bots WHERE user_id = ?1 AND agent = ?2",
            params![user, agent],
        )?;
        Ok(())
    }

    /// (agent, bot) of one account.
    pub fn bots_of(&self, user: i64) -> Result<Vec<(String, Bot)>> {
        let mut st = self.conn.prepare(
            "SELECT agent, bot_id, client_id, name, avatar FROM agent_bots
             WHERE user_id = ?1 ORDER BY agent",
        )?;
        let rows = st.query_map(params![user], |r| {
            let bot = Bot {
                id: r.get(1)?,
                client_id: r.get(2)?,
                name: r.get(3)?,
                avatar: r.get(4)?,
            };
            Ok((r.get(0)?, bot))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn bot_picture(&self, login: &str, viewer: i64, agent: &str) -> Result<Option<Picture>> {
        let sql = format!(
            "SELECT b.image FROM agent_bots b JOIN users u ON u.id = b.user_id
             WHERE u.login = ?1 AND b.agent = ?3 AND {MAY_SEE}"
        );
        let bytes = self
            .conn
            .query_row(&sql, params![login, viewer, agent], |r| r.get(0))
            .optional()?;
        Ok(picture_of(bytes.flatten()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_addresses() {
        // the example from Gravatar's documentation
        let hash = "84059b07d4be67b806386c0aad8070a23f18836bbaae342275dc0a83414c32ee";
        assert_eq!(
            email_hash(" MyEmailAddress@example.com ").as_deref(),
            Some(hash)
        );
        for bad in ["", "alice", "@example.com", "a@b", "a b@example.com"] {
            assert_eq!(email_hash(bad), None, "{bad}");
        }
    }

    #[test]
    fn discord_addresses() {
        assert_eq!(discord_at(7, "a_1f").as_deref(), Some("7/a_1f"));
        for bad in ["", "../x", "A", "a?b", "a/b", "a.b"] {
            assert_eq!(discord_at(7, bad), None, "{bad}");
        }
        assert_eq!(discord_at(-7, "ab"), None);
    }

    #[test]
    fn only_plain_images() {
        assert_eq!(kind_of(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(kind_of(b"<svg onload=alert(1)>"), None);
        assert_eq!(kind_of(b""), None);
        let drawn = String::from_utf8(initial("<script>")).unwrap();
        assert!(drawn.contains(">S</text>") && !drawn.contains("script"));
    }
}

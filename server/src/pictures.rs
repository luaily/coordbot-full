//! Profile pictures: the person's Gravatar, or their initial.
//!
//! The server fetches and serves them, so nobody who looks at a page contacts Gravatar. Of the
//! email address only the hash that Gravatar works with is kept.

use std::time::Duration;

use reqwest::{redirect, StatusCode};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::store::{hex, Result, Store};

const MAX_BYTES: usize = 200 * 1024;
/// A changed Gravatar shows up here after at most this long.
const FRESH_FOR_S: i64 = 24 * 3600;

pub struct Gravatar {
    http: reqwest::Client,
    web: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub kind: &'static str,
    pub bytes: Vec<u8>,
}

/// The name Gravatar knows an email address by. None: not an address.
pub fn email_hash(email: &str) -> Option<String> {
    let email = email.trim().to_lowercase();
    let (name, host) = email.split_once('@')?;
    let fine = !name.is_empty() && host.contains('.') && email.len() <= 254;
    (fine && !email.contains(char::is_whitespace)).then(|| hex(&Sha256::digest(email.as_bytes())))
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

impl Gravatar {
    pub fn new(web: String) -> std::result::Result<Gravatar, reqwest::Error> {
        let http = reqwest::Client::builder()
            .user_agent("coordbot-server")
            .timeout(Duration::from_secs(8))
            .redirect(redirect::Policy::none())
            .build()?;
        Ok(Gravatar { http, web })
    }

    /// None: there is no picture for this address, or none fit for everyone.
    pub async fn fetch(&self, hash: &str) -> std::result::Result<Option<Picture>, String> {
        let url = format!("{}/avatar/{hash}?s=160&d=404&r=g", self.web);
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

impl Store {
    pub fn set_picture(&self, user: i64, hash: &str, picture: &Picture, now: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO pictures (user_id, email_hash, image, checked_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (user_id) DO UPDATE SET email_hash = excluded.email_hash,
               image = excluded.image, checked_at = excluded.checked_at",
            params![user, hash, picture.bytes, now],
        )?;
        Ok(())
    }

    /// A later look at Gravatar found this. Ignored if the person chose another address meanwhile.
    pub fn refresh_picture(&self, user: i64, hash: &str, picture: Option<&Picture>) -> Result<()> {
        self.conn.execute(
            "UPDATE pictures SET image = ?3 WHERE user_id = ?1 AND email_hash = ?2",
            params![user, hash, picture.map(|p| &p.bytes)],
        )?;
        Ok(())
    }

    pub fn remove_picture(&self, user: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM pictures WHERE user_id = ?1", params![user])?;
        Ok(())
    }

    pub fn has_picture(&self, user: i64) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pictures WHERE user_id = ?1)",
            params![user],
            |r| r.get(0),
        )?)
    }

    /// `login`'s picture, for somebody who shares a project with them or is them. The second value
    /// is set, at most once a day, when it is time to ask Gravatar again: (account, hash).
    #[allow(clippy::type_complexity)]
    pub fn picture_for(
        &self,
        login: &str,
        viewer: i64,
        now: i64,
    ) -> Result<(Option<Picture>, Option<(i64, String)>)> {
        let found: Option<(i64, String, Option<Vec<u8>>, i64)> = self
            .conn
            .query_row(
                "SELECT p.user_id, p.email_hash, p.image, p.checked_at
                 FROM pictures p JOIN users u ON u.id = p.user_id
                 WHERE u.login = ?1 AND (u.id = ?2 OR EXISTS (
                   SELECT 1 FROM members a JOIN members b ON a.project_id = b.project_id
                   WHERE a.user_id = u.id AND b.user_id = ?2))",
                params![login, viewer],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((user, hash, bytes, checked_at)) = found else {
            return Ok((None, None));
        };
        let mut look_again = None;
        if checked_at <= now - FRESH_FOR_S {
            self.conn.execute(
                "UPDATE pictures SET checked_at = ?2 WHERE user_id = ?1",
                params![user, now],
            )?;
            look_again = Some((user, hash));
        }
        let picture = bytes.and_then(|bytes| {
            let kind = kind_of(&bytes)?;
            Some(Picture { kind, bytes })
        });
        Ok((picture, look_again))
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
    fn only_plain_images() {
        assert_eq!(kind_of(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(kind_of(b"<svg onload=alert(1)>"), None);
        assert_eq!(kind_of(b""), None);
        let drawn = String::from_utf8(initial("<script>")).unwrap();
        assert!(drawn.contains(">S</text>") && !drawn.contains("script"));
    }
}

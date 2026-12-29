//! Discord as a second way to sign in, for accounts that were made with GitHub and linked to it.
//!
//! Asks only who the person is. The token is used once and never stored.

use std::time::Duration;

use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use reqwest::{redirect, Url};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub struct Discord {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    web: String,
}

/// A Discord account. The id decides who it is; the name is only for showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordUser {
    pub id: i64,
    pub name: String,
    /// What Discord calls their current picture.
    pub avatar: Option<String>,
}

impl Discord {
    pub fn new(
        client_id: String,
        client_secret: String,
        web: String,
    ) -> Result<Discord, reqwest::Error> {
        let http = reqwest::Client::builder()
            .user_agent("coordbot-server")
            .timeout(Duration::from_secs(10))
            .redirect(redirect::Policy::none())
            .build()?;
        Ok(Discord {
            http,
            client_id,
            client_secret,
            web,
        })
    }

    pub fn authorize_url(&self, callback: &str, state: &str, verifier: &str) -> String {
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let base = format!("{}/oauth2/authorize", self.web);
        Url::parse_with_params(
            &base,
            [
                ("response_type", "code"),
                ("client_id", self.client_id.as_str()),
                ("scope", "identify"),
                ("redirect_uri", callback),
                ("state", state),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
        )
        .map_or(base, String::from)
    }

    /// Who came back from Discord. None when the code isn't valid (any more).
    pub async fn who(
        &self,
        code: &str,
        verifier: &str,
        callback: &str,
    ) -> Result<Option<DiscordUser>, String> {
        let form = [
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", callback),
            ("code_verifier", verifier),
        ];
        let url = format!("{}/api/v10/oauth2/token", self.web);
        let (status, answer) = read(self.http.post(url).form(&form)).await?;
        if status == 400 && answer["error"] == "invalid_grant" {
            return Ok(None);
        }
        let Some(token) = answer["access_token"].as_str().filter(|_| status == 200) else {
            let why = answer["error"].as_str().unwrap_or("no reason given");
            return Err(format!("sign-in failed with status {status}: {why}"));
        };
        let url = format!("{}/api/v10/users/@me", self.web);
        let (status, me) = read(self.http.get(url).bearer_auth(token)).await?;
        let id = me["id"].as_str().and_then(|id| id.parse::<i64>().ok());
        let name = me["username"].as_str().map(shown);
        let avatar = me["avatar"].as_str().map(str::to_string);
        match (status, id, name) {
            (200, Some(id), Some(name)) if id > 0 && !name.is_empty() => {
                Ok(Some(DiscordUser { id, name, avatar }))
            }
            _ => Err(format!("unexpected answer about the user, status {status}")),
        }
    }
}

fn shown(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect::<String>()
        .trim()
        .to_string()
}

async fn read(req: reqwest::RequestBuilder) -> Result<(u16, Value), String> {
    // without_url: the address could hold a secret
    let res = req.send().await.map_err(|e| e.without_url().to_string())?;
    let status = res.status().as_u16();
    let body = res.bytes().await.map_err(|e| e.without_url().to_string())?;
    Ok((status, serde_json::from_slice(&body).unwrap_or_default()))
}

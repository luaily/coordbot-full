//! GitHub: who is signing in, and who can push to a repository.
//!
//! Access is checked with the App's own key and its "Metadata: read-only" permission. A person's
//! login token is used once, to learn who they are, and is never stored.

use std::time::Duration;

use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::{redirect, Method, StatusCode, Url};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::api::now;
use crate::pictures::email_hash;

pub struct Settings {
    pub client_id: String,
    pub client_secret: String,
    /// The App's private key file, as GitHub hands it out (PEM).
    pub private_key: Vec<u8>,
    /// The App's name in its github.com/apps/<slug> address.
    pub app_slug: String,
    pub web: String,
    pub api: String,
}

pub struct GitHub {
    http: reqwest::Client,
    key: EncodingKey,
    settings: Settings,
}

/// No clear answer: GitHub is down, or our App is set up wrong. Never a reason to remove anyone.
#[derive(Debug)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GitHub: {}", self.0)
    }
}

type Answer<T> = Result<T, Unavailable>;

/// Who signed in. The email address itself goes no further than this module.
pub struct GitHubUser {
    pub id: i64,
    pub login: String,
    /// For their Gravatar. None: GitHub doesn't tell us an address.
    pub email_hash: Option<String>,
}

/// A repository the App is installed on, with a short-lived key to ask about it.
pub struct Repo {
    pub id: i64,
    pub full_name: String,
    pub installation_id: i64,
    token: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    None,
    Push,
    Admin,
}

/// "owner/name", safe to put into a URL.
pub fn valid_repo(full_name: &str) -> bool {
    let Some((owner, name)) = full_name.split_once('/') else {
        return false;
    };
    valid_login(owner)
        && (1..=100).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Company-managed accounts have an underscore in their name.
fn valid_login(login: &str) -> bool {
    (1..=100).contains(&login.len())
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn text(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::to_string)
}

fn odd(what: &str) -> Unavailable {
    Unavailable(format!("unexpected answer about {what}"))
}

impl GitHub {
    pub fn new(settings: Settings) -> Result<GitHub, Box<dyn std::error::Error>> {
        let key = EncodingKey::from_rsa_pem(&settings.private_key)?;
        // A renamed repository answers with a redirect. Follow it only within the same host.
        let policy = redirect::Policy::custom(|a| {
            let same = a.previous().last().and_then(Url::host_str) == a.url().host_str();
            if same && a.previous().len() <= 3 {
                a.follow()
            } else {
                a.stop()
            }
        });
        let http = reqwest::Client::builder()
            .user_agent("coordbot-server")
            .timeout(Duration::from_secs(10))
            .redirect(policy)
            .build()?;
        Ok(GitHub {
            http,
            key,
            settings,
        })
    }

    pub fn install_url(&self) -> String {
        let s = &self.settings;
        format!("{}/apps/{}/installations/new", s.web, s.app_slug)
    }

    // ---------- signing in ----------

    pub fn authorize_url(&self, callback: &str, state: &str, verifier: &str) -> String {
        let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let base = format!("{}/login/oauth/authorize", self.settings.web);
        Url::parse_with_params(
            &base,
            [
                ("client_id", self.settings.client_id.as_str()),
                ("redirect_uri", callback),
                ("state", state),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
        )
        .map_or(base, String::from)
    }

    /// Who came back from GitHub. None when the code isn't valid (any more).
    pub async fn who(
        &self,
        code: &str,
        verifier: &str,
        callback: &str,
    ) -> Answer<Option<GitHubUser>> {
        let s = &self.settings;
        let form = [
            ("client_id", s.client_id.as_str()),
            ("client_secret", s.client_secret.as_str()),
            ("code", code),
            ("redirect_uri", callback),
            ("code_verifier", verifier),
        ];
        let req = self
            .http
            .post(format!("{}/login/oauth/access_token", s.web))
            .header("accept", "application/json")
            .form(&form);
        let Some(answer) = read(req).await? else {
            return Ok(None);
        };
        let Some(token) = text(&answer, "access_token") else {
            // GitHub answers 200 with an error name
            return match answer["error"].as_str() {
                Some("bad_verification_code") => Ok(None),
                other => Err(Unavailable(format!(
                    "sign-in failed: {}",
                    other.unwrap_or("no reason given")
                ))),
            };
        };
        let me = self
            .get("/user", &token)
            .await?
            .ok_or_else(|| odd("the user"))?;
        match (me["id"].as_i64(), text(&me, "login")) {
            (Some(id), Some(login)) if valid_login(&login) => {
                let email_hash = self.email_hash(&me, &token).await;
                Ok(Some(GitHubUser {
                    id,
                    login,
                    email_hash,
                }))
            }
            _ => Err(odd("the user")),
        }
    }

    // ---------- repositories ----------

    /// None: no such repository, or the App isn't installed on it.
    pub async fn repo_by_name(&self, full_name: &str) -> Answer<Option<Repo>> {
        let found = self
            .get(
                &format!("/repos/{full_name}/installation"),
                &self.app_jwt()?,
            )
            .await?;
        let Some(found) = found.filter(|f| f["suspended_at"].is_null()) else {
            return Ok(None);
        };
        let id = found["id"]
            .as_i64()
            .ok_or_else(|| odd("the installation"))?;
        let Some(granted) = self.installation_token(id, json!({})).await? else {
            return Ok(None);
        };
        let token = text(&granted, "token").ok_or_else(|| odd("the installation"))?;
        let Some(repo) = self.get(&format!("/repos/{full_name}"), &token).await? else {
            return Ok(None);
        };
        Repo::from(&repo, id, token).map(Some)
    }

    /// By id, so renaming a repository changes nothing. None: gone, or the App was removed.
    pub async fn repo_by_id(
        &self,
        repo_id: i64,
        installation_id: i64,
        last_name: &str,
    ) -> Answer<Option<Repo>> {
        let only = json!({"repository_ids": [repo_id]});
        if let Some(granted) = self.installation_token(installation_id, only).await? {
            let token = text(&granted, "token").ok_or_else(|| odd("the installation"))?;
            return Repo::from(&granted["repositories"][0], installation_id, token).map(Some);
        }
        // Moved to another owner, or the App was installed again: that makes a new installation.
        let repo = self.repo_by_name(last_name).await?;
        Ok(repo.filter(|r| r.id == repo_id))
    }

    /// What this person may do in the repository, and their current name on GitHub.
    pub async fn access(
        &self,
        repo: &Repo,
        github_id: i64,
        login: &str,
    ) -> Answer<(Access, String)> {
        let mut login = login.to_string();
        for renamed in [false, true] {
            if renamed {
                // Not found under that name, or the name belongs to someone else now.
                let user = self.get(&format!("/user/{github_id}"), &repo.token).await?;
                match user.and_then(|u| text(&u, "login")) {
                    Some(new) if valid_login(&new) && new != login => login = new,
                    _ => break,
                }
            }
            if !valid_login(&login) {
                continue;
            }
            let path = format!("/repos/{}/collaborators/{login}/permission", repo.full_name);
            if let Some(v) = self.get(&path, &repo.token).await? {
                if v["user"]["id"].as_i64() == Some(github_id) {
                    let access = match v["permission"].as_str() {
                        Some("admin") => Access::Admin,
                        Some("write") => Access::Push,
                        Some(_) => Access::None,
                        None => return Err(odd("a collaborator")),
                    };
                    return Ok((access, login));
                }
            }
        }
        Ok((Access::None, login))
    }

    // ---------- requests ----------

    /// Proves we are the App, for a few minutes.
    fn app_jwt(&self) -> Answer<String> {
        let t = now();
        let claims = json!({"iat": t - 60, "exp": t + 300, "iss": self.settings.client_id});
        jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &self.key)
            .map_err(|e| Unavailable(format!("can't use the App's key: {e}")))
    }

    /// Their public address. Without one, the main one: GitHub only tells that if the App has the
    /// permission "Email addresses", and a picture isn't worth failing a sign-in for.
    async fn email_hash(&self, me: &Value, token: &str) -> Option<String> {
        if let Some(hash) = me["email"].as_str().and_then(email_hash) {
            return Some(hash);
        }
        let all = self.get("/user/emails", token).await.ok()??;
        all.as_array()?
            .iter()
            .find(|e| e["primary"] == true && e["verified"] == true)
            .and_then(|e| email_hash(e["email"].as_str()?))
    }

    async fn installation_token(&self, id: i64, mut body: Value) -> Answer<Option<Value>> {
        body["permissions"] = json!({"metadata": "read"});
        let path = format!("/app/installations/{id}/access_tokens");
        let req = self
            .request(Method::POST, &path, &self.app_jwt()?)
            .json(&body);
        read(req).await
    }

    async fn get(&self, path: &str, token: &str) -> Answer<Option<Value>> {
        read(self.request(Method::GET, path, token)).await
    }

    fn request(&self, method: Method, path: &str, token: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.settings.api))
            .bearer_auth(token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
    }
}

impl Repo {
    fn from(v: &Value, installation_id: i64, token: String) -> Answer<Repo> {
        match (v["id"].as_i64(), text(v, "full_name")) {
            (Some(id), Some(full_name)) if valid_repo(&full_name) => Ok(Repo {
                id,
                full_name,
                installation_id,
                token,
            }),
            _ => Err(odd("the repository")),
        }
    }
}

/// None for "not found" (404, or 422 for a repository an installation doesn't cover).
async fn read(req: reqwest::RequestBuilder) -> Answer<Option<Value>> {
    let gone = |e: reqwest::Error| Unavailable(e.without_url().to_string());
    let res = req.send().await.map_err(gone)?;
    match res.status() {
        StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => Ok(None),
        s if s.is_success() => Ok(Some(res.json().await.map_err(gone)?)),
        s => Err(Unavailable(format!("answered {s}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_names() {
        for good in ["luaily/coordbot-full", "a/b.c_d", "corp_x/r"] {
            assert!(valid_repo(good), "{good}");
        }
        for bad in [
            "a", "a/", "/b", "a/..", "a/b/c", "a/b?x", "a b/c", "a/%2e", "",
        ] {
            assert!(!valid_repo(bad), "{bad}");
        }
    }
}

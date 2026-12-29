//! Who may use a repository's project: joining, and asking GitHub again every hour.

use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{json, Value};

use crate::accounts::{RepoProject, User};
use crate::api::{now, ApiError, AppState};
use crate::github::{Access, GitHub, Repo, Unavailable};
use crate::web::SignIn;

const CHECK_EVERY_S: i64 = 3600;
const RETRY_AFTER_S: i64 = 300;

impl From<Unavailable> for ApiError {
    fn from(e: Unavailable) -> Self {
        tracing::warn!("{e}");
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitHub can't be reached to check access. Try again in a moment.",
        )
    }
}

/// Adds the user to the repository's project. Someone with admin access creates it.
pub async fn join(
    state: &AppState,
    sign_in: &SignIn,
    user: User,
    full_name: &str,
) -> Result<Value, ApiError> {
    let gh = &sign_in.github;
    let Some(github_id) = user.github_id else {
        return Err(ApiError::bad("test accounts can't use GitHub repositories"));
    };
    // One answer for every reason, so it doesn't reveal which private repositories exist.
    let refused = || {
        ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "can't use {full_name}: either @{} can't push to it, or coordbot isn't installed \
                 on it. Someone who administers it can install it at {}",
                user.login,
                gh.install_url()
            ),
        )
    };
    let repo = gh.repo_by_name(full_name).await?.ok_or_else(refused)?;
    let (access, _) = gh.access(&repo, github_id, &user.login).await?;
    if access < Access::Push {
        return Err(refused());
    }
    if !sign_in.serves(&repo.full_name) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "this server doesn't take repositories of {}",
                repo.full_name.split('/').next().unwrap_or_default()
            ),
        ));
    }
    let user_id = user.id;
    state
        .db(move |s, _| {
            if s.repo_project(repo.id)?.is_none() {
                if access < Access::Admin {
                    return Err(ApiError::new(
                        StatusCode::FORBIDDEN,
                        format!(
                            "{} doesn't use coordbot yet: one of its administrators has to run \
                             `coordbot connect` first",
                            repo.full_name
                        ),
                    ));
                }
                if s.is_full()? {
                    return Err(ApiError::new(
                        StatusCode::INSUFFICIENT_STORAGE,
                        "this server has no room for new projects",
                    ));
                }
            }
            let (inst, name) = (repo.installation_id, &repo.full_name);
            let id = s.join_repo(repo.id, inst, name, user_id, now())?;
            Ok(json!({"id": id, "name": repo.full_name}))
        })
        .await
}

/// Runs for as long as the server: removes people who can't push any more.
pub async fn keep_checking(state: AppState, gh: std::sync::Arc<GitHub>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        let due = state.db(|s, _| Ok(s.projects_to_check(now(), 20)?)).await;
        for project in due.unwrap_or_default() {
            let id = project.id;
            let wait = match check(&state, &gh, project).await {
                Ok(()) => CHECK_EVERY_S,
                Err(why) => {
                    tracing::warn!("access check of project {id} failed: {why}");
                    RETRY_AFTER_S
                }
            };
            let _ = state
                .db(move |s, _| Ok(s.check_again_at(id, now() + wait)?))
                .await;
        }
    }
}

async fn check(state: &AppState, gh: &GitHub, p: RepoProject) -> Result<(), String> {
    let repo = gh
        .repo_by_id(p.repo_id, p.installation_id, &p.name)
        .await
        .map_err(|e| e.to_string())?;
    let id = p.id;
    let members = state
        .db(move |s, _| Ok(s.members_of(id)?))
        .await
        .map_err(|e| e.to_string())?;
    if let Some(Repo {
        full_name,
        installation_id,
        ..
    }) = &repo
    {
        let (name, inst) = (full_name.clone(), *installation_id);
        state
            .db(move |s, _| Ok(s.update_repo(id, &name, inst)?))
            .await
            .map_err(|e| e.to_string())?;
    }
    for m in members {
        let mut login = m.login.clone();
        let mut access = Access::None;
        if let (Some(repo), Some(github_id)) = (&repo, m.github_id) {
            (access, login) = gh
                .access(repo, github_id, &m.login)
                .await
                .map_err(|e| e.to_string())?;
        }
        let ok = access >= Access::Push;
        if !ok {
            tracing::info!("project {id}: user {} can't push any more, removed", m.id);
        }
        state
            .db(move |s, _| {
                if let (true, Some(github_id)) = (login != m.login, m.github_id) {
                    s.sign_in(github_id, &login, now())?; // renamed on GitHub
                }
                Ok(s.set_access(id, m.id, ok.then(now))?)
            })
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

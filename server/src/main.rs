//! coordbot-server serve
//! coordbot-server backup <folder>   copy the database there (safe while serving), keep the newest 7
//!
//! COORDBOT_DB      database file (default: coordbot.db)
//! COORDBOT_LISTEN  loopback address to listen on (default: 127.0.0.1:8787)
//!
//! Sign-in with GitHub (all of them, or none):
//! COORDBOT_URL                 the address people open, like https://coordbot.example.com
//! COORDBOT_REPO_OWNERS         GitHub accounts whose repositories may use this server, separated
//!                              by commas (* = everyone's)
//! COORDBOT_GITHUB_APP          the App's name in its github.com/apps/<name> address
//! COORDBOT_GITHUB_CLIENT_ID    the App's client ID
//! COORDBOT_GITHUB_SECRET_FILE  file with the App's client secret
//! COORDBOT_GITHUB_KEY_FILE     file with the App's private key (.pem)
//!
//! Signing in with Discord too, for people who linked it (both, or none):
//! COORDBOT_DISCORD_CLIENT_ID    the Discord application's client ID
//! COORDBOT_DISCORD_SECRET_FILE  file with its client secret
//!
//! Test accounts are made with the `dev-` commands (needs COORDBOT_DEV=1). In that mode
//! COORDBOT_GITHUB_WEB, COORDBOT_GITHUB_API, COORDBOT_DISCORD_WEB and COORDBOT_GRAVATAR_WEB can
//! point to stand-ins.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use coordbot_server::access::keep_checking;
use coordbot_server::api::{router, AppState};
use coordbot_server::backup::{backup, KEEP};
use coordbot_server::discord::Discord;
use coordbot_server::github::{GitHub, Settings};
use coordbot_server::pictures::Pictures;
use coordbot_server::store::{new_token, Limits, Store};
use coordbot_server::web::SignIn;

const USAGE: &str = "usage:
  coordbot-server serve
  coordbot-server backup <folder>                      copy the database, keep the newest 7
  coordbot-server dev-pc <login> <pc name>             add a test account's PC, print its token
  coordbot-server dev-project <name> <login>...        add a test project with these members
  coordbot-server dev-revoke <pc id>                   revoke a PC";

type Error = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: &[String]) -> Result<(), Error> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if args.first().is_some_and(|c| c.starts_with("dev-")) && !dev_mode() {
        return Err("dev commands need COORDBOT_DEV=1 (never set it in production)".into());
    }
    match args.as_slice() {
        ["serve"] => serve().await,
        ["backup", folder] => {
            let made = backup(&open()?, Path::new(folder), KEEP, unix_now()?)?;
            println!("{}", made.display());
            Ok(())
        }
        ["dev-pc", login, name] => {
            let (store, now) = (open()?, unix_now()?);
            let user = store.add_user(login, now)?;
            let token = new_token();
            let id = store.add_pc(user, name, &token, now)?;
            println!("pc id: {id}\ntoken: {token}");
            Ok(())
        }
        ["dev-project", name, logins @ ..] if !logins.is_empty() => {
            let (store, now) = (open()?, unix_now()?);
            let project = store.add_project(name, now)?;
            for login in logins {
                store.add_member(project, store.add_user(login, now)?)?;
            }
            println!("project id: {project}");
            Ok(())
        }
        ["dev-revoke", id] => {
            let revoked = open()?.revoke_pc(id.parse()?, unix_now()?)?;
            println!(
                "{}",
                if revoked {
                    "revoked"
                } else {
                    "nothing to revoke"
                }
            );
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

async fn serve() -> Result<(), Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let listen = std::env::var("COORDBOT_LISTEN").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let addr: SocketAddr = listen.parse()?;
    if !addr.ip().is_loopback() {
        return Err(
            "COORDBOT_LISTEN must be a loopback address: the tunnel connects locally".into(),
        );
    }
    let mut state = AppState::new(open()?, Duration::from_secs(30));
    if let Some(sign_in) = sign_in()? {
        let github = sign_in.github.clone();
        state = state.with_sign_in(sign_in);
        tokio::spawn(keep_checking(
            state.clone(),
            github,
            Duration::from_secs(60),
        ));
    } else {
        tracing::warn!("sign-in with GitHub is off: COORDBOT_URL is not set");
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    // Live connections never finish by themselves, so stop at once: SQLite commits are atomic
    // and clients reconnect.
    tokio::select! {
        result = axum::serve(listener, router(state)) => result?,
        result = stop_signal() => result?,
    }
    tracing::info!("stopped");
    Ok(())
}

fn dev_mode() -> bool {
    std::env::var("COORDBOT_DEV").as_deref() == Ok("1")
}

fn sign_in() -> Result<Option<SignIn>, Error> {
    let need = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or(format!("{name} is not set (see the README)"))
    };
    let Ok(url) = need("COORDBOT_URL") else {
        return Ok(None);
    };
    let local = url.starts_with("http://127.0.0.1:") && dev_mode();
    if !(url.starts_with("https://") || local) || url.matches('/').count() != 2 {
        return Err("COORDBOT_URL must be an https:// address without a path".into());
    }
    let file = |name: &str| -> Result<Vec<u8>, Error> {
        let path = need(name)?;
        Ok(std::fs::read(&path).map_err(|e| format!("{name}: can't read {path}: {e}"))?)
    };
    let address = |name: &str, real: &str| match std::env::var(name) {
        Ok(v) if dev_mode() => v,
        _ => real.to_string(),
    };
    let settings = Settings {
        client_id: need("COORDBOT_GITHUB_CLIENT_ID")?,
        client_secret: String::from_utf8(file("COORDBOT_GITHUB_SECRET_FILE")?)?
            .trim()
            .to_string(),
        private_key: file("COORDBOT_GITHUB_KEY_FILE")?,
        app_slug: need("COORDBOT_GITHUB_APP")?,
        web: address("COORDBOT_GITHUB_WEB", "https://github.com"),
        api: address("COORDBOT_GITHUB_API", "https://api.github.com"),
    };
    let discord = match need("COORDBOT_DISCORD_CLIENT_ID") {
        Ok(id) => {
            let secret = String::from_utf8(file("COORDBOT_DISCORD_SECRET_FILE")?)?;
            let web = address("COORDBOT_DISCORD_WEB", "https://discord.com");
            Some(Arc::new(Discord::new(id, secret.trim().into(), web)?))
        }
        Err(_) => None,
    };
    let pictures = Pictures::new(
        address("COORDBOT_GRAVATAR_WEB", "https://gravatar.com"),
        address("COORDBOT_DISCORD_CDN", "https://cdn.discordapp.com"),
    )?;
    Ok(Some(SignIn {
        github: Arc::new(GitHub::new(settings)?),
        discord,
        pictures: Arc::new(pictures),
        url,
        owners: need("COORDBOT_REPO_OWNERS")?
            .split(',')
            .map(|o| o.trim().to_string())
            .collect(),
    }))
}

async fn stop_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = term.recv() => Ok(()),
    }
}

fn open() -> Result<Store, Error> {
    let path = std::env::var_os("COORDBOT_DB").unwrap_or_else(|| "coordbot.db".into());
    Ok(Store::open(&PathBuf::from(path), Limits::default())?)
}

fn unix_now() -> Result<i64, Error> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?)
}

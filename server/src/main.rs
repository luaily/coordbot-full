//! coordbot-server serve
//!
//! COORDBOT_DB      database file (default: coordbot.db)
//! COORDBOT_LISTEN  loopback address to listen on (default: 127.0.0.1:8787)
//!
//! Until sign-in exists, test accounts are made with the `dev-` commands (needs COORDBOT_DEV=1).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use coordbot_server::api::{router, AppState};
use coordbot_server::store::{new_token, Limits, Store};

const USAGE: &str = "usage:
  coordbot-server serve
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
    if args.first().is_some_and(|c| c.starts_with("dev-"))
        && std::env::var("COORDBOT_DEV").as_deref() != Ok("1")
    {
        return Err("dev commands need COORDBOT_DEV=1 (never set it in production)".into());
    }
    match args.as_slice() {
        ["serve"] => serve().await,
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
    let state = AppState::new(open()?, Duration::from_secs(30));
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

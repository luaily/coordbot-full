//! Live lobbies, in memory only. A lobby exists while at least one connection is in it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

/// Messages a slow connection may fall behind before it is told to resync.
const BACKLOG: usize = 256;
const MAX_PER_LOBBY: usize = 200;
const MAX_PER_PC: usize = 20;

#[derive(Clone, Debug, Serialize)]
pub struct Presence {
    /// Set by `join`; names this connection in `joined` and `left` messages.
    pub conn: u64,
    pub user: String,
    pub pc: String,
    pub pc_id: i64,
    pub agent: String,
    pub session: String,
}

struct Lobby {
    tx: broadcast::Sender<Arc<str>>,
    online: HashMap<u64, Presence>,
}

#[derive(Default)]
struct Inner {
    next_conn: u64,
    lobbies: HashMap<i64, Lobby>,
}

#[derive(Clone, Default)]
pub struct Lobbies(Arc<Mutex<Inner>>);

impl Lobbies {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Joins a project's lobby and returns who is online, including the newcomer. The others only
    /// hear about the newcomer: sending everyone the full list on every join floods a big lobby.
    /// None when the lobby or this PC has too many connections. Dropping the guard leaves.
    pub fn join(&self, project: i64, mut who: Presence) -> Option<Joined> {
        let mut inner = self.lock();
        if let Some(lobby) = inner.lobbies.get(&project) {
            let same_pc = lobby.online.values().filter(|p| p.pc_id == who.pc_id);
            if lobby.online.len() >= MAX_PER_LOBBY || same_pc.count() >= MAX_PER_PC {
                return None;
            }
        }
        inner.next_conn += 1;
        who.conn = inner.next_conn;
        let lobby = inner.lobbies.entry(project).or_insert_with(|| Lobby {
            tx: broadcast::channel(BACKLOG).0,
            online: HashMap::new(),
        });
        lobby.send(&json!({"kind": "joined", "who": who})); // before subscribing: not to itself
        let rx = lobby.tx.subscribe();
        let membership = Membership {
            lobbies: self.clone(),
            project,
            conn: who.conn,
        };
        lobby.online.insert(who.conn, who);
        Some(Joined {
            membership,
            rx,
            online: lobby.present(),
        })
    }

    pub fn publish(&self, project: i64, message: &str) {
        if let Some(lobby) = self.lock().lobbies.get(&project) {
            let _ = lobby.tx.send(message.into()); // fails only when nobody listens
        }
    }

    pub fn online(&self, project: i64) -> Vec<Presence> {
        self.lock()
            .lobbies
            .get(&project)
            .map(Lobby::present)
            .unwrap_or_default()
    }

    pub fn count(&self) -> usize {
        self.lock().lobbies.len()
    }
}

impl Lobby {
    fn present(&self) -> Vec<Presence> {
        let mut online: Vec<_> = self.online.values().cloned().collect();
        online.sort_by_key(|p| p.conn);
        online
    }

    fn send(&self, message: &Value) {
        let _ = self.tx.send(message.to_string().into());
    }
}

pub struct Joined {
    pub membership: Membership,
    pub rx: broadcast::Receiver<Arc<str>>,
    pub online: Vec<Presence>,
}

pub struct Membership {
    lobbies: Lobbies,
    project: i64,
    conn: u64,
}

impl Drop for Membership {
    fn drop(&mut self) {
        let mut inner = self.lobbies.lock();
        if let Some(lobby) = inner.lobbies.get_mut(&self.project) {
            lobby.online.remove(&self.conn);
            if lobby.online.is_empty() {
                inner.lobbies.remove(&self.project);
            } else {
                lobby.send(&json!({"kind": "left", "conn": self.conn}));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_pc(pc_id: i64) -> Presence {
        Presence {
            conn: 0,
            user: "u".into(),
            pc: "p".into(),
            pc_id,
            agent: "a".into(),
            session: "s".into(),
        }
    }

    #[test]
    fn connection_limits() {
        let lobbies = Lobbies::default();
        let mut held: Vec<_> = (0..MAX_PER_PC)
            .map(|_| lobbies.join(1, on_pc(1)).unwrap())
            .collect();
        assert!(lobbies.join(1, on_pc(1)).is_none(), "one PC took too many");
        assert!(lobbies.join(2, on_pc(1)).is_some(), "limits are per lobby");
        for i in MAX_PER_PC..MAX_PER_LOBBY {
            held.push(lobbies.join(1, on_pc(100 + i as i64)).unwrap());
        }
        assert!(lobbies.join(1, on_pc(9999)).is_none(), "the lobby is full");
        held.pop();
        assert!(lobbies.join(1, on_pc(9999)).is_some());
        drop(held);
        assert_eq!(lobbies.count(), 0);
    }
}

//! Copies of the database, made while the server runs.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags};

use crate::store::Store;

pub const KEEP: usize = 7;

/// Writes a checked copy into `folder`, then deletes all but the newest `keep` copies.
pub fn backup(
    store: &Store,
    folder: &Path,
    keep: usize,
    now: i64,
) -> Result<PathBuf, Box<dyn Error>> {
    let stamp: String = store.conn.query_row(
        "SELECT strftime('%Y-%m-%d-%H%M%S', ?1, 'unixepoch')",
        params![now],
        |r| r.get(0),
    )?;
    let made = folder.join(format!("coordbot-{stamp}.db"));
    if made.exists() {
        return Err(format!("{} already exists", made.display()).into());
    }
    let unfinished = folder.join("unfinished.tmp");
    if unfinished.exists() {
        fs::remove_file(&unfinished)?;
    }
    let copied = copy(store, &unfinished);
    if copied.is_err() {
        let _ = fs::remove_file(&unfinished);
    }
    copied?;
    fs::rename(&unfinished, &made)?;

    let mut copies: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.starts_with("coordbot-") && name.ends_with(".db")
        })
        .collect();
    copies.sort(); // the names sort by date
    for old in copies.iter().rev().skip(keep) {
        fs::remove_file(old)?;
    }
    Ok(made)
}

fn copy(store: &Store, to: &Path) -> Result<(), Box<dyn Error>> {
    let to_text = to.to_str().ok_or("the folder's name isn't valid text")?;
    store.conn.execute("VACUUM INTO ?1", params![to_text])?;
    let copy = Connection::open_with_flags(to, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let verdict: String = copy.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if verdict != "ok" {
        return Err(format!("the copy is damaged: {verdict}").into());
    }
    fs::File::open(to)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Limits;

    #[test]
    fn copies_can_be_opened_and_old_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("backups");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("notes.txt"), "mine").unwrap();
        let store = Store::open(&dir.path().join("live.db"), Limits::default()).unwrap();
        store.add_user("alice", 1).unwrap();
        let mut last = PathBuf::new();
        for day in 0..5 {
            last = backup(&store, &folder, 3, 1_800_000_000 + day * 86_400).unwrap();
        }
        assert!(backup(&store, &folder, 3, 1_800_000_000 + 4 * 86_400).is_err());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 4); // 3 copies and the notes
        let copy = Store::open(&last, Limits::default()).unwrap();
        let login: String = copy
            .conn
            .query_row("SELECT login FROM users", [], |r| r.get(0))
            .unwrap();
        assert_eq!(login, "alice");
    }
}

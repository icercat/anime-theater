use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::util::now;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct User {
    pub name: String,
    pub salt: String,
    pub hash: String,
    pub iterations: u32,
    /// True while the account still uses the well-known admin/admin password.
    pub default_password: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct CustomSource {
    pub id: String,
    pub name: String,
    /// RSS or Torznab URL containing `{query}`.
    pub url: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct LibraryItem {
    pub title: String,
    pub source: String,
    pub added: i64,
    /// Season this item was added with, when it is one of several single episodes.
    pub season: Option<String>,
    /// Download every file as soon as the list of files is known.
    pub all: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
pub struct Progress {
    pub position: f64,
    pub duration: f64,
    pub updated: i64,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    pub server_id: String,
    pub user: User,
    /// SHA-256 of the session token -> expiry (unix seconds).
    pub sessions: BTreeMap<String, i64>,
    pub disabled_sources: BTreeSet<String>,
    pub custom_sources: Vec<CustomSource>,
    pub library: BTreeMap<String, LibraryItem>,
    /// Info hashes waiting for a free download slot, in order.
    pub queue: Vec<String>,
    /// "<info hash>:<file index>" -> playback position.
    pub progress: BTreeMap<String, Progress>,
    /// Upload credit per torrent, including completed sessions.
    pub uploaded: BTreeMap<String, u64>,
}

/// A small JSON file is enough for one user and avoids keeping a database in memory.
pub struct Store {
    path: PathBuf,
    state: Mutex<State>,
}

impl Store {
    pub fn open(path: PathBuf) -> anyhow::Result<Self> {
        let mut state: State = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .map_err(|e| anyhow::anyhow!("{} is damaged: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        let t = now();
        state.sessions.retain(|_, exp| *exp > t);
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    pub fn read<R>(&self, f: impl FnOnce(&State) -> R) -> R {
        f(&self.state.lock().unwrap())
    }

    /// Change the state and write it to disk before returning.
    pub fn update<R>(&self, f: impl FnOnce(&mut State) -> R) -> anyhow::Result<R> {
        let mut state = self.state.lock().unwrap();
        let r = f(&mut state);
        let tmp = self.path.with_extension("tmp");
        write_private(&tmp, &serde_json::to_vec(&*state)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(r)
    }
}

fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

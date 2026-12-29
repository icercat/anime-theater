//! Torrent engine: a thin layer over librqbit that never blocks a web request on peers.

use std::{
    collections::{HashMap, HashSet},
    net::{Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, DhtSessionConfig,
    ListenerMode, ListenerOptions, ManagedTorrent, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStatsState, api::TorrentIdOrHash, dht::DhtPersistenceConfig,
    limits::LimitsConfig,
};
use serde::{Deserialize, Serialize};
use tokio::{sync::Semaphore, task::AbortHandle};

use crate::{
    config::Config,
    search,
    store::{LibraryItem, Progress, Store},
    subtitles::belongs_to,
    util::{disk_space, now},
};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(600);
/// Every open playback stream holds one slot, so this must stay well above the number of viewers.
const IO_SLOTS: usize = 16;
const TRACKERS: &[&str] = &[
    "http://nyaa.tracker.wf:7777/announce",
    "http://t.acg.rip:6699/announce",
    "http://tr.bangumi.moe:6969/announce",
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://tracker.torrent.eu.org:451/announce",
];

#[derive(Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Video,
    Subtitle,
    Audio,
    Other,
}

pub fn kind_of(path: &str) -> Kind {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mkv" | "mp4" | "m4v" | "webm" | "avi" | "mov" | "ts" | "m2ts" | "wmv" | "flv" | "mpg"
        | "mpeg" => Kind::Video,
        "ass" | "ssa" | "srt" | "vtt" => Kind::Subtitle,
        "mka" | "flac" | "mp3" | "aac" | "m4a" | "ogg" | "opus" | "wav" => Kind::Audio,
        _ => Kind::Other,
    }
}

#[derive(Serialize, Clone)]
pub struct FileView {
    pub index: usize,
    pub path: String,
    pub size: u64,
    pub done: u64,
    pub selected: bool,
    pub kind: Kind,
    pub watched: Option<Progress>,
}

#[derive(Serialize, Clone)]
pub struct TorrentView {
    pub id: String,
    pub title: String,
    pub source: String,
    pub added: i64,
    pub season: Option<String>,
    /// resolving | queued | choose | checking | downloading | paused | done | error
    pub state: &'static str,
    pub error: Option<String>,
    pub size: u64,
    pub done: u64,
    pub down_bps: u64,
    pub up_bps: u64,
    pub uploaded_bytes: u64,
    pub seeding: bool,
    pub peers: u32,
    pub videos: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
}

enum Pending {
    Resolving(AbortHandle),
    Choose(Vec<(String, u64)>),
    Failed(String),
}

/// The engine counter is per live session, and falls back to zero on pause.
#[derive(Default)]
struct UploadMeter {
    total: u64,
    last: u64,
    saved: u64,
    since: Option<Instant>,
}

impl UploadMeter {
    fn restored(total: u64) -> Self {
        Self {
            total,
            saved: total,
            ..Self::default()
        }
    }

    fn observe(&mut self, session: u64) {
        let delta = session.checked_sub(self.last).unwrap_or(session);
        self.total = self.total.saturating_add(delta);
        self.last = session;
    }

    fn reached(&mut self, finished: bool, size: u64, ratio: f64, hours: u64) -> bool {
        if !finished || size == 0 {
            self.since = None;
            return false;
        }
        let age = self.since.get_or_insert_with(Instant::now).elapsed();
        let uploaded = if ratio == 1.0 {
            self.total >= size
        } else {
            self.total as f64 >= ratio * size as f64
        };
        uploaded || (hours > 0 && age.as_secs() >= hours.saturating_mul(3600))
    }
}

pub struct Engine {
    session: Arc<Session>,
    pending: Mutex<HashMap<String, Pending>>,
    uploads: Mutex<HashMap<String, UploadMeter>>,
    store: Arc<Store>,
    http: reqwest::Client,
    meta_dir: PathBuf,
    download_dir: PathBuf,
    max_active: usize,
    /// Looking for the file list of many torrents at once would open hundreds of connections.
    resolving: Semaphore,
}

/// What to add, and how.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct NewTorrent {
    pub link: String,
    pub title: String,
    pub source: String,
    pub season: Option<String>,
    /// Download every file instead of asking when there are several videos.
    pub all: bool,
}

fn bps(kbps: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(kbps.saturating_mul(1024))
}

impl Engine {
    pub async fn start(
        cfg: &Config,
        store: Arc<Store>,
        http: reqwest::Client,
    ) -> anyhow::Result<Arc<Self>> {
        let opts = SessionOptions {
            dht: Some(DhtSessionConfig {
                persistence: Some(DhtPersistenceConfig {
                    config_filename: Some(cfg.config_dir.join("dht.json")),
                    // The default of one minute would keep NAS disks from ever sleeping.
                    dump_interval: Some(Duration::from_secs(3600)),
                }),
                ..Default::default()
            }),
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(cfg.config_dir.join("torrents")),
            }),
            // Incoming connections cannot arrive through a SOCKS proxy and would leak the real address.
            listen: cfg.socks_proxy.is_none().then(|| ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: SocketAddr::from((Ipv6Addr::UNSPECIFIED, cfg.bt_port)),
                enable_upnp_port_forwarding: cfg.upnp,
                max_pending_incoming_handshake_checks: 32,
                ..Default::default()
            }),
            connect: Some(ConnectionOptions {
                proxy_url: cfg.socks_proxy.clone(),
                ..Default::default()
            }),
            concurrent_init_limit: Some(1),
            runtime_worker_threads: Some(IO_SLOTS),
            ratelimits: LimitsConfig {
                download_bps: bps(cfg.max_download_kbps),
                upload_bps: bps(cfg.max_upload_kbps),
            },
            trackers: TRACKERS.iter().filter_map(|t| t.parse().ok()).collect(),
            peer_limit: Some(cfg.peer_limit),
            disable_local_service_discovery: true,
            ..Default::default()
        };
        let session = Session::new_with_opts(cfg.download_dir.clone(), opts)
            .await
            .context("cannot start the torrent engine")?;
        let engine = Arc::new(Self {
            session,
            pending: Mutex::default(),
            uploads: Mutex::default(),
            store,
            http,
            meta_dir: cfg.config_dir.join("meta"),
            download_dir: cfg.download_dir.clone(),
            max_active: cfg.max_active,
            resolving: Semaphore::new(4),
        });
        engine.restore_choices().await;
        Ok(engine)
    }

    /// Torrents still waiting for a file choice are kept as .torrent files across restarts.
    async fn restore_choices(self: &Arc<Self>) {
        for id in self
            .store
            .read(|s| s.library.keys().cloned().collect::<Vec<_>>())
        {
            if self.get(&id).is_some() {
                continue;
            }
            let state = match std::fs::read(self.meta_path(&id)) {
                Ok(b) => self.inspect(b).await.map(|(_, f)| Pending::Choose(f)),
                Err(_) => Err(anyhow::anyhow!(
                    "伺服器重新啟動時尚未取得種子資訊，請重新加入"
                )),
            };
            self.pending.lock().unwrap().insert(
                id,
                state.unwrap_or_else(|e| Pending::Failed(format!("{e:#}"))),
            );
        }
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.meta_dir.join(format!("{id}.torrent"))
    }

    pub fn get(&self, id: &str) -> Option<Arc<ManagedTorrent>> {
        self.session.get(TorrentIdOrHash::parse(id).ok()?)
    }

    pub async fn stop(&self) {
        for t in self.all_handles() {
            if !t.is_paused() {
                self.record_upload(&t, false);
            }
        }
        self.flush_uploads();
        self.session.stop().await;
    }

    fn all_handles(&self) -> Vec<Arc<ManagedTorrent>> {
        self.session
            .with_torrents(|it| it.map(|(_, t)| t.clone()).collect())
    }

    fn record_upload(&self, t: &ManagedTorrent, pausing: bool) {
        let id = t.info_hash().as_string();
        let bytes = t.stats().uploaded_bytes;
        let mut uploads = self.uploads.lock().unwrap();
        let m = uploads
            .entry(id.clone())
            .or_insert_with(|| self.restored_upload(&id));
        m.observe(bytes);
        if pausing {
            m.last = 0;
            m.since = None;
        }
    }

    fn restored_upload(&self, id: &str) -> UploadMeter {
        UploadMeter::restored(
            self.store
                .read(|s| s.uploaded.get(id).copied().unwrap_or(0)),
        )
    }

    fn flush_uploads(&self) {
        let mut meters = self.uploads.lock().unwrap();
        if meters.values().all(|m| m.saved == m.total) {
            return;
        }
        let result = self.store.update(|s| {
            for (id, m) in meters.iter() {
                if m.total != m.saved && s.library.contains_key(id) {
                    s.uploaded.insert(id.clone(), m.total);
                }
            }
        });
        if let Err(e) = result {
            tracing::warn!("cannot save upload counters: {e:#}");
        } else {
            for meter in meters.values_mut() {
                meter.saved = meter.total;
            }
        }
    }

    /// Read a .torrent file without starting it.
    async fn inspect(&self, bytes: Vec<u8>) -> anyhow::Result<(String, Vec<(String, u64)>)> {
        let opts = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        match self
            .session
            .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await?
        {
            AddTorrentResponse::ListOnly(l) => Ok((l.info_hash.as_string(), list_files(&l)?)),
            _ => bail!("unexpected engine response"),
        }
    }

    /// Add a magnet link or .torrent URL. Returns the info hash at once; peers are contacted later.
    pub async fn add(self: &Arc<Self>, new: &NewTorrent) -> anyhow::Result<String> {
        let mut link = new.link.trim().to_owned();
        let mut bytes = None;
        if link.starts_with("http://") || link.starts_with("https://") {
            let res = self
                .http
                .get(&link)
                .send()
                .await
                .context("無法下載種子檔")?;
            // Indexers such as Jackett answer with a redirect to a magnet link.
            let magnet = res
                .headers()
                .get("location")
                .and_then(|l| l.to_str().ok())
                .filter(|l| res.status().is_redirection() && l.starts_with("magnet:"));
            if let Some(m) = magnet {
                link = m.to_owned();
            } else {
                if !res.status().is_success() {
                    bail!("種子檔下載失敗（HTTP {}）", res.status().as_u16());
                }
                bytes = Some(search::read_limited(res, 10 * 1024 * 1024).await?);
            }
        }
        if let Some(bytes) = bytes {
            let (id, files) = self
                .inspect(bytes.clone())
                .await
                .context("這不是有效的種子檔")?;
            if self.known(&id) {
                self.add_again(&id, new).await?;
                return Ok(id);
            }
            self.remember(&id, new, files.first().map(|f| f.0.as_str()))?;
            self.resolved(&id, &bytes, files).await?;
            return Ok(id);
        }
        let id = search::magnet_hash(&link).context("這不是有效的磁力連結")?;
        if self.known(&id) {
            self.add_again(&id, new).await?;
            return Ok(id);
        }
        self.remember(&id, new, None)?;
        // The engine wants hex hashes while some sites use base32.
        let query = link.split_once('?').map_or("", |(_, q)| q);
        let rest: String = query
            .split('&')
            .filter(|p| p.starts_with("tr=") || p.starts_with("dn="))
            .map(|p| format!("&{p}"))
            .collect();
        let magnet = format!("magnet:?xt=urn:btih:{id}{rest}");
        let (this, key) = (self.clone(), id.clone());
        // Hold the lock so the task cannot report a result before its entry exists.
        let mut pending = self.pending.lock().unwrap();
        let task = tokio::spawn(async move {
            let _slot = this.resolving.acquire().await;
            let r = tokio::time::timeout(RESOLVE_TIMEOUT, this.resolve(&key, &magnet))
                .await
                .unwrap_or_else(|_| {
                    Err(anyhow::anyhow!(
                        "找不到可用的來源，10 分鐘內沒有取得種子資訊"
                    ))
                });
            if let Err(e) = r {
                this.pending
                    .lock()
                    .unwrap()
                    .insert(key, Pending::Failed(format!("{e:#}")));
            }
        });
        pending.insert(id.clone(), Pending::Resolving(task.abort_handle()));
        Ok(id)
    }

    /// Something already in the library was added once more, now as part of a season or as a whole.
    async fn add_again(&self, id: &str, new: &NewTorrent) -> anyhow::Result<()> {
        if new.season.is_none() && !new.all {
            return Ok(());
        }
        self.store.update(|s| {
            if let Some(i) = s.library.get_mut(id) {
                i.all |= new.all;
                if new.season.is_some() {
                    i.season = new.season.clone();
                    i.title = new.title.clone();
                }
            }
        })?;
        // While the file list is still unknown, `all` takes effect as soon as it arrives.
        let files = if new.all {
            self.view(id, true).map_or(0, |v| v.files.len())
        } else {
            0
        };
        if files > 0 {
            self.select(id, (0..files).collect(), false).await
        } else {
            Ok(())
        }
    }

    fn known(&self, id: &str) -> bool {
        self.get(id).is_some()
            || matches!(
                self.pending.lock().unwrap().get(id),
                Some(Pending::Resolving(_) | Pending::Choose(_))
            )
    }

    fn remember(&self, id: &str, new: &NewTorrent, fallback: Option<&str>) -> anyhow::Result<()> {
        let title = [new.title.trim(), fallback.unwrap_or(id)]
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or(id);
        let item = LibraryItem {
            title: title.to_owned(),
            source: new.source.clone(),
            added: now(),
            season: new.season.clone(),
            all: new.all,
        };
        self.store
            .update(|s| s.library.insert(id.to_owned(), item))
            .map(drop)
    }

    async fn resolve(self: &Arc<Self>, id: &str, magnet: &str) -> anyhow::Result<()> {
        let opts = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        match self
            .session
            .add_torrent(AddTorrent::from_url(magnet), Some(opts))
            .await?
        {
            AddTorrentResponse::ListOnly(l) => {
                let files = list_files(&l)?;
                self.resolved(id, &l.torrent_bytes, files).await
            }
            _ => Ok(()),
        }
    }

    /// One video, or a season the user asked for: start. Any other batch: wait for a choice.
    async fn resolved(
        &self,
        id: &str,
        bytes: &[u8],
        files: Vec<(String, u64)>,
    ) -> anyhow::Result<()> {
        std::fs::write(self.meta_path(id), bytes)?;
        let videos = files
            .iter()
            .filter(|(p, _)| kind_of(p) == Kind::Video)
            .count();
        let all = (0..files.len()).collect();
        self.pending
            .lock()
            .unwrap()
            .insert(id.to_owned(), Pending::Choose(files));
        let want_all = self
            .store
            .read(|s| s.library.get(id).is_some_and(|i| i.all));
        if videos <= 1 || want_all {
            self.select(id, all, false).await
        } else {
            Ok(())
        }
    }

    /// Torrents that are downloading right now.
    fn active(&self) -> usize {
        self.session
            .with_torrents(|it| it.map(|(_, t)| t.clone()).collect::<Vec<_>>())
            .iter()
            .filter(|t| !t.is_paused() && !t.stats().finished)
            .count()
    }

    fn set_queued(&self, id: &str, queued: bool) -> anyhow::Result<()> {
        if self.store.read(|s| s.queue.iter().any(|q| q == id)) == queued {
            return Ok(());
        }
        self.store.update(|s| {
            s.queue.retain(|q| q != id);
            if queued {
                s.queue.push(id.to_owned());
            }
        })
    }

    /// Start waiting downloads while there are free slots.
    async fn run_queue(&self) {
        while self.active() < self.max_active {
            let Some(id) = self.store.read(|s| s.queue.first().cloned()) else {
                return;
            };
            if let Some(t) = self.get(&id)
                && t.wait_until_initialized().await.is_ok()
                && t.is_paused()
                && !t.stats().finished
                && let Err(e) = self.session.unpause(&t).await
            {
                tracing::warn!("cannot start {id}: {e:#}");
            }
            if self.set_queued(&id, false).is_err() {
                return;
            }
        }
    }

    /// Download these files in addition to the ones already selected. `now` skips the queue, for
    /// something the user wants to watch at once.
    pub async fn select(&self, id: &str, files: HashSet<usize>, now: bool) -> anyhow::Result<()> {
        if files.is_empty() {
            bail!("請至少選擇一個檔案");
        }
        if let Some(t) = self.get(id) {
            let current = t.only_files();
            let count = t.with_metadata(|m| m.file_infos.len())?;
            if files.iter().any(|f| *f >= count) {
                bail!("找不到檔案");
            }
            // None means everything is selected already.
            if let Some(current) = current {
                let names = t.with_metadata(|m| {
                    m.file_infos
                        .iter()
                        .map(|f| f.relative_filename.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                })?;
                let files = with_subtitles(files, &names);
                let all: HashSet<usize> = current.iter().copied().chain(files).collect();
                if all.len() != current.len() {
                    t.wait_until_initialized().await?;
                    self.check_space(&t, &all)?;
                    self.session.update_only_files(&t, &all).await?;
                }
            }
            if t.is_paused() && !t.stats().finished {
                if now || self.active() < self.max_active {
                    self.session.unpause(&t).await?;
                    self.set_queued(id, false)?;
                } else {
                    self.set_queued(id, true)?;
                }
            }
            return Ok(());
        }
        let (need, files): (u64, _) = match self.pending.lock().unwrap().get(id) {
            Some(Pending::Choose(list)) => {
                if files.iter().any(|f| *f >= list.len()) {
                    bail!("找不到檔案");
                }
                let names: Vec<String> = list.iter().map(|f| f.0.clone()).collect();
                let files = with_subtitles(files, &names);
                (files.iter().map(|f| list[*f].1).sum(), files)
            }
            Some(Pending::Resolving(_)) => bail!("還在取得種子資訊，請稍候"),
            Some(Pending::Failed(e)) => bail!("{e}"),
            None => bail!("找不到這個項目"),
        };
        let free = disk_space(&self.download_dir).0;
        if need > free {
            bail!("空間不足：需要 {}，剩餘 {}", human(need), human(free));
        }
        let bytes = std::fs::read(self.meta_path(id)).context("種子資訊遺失，請刪除後重新加入")?;
        let mut only: Vec<usize> = files.into_iter().collect();
        only.sort_unstable();
        let wait = !now && self.active() >= self.max_active;
        let opts = AddTorrentOptions {
            only_files: Some(only),
            overwrite: true,
            paused: wait,
            ..Default::default()
        };
        self.set_queued(id, wait)?;
        self.session
            .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await?;
        self.pending.lock().unwrap().remove(id);
        let _ = std::fs::remove_file(self.meta_path(id));
        Ok(())
    }

    fn check_space(&self, t: &ManagedTorrent, files: &HashSet<usize>) -> anyhow::Result<()> {
        let done = t.stats().file_progress;
        let need: u64 = t.with_metadata(|m| {
            files
                .iter()
                .map(|i| {
                    m.file_infos[*i]
                        .len
                        .saturating_sub(done.get(*i).copied().unwrap_or(0))
                })
                .sum()
        })?;
        let free = disk_space(&self.download_dir).0;
        if need > free {
            bail!("空間不足：需要 {}，剩餘 {}", human(need), human(free));
        }
        Ok(())
    }

    pub async fn set_paused(&self, id: &str, paused: bool) -> anyhow::Result<()> {
        let t = self.get(id).context("這個項目還沒開始下載")?;
        // Either choice of the user replaces waiting in the queue.
        self.set_queued(id, false)?;
        if t.is_paused() == paused {
            return Ok(());
        }
        if paused {
            self.record_upload(&t, false);
            self.session.pause(&t).await?;
            self.record_upload(&t, true);
            self.flush_uploads();
            Ok(())
        } else {
            self.session.unpause(&t).await
        }
    }

    pub async fn delete(&self, id: &str, files: bool) -> anyhow::Result<()> {
        if let Some(Pending::Resolving(task)) = self.pending.lock().unwrap().remove(id) {
            task.abort();
        }
        let _ = std::fs::remove_file(self.meta_path(id));
        if self.get(id).is_some() {
            self.session
                .delete(TorrentIdOrHash::parse(id)?, files)
                .await?;
        }
        self.uploads.lock().unwrap().remove(id);
        self.store.update(|s| {
            s.uploaded.remove(id);
            s.library.remove(id);
            s.queue.retain(|q| q != id);
            let prefix = format!("{id}:");
            s.progress.retain(|k, _| !k.starts_with(&prefix));
        })
    }

    pub fn list(&self) -> Vec<TorrentView> {
        self.library(false)
    }

    /// Album clients can retrieve the file list and watch positions in one authenticated call.
    pub fn library(&self, with_files: bool) -> Vec<TorrentView> {
        let mut ids: HashSet<String> = self.store.read(|s| s.library.keys().cloned().collect());
        ids.extend(self.session.with_torrents(|it| {
            it.map(|(_, t)| t.info_hash().as_string())
                .collect::<Vec<_>>()
        }));
        let mut out: Vec<_> = ids
            .iter()
            .filter_map(|id| self.view(id, with_files))
            .collect();
        // Newest first, but episodes of one season stay together in order.
        let mut newest: HashMap<String, i64> = HashMap::new();
        for t in &out {
            if let Some(s) = &t.season {
                let n = newest.entry(s.clone()).or_default();
                *n = t.added.max(*n);
            }
        }
        out.sort_by_cached_key(|t| {
            let when = t.season.as_ref().map_or(t.added, |s| newest[s]);
            (std::cmp::Reverse(when), t.season.clone(), natural(&t.title))
        });
        out
    }

    pub fn view(&self, id: &str, with_files: bool) -> Option<TorrentView> {
        let item = self.store.read(|s| s.library.get(id).cloned());
        let mut v = TorrentView {
            id: id.to_owned(),
            title: String::new(),
            source: String::new(),
            added: 0,
            season: None,
            state: "error",
            error: None,
            size: 0,
            done: 0,
            down_bps: 0,
            up_bps: 0,
            uploaded_bytes: 0,
            seeding: false,
            peers: 0,
            videos: 0,
            files: Vec::new(),
        };
        let known = item.is_some();
        if let Some(i) = item {
            (v.title, v.source, v.added, v.season) = (i.title, i.source, i.added, i.season);
        }
        let mut files;
        if let Some(t) = self.get(id) {
            let s = t.stats();
            v.state = match s.state {
                TorrentStatsState::Error => "error",
                _ if s.finished => "done",
                TorrentStatsState::Initializing { .. } => "checking",
                TorrentStatsState::Live => "downloading",
                TorrentStatsState::Paused
                    if self.store.read(|s| s.queue.iter().any(|q| q == id)) =>
                {
                    "queued"
                }
                TorrentStatsState::Paused => "paused",
            };
            v.error = s.error;
            (v.size, v.done) = (s.total_bytes, s.progress_bytes);
            v.seeding = s.finished && s.live.is_some();
            v.uploaded_bytes = self
                .uploads
                .lock()
                .unwrap()
                .get(id)
                .map(|m| m.total)
                .unwrap_or_else(|| self.restored_upload(id).total);
            if let Some(l) = s.live {
                // `mbps` is MiB per second.
                v.down_bps = (l.download_speed.mbps * 1048576.0) as u64;
                v.up_bps = (l.upload_speed.mbps * 1048576.0) as u64;
                v.peers = l.snapshot.peer_stats.live;
            }
            if v.title.is_empty() {
                v.title = t.name().unwrap_or_else(|| id.to_owned());
            }
            let only = t.only_files();
            files = t
                .with_metadata(|m| {
                    m.file_infos
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| !f.attrs.padding)
                        .map(|(i, f)| {
                            let path = f.relative_filename.to_string_lossy().into_owned();
                            FileView {
                                index: i,
                                kind: kind_of(&path),
                                path,
                                size: f.len,
                                done: s.file_progress.get(i).copied().unwrap_or(0),
                                selected: only.as_ref().is_none_or(|o| o.contains(&i)),
                                watched: None,
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
        } else {
            files = Vec::new();
            match self.pending.lock().unwrap().get(id) {
                Some(Pending::Resolving(_)) => v.state = "resolving",
                Some(Pending::Failed(e)) => v.error = Some(e.clone()),
                Some(Pending::Choose(list)) => {
                    v.state = "choose";
                    v.size = list.iter().map(|f| f.1).sum();
                    files = list
                        .iter()
                        .enumerate()
                        .map(|(index, (path, size))| FileView {
                            index,
                            kind: kind_of(path),
                            path: path.clone(),
                            size: *size,
                            done: 0,
                            selected: false,
                            watched: None,
                        })
                        .collect();
                }
                None if known => v.error = Some("種子資訊遺失，請刪除後重新加入".into()),
                None => return None,
            }
        }
        v.videos = files.iter().filter(|f| f.kind == Kind::Video).count();
        if with_files {
            self.store.read(|s| {
                for f in &mut files {
                    f.watched = s.progress.get(&format!("{id}:{}", f.index)).copied();
                }
            });
            files.sort_by_key(|f| natural(&f.path));
            v.files = files;
        }
        Some(v)
    }

    /// Where a file is stored, its length, and whether it is completely downloaded.
    pub fn locate(&self, id: &str, index: usize) -> anyhow::Result<(PathBuf, u64, bool)> {
        let t = self.get(id).context("這個項目還沒開始下載")?;
        let done = t.stats().file_progress.get(index).copied().unwrap_or(0);
        t.with_metadata(|m| {
            m.file_infos.get(index).map(|f| {
                (
                    t.output_folder().join(&f.relative_filename),
                    f.len,
                    done >= f.len,
                )
            })
        })?
        .context("找不到檔案")
    }

    /// Check the ratio only after completion. Never resume manually paused jobs.
    pub async fn housekeeping(self: Arc<Self>, ratio: f64, hours: u64) {
        let mut next_queue = Instant::now();
        let mut next_flush = Instant::now() + Duration::from_secs(60);
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if Instant::now() >= next_queue {
                self.run_queue().await;
                next_queue = Instant::now() + Duration::from_secs(10);
            }
            let mut stopped = false;
            for t in self.all_handles() {
                if t.is_paused() {
                    continue;
                }
                let s = t.stats();
                if s.live.is_none() {
                    continue;
                }
                let id = t.info_hash().as_string();
                let stop = {
                    let mut meters = self.uploads.lock().unwrap();
                    let m = meters
                        .entry(id.clone())
                        .or_insert_with(|| self.restored_upload(&id));
                    m.observe(s.uploaded_bytes);
                    m.reached(s.finished, s.total_bytes, ratio, hours)
                };
                if stop && t.stats().finished && !t.is_paused() {
                    if let Err(e) = self.session.pause(&t).await {
                        tracing::warn!("cannot stop seeding {id}: {e:#}");
                    } else {
                        self.record_upload(&t, true);
                        stopped = true;
                    }
                }
            }
            if stopped || Instant::now() >= next_flush {
                self.flush_uploads();
                next_flush = Instant::now() + Duration::from_secs(60);
            }
        }
    }
}

fn list_files(l: &librqbit::ListOnlyResponse) -> anyhow::Result<Vec<(String, u64)>> {
    l.info
        .iter_file_details()
        .map(|f| {
            Ok((
                f.filename.to_pathbuf().to_string_lossy().into_owned(),
                f.len,
            ))
        })
        .collect()
}

pub fn human(bytes: u64) -> String {
    let gib = bytes as f64 / (1u64 << 30) as f64;
    if gib >= 1.0 {
        format!("{gib:.1} GB")
    } else {
        format!("{:.0} MB", gib * 1024.0)
    }
}

/// Sort key that puts episode 2 before episode 10.
fn natural(s: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let text = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (head, tail) = rest.split_at(text);
        let digits = tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len());
        out.push((0, head.to_lowercase()));
        if digits > 0 {
            out.push((tail[..digits].parse().unwrap_or(u64::MAX), String::new()));
        }
        rest = &tail[digits..];
    }
    out
}

/// Add the subtitle files that belong to the chosen videos.
fn with_subtitles(mut files: HashSet<usize>, all: &[String]) -> HashSet<usize> {
    let videos: Vec<&String> = files
        .iter()
        .filter_map(|i| all.get(*i))
        .filter(|p| kind_of(p) == Kind::Video)
        .collect();
    let extra: Vec<usize> = (0..all.len())
        .filter(|i| videos.iter().any(|v| belongs_to(&all[*i], v)))
        .collect();
    files.extend(extra);
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_one_copy_not_before_completion() {
        let mut m = UploadMeter::default();
        m.observe(99);
        assert!(!m.reached(true, 100, 1.0, 0));
        m.observe(100);
        assert!(!m.reached(false, 100, 1.0, 0));
        assert!(m.reached(true, 100, 1.0, 0));
        assert!(!m.reached(true, 200, 1.0, 0));
        m.observe(210);
        assert!(m.reached(true, 200, 1.0, 0));
    }

    #[test]
    fn no_implicit_deadline_and_optional_legacy_limits() {
        let mut m = UploadMeter {
            since: Some(Instant::now() - Duration::from_secs(25 * 3600)),
            ..Default::default()
        };
        assert!(!m.reached(true, 100, 1.0, 0));
        assert!(m.reached(true, 100, 1.0, 24));
        assert!(m.reached(true, 100, 0.0, 0));
        assert!(!m.reached(false, 100, 0.0, 0));
    }

    #[test]
    fn keep_credit_after_pause_and_restart() {
        let mut m = UploadMeter::default();
        m.observe(40);
        m.observe(40);
        m.observe(0);
        m.observe(20);
        assert_eq!(m.total, 60);
        let mut restarted = UploadMeter::restored(m.total);
        restarted.observe(39);
        assert!(!restarted.reached(true, 100, 1.0, 0));
        restarted.observe(40);
        assert!(restarted.reached(true, 100, 1.0, 0));
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["EP10.mkv", "EP2.mkv", "ep1.mkv"];
        v.sort_by_key(|s| natural(s));
        assert_eq!(v, ["ep1.mkv", "EP2.mkv", "EP10.mkv"]);
    }

    #[test]
    fn choosing_a_video_includes_its_subtitles() {
        let all = [
            "Show 01.mkv",
            "Show 01.cht.ass",
            "subs/Show 01.srt",
            "Show 02.ass",
            "Show 02.mkv",
        ]
        .map(str::to_owned);
        let mut v: Vec<_> = with_subtitles(HashSet::from([0]), &all)
            .into_iter()
            .collect();
        v.sort_unstable();
        assert_eq!(v, [0, 1, 2]);
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_of("a/B.MKV"), Kind::Video);
        assert_eq!(kind_of("a.ass"), Kind::Subtitle);
        assert_eq!(kind_of("README"), Kind::Other);
    }
}

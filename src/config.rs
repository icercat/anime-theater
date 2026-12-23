use std::{env, path::PathBuf, str::FromStr};

/// All settings come from environment variables so the container needs no config file.
#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub config_dir: PathBuf,
    pub download_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub bt_port: u16,
    pub upnp: bool,
    pub peer_limit: usize,
    pub max_active: usize,
    pub max_download_kbps: u32,
    pub max_upload_kbps: u32,
    pub seed_ratio: f64,
    pub seed_hours: u64,
    pub allow_transcode: bool,
    pub transcode_height: u32,
    pub ffmpeg_threads: u32,
    pub max_play_sessions: usize,
    pub admin_user: String,
    pub admin_password: String,
    pub socks_proxy: Option<String>,
}

fn var<T: FromStr>(key: &str, default: T) -> T {
    match env::var(key) {
        Ok(v) if !v.trim().is_empty() => v.trim().parse().unwrap_or_else(|_| {
            eprintln!("ignoring invalid value for {key}");
            default
        }),
        _ => default,
    }
}

impl Config {
    pub fn from_env() -> Self {
        let config_dir: PathBuf = var("CONFIG_DIR", PathBuf::from("/config"));
        Self {
            port: var("PORT", 8080),
            cache_dir: var("CACHE_DIR", config_dir.join("cache")),
            config_dir,
            download_dir: var("DOWNLOAD_DIR", PathBuf::from("/downloads")),
            bt_port: var("BT_PORT", 42069),
            upnp: var("UPNP", false),
            peer_limit: var("PEER_LIMIT", 40),
            max_active: var("MAX_ACTIVE_DOWNLOADS", 3usize).max(1),
            max_download_kbps: var("MAX_DOWNLOAD_KBPS", 0),
            max_upload_kbps: var("MAX_UPLOAD_KBPS", 0),
            seed_ratio: var("SEED_RATIO", 1.0),
            seed_hours: var("SEED_HOURS", 24),
            allow_transcode: var("ALLOW_TRANSCODE", true),
            transcode_height: var("TRANSCODE_HEIGHT", 720),
            ffmpeg_threads: var("FFMPEG_THREADS", 2),
            max_play_sessions: var("MAX_PLAY_SESSIONS", 2usize).max(1),
            admin_user: var("ADMIN_USER", "admin".to_owned()),
            admin_password: var("ADMIN_PASSWORD", "admin".to_owned()),
            socks_proxy: env::var("SOCKS_PROXY").ok().filter(|s| !s.is_empty()),
        }
    }
}

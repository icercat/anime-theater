mod auth;
mod config;
mod media;
mod search;
mod seasons;
mod store;
mod subtitles;
mod torrents;
mod util;

use std::{collections::HashSet, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderValue, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    config::Config,
    store::{CustomSource, Progress, Store},
    util::{ApiError, ApiResult, disk_space, now, random_hex, rss},
};

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub struct App {
    pub cfg: Config,
    pub store: Arc<Store>,
    pub engine: Arc<torrents::Engine>,
    pub player: media::Player,
    pub guard: auth::LoginGuard,
    pub http: reqwest::Client,
    /// Lets ffmpeg in this container read unfinished files.
    pub secret: String,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("LOG_LEVEL")
                .unwrap_or_else(|_| "warn,anime_theater=info,librqbit::bitv=error".into()),
        )
        .with_target(false)
        .init();
    // Two workers are plenty for a home server and keep per-thread memory low.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(24)
        .thread_stack_size(1024 * 1024)
        .thread_keep_alive(Duration::from_secs(5))
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let cfg = Config::from_env();
    for d in [
        &cfg.config_dir,
        &cfg.config_dir.join("meta"),
        &cfg.download_dir,
    ] {
        std::fs::create_dir_all(d).with_context(|| {
            format!(
                "cannot write to {}; check the folder permissions and PUID/PGID",
                d.display()
            )
        })?;
    }
    // Playback leftovers from an earlier run.
    if cfg.cache_dir.exists() {
        for e in std::fs::read_dir(&cfg.cache_dir)?.flatten() {
            let name = e.file_name();
            if name.len() == 24 && util::unhex(&name.to_string_lossy()).is_some() {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    std::fs::create_dir_all(&cfg.cache_dir)?;

    let store = Arc::new(Store::open(cfg.config_dir.join("state.json"))?);
    if store.read(|s| s.user.name.is_empty()) {
        let user = auth::make_user(&cfg.admin_user, &cfg.admin_password);
        store
            .update(|s| s.user = user)
            .context("cannot write to the config folder")?;
    }
    if store.read(|s| s.server_id.is_empty()) {
        store.update(|s| s.server_id = random_hex(8))?;
    }
    let http = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::custom(|a| {
            // Stop at magnet links so the caller can read them.
            if a.previous().len() > 5 || !matches!(a.url().scheme(), "http" | "https") { a.stop() } else { a.follow() }
        }));
    let http = match &cfg.socks_proxy {
        Some(p) => http.proxy(reqwest::Proxy::all(p)?),
        None => http,
    }
    .build()?;
    let engine = torrents::Engine::start(&cfg, store.clone(), http.clone()).await?;
    tokio::spawn(engine.clone().housekeeping(cfg.seed_ratio, cfg.seed_hours));
    let port = cfg.port;
    let app = Arc::new(App {
        cfg,
        store,
        engine,
        player: media::Player::default(),
        guard: auth::LoginGuard::default(),
        http,
        secret: random_hex(16),
    });
    tokio::spawn(media::Player::reap(app.clone()));

    let api = Router::new()
        .route("/api/me", get(auth::me))
        .route("/api/logout", post(auth::logout))
        .route("/api/password", post(auth::change_password))
        .route("/api/status", get(status))
        .route("/api/search", get(search_api))
        .route("/api/album-names", post(album_names))
        .route("/api/media/{id}/{file}/cover", get(media::cover))
        .route(
            "/api/seasons",
            get(seasons_api)
                .post(add_season)
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/api/sources", get(sources).post(add_source))
        .route(
            "/api/sources/{id}",
            put(toggle_source).delete(delete_source),
        )
        .route("/api/torrents", get(list).post(add))
        .route("/api/torrents/{id}", get(detail).delete(remove))
        .route("/api/torrents/{id}/files", post(select))
        .route("/api/torrents/{id}/subtitles", get(media::subtitle_index))
        .route("/api/torrents/{id}/pause", post(pause))
        .route("/api/torrents/{id}/resume", post(resume))
        .route("/api/media/{id}/{file}/stream", get(media::stream))
        .route("/api/media/{id}/{file}/info", get(media::probe))
        .route("/api/media/{id}/{file}/vtt", get(media::torrent_subtitle))
        .route("/api/media/{id}/{file}/beside", get(media::beside_subtitle))
        .route("/api/media/{id}/{file}/hls", post(media::hls_start))
        .route("/api/media/{id}/{file}/progress", put(save_progress))
        .route(
            "/api/hls/{session}",
            get(media::hls_status).delete(media::hls_stop),
        )
        .route("/api/hls/{session}/{name}", get(media::hls_file))
        .route_layer(middleware::from_fn_with_state(
            app.clone(),
            auth::require_login,
        ))
        .route("/api/login", post(auth::login))
        .route(
            "/internal/{secret}/{id}/{file}",
            get(media::internal_stream),
        )
        .route("/healthz", get(health))
        .fallback(assets)
        .layer(middleware::from_fn(common_headers))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(app.clone());

    let listener = match tokio::net::TcpListener::bind(("::", port)).await {
        Ok(l) => l,
        // Some NAS systems have IPv6 turned off.
        Err(_) => tokio::net::TcpListener::bind(("0.0.0.0", port)).await?,
    };
    tracing::info!("listening on port {port}");
    if app.store.read(|s| s.user.default_password) {
        tracing::warn!(
            "the default password admin/admin is still in use; change it on the settings page"
        );
    }
    // Do not wait for viewers on shutdown: long streams would hold it up until Docker kills us.
    tokio::select! {
        r = axum::serve(listener, api.into_make_service_with_connect_info::<SocketAddr>()) => r?,
        _ = shutdown() => {}
    }
    app.player.clear();
    let _ = tokio::time::timeout(Duration::from_secs(8), app.engine.stop()).await;
    Ok(())
}

/// Public: lets apps check that an address is this very server before sending their login token.
async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({
        "app": "anime-theater",
        "version": env!("CARGO_PKG_VERSION"),
        "id": app.store.read(|s| s.server_id.clone())
    }))
}

async fn shutdown() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("cannot listen for SIGTERM");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

// ---- web page ----

async fn assets(request: Request) -> Response {
    let (kind, body): (&str, &'static [u8]) = match request.uri().path() {
        "/" | "/index.html" => (
            "text/html; charset=utf-8",
            include_bytes!("../web/index.html"),
        ),
        "/albums.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../web/albums.js"),
        ),
        "/app.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../web/app.js"),
        ),
        "/player.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../web/player.js"),
        ),
        "/style.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../web/style.css"),
        ),
        "/hls.light.min.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../web/hls.light.min.js"),
        ),
        "/icon.svg" => ("image/svg+xml", include_bytes!("../web/icon.svg")),
        "/manifest.webmanifest" => (
            "application/manifest+json",
            include_bytes!("../web/manifest.webmanifest"),
        ),
        _ => return ApiError::not_found("找不到網頁").into_response(),
    };
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

async fn common_headers(request: Request, next: Next) -> Response {
    let mut res = next.run(request).await;
    let h = res.headers_mut();
    // `no-store` keeps Cloudflare and browsers from caching video; `no-transform` keeps proxies
    // from rewriting the page.
    h.entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("private, no-store, no-transform"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; media-src 'self' blob:; worker-src 'self' blob:; img-src 'self' data:; \
             object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        ),
    );
    res
}

// ---- search ----

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    /// Comma separated source ids; empty means every enabled source.
    #[serde(default)]
    source: String,
    /// `torrent` (default) or `library`.
    #[serde(default)]
    target: String,
}

async fn search_api(
    State(app): State<Arc<App>>,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let query = q.q.trim();
    if query.len() > 300 {
        return Err(ApiError::bad("搜尋文字太長"));
    }
    if q.target == "library" {
        let words: Vec<String> = query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let hits: Vec<_> = app
            .engine
            .list()
            .into_iter()
            .filter(|t| {
                let title = t.title.to_lowercase();
                words.iter().all(|w| title.contains(w))
            })
            .collect();
        return Ok(Json(json!({ "library": hits })));
    }
    let wanted: HashSet<&str> = q.source.split(',').filter(|s| !s.is_empty()).collect();
    let (disabled, custom) = app
        .store
        .read(|s| (s.disabled_sources.clone(), s.custom_sources.clone()));
    let use_it = |id: &str| {
        if wanted.is_empty() {
            !disabled.contains(id)
        } else {
            wanted.contains(id)
        }
    };
    let builtin: Vec<_> = search::BUILTIN.iter().filter(|b| use_it(b.id)).collect();
    let custom: Vec<_> = custom.into_iter().filter(|c| use_it(&c.id)).collect();
    if builtin.is_empty() && custom.is_empty() {
        return Err(ApiError::bad("沒有啟用任何來源，請到設定開啟"));
    }
    let r = search::search(&app.http, query, builtin, custom).await;
    Ok(Json(json!(r)))
}

/// Whole seasons: packs, and sets of single episodes. Without a query, the newest packs.
async fn seasons_api(
    State(app): State<Arc<App>>,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Value>> {
    let query = q.q.trim();
    if query.len() > 300 {
        return Err(ApiError::bad("搜尋文字太長"));
    }
    let (disabled, custom) = app
        .store
        .read(|s| (s.disabled_sources.clone(), s.custom_sources.clone()));
    let mut builtin: Vec<_> = search::BUILTIN
        .iter()
        .filter(|b| !disabled.contains(b.id))
        .collect();
    if !disabled.contains("dmhy") {
        builtin.push(&search::DMHY_SEASONS);
    }
    let custom: Vec<_> = custom
        .into_iter()
        .filter(|c| !disabled.contains(&c.id))
        .collect();
    let r = search::search(&app.http, query, builtin, custom).await;
    let found = seasons::find(r.results);
    Ok(Json(
        json!({ "packs": found.packs, "sets": found.sets, "errors": r.errors }),
    ))
}

#[derive(Deserialize)]
struct SeasonBody {
    title: String,
    episodes: Vec<torrents::NewTorrent>,
}

/// Add every episode of a season. Downloads wait in the queue, so memory use stays flat.
async fn add_season(
    State(app): State<Arc<App>>,
    Json(b): Json<SeasonBody>,
) -> ApiResult<Json<Value>> {
    if b.episodes.is_empty() || b.episodes.len() > 200 {
        return Err(ApiError::bad("集數必須在 1 到 200 之間"));
    }
    let title: String = b.title.chars().take(300).collect();
    let jobs = b.episodes.into_iter().map(|mut e| {
        e.season = Some(title.clone());
        let engine = app.engine.clone();
        async move {
            engine
                .add(&e)
                .await
                .map_err(|err| format!("{}：{err:#}", e.title))
        }
    });
    let done: Vec<Result<String, String>> = stream::iter(jobs.collect::<Vec<_>>())
        .buffered(4)
        .collect()
        .await;
    let failed: Vec<&String> = done.iter().filter_map(|r| r.as_ref().err()).collect();
    Ok(Json(
        json!({ "added": done.len() - failed.len(), "failed": failed }),
    ))
}

async fn sources(State(app): State<Arc<App>>) -> Json<Value> {
    let (disabled, custom) = app
        .store
        .read(|s| (s.disabled_sources.clone(), s.custom_sources.clone()));
    let list: Vec<_> = search::BUILTIN
        .iter()
        .map(|b| json!({ "id": b.id, "name": b.name, "builtin": true, "enabled": !disabled.contains(b.id) }))
        .chain(custom.iter().map(|c| {
            json!({ "id": c.id, "name": c.name, "url": c.url, "builtin": false, "enabled": !disabled.contains(&c.id) })
        }))
        .collect();
    Json(json!(list))
}

#[derive(Deserialize)]
struct NewSource {
    name: String,
    url: String,
}

async fn add_source(
    State(app): State<Arc<App>>,
    Json(b): Json<NewSource>,
) -> ApiResult<Json<Value>> {
    let (name, url) = (b.name.trim().to_owned(), b.url.trim().to_owned());
    if name.is_empty() || name.chars().count() > 40 {
        return Err(ApiError::bad("請填寫名稱（40 字以內）"));
    }
    let valid = url::Url::parse(&url.replace("{query}", "x"))
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    if !valid || !url.contains("{query}") || url.len() > 1000 {
        return Err(ApiError::bad("網址必須以 http 開頭，並包含 {query}"));
    }
    let id = format!("c{}", random_hex(4));
    let source = CustomSource {
        id: id.clone(),
        name,
        url,
    };
    let added = app.store.update(|s| {
        let room = s.custom_sources.len() < 20;
        if room {
            s.custom_sources.push(source);
        }
        room
    })?;
    if added {
        Ok(Json(json!({ "id": id })))
    } else {
        Err(ApiError::bad("自訂來源最多 20 個"))
    }
}

#[derive(Deserialize)]
struct Toggle {
    enabled: bool,
}

async fn toggle_source(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(b): Json<Toggle>,
) -> ApiResult<Json<Value>> {
    let known = search::BUILTIN.iter().any(|s| s.id == id)
        || app
            .store
            .read(|s| s.custom_sources.iter().any(|c| c.id == id));
    if !known {
        return Err(ApiError::not_found("找不到這個來源"));
    }
    app.store.update(|s| {
        if b.enabled {
            s.disabled_sources.remove(&id)
        } else {
            s.disabled_sources.insert(id)
        }
    })?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_source(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    app.store.update(|s| {
        s.custom_sources.retain(|c| c.id != id);
        s.disabled_sources.remove(&id);
    })?;
    Ok(Json(json!({ "ok": true })))
}

// ---- downloads ----

fn check_id(id: &str) -> ApiResult<()> {
    if search::normalize_hash(id).as_deref() == Some(id) {
        Ok(())
    } else {
        Err(ApiError::not_found("找不到這個項目"))
    }
}

fn user_error(e: anyhow::Error) -> ApiError {
    ApiError::bad(format!("{e:#}"))
}

#[derive(Deserialize)]
struct NameQuery {
    keyword: String,
}

async fn album_names(
    State(app): State<Arc<App>>,
    Json(input): Json<NameQuery>,
) -> ApiResult<Json<Value>> {
    let keyword = input.keyword.trim();
    if keyword.is_empty()
        || keyword.chars().count() > 80
        || keyword.contains("://")
        || keyword.contains('@')
        || keyword.to_ascii_lowercase().starts_with("magnet:")
    {
        return Err(ApiError::bad("請只輸入作品名稱，最多 80 字"));
    }
    let unavailable = || ApiError::bad("暫時無法查詢片名，請稍後再試");
    // Only an explicit search term goes to Bangumi. Never forward any browser headers.
    let response = app
        .http
        .post("https://api.bgm.tv/v0/search/subjects?limit=8")
        .header(
            header::USER_AGENT,
            concat!(
                "icercat/anime-theater/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/icercat/anime-theater)"
            ),
        )
        .timeout(Duration::from_secs(10))
        .json(&json!({"keyword":keyword,"sort":"match","filter":{"type":[2]}}))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| unavailable())?;
    let bytes = search::read_limited(response, 1024 * 1024)
        .await
        .map_err(|_| unavailable())?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    let names = data["data"].as_array().ok_or_else(unavailable)?.iter().take(8)
        .map(|row| json!({"name":row["name"],"name_cn":row["name_cn"],"date":row["date"],"infobox":row["infobox"]}))
        .collect();
    Ok(Json(Value::Array(names)))
}

#[derive(Deserialize)]
struct LibraryQuery {
    #[serde(default)]
    files: bool,
}

async fn list(State(app): State<Arc<App>>, Query(query): Query<LibraryQuery>) -> Json<Value> {
    Json(json!(app.engine.library(query.files)))
}

async fn add(
    State(app): State<Arc<App>>,
    Json(b): Json<torrents::NewTorrent>,
) -> ApiResult<Json<Value>> {
    let id = app.engine.add(&b).await.map_err(user_error)?;
    Ok(Json(json!(app.engine.view(&id, true))))
}

async fn detail(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    check_id(&id)?;
    let view = app
        .engine
        .view(&id, true)
        .ok_or_else(|| ApiError::not_found("找不到這個項目"))?;
    // Lets a player go on to the next episode when each one is a torrent of its own.
    let next = view.season.as_ref().and_then(|season| {
        let list = app.engine.list();
        let at = list.iter().position(|t| t.id == id)?;
        list.get(at + 1)
            .filter(|t| t.season.as_ref() == Some(season))
            .map(|t| t.id.clone())
    });
    let mut out = json!(view);
    out["next"] = json!(next);
    Ok(Json(out))
}

#[derive(Deserialize)]
struct SelectBody {
    files: HashSet<usize>,
}

async fn select(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(b): Json<SelectBody>,
) -> ApiResult<Json<Value>> {
    check_id(&id)?;
    app.engine
        .select(&id, b.files, false)
        .await
        .map_err(user_error)?;
    Ok(Json(json!(app.engine.view(&id, true))))
}

async fn pause(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    check_id(&id)?;
    app.engine.set_paused(&id, true).await.map_err(user_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn resume(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    check_id(&id)?;
    app.engine
        .set_paused(&id, false)
        .await
        .map_err(user_error)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct RemoveQuery {
    #[serde(default)]
    files: bool,
}

async fn remove(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Query(q): Query<RemoveQuery>,
) -> ApiResult<Json<Value>> {
    check_id(&id)?;
    app.engine.delete(&id, q.files).await?;
    app.player.forget(&id);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ProgressBody {
    position: f64,
    duration: f64,
}

async fn save_progress(
    State(app): State<Arc<App>>,
    Path((id, file)): Path<(String, usize)>,
    Json(b): Json<ProgressBody>,
) -> ApiResult<Json<Value>> {
    check_id(&id)?;
    if app.engine.get(&id).is_none() || !(b.position >= 0.0 && b.duration >= 0.0) {
        return Err(ApiError::not_found("找不到這個項目"));
    }
    let p = Progress {
        position: b.position,
        duration: b.duration,
        updated: now(),
    };
    app.store
        .update(|s| s.progress.insert(format!("{id}:{file}"), p))?;
    Ok(Json(json!({ "ok": true })))
}

async fn status(State(app): State<Arc<App>>) -> Json<Value> {
    let (free, total) = disk_space(&app.cfg.download_dir);
    let ffmpeg: u64 = app.player.pids().iter().map(|p| rss(&p.to_string())).sum();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "memory": rss("self"), "ffmpeg_memory": ffmpeg,
        "disk_free": free, "disk_total": total,
        "allow_transcode": app.cfg.allow_transcode,
    }))
}

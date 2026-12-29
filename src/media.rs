//! Playback: direct file streaming for apps, on-demand HLS for browsers.
//!
//! Browsers cannot open most anime releases (MKV, FLAC, ASS subtitles), so ffmpeg repackages the
//! file into short HLS segments while it is being watched. Segments live on disk, never in memory.
//! Every request answers quickly; slow work is polled. That keeps proxies such as Cloudflare, which
//! drop requests after about two minutes of silence, happy.

use std::{
    collections::{HashMap, HashSet},
    io::SeekFrom,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Context;
use axum::{
    Json,
    body::Body,
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    process::{Child, Command},
};
use tokio_util::io::ReaderStream;

use crate::{
    App, subtitles,
    torrents::{FileView, Kind, kind_of},
    util::{ApiError, ApiResult, random_hex},
};

const CHUNK: usize = 64 * 1024;
const SESSION_IDLE: Duration = Duration::from_secs(180);

#[derive(Default)]
pub struct Player {
    sessions: Mutex<HashMap<String, PlaySession>>,
    probes: Mutex<HashMap<String, Probe>>,
    covers: tokio::sync::Mutex<std::collections::VecDeque<(String, usize, bytes::Bytes)>>,
}

struct PlaySession {
    dir: PathBuf,
    last_used: Instant,
    /// Real start in the source file; copied video can only start on a key frame.
    start: f64,
    subtitle_start: f64,
    error: Option<String>,
    task: tokio::task::AbortHandle,
    pid: Option<u32>,
}

impl Drop for PlaySession {
    fn drop(&mut self) {
        // Aborting the task drops the child, which is started with kill_on_drop.
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Serialize, Clone)]
pub struct Track {
    index: usize,
    codec: String,
    language: Option<String>,
    title: Option<String>,
    default: bool,
    /// Bitmap subtitles (PGS, VobSub) cannot be shown by the web player.
    text: bool,
    channels: Option<u64>,
}

#[derive(Serialize, Clone)]
pub struct Probe {
    duration: f64,
    video: Option<VideoInfo>,
    audio: Vec<Track>,
    subtitles: Vec<Track>,
}

#[derive(Serialize, Clone)]
pub struct VideoInfo {
    codec: String,
    /// Codec string for MediaSource.isTypeSupported.
    mse: Option<String>,
    width: u64,
    height: u64,
}

// ---- direct streaming ----

pub fn content_type(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "mkv" | "mka" => "video/x-matroska",
        "mp4" | "m4v" | "mov" | "m4s" => "video/mp4",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "ts" | "m2ts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "flac" => "audio/flac",
        "m3u8" => "application/vnd.apple.mpegurl",
        "vtt" => "text/vtt; charset=utf-8",
        "ass" | "ssa" => "text/x-ssa",
        "srt" => "application/x-subrip",
        _ => "application/octet-stream",
    }
}

/// First range of a Range header as (start, end inclusive). `Err` means it cannot be satisfied.
fn parse_range(value: &str, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    let Some((a, b)) = spec.split(',').next().unwrap_or("").trim().split_once('-') else {
        return Ok(None);
    };
    let (start, end) = match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(s), Ok(e)) if s <= e => (s, e.min(len.saturating_sub(1))),
        (Ok(s), Err(_)) if b.is_empty() => (s, len.saturating_sub(1)),
        (Err(_), Ok(n)) if a.is_empty() && n > 0 => (len.saturating_sub(n), len.saturating_sub(1)),
        _ => return Ok(None),
    };
    if start >= len {
        Err(())
    } else {
        Ok(Some((start, end)))
    }
}

async fn send_file(app: &App, id: &str, index: usize, headers: &HeaderMap) -> ApiResult<Response> {
    let torrent = app
        .engine
        .get(id)
        .ok_or_else(|| ApiError::not_found("這個項目還沒開始下載"))?;
    // Playing an episode that was not picked before also downloads it.
    app.engine
        .select(id, HashSet::from([index]), true)
        .await
        .map_err(|e| ApiError::bad(format!("{e:#}")))?;
    let (path, len, complete) = app.engine.locate(id, index)?;
    let range = match headers.get(header::RANGE).and_then(|r| r.to_str().ok()) {
        Some(r) => parse_range(r, len).map_err(|()| {
            ApiError(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "bad_range",
                "超出檔案範圍".into(),
            )
        })?,
        None => None,
    };
    let (start, end) = range.unwrap_or((0, len.saturating_sub(1)));
    let count = if len == 0 { 0 } else { end - start + 1 };
    let reader: Box<dyn AsyncRead + Send + Unpin> = if complete {
        let mut f = tokio::fs::File::open(&path).await.context("無法開啟檔案")?;
        f.seek(SeekFrom::Start(start))
            .await
            .context("無法讀取檔案")?;
        Box::new(f)
    } else {
        // Reads wait for missing pieces and move them to the front of the download queue.
        let mut s = torrent.stream(index).await?;
        s.seek(SeekFrom::Start(start))
            .await
            .context("無法讀取檔案")?;
        Box::new(s)
    };
    let mut res = Response::builder()
        .status(if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, content_type(&path.to_string_lossy()))
        .header(header::CONTENT_LENGTH, count)
        .header(header::ACCEPT_RANGES, "bytes");
    if range.is_some() {
        res = res.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
    }
    res.body(Body::from_stream(ReaderStream::with_capacity(
        reader.take(count),
        CHUNK,
    )))
    .map_err(|e| anyhow::anyhow!(e).into())
}

pub async fn stream(
    State(app): State<Arc<App>>,
    Path((id, index)): Path<(String, usize)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    send_file(&app, &id, index, &headers).await
}

/// Same as `stream`, for ffmpeg inside this container only.
pub async fn internal_stream(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    Path((secret, id, index)): Path<(String, String, usize)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if !peer.ip().to_canonical().is_loopback() || secret != app.secret {
        return Err(ApiError::not_found("not found"));
    }
    send_file(&app, &id, index, &headers).await
}

/// ffmpeg reads finished files from disk and unfinished ones through the torrent engine.
fn input_for(app: &App, id: &str, index: usize) -> anyhow::Result<String> {
    let (path, _, complete) = app.engine.locate(id, index)?;
    Ok(if complete {
        format!("file:{}", path.to_string_lossy())
    } else {
        format!(
            "http://127.0.0.1:{}/internal/{}/{id}/{index}",
            app.cfg.port, app.secret
        )
    })
}

/// Generate one small still at a time. Never start a download or an HLS session for a preview.
pub async fn cover(
    State(app): State<Arc<App>>,
    Path((id, index)): Path<(String, usize)>,
) -> ApiResult<Response> {
    crate::check_id(&id)?;
    let (path, _, complete) = app
        .engine
        .locate(&id, index)
        .map_err(|_| ApiError::not_found("找不到影片"))?;
    if !complete || kind_of(&path.to_string_lossy()) != Kind::Video {
        return Err(ApiError::not_found("影片尚未下載完成"));
    }
    let mut cache = app.player.covers.lock().await;
    if let Some(pos) = cache.iter().position(|(k, i, _)| *i == index && k == &id)
        && let Some(hit) = cache.remove(pos)
    {
        let jpeg = hit.2.clone();
        cache.push_front(hit);
        return Ok(([(header::CONTENT_TYPE, "image/jpeg")], jpeg).into_response());
    }
    for second in ["90", "0"] {
        let mut c = command("ffmpeg");
        c.args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-threads",
            "1",
            "-ss",
            second,
            "-i",
        ])
        .arg(&path)
        .args([
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-frames:v",
            "1",
            "-vf",
            "scale=480:270:force_original_aspect_ratio=increase,crop=480:270,setsar=1",
            "-threads",
            "1",
            "-c:v",
            "mjpeg",
            "-q:v",
            "5",
            "-f",
            "image2pipe",
            "pipe:1",
        ]);
        if let Ok(data) = output(c, Duration::from_secs(8)).await
            && data.starts_with(&[0xff, 0xd8])
        {
            let jpeg = bytes::Bytes::from(data);
            cache.push_front((id, index, jpeg.clone()));
            let mut budget = 4 * 1024 * 1024usize;
            let keep = cache
                .iter()
                .take(100)
                .take_while(|(_, _, pic)| {
                    if pic.len() > budget {
                        return false;
                    }
                    budget -= pic.len();
                    true
                })
                .count();
            cache.truncate(keep);
            return Ok(([(header::CONTENT_TYPE, "image/jpeg")], jpeg).into_response());
        }
    }
    Err(ApiError::not_found("無法產生縮圖"))
}

// ---- probing ----

fn command(program: &str) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

fn last_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("ffmpeg 執行失敗");
    line.chars().take(300).collect()
}

async fn output(mut c: Command, limit: Duration) -> anyhow::Result<Vec<u8>> {
    let out = tokio::time::timeout(limit, c.output())
        .await
        .context("timeout")??;
    if !out.status.success() {
        anyhow::bail!(last_line(&out.stderr));
    }
    Ok(out.stdout)
}

fn mse_codec(s: &Value) -> Option<String> {
    let level = s["level"].as_i64().unwrap_or(0);
    let profile = s["profile"].as_str().unwrap_or("");
    let ten_bit = s["pix_fmt"].as_str().is_some_and(|p| p.contains("10"));
    Some(match s["codec_name"].as_str()? {
        "h264" => {
            let p = match profile {
                "Constrained Baseline" => "42E0",
                "Baseline" => "4200",
                "Main" => "4D40",
                "High 10" => "6E00",
                p if p.starts_with("High 4:") => return None,
                _ => "6400",
            };
            format!("avc1.{p}{level:02X}")
        }
        "hevc" if profile == "Main 10" => format!("hvc1.2.4.L{level}.B0"),
        "hevc" if profile == "Main" => format!("hvc1.1.6.L{level}.B0"),
        "av1" => format!(
            "av01.0.{:02}M.{}",
            level.max(0),
            if ten_bit { "10" } else { "08" }
        ),
        "vp9" => format!(
            "vp09.{}.{:02}.{}",
            if ten_bit { "02" } else { "00" },
            level.max(10),
            if ten_bit { "10" } else { "08" }
        ),
        _ => return None,
    })
}

fn parse_probe(v: &Value) -> Probe {
    let streams = v["streams"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let tracks = |kind: &str| {
        streams
            .iter()
            .filter(|s| s["codec_type"] == kind)
            .enumerate()
            .map(|(index, s)| {
                let codec = s["codec_name"].as_str().unwrap_or("").to_owned();
                Track {
                    index,
                    text: matches!(
                        codec.as_str(),
                        "ass" | "ssa" | "subrip" | "webvtt" | "mov_text" | "text"
                    ),
                    codec,
                    language: s["tags"]["language"]
                        .as_str()
                        .filter(|l| *l != "und")
                        .map(str::to_owned),
                    title: s["tags"]["title"].as_str().map(str::to_owned),
                    default: s["disposition"]["default"] == 1,
                    channels: s["channels"].as_u64(),
                }
            })
            .collect::<Vec<_>>()
    };
    Probe {
        duration: v["format"]["duration"]
            .as_str()
            .and_then(|d| d.parse().ok())
            .unwrap_or(0.0),
        video: streams
            .iter()
            .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)
            .map(|s| VideoInfo {
                codec: s["codec_name"].as_str().unwrap_or("").to_owned(),
                mse: mse_codec(s),
                width: s["width"].as_u64().unwrap_or(0),
                height: s["height"].as_u64().unwrap_or(0),
            }),
        audio: tracks("audio"),
        subtitles: tracks("subtitle"),
    }
}

/// Tracks of a file. Answers 503 `buffering` when the needed pieces are not there yet; ask again.
pub async fn probe(
    State(app): State<Arc<App>>,
    Path((id, index)): Path<(String, usize)>,
) -> ApiResult<Json<Value>> {
    app.engine
        .select(&id, HashSet::from([index]), true)
        .await
        .map_err(|e| ApiError::bad(format!("{e:#}")))?;
    let key = format!("{id}:{index}");
    let cached = app.player.probes.lock().unwrap().get(&key).cloned();
    let probe = match cached {
        Some(p) => p,
        None => {
            let mut c = command("ffprobe");
            c.args([
                "-v",
                "error",
                "-of",
                "json",
                "-show_format",
                "-show_streams",
                "-probesize",
                "10M",
            ]);
            c.arg(input_for(&app, &id, index)?);
            let out = output(c, Duration::from_secs(45)).await.map_err(|e| {
                let (_, _, complete) = app.engine.locate(&id, index).unwrap_or_default();
                if complete {
                    ApiError(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "unreadable",
                        format!("無法讀取影片：{e:#}"),
                    )
                } else {
                    ApiError(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "buffering",
                        "正在緩衝，請稍候".into(),
                    )
                }
            })?;
            let p = parse_probe(&serde_json::from_slice(&out).context("ffprobe 輸出無法解析")?);
            let mut probes = app.player.probes.lock().unwrap();
            if probes.len() >= 64 {
                probes.clear();
            }
            probes.insert(key.clone(), p.clone());
            p
        }
    };
    let view = app
        .engine
        .view(&id, true)
        .ok_or_else(|| ApiError::not_found("找不到這個項目"))?;
    let path = view
        .files
        .iter()
        .find(|f| f.index == index)
        .map(|f| f.path.clone())
        .unwrap_or_default();
    let external = subtitles_of(&app, &id, &view.files, index);
    let watched = view
        .files
        .iter()
        .find(|f| f.index == index)
        .and_then(|f| f.watched);
    Ok(Json(json!({
        "title": view.title, "path": path, "type": content_type(&path), "probe": probe,
        "external_subtitles": external, "watched": watched, "allow_transcode": app.cfg.allow_transcode,
    })))
}

#[derive(Serialize)]
pub struct ExternalSubtitle {
    name: String,
    /// Below /api; answers with WebVTT.
    url: String,
}

/// Subtitle files with the same name as a video: from the torrent, then from the video's folder.
fn subtitles_of(app: &App, id: &str, files: &[FileView], video: usize) -> Vec<ExternalSubtitle> {
    let Some(v) = files.iter().find(|f| f.index == video) else {
        return Vec::new();
    };
    let mut out: Vec<_> = files
        .iter()
        .filter(|f| subtitles::belongs_to(&f.path, &v.path))
        .map(|f| ExternalSubtitle {
            name: f.path.rsplit('/').next().unwrap_or(&f.path).to_owned(),
            url: format!("/media/{id}/{}/vtt", f.index),
        })
        .collect();
    let Ok((path, ..)) = app.engine.locate(id, video) else {
        return out;
    };
    for name in subtitles::beside(&path) {
        let short = name.rsplit('/').next().unwrap_or(&name);
        // Files of the torrent itself are in the same folder and already listed.
        if !out.iter().any(|o| o.name == short) {
            let query = utf8_percent_encode(&name, NON_ALPHANUMERIC);
            out.push(ExternalSubtitle {
                name: short.to_owned(),
                url: format!("/media/{id}/{video}/beside?name={query}"),
            });
        }
    }
    out
}

/// Same-name subtitles of every video in a torrent, keyed by file index.
pub async fn subtitle_index(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let view = app
        .engine
        .view(&id, true)
        .ok_or_else(|| ApiError::not_found("找不到這個項目"))?;
    let all: HashMap<usize, _> = view
        .files
        .iter()
        .filter(|f| f.kind == Kind::Video)
        .map(|f| (f.index, subtitles_of(&app, &id, &view.files, f.index)))
        .filter(|(_, s)| !s.is_empty())
        .collect();
    Ok(Json(json!(all)))
}

const MAX_SUBTITLE: u64 = 20 * 1024 * 1024;

/// Seconds added to the times in `sub.vtt`; `subtitle_start` makes up for it.
const SUBTITLE_SHIFT: f64 = 100.0;

async fn to_vtt(name: &str, bytes: Vec<u8>) -> ApiResult<Response> {
    let mut c = command("ffmpeg");
    c.args(["-v", "error"]);
    if let Some(encoding) = subtitles::legacy_encoding(&bytes) {
        c.args(["-sub_charenc", encoding]);
    }
    c.args([
        "-f",
        subtitles::format_of(name),
        "-i",
        "pipe:0",
        "-f",
        "webvtt",
        "pipe:1",
    ]);
    c.stdin(Stdio::piped());
    let mut child = c.spawn().context("無法執行 ffmpeg")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    tokio::spawn(async move {
        let _ = stdin.write_all(&bytes).await;
    });
    let out = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .context("字幕轉換逾時")?
        .context("字幕轉換失敗")?;
    if !out.status.success() {
        return Err(ApiError::bad(format!(
            "字幕轉換失敗：{}",
            last_line(&out.stderr)
        )));
    }
    Ok((
        [(header::CONTENT_TYPE, "text/vtt; charset=utf-8")],
        out.stdout,
    )
        .into_response())
}

/// A subtitle file of the torrent as WebVTT.
pub async fn torrent_subtitle(
    State(app): State<Arc<App>>,
    Path((id, index)): Path<(String, usize)>,
) -> ApiResult<Response> {
    app.engine
        .select(&id, HashSet::from([index]), true)
        .await
        .map_err(|e| ApiError::bad(format!("{e:#}")))?;
    let (path, len, complete) = app.engine.locate(&id, index)?;
    let name = path.to_string_lossy();
    if kind_of(&name) != Kind::Subtitle || len > MAX_SUBTITLE {
        return Err(ApiError::bad("這不是字幕檔"));
    }
    let bytes = if complete {
        tokio::fs::read(&path).await.context("無法讀取字幕")?
    } else {
        let torrent = app
            .engine
            .get(&id)
            .ok_or_else(|| ApiError::not_found("找不到這個項目"))?;
        let mut stream = torrent.stream(index).await?;
        let mut buf = Vec::with_capacity(len as usize);
        tokio::time::timeout(Duration::from_secs(60), stream.read_to_end(&mut buf))
            .await
            .context("字幕還沒下載完成，請稍後再試")?
            .context("無法讀取字幕")?;
        buf
    };
    to_vtt(&name, bytes).await
}

#[derive(Deserialize)]
pub struct Beside {
    name: String,
}

/// A subtitle file the viewer put into the video's folder, as WebVTT.
pub async fn beside_subtitle(
    State(app): State<Arc<App>>,
    Path((id, index)): Path<(String, usize)>,
    Query(q): Query<Beside>,
) -> ApiResult<Response> {
    let (path, ..) = app.engine.locate(&id, index)?;
    // Only names from our own listing are accepted, so the name cannot point anywhere else.
    if !subtitles::beside(&path).contains(&q.name) {
        return Err(ApiError::not_found("找不到字幕檔"));
    }
    let file = path.parent().context("no folder")?.join(&q.name);
    if tokio::fs::metadata(&file)
        .await
        .context("無法讀取字幕")?
        .len()
        > MAX_SUBTITLE
    {
        return Err(ApiError::bad("字幕檔太大"));
    }
    to_vtt(
        &q.name,
        tokio::fs::read(&file).await.context("無法讀取字幕")?,
    )
    .await
}

// ---- HLS sessions ----

#[derive(Deserialize, Clone)]
pub struct HlsBody {
    #[serde(default)]
    start: f64,
    audio: Option<usize>,
    subtitle: Option<usize>,
    #[serde(default)]
    transcode: bool,
}

pub async fn hls_start(
    State(app): State<Arc<App>>,
    Path((id, index)): Path<(String, usize)>,
    Json(body): Json<HlsBody>,
) -> ApiResult<Json<Value>> {
    if body.transcode && !app.cfg.allow_transcode {
        return Err(ApiError::bad("這台伺服器已關閉轉檔功能"));
    }
    app.engine
        .select(&id, HashSet::from([index]), true)
        .await
        .map_err(|e| ApiError::bad(format!("{e:#}")))?;
    let sid = random_hex(12);
    let dir = app.cfg.cache_dir.join(&sid);
    std::fs::create_dir_all(&dir).context("無法建立暫存資料夾")?;
    let start = if body.start.is_finite() {
        body.start.max(0.0)
    } else {
        0.0
    };
    let mut sessions = app.player.sessions.lock().unwrap();
    while sessions.len() >= app.cfg.max_play_sessions {
        // Replace the session that was idle the longest.
        let Some(oldest) = sessions
            .iter()
            .min_by_key(|(_, s)| s.last_used)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        sessions.remove(&oldest);
    }
    let (app2, sid2, dir2) = (app.clone(), sid.clone(), dir.clone());
    // The lock is held, so the task cannot look up its session before it is inserted.
    let task = tokio::spawn(async move {
        if let Err(e) = run_hls(&app2, &sid2, &dir2, &id, index, start, body).await {
            tracing::warn!("playback failed: {e:#}");
            if let Some(s) = app2.player.sessions.lock().unwrap().get_mut(&sid2) {
                s.error = Some(format!("{e:#}"));
            }
        }
    });
    sessions.insert(
        sid.clone(),
        PlaySession {
            dir,
            last_used: Instant::now(),
            start,
            subtitle_start: start - SUBTITLE_SHIFT,
            error: None,
            task: task.abort_handle(),
            pid: None,
        },
    );
    Ok(Json(json!({ "session": sid })))
}

async fn run_hls(
    app: &Arc<App>,
    sid: &str,
    dir: &std::path::Path,
    id: &str,
    index: usize,
    mut start: f64,
    body: HlsBody,
) -> anyhow::Result<()> {
    let input = input_for(app, id, index)?;
    let hevc = app
        .player
        .probes
        .lock()
        .unwrap()
        .get(&format!("{id}:{index}"))
        .and_then(|p| p.video.as_ref())
        .is_some_and(|v| v.codec == "hevc");
    if start > 0.0 && !body.transcode {
        // Copied video starts on a key frame. Find it so subtitles and the seek bar stay in sync.
        let mut c = command("ffprobe");
        c.args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "csv=p=0",
        ]);
        c.args(["-read_intervals", &format!("{start:.3}%+#1"), &input]);
        let out = output(c, Duration::from_secs(300)).await?;
        if let Some(t) = String::from_utf8_lossy(&out)
            .lines()
            .next()
            .and_then(|l| l.split(',').next()?.trim().parse::<f64>().ok())
        {
            start = t.clamp(0.0, start);
        }
    }
    let mut c = command("ffmpeg");
    c.current_dir(dir).stdout(Stdio::null());
    let threads = app.cfg.ffmpeg_threads.to_string();
    c.args(["-v", "error", "-nostdin", "-threads", &threads]);
    // Stay a little ahead of playback instead of repackaging the whole file to disk at once.
    c.args(["-readrate", "2.5", "-readrate_initial_burst", "45"]);
    // For video with B-frames ffmpeg seeks 3/23 s earlier than asked. Without this margin it would
    // land on the key frame before the one found above. Subtitles are timed from the asked position.
    let margin = if body.transcode || start == 0.0 {
        0.0
    } else {
        0.15
    };
    if start > 0.0 {
        c.args(["-ss", &format!("{:.3}", start + margin)]);
    }
    c.args([
        "-i",
        &input,
        "-map",
        "0:v:0",
        "-map",
        &format!("0:a:{}?", body.audio.unwrap_or(0)),
    ]);
    if body.transcode {
        let h = app.cfg.transcode_height;
        c.args([
            "-c:v",
            "libx264",
            "-preset",
            "superfast",
            "-tune",
            "animation",
            "-crf",
            "24",
            "-threads",
            &threads,
        ]);
        c.args(["-vf", &format!("scale=-2:'min({h},ih)',format=yuv420p")]);
        c.args(["-force_key_frames", "expr:gte(t,n_forced*4)"]);
    } else {
        c.args(["-c:v", "copy"]);
        if hevc {
            c.args(["-tag:v", "hvc1"]);
        }
    }
    c.args([
        "-c:a",
        "aac",
        "-b:a",
        "160k",
        "-ac",
        "2",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
    ]);
    c.args([
        "-f",
        "hls",
        "-hls_time",
        "4",
        "-hls_list_size",
        "0",
        "-hls_playlist_type",
        "event",
    ]);
    c.args([
        "-hls_segment_type",
        "fmp4",
        "-hls_fmp4_init_filename",
        "init.mp4",
    ]);
    c.args([
        "-hls_segment_filename",
        "s%05d.m4s",
        "-hls_flags",
        "independent_segments+temp_file",
        "index.m3u8",
    ]);
    if let Some(s) = body.subtitle {
        c.args([
            "-map",
            &format!("0:s:{s}"),
            "-c:s",
            "webvtt",
            "-flush_packets",
            "1",
        ]);
        // A line that is already showing at the start has a negative time, and ffmpeg would delay all
        // subtitles to make it zero. Moving everything later keeps the times exact.
        c.args([
            "-output_ts_offset",
            &SUBTITLE_SHIFT.to_string(),
            "-f",
            "webvtt",
            "sub.vtt",
        ]);
    }
    let mut child: Child = c.spawn().context("無法執行 ffmpeg")?;
    if let Some(s) = app.player.sessions.lock().unwrap().get_mut(sid) {
        s.start = start;
        s.subtitle_start = start + margin - SUBTITLE_SHIFT;
        s.pid = child.id();
    }
    let mut stderr = child.stderr.take().context("no stderr")?;
    // Keep only the end of the log; a damaged file can print a lot.
    let mut tail = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok(n @ 1..) = stderr.read(&mut buf).await {
        tail.extend_from_slice(&buf[..n]);
        if tail.len() > 8192 {
            tail.drain(..tail.len() - 4096);
        }
    }
    let status = child.wait().await?;
    if let Some(s) = app.player.sessions.lock().unwrap().get_mut(sid) {
        s.pid = None;
    }
    if !status.success() {
        anyhow::bail!(last_line(&tail));
    }
    Ok(())
}

/// Polled by the player until `ready` is true.
pub async fn hls_status(
    State(app): State<Arc<App>>,
    Path(sid): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut sessions = app.player.sessions.lock().unwrap();
    let s = sessions
        .get_mut(&sid)
        .ok_or_else(|| ApiError::not_found("播放工作已結束"))?;
    s.last_used = Instant::now();
    Ok(Json(
        json!({ "ready": s.dir.join("index.m3u8").exists(), "start": s.start, "subtitle_start": s.subtitle_start, "error": s.error }),
    ))
}

pub async fn hls_file(
    State(app): State<Arc<App>>,
    Path((sid, name)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    let ok = matches!(name.as_str(), "index.m3u8" | "init.mp4" | "sub.vtt")
        || (name.starts_with('s')
            && name.ends_with(".m4s")
            && name[1..name.len() - 4].bytes().all(|b| b.is_ascii_digit()));
    if !ok {
        return Err(ApiError::not_found("not found"));
    }
    let path = {
        let mut sessions = app.player.sessions.lock().unwrap();
        let s = sessions
            .get_mut(&sid)
            .ok_or_else(|| ApiError::not_found("播放工作已結束"))?;
        s.last_used = Instant::now();
        s.dir.join(&name)
    };
    let mut f = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::not_found("尚未產生"))?;
    let len = f.metadata().await.map_err(anyhow::Error::from)?.len();
    // Subtitles grow while ffmpeg runs: the player asks for the part after what it already has.
    let from = q
        .get("from")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(len);
    f.seek(SeekFrom::Start(from))
        .await
        .map_err(anyhow::Error::from)?;
    let body = Body::from_stream(ReaderStream::with_capacity(f.take(len - from), CHUNK));
    let headers = [
        (header::CONTENT_TYPE, content_type(&name).to_owned()),
        (header::CONTENT_LENGTH, (len - from).to_string()),
    ];
    Ok((headers, body).into_response())
}

pub async fn hls_stop(State(app): State<Arc<App>>, Path(sid): Path<String>) -> Json<Value> {
    app.player.sessions.lock().unwrap().remove(&sid);
    Json(json!({ "ok": true }))
}

impl Player {
    /// End sessions whose viewer is gone.
    pub async fn reap(app: Arc<App>) {
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            app.player
                .sessions
                .lock()
                .unwrap()
                .retain(|_, s| s.last_used.elapsed() < SESSION_IDLE);
        }
    }

    pub fn clear(&self) {
        self.sessions.lock().unwrap().clear();
    }

    pub fn forget(&self, id: &str) {
        self.probes
            .lock()
            .unwrap()
            .retain(|k, _| !k.starts_with(id));
    }

    pub fn pids(&self) -> Vec<u32> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter_map(|s| s.pid)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 100), Ok(Some((0, 99))));
        assert_eq!(parse_range("bytes=10-19", 100), Ok(Some((10, 19))));
        assert_eq!(parse_range("bytes=10-999", 100), Ok(Some((10, 99))));
        assert_eq!(parse_range("bytes=-30", 100), Ok(Some((70, 99))));
        assert_eq!(parse_range("bytes=-300", 100), Ok(Some((0, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Err(()));
        assert_eq!(parse_range("bytes=9-3", 100), Ok(None));
        assert_eq!(parse_range("items=1-2", 100), Ok(None));
        assert_eq!(parse_range("bytes=0-", 0), Err(()));
    }

    #[test]
    fn probe_output() {
        let v = json!({ "format": { "duration": "1420.5" }, "streams": [
            { "codec_type": "video", "codec_name": "hevc", "profile": "Main 10", "level": 120, "pix_fmt": "yuv420p10le", "width": 1920, "height": 1080 },
            { "codec_type": "audio", "codec_name": "flac", "channels": 2, "tags": { "language": "jpn" }, "disposition": { "default": 1 } },
            { "codec_type": "subtitle", "codec_name": "ass", "tags": { "language": "chi", "title": "繁體" } },
            { "codec_type": "subtitle", "codec_name": "hdmv_pgs_subtitle" },
            { "codec_type": "video", "codec_name": "mjpeg", "disposition": { "attached_pic": 1 } } ] });
        let p = parse_probe(&v);
        assert_eq!(p.duration, 1420.5);
        assert_eq!(p.video.unwrap().mse.as_deref(), Some("hvc1.2.4.L120.B0"));
        assert!(p.audio[0].default);
        assert_eq!(
            (
                p.subtitles[0].text,
                p.subtitles[1].text,
                p.subtitles[1].index
            ),
            (true, false, 1)
        );
    }
}

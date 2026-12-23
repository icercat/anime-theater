use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    num::NonZeroU32,
    sync::{Arc, Mutex},
};

use axum::{
    Json,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use ring::{digest, pbkdf2};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Semaphore;

use crate::{
    App,
    store::User,
    util::{ApiError, ApiResult, hex, now, random_hex, unhex},
};

const COOKIE: &str = "theater_session";
const SESSION_DAYS: i64 = 30;
const ITERATIONS: u32 = 300_000;
const MAX_FAILURES: u32 = 8;
const FAILURE_WINDOW: i64 = 600;

pub struct LoginGuard {
    failures: Mutex<HashMap<IpAddr, (u32, i64)>>,
    /// Hash one password at a time: caps CPU use and slows down guessing.
    hashing: Semaphore,
}

impl Default for LoginGuard {
    fn default() -> Self {
        Self {
            failures: Mutex::default(),
            hashing: Semaphore::new(1),
        }
    }
}

impl LoginGuard {
    fn blocked(&self, ip: IpAddr) -> bool {
        let mut f = self.failures.lock().unwrap();
        let t = now();
        f.retain(|_, (_, since)| t - *since < FAILURE_WINDOW);
        f.get(&ip).is_some_and(|(n, _)| *n >= MAX_FAILURES)
    }
    fn failed(&self, ip: IpAddr) {
        let mut f = self.failures.lock().unwrap();
        if f.len() < 4096 || f.contains_key(&ip) {
            f.entry(ip).or_insert((0, now())).0 += 1;
        }
    }
    fn succeeded(&self, ip: IpAddr) {
        self.failures.lock().unwrap().remove(&ip);
    }
}

pub fn make_user(name: &str, password: &str) -> User {
    let salt = random_hex(16);
    let mut out = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(ITERATIONS).unwrap(),
        salt.as_bytes(),
        password.as_bytes(),
        &mut out,
    );
    User {
        name: name.to_owned(),
        salt,
        hash: hex(&out),
        iterations: ITERATIONS,
        default_password: password == "admin",
    }
}

fn verify(user: &User, name: &str, password: &str) -> bool {
    let (Some(hash), Some(iter)) = (unhex(&user.hash), NonZeroU32::new(user.iterations)) else {
        return false;
    };
    let ok = pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iter,
        user.salt.as_bytes(),
        password.as_bytes(),
        &hash,
    )
    .is_ok();
    ok && user.name == name
}

async fn verify_password(app: &App, name: &str, password: &str) -> bool {
    let _permit = app.guard.hashing.acquire().await;
    let user = app.store.read(|s| s.user.clone());
    let (name, password) = (name.to_owned(), password.to_owned());
    tokio::task::spawn_blocking(move || verify(&user, &name, &password))
        .await
        .unwrap_or(false)
}

fn token_key(token: &str) -> String {
    hex(digest::digest(&digest::SHA256, token.as_bytes()).as_ref())
}

fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
    }
}

fn header_ip(headers: &HeaderMap, name: &str) -> Option<IpAddr> {
    headers
        .get(name)?
        .to_str()
        .ok()?
        .split(',')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Address of the visitor. Proxy headers only count when the proxy itself is on a private network.
fn client_ip(headers: &HeaderMap, peer: SocketAddr) -> IpAddr {
    let peer = peer.ip().to_canonical();
    if !is_private(peer) {
        return peer;
    }
    header_ip(headers, "cf-connecting-ip")
        .or_else(|| header_ip(headers, "x-forwarded-for"))
        .unwrap_or(peer)
}

/// True when the request reached us from the internet (Cloudflare or another public proxy).
fn from_internet(headers: &HeaderMap, peer: SocketAddr) -> bool {
    headers.contains_key("cf-ray")
        || headers.contains_key("cf-connecting-ip")
        || !is_private(client_ip(headers, peer))
}

fn is_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .is_some_and(|v| v.as_bytes().starts_with(b"https"))
}

fn token_from(headers: &HeaderMap) -> Option<&str> {
    if let Some(v) = headers.get(header::AUTHORIZATION) {
        return v.to_str().ok()?.strip_prefix("Bearer ").map(str::trim);
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

fn cookie(value: &str, max_age: i64, https: bool) -> HeaderValue {
    let secure = if https { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .expect("cookie is ASCII")
}

/// Guards every /api route except login.
pub async fn require_login(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    let unauthorized = || {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "login_required",
            "請先登入".into(),
        )
        .into_response()
    };
    let Some(key) = token_from(headers).map(token_key) else {
        return unauthorized();
    };
    let (expiry, default_password) = app
        .store
        .read(|s| (s.sessions.get(&key).copied(), s.user.default_password));
    let t = now();
    if expiry.is_none_or(|e| e <= t) {
        return unauthorized();
    }
    let path = request.uri().path();
    let account_route = matches!(path, "/api/me" | "/api/password" | "/api/logout");
    if default_password && !account_route && from_internet(headers, peer) {
        return ApiError(
            StatusCode::FORBIDDEN,
            "password_change_required",
            "從外網使用前，請先更改預設密碼".into(),
        )
        .into_response();
    }
    // Extend active sessions at most once a day to avoid needless disk writes.
    if expiry.is_some_and(|e| e - t < (SESSION_DAYS - 1) * 86400) {
        let _ = app
            .store
            .update(|s| s.sessions.insert(key, t + SESSION_DAYS * 86400));
    }
    next.run(request).await
}

#[derive(Deserialize)]
pub struct LoginBody {
    username: String,
    password: String,
}

pub async fn login(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> ApiResult<Response> {
    let ip = client_ip(&headers, peer);
    if app.guard.blocked(ip) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "登入失敗次數過多，請 10 分鐘後再試".into(),
        ));
    }
    if body.password.len() > 256 || !verify_password(&app, &body.username, &body.password).await {
        app.guard.failed(ip);
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "wrong_password",
            "帳號或密碼錯誤".into(),
        ));
    }
    app.guard.succeeded(ip);
    let token = random_hex(32);
    let t = now();
    let default_password = app.store.update(|s| {
        s.sessions.retain(|_, e| *e > t);
        s.sessions
            .insert(token_key(&token), t + SESSION_DAYS * 86400);
        s.user.default_password
    })?;
    let mut res = Json(json!({
        "token": token,
        "user": body.username,
        "default_password": default_password,
        "must_change_password": default_password && from_internet(&headers, peer),
    }))
    .into_response();
    res.headers_mut().insert(
        header::SET_COOKIE,
        cookie(&token, SESSION_DAYS * 86400, is_https(&headers)),
    );
    Ok(res)
}

pub async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(t) = token_from(&headers) {
        let key = token_key(t);
        app.store.update(|s| s.sessions.remove(&key))?;
    }
    let mut res = Json(json!({ "ok": true })).into_response();
    res.headers_mut()
        .insert(header::SET_COOKIE, cookie("", 0, is_https(&headers)));
    Ok(res)
}

pub async fn me(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<serde_json::Value> {
    let (user, default_password) = app
        .store
        .read(|s| (s.user.name.clone(), s.user.default_password));
    Json(json!({
        "user": user,
        "default_password": default_password,
        "must_change_password": default_password && from_internet(&headers, peer),
    }))
}

#[derive(Deserialize)]
pub struct PasswordBody {
    current: String,
    new: String,
    username: Option<String>,
}

pub async fn change_password(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<PasswordBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let ip = client_ip(&headers, peer);
    if app.guard.blocked(ip) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "請稍後再試".into(),
        ));
    }
    let name = app.store.read(|s| s.user.name.clone());
    if !verify_password(&app, &name, &body.current).await {
        app.guard.failed(ip);
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "wrong_password",
            "目前的密碼不正確".into(),
        ));
    }
    if body.new.chars().count() < 8 || body.new.len() > 256 {
        return Err(ApiError::bad("新密碼至少要 8 個字元"));
    }
    let new_name = body
        .username
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .unwrap_or(name);
    let user = tokio::task::spawn_blocking(move || make_user(&new_name, &body.new))
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    let keep = token_from(&headers).map(token_key);
    app.store.update(|s| {
        s.user = user;
        // Sign out every other device.
        s.sessions.retain(|k, _| Some(k) == keep.as_ref());
    })?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap()))
            .collect::<HeaderMap>()
    }

    #[test]
    fn password_roundtrip() {
        let u = make_user("admin", "admin");
        assert!(u.default_password);
        assert!(verify(&u, "admin", "admin"));
        assert!(!verify(&u, "admin", "wrong"));
        assert!(!verify(&u, "other", "admin"));
        assert!(!make_user("admin", "long enough").default_password);
    }

    #[test]
    fn cloudflare_requests_count_as_internet() {
        let lan: SocketAddr = "192.168.0.9:5000".parse().unwrap();
        assert!(!from_internet(&headers(&[]), lan));
        assert!(from_internet(&headers(&[("cf-ray", "abc")]), lan));
        assert!(from_internet(
            &headers(&[("x-forwarded-for", "8.8.8.8")]),
            lan
        ));
        assert!(!from_internet(
            &headers(&[("x-forwarded-for", "192.168.0.7")]),
            lan
        ));
        assert!(from_internet(&headers(&[]), "8.8.8.8:1".parse().unwrap()));
    }

    #[test]
    fn proxy_headers_from_public_peers_are_ignored() {
        let h = headers(&[("cf-connecting-ip", "1.2.3.4")]);
        assert_eq!(
            client_ip(&h, "8.8.8.8:1".parse().unwrap()).to_string(),
            "8.8.8.8"
        );
        assert_eq!(
            client_ip(&h, "172.18.0.2:1".parse().unwrap()).to_string(),
            "1.2.3.4"
        );
    }

    #[test]
    fn token_sources() {
        assert_eq!(
            token_from(&headers(&[("authorization", "Bearer abc")])),
            Some("abc")
        );
        assert_eq!(
            token_from(&headers(&[("cookie", "a=1; theater_session=xyz")])),
            Some("xyz")
        );
        assert_eq!(token_from(&headers(&[("cookie", "a=1")])), None);
    }

    #[test]
    fn blocks_after_repeated_failures() {
        let g = LoginGuard::default();
        let ip = "1.1.1.1".parse().unwrap();
        for _ in 0..MAX_FAILURES {
            assert!(!g.blocked(ip));
            g.failed(ip);
        }
        assert!(g.blocked(ip));
        assert!(!g.blocked("2.2.2.2".parse().unwrap()));
    }
}

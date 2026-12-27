//! Shared lyric-translation cache server (contract §3).
//!
//! - `GET  /v1/translations/{lyrics_hash}/{lang}` → every model's translation, newest first.
//! - `POST /v1/translations` → store one translation; the first write per (hash, lang, model) wins,
//!   except that a translation with pairs replaces one without.
//! - `GET  /healthz` → `ok`.

pub mod hash;
pub mod ratelimit;
pub mod store;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

pub use hash::{lyrics_hash, norm};
pub use ratelimit::RateLimiter;
pub use store::{Store, StoreError};

/// Max POST body.
pub const MAX_BODY_BYTES: usize = 128 * 1024;
/// Max lyric lines per POST.
pub const MAX_LINES: usize = 500;
const GET_CACHE_CONTROL: &str = "public, max-age=300";

pub struct Config {
    /// When set, POST requires `Authorization: Bearer <token>`.
    pub write_token: Option<String>,
    /// Per-client POSTs per hour; 0 disables the limit.
    pub post_per_hour: u32,
    /// Take the client IP from `CF-Connecting-IP` / `X-Forwarded-For` (only behind a proxy).
    pub trust_proxy: bool,
}

pub struct AppState {
    store: Store,
    limiter: RateLimiter,
    write_token: Option<String>,
    trust_proxy: bool,
}

/// Builds the service. Serve it with `into_make_service_with_connect_info::<SocketAddr>()`.
pub fn router(store: Store, config: Config) -> Router {
    let state = Arc::new(AppState {
        store,
        limiter: RateLimiter::new(config.post_per_hour),
        write_token: config.write_token.filter(|t| !t.is_empty()),
        trust_proxy: config.trust_proxy,
    });
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/translations", post(post_translation))
        .route("/v1/translations/{lyrics_hash}/{lang}", get(get_translations))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

struct ApiError {
    status: StatusCode,
    code: &'static str,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str) -> Self {
        ApiError { status, code }
    }

    fn bad_request(code: &'static str) -> Self {
        ApiError::new(StatusCode::BAD_REQUEST, code)
    }

    fn internal(err: StoreError) -> Self {
        tracing::error!("database error: {err}");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(serde_json::json!({ "error": self.code }))).into_response()
    }
}

/// `[A-Za-z0-9._:/@+-]{1,128}` — the charset for `lang` and `model`.
fn valid_key_part(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
}

async fn healthz(State(state): State<Arc<AppState>>) -> Response {
    match state.store.ping().await {
        Ok(()) => (StatusCode::OK, "ok").into_response(),
        Err(e) => {
            tracing::error!("healthz: {e}");
            (StatusCode::SERVICE_UNAVAILABLE, "db unavailable").into_response()
        }
    }
}

async fn get_translations(
    State(state): State<Arc<AppState>>,
    Path((lyrics_hash, lang)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    if !hash::is_lyrics_hash(&lyrics_hash) {
        return Err(ApiError::bad_request("bad_lyrics_hash"));
    }
    if !valid_key_part(&lang) {
        return Err(ApiError::bad_request("bad_lang"));
    }
    let translations = state.store.list(lyrics_hash, lang).await.map_err(ApiError::internal)?;
    if translations.is_empty() {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "not_found"));
    }
    let mut res = Json(serde_json::json!({ "translations": translations })).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(GET_CACHE_CONTROL));
    Ok(res)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PostBody {
    lyrics_hash: String,
    lang: String,
    model: String,
    source: Vec<String>,
    lines: Vec<Option<String>>,
    #[serde(default)]
    pairs: Vec<Vec<(String, String)>>,
}

async fn post_translation(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    if let Some(token) = &state.write_token {
        if !bearer_matches(&headers, token) {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
    }

    let ip = client_ip(&headers, peer, state.trust_proxy);
    if let Err(wait) = state.limiter.check(ip) {
        let mut res = ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited").into_response();
        res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait.as_secs() + 1));
        return Ok(res);
    }

    let body = body.map_err(|e| match e.status() {
        StatusCode::PAYLOAD_TOO_LARGE => ApiError::new(e.status(), "body_too_large"),
        status => ApiError::new(status, "bad_body"),
    })?;
    let req: PostBody =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("bad_json"))?;

    if !hash::is_lyrics_hash(&req.lyrics_hash) {
        return Err(ApiError::bad_request("bad_lyrics_hash"));
    }
    if !valid_key_part(&req.lang) {
        return Err(ApiError::bad_request("bad_lang"));
    }
    if !valid_key_part(&req.model) {
        return Err(ApiError::bad_request("bad_model"));
    }
    if req.source.is_empty() {
        return Err(ApiError::bad_request("no_lines"));
    }
    if req.source.len() > MAX_LINES {
        return Err(ApiError::bad_request("too_many_lines"));
    }
    let lines = req.source.len();
    if req.lines.len() != lines || !(req.pairs.is_empty() || req.pairs.len() == lines) {
        return Err(ApiError::bad_request("length_mismatch"));
    }
    if hash::lyrics_hash(&req.source) != req.lyrics_hash {
        return Err(ApiError::bad_request("hash_mismatch"));
    }

    let lines_json = serde_json::to_string(&req.lines).expect("Vec<Option<String>> serializes");
    let paired = req.pairs.iter().any(|line| !line.is_empty());
    let pairs_json =
        paired.then(|| serde_json::to_string(&req.pairs).expect("pairs of strings serialize"));
    let stored = state
        .store
        .put(req.lyrics_hash, req.lang, req.model, lines_json, pairs_json)
        .await
        .map_err(ApiError::internal)?;
    let status = if stored { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(serde_json::json!({ "stored": stored }))).into_response())
}

/// Constant-time check of `Authorization: Bearer <token>`.
fn bearer_matches(headers: &HeaderMap, token: &str) -> bool {
    let Some(given) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    let (a, b) = (given.trim().as_bytes(), token.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The peer address, or — behind a trusted proxy — `CF-Connecting-IP`, else the right-most
/// `X-Forwarded-For` entry (the one the proxy itself appended; anything left of it is
/// client-supplied and spoofable).
fn client_ip(headers: &HeaderMap, peer: SocketAddr, trust_proxy: bool) -> IpAddr {
    if trust_proxy {
        let header_ip = |name: &str, pick_last: bool| {
            let value = headers.get(name)?.to_str().ok()?;
            let entry = if pick_last { value.rsplit(',').next()? } else { value };
            entry.trim().parse::<IpAddr>().ok()
        };
        if let Some(ip) = header_ip("cf-connecting-ip", false) {
            return ip;
        }
        if let Some(ip) = header_ip("x-forwarded-for", true) {
            return ip;
        }
    }
    peer.ip()
}

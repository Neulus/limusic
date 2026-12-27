use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use translation_cache::{lyrics_hash, router, Config, Store};

const PEER: ([u8; 4], u16) = ([192, 0, 2, 10], 40000);

fn app_with(config: Config) -> Router {
    router(Store::open(":memory:").unwrap(), config).layer(MockConnectInfo(SocketAddr::from(PEER)))
}

fn app() -> Router {
    app_with(Config { write_token: None, post_per_hour: 60, trust_proxy: false })
}

fn source() -> Vec<&'static str> {
    vec!["  Hello   world ", "", "안녕\t하세요"]
}

fn body_for(model: &str, lines: Value) -> Value {
    let src = source();
    json!({
        "lyricsHash": lyrics_hash(&src),
        "lang": "ko",
        "model": model,
        "source": src,
        "lines": lines,
    })
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, headers, value)
}

fn post_req(body: &Value) -> Request<Body> {
    Request::post("/v1/translations")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

async fn post(app: &Router, body: &Value) -> (StatusCode, Value) {
    let (s, _, v) = send(app, post_req(body)).await;
    (s, v)
}

async fn get_path(app: &Router, path: &str) -> (StatusCode, axum::http::HeaderMap, Value) {
    send(app, Request::get(path).body(Body::empty()).unwrap()).await
}

fn get_url() -> String {
    format!("/v1/translations/{}/ko", lyrics_hash(source()))
}

#[tokio::test]
async fn healthz() {
    let (status, _, body) = get_path(&app(), "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!("ok"));
}

#[tokio::test]
async fn post_get_round_trip() {
    let app = app();
    let lines = json!(["안녕 세상", null, null]);
    let (status, body) = post(&app, &body_for("openai-codex/gpt-5-mini", lines.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body, json!({ "stored": true }));

    let (status, headers, body) = get_path(&app, &get_url()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=300");
    let list = body["translations"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["model"], "openai-codex/gpt-5-mini");
    assert_eq!(list[0]["lines"], lines);
    assert!(list[0]["createdAt"].as_i64().unwrap() > 1_700_000_000);
}

#[tokio::test]
async fn pairs_are_kept_when_sent_and_absent_when_not() {
    let app = app();
    let mut synced = body_for("m/synced", json!(["안녕 세상", null, null]));
    synced["pairs"] = json!([[["Hello", "안녕"], ["world", "세상"]], [], []]);
    assert_eq!(post(&app, &synced).await.0, StatusCode::CREATED);
    let plain = body_for("m/plain", json!(["안녕 세상", null, null]));
    assert_eq!(post(&app, &plain).await.0, StatusCode::CREATED);

    let (_, _, body) = get_path(&app, &get_url()).await;
    assert_eq!(body["translations"][1]["pairs"], synced["pairs"]);
    assert!(body["translations"][0].get("pairs").is_none());

    synced["pairs"] = json!([[["Hello", "안녕"]]]);
    synced["model"] = json!("m/short");
    let (status, resp) = post(&app, &synced).await;
    assert_eq!((status, resp), (StatusCode::BAD_REQUEST, json!({ "error": "length_mismatch" })));
}

#[test]
fn a_database_from_before_pairs_opens() {
    let path = std::env::temp_dir().join(format!("translation-cache-{}.db", std::process::id()));
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(
        "CREATE TABLE translations (
             lyrics_hash TEXT NOT NULL, lang TEXT NOT NULL, model TEXT NOT NULL,
             lines TEXT NOT NULL, created_at INTEGER NOT NULL,
             PRIMARY KEY (lyrics_hash, lang, model));
         INSERT INTO translations VALUES ('h', 'ko', 'm/x', '[\"안녕\"]', 1);",
    )
    .unwrap();
    drop(old);
    let store = Store::open(&path).unwrap();
    let rows = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(store.list("h".into(), "ko".into()))
        .unwrap();
    assert_eq!((rows[0].lines.get(), rows[0].pairs.is_none()), (r#"["안녕"]"#, true));
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn get_lists_all_models_newest_first() {
    let app = app();
    assert_eq!(
        post(&app, &body_for("a/one", json!(["1", null, "x"]))).await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        post(&app, &body_for("b/two", json!(["2", null, "y"]))).await.0,
        StatusCode::CREATED
    );
    let (status, _, body) = get_path(&app, &get_url()).await;
    assert_eq!(status, StatusCode::OK);
    let models: Vec<_> =
        body["translations"].as_array().unwrap().iter().map(|t| t["model"].clone()).collect();
    assert_eq!(models, vec![json!("b/two"), json!("a/one")]);
    // Other language: nothing.
    let other = format!("/v1/translations/{}/ja", lyrics_hash(source()));
    assert_eq!(get_path(&app, &other).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn not_found_when_absent() {
    let (status, headers, body) = get_path(&app(), &get_url()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(headers.get(header::CACHE_CONTROL).is_none());
    assert_eq!(body, json!({ "error": "not_found" }));
}

#[tokio::test]
async fn get_rejects_bad_hash() {
    let (status, _, body) = get_path(&app(), "/v1/translations/NOTAHASH/ko").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "bad_lyrics_hash" }));
}

#[tokio::test]
async fn hash_mismatch() {
    let mut body = body_for("m/x", json!(["a", null, "b"]));
    body["source"] = json!(["Hello world", "", "different"]);
    let (status, resp) = post(&app(), &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp, json!({ "error": "hash_mismatch" }));
}

#[tokio::test]
async fn normalized_source_hashes_the_same() {
    // The client sends already-normalized lines; the server's re-normalization must be a no-op.
    let mut body = body_for("m/x", json!(["a", null, "b"]));
    body["source"] = json!(["Hello world", "", "안녕 하세요"]);
    assert_eq!(post(&app(), &body).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn length_mismatch() {
    let (status, resp) = post(&app(), &body_for("m/x", json!(["a", null]))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp, json!({ "error": "length_mismatch" }));
}

#[tokio::test]
async fn too_many_lines() {
    let src: Vec<String> = (0..501).map(|i| format!("line {i}")).collect();
    let body = json!({
        "lyricsHash": lyrics_hash(&src),
        "lang": "ko",
        "model": "m/x",
        "source": src,
        "lines": vec![Value::Null; 501],
    });
    let (status, resp) = post(&app(), &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(resp, json!({ "error": "too_many_lines" }));
}

#[tokio::test]
async fn bad_model_and_lang() {
    let app = app();
    let (status, resp) = post(&app, &body_for("has space", json!(["a", null, "b"]))).await;
    assert_eq!((status, resp), (StatusCode::BAD_REQUEST, json!({ "error": "bad_model" })));
    let long = "m".repeat(129);
    let (status, resp) = post(&app, &body_for(&long, json!(["a", null, "b"]))).await;
    assert_eq!((status, resp), (StatusCode::BAD_REQUEST, json!({ "error": "bad_model" })));
    let mut body = body_for("openai/gpt-5@2025+x:y.z-w", json!(["a", null, "b"]));
    body["lang"] = json!("ko;drop");
    let (status, resp) = post(&app, &body).await;
    assert_eq!((status, resp), (StatusCode::BAD_REQUEST, json!({ "error": "bad_lang" })));
    body["lang"] = json!("zh-Hans");
    assert_eq!(post(&app, &body).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn bad_json() {
    let req = Request::post("/v1/translations").body(Body::from("{not json")).unwrap();
    let (status, _, resp) = send(&app(), req).await;
    assert_eq!((status, resp), (StatusCode::BAD_REQUEST, json!({ "error": "bad_json" })));
}

#[tokio::test]
async fn body_too_large() {
    let big = "x".repeat(130 * 1024);
    let mut body = body_for("m/x", json!(["a", null, "b"]));
    body["lines"] = json!([big, null, "b"]);
    let (status, resp) = post(&app(), &body).await;
    assert_eq!(
        (status, resp),
        (StatusCode::PAYLOAD_TOO_LARGE, json!({ "error": "body_too_large" }))
    );
}

#[tokio::test]
async fn token_required_when_set() {
    let app = app_with(Config {
        write_token: Some("s3cret".into()),
        post_per_hour: 60,
        trust_proxy: false,
    });
    let body = body_for("m/x", json!(["a", null, "b"]));

    let (status, resp) = post(&app, &body).await;
    assert_eq!((status, resp), (StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" })));

    let mut wrong = post_req(&body);
    wrong.headers_mut().insert(header::AUTHORIZATION, "Bearer nope".parse().unwrap());
    assert_eq!(send(&app, wrong).await.0, StatusCode::UNAUTHORIZED);

    let mut right = post_req(&body);
    right.headers_mut().insert(header::AUTHORIZATION, "Bearer s3cret".parse().unwrap());
    assert_eq!(send(&app, right).await.0, StatusCode::CREATED);

    // Reads stay public.
    assert_eq!(get_path(&app, &get_url()).await.0, StatusCode::OK);
}

#[tokio::test]
async fn the_first_write_wins_until_one_brings_pairs() {
    let app = app();
    let plain = |word: &str| body_for("m/x", json!([word, null, word]));
    let paired = |word: &str| {
        let mut body = plain(word);
        body["pairs"] = json!([[["Hello", word]], [], []]);
        body
    };
    let mut unpaired = plain("empty pairs");
    unpaired["pairs"] = json!([[], [], []]);

    for (body, stored, kept) in [
        (plain("first"), true, "first"),
        (plain("second"), false, "first"),
        (unpaired, false, "first"),
        (paired("third"), true, "third"),
        (paired("fourth"), false, "third"),
        (plain("fifth"), false, "third"),
    ] {
        assert_eq!(post(&app, &body).await.1, json!({ "stored": stored }));
        let (_, _, body) = get_path(&app, &get_url()).await;
        assert_eq!(body["translations"].as_array().unwrap().len(), 1);
        assert_eq!(body["translations"][0]["lines"][0], kept);
    }
}

#[tokio::test]
async fn rate_limited_per_ip() {
    let app = app_with(Config { write_token: None, post_per_hour: 2, trust_proxy: false });
    for model in ["m/1", "m/2"] {
        assert_eq!(
            post(&app, &body_for(model, json!(["a", null, "b"]))).await.0,
            StatusCode::CREATED
        );
    }
    let (status, headers, resp) =
        send(&app, post_req(&body_for("m/3", json!(["a", null, "b"])))).await;
    assert_eq!((status, resp), (StatusCode::TOO_MANY_REQUESTS, json!({ "error": "rate_limited" })));
    let retry: u64 = headers[header::RETRY_AFTER].to_str().unwrap().parse().unwrap();
    assert!((1700..=1801).contains(&retry), "retry-after {retry}");
    // GETs are not limited.
    assert_eq!(get_path(&app, &get_url()).await.0, StatusCode::OK);
}

#[tokio::test]
async fn forwarded_ip_only_when_trusted() {
    let body = body_for("m/x", json!(["a", null, "b"]));
    let with_ip = |ip: &str| {
        let mut req = post_req(&body);
        req.headers_mut().insert("cf-connecting-ip", ip.parse().unwrap());
        req
    };

    // Untrusted: header ignored, every request shares the peer's bucket.
    let app = app_with(Config { write_token: None, post_per_hour: 1, trust_proxy: false });
    assert_eq!(send(&app, with_ip("198.51.100.1")).await.0, StatusCode::CREATED);
    assert_eq!(send(&app, with_ip("198.51.100.2")).await.0, StatusCode::TOO_MANY_REQUESTS);

    // Trusted: separate buckets per forwarded client.
    let app = app_with(Config { write_token: None, post_per_hour: 1, trust_proxy: true });
    assert_eq!(send(&app, with_ip("198.51.100.1")).await.0, StatusCode::CREATED);
    assert_eq!(send(&app, with_ip("198.51.100.2")).await.0, StatusCode::OK);
    assert_eq!(send(&app, with_ip("198.51.100.1")).await.0, StatusCode::TOO_MANY_REQUESTS);

    // X-Forwarded-For: the proxy-appended (right-most) entry counts, not the spoofable left one.
    let mut req = post_req(&body);
    req.headers_mut().insert("x-forwarded-for", "198.51.100.9, 198.51.100.2".parse().unwrap());
    assert_eq!(send(&app, req).await.0, StatusCode::TOO_MANY_REQUESTS);
}

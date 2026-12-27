//! Fork: client for the shared translation cache (contract §3, server `crates/translation-cache`).
//! Translations made by anyone running Limusic, keyed by the lyric's hash, so a song is
//! translated once per (language, model) rather than once per listener.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::pairs::Translation;

const GET_TIMEOUT: Duration = Duration::from_secs(8);
const POST_TIMEOUT: Duration = Duration::from_secs(15);
/// The server's limits; a bigger post is not worth sending.
pub const MAX_LINES: usize = 500;
const MAX_BODY: usize = 128 * 1024;

fn user_agent() -> String {
    format!("Limusic/{}", env!("CARGO_PKG_VERSION"))
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedTranslation {
    pub model: String,
    #[serde(flatten)]
    pub translation: Translation,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Deserialize)]
struct GetBody {
    translations: Vec<SharedTranslation>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PostBody<'a> {
    lyrics_hash: &'a str,
    lang: &'a str,
    model: &'a str,
    source: &'a [String],
    #[serde(flatten)]
    translation: &'a Translation,
}

#[derive(Deserialize)]
struct PostAnswer {
    #[serde(default)]
    stored: bool,
}

/// Every model's translation of the lyric into `lang`, newest first; empty when there is none.
pub async fn fetch(base: &str, hash: &str, lang: &str) -> Result<Vec<SharedTranslation>, String> {
    let url = format!(
        "{}/v1/translations/{}/{}",
        base.trim_end_matches('/'),
        urlencoding::encode(hash),
        urlencoding::encode(lang)
    );
    let resp = crate::http::client()
        .get(&url)
        .header(reqwest::header::USER_AGENT, user_agent())
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(GET_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("shared cache: {e}"))?;
    match resp.status() {
        reqwest::StatusCode::NOT_FOUND => Ok(Vec::new()),
        s if s.is_success() => {
            let body: GetBody = resp.json().await.map_err(|e| format!("shared cache: {e}"))?;
            Ok(body.translations)
        }
        s => Err(format!("shared cache: HTTP {s}")),
    }
}

/// Offers a fresh translation to the shared cache. `Ok(true)` when it was stored, `Ok(false)`
/// when the server kept the one it had for the key or the post is over its limits.
pub async fn publish(
    base: &str,
    token: &str,
    hash: &str,
    lang: &str,
    model: &str,
    source: &[String],
    translation: &Translation,
) -> Result<bool, String> {
    if source.len() != translation.lines.len() || source.is_empty() || source.len() > MAX_LINES {
        return Ok(false);
    }
    let body = PostBody { lyrics_hash: hash, lang, model, source, translation };
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    if body.len() > MAX_BODY {
        return Ok(false);
    }
    let mut req = crate::http::client()
        .post(format!("{}/v1/translations", base.trim_end_matches('/')))
        .header(reqwest::header::USER_AGENT, user_agent())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .timeout(POST_TIMEOUT)
        .body(body);
    if !token.is_empty() {
        req = req.bearer_auth(token);
    }
    let resp = req.send().await.map_err(|e| format!("shared cache: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("shared cache: HTTP {status} {}", text.trim()));
    }
    let answer: PostAnswer = resp.json().await.map_err(|e| format!("shared cache: {e}"))?;
    Ok(answer.stored)
}

#[cfg(test)]
mod tests {
    use super::super::pairs::plain;
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A one-shot HTTP server: answers the first request with `status` and `body`, and hands back
    /// what it was sent (head and body).
    async fn mock(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())?
                        })
                        .unwrap_or(0usize);
                    if got.len() >= end + 4 + len || n == 0 {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.ok();
            String::from_utf8_lossy(&got).to_string()
        });
        (base, task)
    }

    #[tokio::test]
    async fn fetch_parses_hits_and_404() {
        let (base, req) = mock(
            "200 OK",
            r#"{"translations":[{"model":"openai-codex/gpt-5.1-codex-mini","lines":["안녕",null],"createdAt":1764300000}]}"#,
        )
        .await;
        let got = fetch(&format!("{base}/"), "abc123", "zh-Hans").await.unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].model, "openai-codex/gpt-5.1-codex-mini");
        assert_eq!(got[0].translation, plain(&[Some("안녕"), None]));
        assert_eq!(got[0].created_at, 1764300000);
        let req = req.await.unwrap();
        assert!(req.starts_with("GET /v1/translations/abc123/zh-Hans HTTP/1.1"), "{req}");
        assert!(req.to_ascii_lowercase().contains("user-agent: limusic/"), "{req}");

        let (base, _) = mock("404 Not Found", "").await;
        assert!(fetch(&base, "abc", "ko").await.unwrap().is_empty());

        let (base, _) = mock("500 Internal Server Error", "").await;
        assert!(fetch(&base, "abc", "ko").await.is_err());
    }

    #[tokio::test]
    async fn publish_posts_the_contract_body() {
        let (base, req) = mock("201 Created", r#"{"stored":true}"#).await;
        let source = vec!["Hello".to_owned(), "".to_owned()];
        let lines = plain(&[Some("안녕"), None]);
        let stored = publish(&base, "tok", "h1", "ko", "p/m", &source, &lines).await.unwrap();
        assert!(stored);
        let req = req.await.unwrap();
        assert!(req.starts_with("POST /v1/translations HTTP/1.1"), "{req}");
        assert!(req.to_ascii_lowercase().contains("authorization: bearer tok"), "{req}");
        let body = &req[req.find("\r\n\r\n").unwrap() + 4..];
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"lyricsHash":"h1","lang":"ko","model":"p/m","source":["Hello",""],"lines":["안녕",null]})
        );

        let (base, _) = mock("200 OK", r#"{"stored":false}"#).await;
        assert!(!publish(&base, "", "h1", "ko", "p/m", &source, &lines).await.unwrap());

        let (base, _) = mock("400 Bad Request", r#"{"error":"hash_mismatch"}"#).await;
        let err = publish(&base, "", "h1", "ko", "p/m", &source, &lines).await.unwrap_err();
        assert!(err.contains("hash_mismatch"), "{err}");

        // Mismatched lengths never leave the machine.
        let short = plain(&[Some("안녕")]);
        assert!(!publish("http://127.0.0.1:9", "", "h", "ko", "p/m", &source, &short)
            .await
            .unwrap());
    }
}

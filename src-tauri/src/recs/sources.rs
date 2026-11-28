//! Third-party music metadata and recommendation sources: Deezer, Last.fm, MusicBrainz, and
//! ListenBrainz. Every call uses the shared outbound HTTP client (`crate::http::client`) with a
//! short per-request timeout and fails soft to an empty list.

use std::time::{Duration, Instant};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use super::{cache, text};
use crate::db::{now_secs, Db};

const USER_AGENT: &str =
    concat!("Limusic/", env!("CARGO_PKG_VERSION"), " (https://github.com/Neulus/limusic)");
const TIMEOUT: Duration = Duration::from_secs(8);
const GRAPH_CACHE_TTL: i64 = 7 * 24 * 3600;
const USER_CACHE_TTL: i64 = 6 * 3600;

/// A canonical track from a third-party catalog, before resolution to a YouTube `videoId`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<u64>,
    pub thumbnail: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct TimedJson<T> {
    at: i64,
    data: T,
}

fn cached_json<T: DeserializeOwned>(db: &Db, key: &str, ttl: i64) -> Option<T> {
    let raw = cache::lookup(db, key)??;
    let parsed: TimedJson<T> = serde_json::from_str(&raw).ok()?;
    (now_secs().saturating_sub(parsed.at) <= ttl).then_some(parsed.data)
}

fn store_json<T: Serialize>(db: &Db, key: &str, data: &T) {
    let wrapped = TimedJson { at: now_secs(), data };
    if let Ok(json) = serde_json::to_string(&wrapped) {
        cache::store_lookup(db, key, Some(&json));
    }
}

fn is_karaoke_artist(name: &str) -> bool {
    let lower = name.to_lowercase();
    text::is_karaoke_or_cover_spam(name)
        || lower.contains("歌っちゃ")
        || lower.contains("karaoke")
        || lower.contains("カラオケ")
        || lower.contains("off vocal")
        || lower.contains("8-bit")
        || lower.contains("lullaby")
        || lower.contains("piano cover")
}

async fn get_json(url: &str) -> Option<Value> {
    let resp = crate::http::client()
        .get(url)
        .header("User-Agent", USER_AGENT)
        .timeout(TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::debug!(status = %resp.status(), url, "recs source non-2xx");
        return None;
    }
    resp.json::<Value>().await.ok()
}

async fn get_json_token(url: &str, token: &str) -> Option<Value> {
    let resp = crate::http::client()
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Authorization", format!("Token {token}"))
        .timeout(TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::debug!(status = %resp.status(), url, "recs authed source non-2xx");
        return None;
    }
    resp.json::<Value>().await.ok()
}

async fn post_json(url: &str, body: &Value) -> Option<Value> {
    let resp = crate::http::client()
        .post(url)
        .header("User-Agent", USER_AGENT)
        .json(body)
        .timeout(TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::debug!(status = %resp.status(), url, "recs POST source non-2xx");
        return None;
    }
    resp.json::<Value>().await.ok()
}

pub mod deezer {
    use super::*;

    const ROOT: &str = "https://api.deezer.com";

    pub async fn search_tracks(query: &str, limit: usize) -> Vec<Candidate> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let url = format!("{ROOT}/search/track?q={}&limit={limit}", urlencoding::encode(q));
        get_json(&url).await.map(|v| parse_tracks(&v, limit)).unwrap_or_default()
    }

    pub async fn artist_id(db: &Db, artist: &str) -> Option<String> {
        let clean = text::norm(artist);
        if clean.is_empty() {
            return None;
        }
        let cache_key = format!("deezer:{clean}");
        if let Some(cached) = cache::lookup(db, &cache_key) {
            return cached;
        }
        let url = format!("{ROOT}/search/artist?q={}&limit=5", urlencoding::encode(artist.trim()));
        let v = get_json(&url).await?;
        let found = pick_artist_id(&v, &clean);
        cache::store_lookup(db, &cache_key, found.as_deref());
        found
    }

    pub async fn artist_radio(db: &Db, artist: &str, limit: usize) -> Vec<Candidate> {
        let Some(id) = artist_id(db, artist).await else { return Vec::new() };
        let radio_url = format!("{ROOT}/artist/{id}/radio?limit={}", limit.saturating_add(6));
        if let Some(v) = get_json(&radio_url).await {
            let tracks: Vec<Candidate> = parse_tracks(&v, limit.saturating_add(6))
                .into_iter()
                .filter(|t| {
                    !is_karaoke_artist(&t.artist) && !text::is_karaoke_or_cover_spam(&t.title)
                })
                .take(limit)
                .collect();
            if !tracks.is_empty() {
                return tracks;
            }
        }
        artist_top_tracks(db, artist, limit).await
    }

    pub async fn artist_top_tracks(db: &Db, artist: &str, limit: usize) -> Vec<Candidate> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(id) = artist_id(db, artist).await else { return Vec::new() };
        let top_url = format!("{ROOT}/artist/{id}/top?limit={}", limit.saturating_add(4));
        get_json(&top_url)
            .await
            .map(|v| {
                parse_tracks(&v, limit.saturating_add(4))
                    .into_iter()
                    .filter(|t| {
                        !is_karaoke_artist(&t.artist) && !text::is_karaoke_or_cover_spam(&t.title)
                    })
                    .take(limit)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn related_artists(
        db: &Db,
        artist: &str,
        limit: usize,
    ) -> Vec<(String, Option<String>)> {
        let Some(id) = artist_id(db, artist).await else { return Vec::new() };
        let url = format!("{ROOT}/artist/{id}/related?limit={limit}");
        get_json(&url).await.map(|v| parse_related(&v, limit)).unwrap_or_default()
    }

    /// Related artists with rank-calibrated similarity scores in `(0, 1]`, cached in SQLite and
    /// scrubbed of karaoke/cover spam channels.
    pub async fn related_artists_scored(db: &Db, artist: &str, limit: usize) -> Vec<(String, f64)> {
        let clean = text::norm(artist);
        if clean.is_empty() || limit == 0 {
            return Vec::new();
        }
        let cache_key = format!("dz_rel:{clean}");
        if let Some(mut cached) = cached_json::<Vec<(String, f64)>>(db, &cache_key, GRAPH_CACHE_TTL)
        {
            cached.truncate(limit);
            return cached;
        }
        let rows = related_artists(db, artist, limit.max(20)).await;
        let mut scored: Vec<(String, f64)> = rows
            .into_iter()
            .filter(|(name, _)| !is_karaoke_artist(name))
            .enumerate()
            .map(|(rank, (name, _))| {
                let s = (0.80 / (2.0 + rank as f64).ln() * 2.0_f64.ln()).clamp(0.30, 0.80);
                (name, s)
            })
            .collect();
        store_json(db, &cache_key, &scored);
        scored.truncate(limit);
        scored
    }

    pub async fn chart_tracks(limit: usize) -> Vec<Candidate> {
        let url = format!("{ROOT}/chart/0/tracks?limit={limit}");
        get_json(&url).await.map(|v| parse_tracks(&v, limit)).unwrap_or_default()
    }

    pub(super) fn pick_artist_id(root: &Value, want_norm: &str) -> Option<String> {
        let rows = root.get("data")?.as_array()?;
        let id_str = |item: &Value| {
            item.get("id").and_then(|i| {
                i.as_u64().map(|n| n.to_string()).or_else(|| i.as_str().map(str::to_owned))
            })
        };
        for item in rows {
            let Some(name) = item.get("name").and_then(Value::as_str) else { continue };
            if text::norm(name) == want_norm {
                return id_str(item);
            }
        }
        let first = rows.first()?;
        let name = first.get("name")?.as_str()?;
        (strsim::jaro_winkler(&text::norm(name), want_norm) >= 0.86)
            .then(|| id_str(first))
            .flatten()
    }

    pub(super) fn parse_tracks(root: &Value, limit: usize) -> Vec<Candidate> {
        let Some(rows) = root.get("data").and_then(Value::as_array) else { return Vec::new() };
        rows.iter()
            .filter_map(|t| {
                let title = t
                    .get("title")
                    .or_else(|| t.get("title_short"))
                    .and_then(Value::as_str)?
                    .trim()
                    .to_owned();
                let artist = t.pointer("/artist/name")?.as_str()?.trim().to_owned();
                if title.is_empty() || artist.is_empty() {
                    return None;
                }
                let album = t
                    .pointer("/album/title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let duration_secs = t.get("duration").and_then(Value::as_u64).filter(|&d| d > 0);
                let thumbnail = t
                    .pointer("/album/cover_big")
                    .or_else(|| t.pointer("/album/cover_medium"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                Some(Candidate { title, artist, album, duration_secs, thumbnail })
            })
            .take(limit)
            .collect()
    }

    pub(super) fn parse_related(root: &Value, limit: usize) -> Vec<(String, Option<String>)> {
        let Some(rows) = root.get("data").and_then(Value::as_array) else { return Vec::new() };
        rows.iter()
            .filter_map(|a| {
                let name = a.get("name")?.as_str()?.trim().to_owned();
                if name.is_empty() {
                    return None;
                }
                let pic = a
                    .get("picture_big")
                    .or_else(|| a.get("picture_medium"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                Some((name, pic))
            })
            .take(limit)
            .collect()
    }
}

pub mod lastfm {
    use super::*;

    const API_ROOT: &str = "https://ws.audioscrobbler.com/2.0/";
    const API_KEY: &str = match option_env!("LIMUSIC_LASTFM_API_KEY") {
        Some(v) => v,
        None => "",
    };

    pub fn available() -> bool {
        !API_KEY.is_empty()
    }

    #[allow(dead_code)]
    pub async fn similar_tracks(title: Option<&str>, artist: &str, limit: usize) -> Vec<Candidate> {
        if !available() || artist.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        if let Some(t) = title.map(text::strip_brackets).filter(|t| !t.is_empty()) {
            let url = format!(
                "{API_ROOT}?method=track.getSimilar&artist={}&track={}&autocorrect=1&limit={limit}&api_key={API_KEY}&format=json",
                urlencoding::encode(artist.trim()),
                urlencoding::encode(&t),
            );
            if let Some(v) = get_json(&url).await {
                let tracks = parse_similar_tracks(&v, limit);
                if !tracks.is_empty() {
                    return tracks;
                }
            }
        }
        // Artist-only seed, or a track Last.fm had no similarity graph for: pull top tracks from
        // similar artists (plus the seed artist).
        let mut artists = vec![artist.trim().to_owned()];
        artists.extend(similar_artists(artist, 5).await);
        let per_artist = (limit / artists.len().max(1)).clamp(2, 5);
        let mut out = Vec::new();
        for a in artists {
            let url = format!(
                "{API_ROOT}?method=artist.getTopTracks&artist={}&autocorrect=1&limit={per_artist}&api_key={API_KEY}&format=json",
                urlencoding::encode(&a),
            );
            if let Some(v) = get_json(&url).await {
                out.extend(parse_top_tracks(&v, per_artist));
            }
            if out.len() >= limit {
                break;
            }
        }
        out.truncate(limit);
        out
    }

    pub async fn similar_artists(artist: &str, limit: usize) -> Vec<String> {
        similar_artists_raw(artist, limit).await.into_iter().map(|(name, _)| name).collect()
    }

    async fn similar_artists_raw(artist: &str, limit: usize) -> Vec<(String, f64)> {
        if !available() || artist.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        let url = format!(
            "{API_ROOT}?method=artist.getSimilar&artist={}&autocorrect=1&limit={limit}&api_key={API_KEY}&format=json",
            urlencoding::encode(artist.trim()),
        );
        get_json(&url).await.map(|v| parse_similar_artists_scored(&v, limit)).unwrap_or_default()
    }

    /// Last.fm `artist.getSimilar` preserving real `match` similarity scores (`0..=1`), cached.
    pub async fn similar_artists_scored(db: &Db, artist: &str, limit: usize) -> Vec<(String, f64)> {
        let clean = text::norm(artist);
        if !available() || clean.is_empty() || limit == 0 {
            return Vec::new();
        }
        let cache_key = format!("lfm_rel:{clean}");
        if let Some(mut cached) = cached_json::<Vec<(String, f64)>>(db, &cache_key, GRAPH_CACHE_TTL)
        {
            cached.truncate(limit);
            return cached;
        }
        let mut rows = similar_artists_raw(artist, limit.max(25)).await;
        store_json(db, &cache_key, &rows);
        rows.truncate(limit);
        rows
    }

    /// Last.fm `track.getSimilar` preserving real `match` similarity scores (`0..=1`), falling
    /// back to top tracks from similar artists when track-level similarity is empty.
    pub async fn similar_tracks_scored(
        db: &Db,
        title: Option<&str>,
        artist: &str,
        limit: usize,
    ) -> Vec<(Candidate, f64)> {
        if !available() || artist.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        if let Some(t) = title.map(text::strip_brackets).filter(|t| !t.is_empty()) {
            let url = format!(
                "{API_ROOT}?method=track.getSimilar&artist={}&track={}&autocorrect=1&limit={limit}&api_key={API_KEY}&format=json",
                urlencoding::encode(artist.trim()),
                urlencoding::encode(&t),
            );
            if let Some(v) = get_json(&url).await {
                let tracks = parse_similar_tracks_scored(&v, limit);
                if !tracks.is_empty() {
                    return tracks;
                }
            }
        }
        let sim_artists = similar_artists_scored(db, artist, 6).await;
        let per_artist = (limit / sim_artists.len().max(1)).clamp(2, 4);
        let mut out = Vec::new();
        for (a, art_score) in sim_artists {
            let url = format!(
                "{API_ROOT}?method=artist.getTopTracks&artist={}&autocorrect=1&limit={per_artist}&api_key={API_KEY}&format=json",
                urlencoding::encode(&a),
            );
            if let Some(v) = get_json(&url).await {
                for (rank, cand) in parse_top_tracks(&v, per_artist).into_iter().enumerate() {
                    let s = (art_score * (0.90 - 0.08 * rank as f64)).clamp(0.15, 0.90);
                    out.push((cand, s));
                }
            }
            if out.len() >= limit {
                break;
            }
        }
        out.truncate(limit);
        out
    }

    /// Connected Last.fm user's 6-month top artists mapped to bounded external profile mass.
    pub async fn user_top_artists(db: &Db, limit: usize) -> Vec<(String, f64)> {
        if !available() || limit == 0 {
            return Vec::new();
        }
        let Some(user) = db.get_setting("lastfm_username").filter(|s| !s.trim().is_empty()) else {
            return Vec::new();
        };
        let user = user.trim().to_owned();
        let cache_key = format!("lfm_user_top:{}", user.to_lowercase());
        if let Some(mut cached) = cached_json::<Vec<(String, f64)>>(db, &cache_key, USER_CACHE_TTL)
        {
            cached.truncate(limit);
            return cached;
        }
        let url = format!(
            "{API_ROOT}?method=user.getTopArtists&user={}&period=6month&limit={}&api_key={API_KEY}&format=json",
            urlencoding::encode(&user),
            limit.max(40),
        );
        let Some(v) = get_json(&url).await else { return Vec::new() };
        let mut parsed = parse_user_top_artists(&v, limit.max(40));
        if !parsed.is_empty() {
            store_json(db, &cache_key, &parsed);
        }
        parsed.truncate(limit);
        parsed
    }

    pub(super) fn parse_match_score(node: &Value, rank: usize) -> f64 {
        let parsed = node
            .get("match")
            .and_then(|m| m.as_f64().or_else(|| m.as_str().and_then(|s| s.parse::<f64>().ok())));
        match parsed {
            Some(v) if v.is_finite() && v > 0.0 => v.clamp(0.15, 0.95),
            _ => (0.82 / (2.0 + rank as f64).ln() * 2.0_f64.ln()).clamp(0.20, 0.82),
        }
    }

    pub(super) fn parse_similar_artists_scored(root: &Value, limit: usize) -> Vec<(String, f64)> {
        let Some(rows) = root.pointer("/similarartists/artist").and_then(Value::as_array) else {
            return Vec::new();
        };
        rows.iter()
            .enumerate()
            .filter_map(|(rank, a)| {
                let name = a.get("name")?.as_str()?.trim().to_owned();
                if name.is_empty() || is_karaoke_artist(&name) {
                    return None;
                }
                Some((name, parse_match_score(a, rank)))
            })
            .take(limit)
            .collect()
    }

    pub(super) fn parse_similar_tracks_scored(root: &Value, limit: usize) -> Vec<(Candidate, f64)> {
        let Some(rows) = root.pointer("/similartracks/track").and_then(Value::as_array) else {
            return Vec::new();
        };
        rows.iter()
            .enumerate()
            .filter_map(|(rank, t)| {
                let cand = parse_track_item(t)?;
                if is_karaoke_artist(&cand.artist) || text::is_karaoke_or_cover_spam(&cand.title) {
                    return None;
                }
                Some((cand, parse_match_score(t, rank)))
            })
            .take(limit)
            .collect()
    }

    pub(super) fn parse_user_top_artists(root: &Value, limit: usize) -> Vec<(String, f64)> {
        let Some(rows) = root.pointer("/topartists/artist").and_then(Value::as_array) else {
            return Vec::new();
        };
        let raw: Vec<(String, u64)> = rows
            .iter()
            .filter_map(|a| {
                let name = a.get("name")?.as_str()?.trim().to_owned();
                if name.is_empty() {
                    return None;
                }
                let plays = a
                    .get("playcount")
                    .and_then(|p| {
                        p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse::<u64>().ok()))
                    })
                    .unwrap_or(1);
                Some((name, plays))
            })
            .take(limit)
            .collect();
        let max_log = raw.iter().map(|(_, p)| (*p as f64).ln_1p()).fold(1.0_f64, f64::max);
        raw.into_iter()
            .map(|(name, plays)| (name, (((plays as f64).ln_1p() / max_log) * 3.0).clamp(0.2, 3.0)))
            .collect()
    }

    pub(super) fn parse_similar_tracks(root: &Value, limit: usize) -> Vec<Candidate> {
        parse_track_list(root.pointer("/similartracks/track"), limit)
    }

    pub(super) fn parse_top_tracks(root: &Value, limit: usize) -> Vec<Candidate> {
        parse_track_list(root.pointer("/toptracks/track"), limit)
    }

    fn parse_track_item(t: &Value) -> Option<Candidate> {
        let title = t.get("name")?.as_str()?.trim().to_owned();
        let artist = t
            .pointer("/artist/name")
            .or_else(|| t.get("artist"))
            .and_then(Value::as_str)?
            .trim()
            .to_owned();
        if title.is_empty() || artist.is_empty() {
            return None;
        }
        let duration_secs = t
            .get("duration")
            .and_then(|d| d.as_u64().or_else(|| d.as_str().and_then(|s| s.parse::<u64>().ok())))
            .filter(|&d| d > 0 && d < 3600);
        Some(Candidate { title, artist, album: None, duration_secs, thumbnail: None })
    }

    fn parse_track_list(node: Option<&Value>, limit: usize) -> Vec<Candidate> {
        let Some(rows) = node.and_then(Value::as_array) else { return Vec::new() };
        rows.iter().filter_map(parse_track_item).take(limit).collect()
    }
}

pub mod musicbrainz {
    use std::sync::Mutex;

    use super::*;

    const ROOT: &str = "https://musicbrainz.org/ws/2";
    const GAP: Duration = Duration::from_millis(1100);
    static NEXT_SLOT: Mutex<Option<Instant>> = Mutex::new(None);

    async fn paced_get(url: &str) -> Option<Value> {
        let wait = {
            let mut slot = NEXT_SLOT.lock().unwrap();
            let now = Instant::now();
            let at = slot.map_or(now, |t| t.max(now));
            *slot = Some(at + GAP);
            at.saturating_duration_since(now)
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        get_json(url).await
    }

    pub async fn artist_mbid(db: &Db, artist: &str) -> Option<String> {
        let clean = text::norm(artist);
        if clean.is_empty() {
            return None;
        }
        let cache_key = format!("mb:{clean}");
        if let Some(cached) = cache::lookup(db, &cache_key) {
            return cached;
        }
        let q = format!("artist:\"{}\"", artist.trim().replace('"', ""));
        let url = format!("{ROOT}/artist/?query={}&limit=5&fmt=json", urlencoding::encode(&q));
        let v = paced_get(&url).await?;
        let found = pick_mbid(&v, &clean);
        cache::store_lookup(db, &cache_key, found.as_deref());
        found
    }

    pub async fn recording_mbid(db: &Db, title: &str, artist: &str) -> Option<String> {
        let clean_title = text::strip_brackets(title);
        let clean_artist = text::primary_artist_display(artist);
        let key = text::song_key(&clean_title, &clean_artist);
        if clean_title.is_empty() || clean_artist.is_empty() || key.is_empty() {
            return None;
        }
        let cache_key = format!("mb_rec:{key}");
        if let Some(cached) = cache::lookup(db, &cache_key) {
            return cached;
        }
        let q = format!(
            "recording:\"{}\" AND artist:\"{}\"",
            clean_title.replace('"', ""),
            clean_artist.replace('"', "")
        );
        let url = format!("{ROOT}/recording/?query={}&limit=5&fmt=json", urlencoding::encode(&q));
        let v = paced_get(&url).await?;
        let found = pick_recording_mbid(
            &v,
            &text::norm(&clean_title),
            &text::primary_artist(&clean_artist),
        );
        cache::store_lookup(db, &cache_key, found.as_deref());
        found
    }

    pub(super) fn pick_recording_mbid(
        root: &Value,
        want_title: &str,
        want_artist: &str,
    ) -> Option<String> {
        let rows = root.get("recordings")?.as_array()?;
        for r in rows {
            let id = r.get("id")?.as_str()?;
            let title = r.get("title").and_then(Value::as_str).unwrap_or("");
            let artist: String = r
                .get("artist-credit")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            c.get("name")
                                .or_else(|| c.pointer("/artist/name"))
                                .and_then(Value::as_str)
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let got_title = text::norm(&text::strip_brackets(title));
            let got_artist = text::primary_artist(&artist);
            let title_ok =
                got_title == want_title || strsim::sorensen_dice(&got_title, want_title) >= 0.78;
            let artist_ok =
                got_artist == want_artist || strsim::jaro_winkler(&got_artist, want_artist) >= 0.85;
            if title_ok && artist_ok {
                return Some(id.to_owned());
            }
        }
        None
    }

    pub async fn search_recordings(query: &str, limit: usize) -> Vec<Candidate> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let url =
            format!("{ROOT}/recording/?query={}&limit={limit}&fmt=json", urlencoding::encode(q));
        paced_get(&url).await.map(|v| parse_recordings(&v, limit)).unwrap_or_default()
    }

    pub(super) fn pick_mbid(root: &Value, want_norm: &str) -> Option<String> {
        let rows = root.get("artists")?.as_array()?;
        for a in rows {
            let id = a.get("id")?.as_str()?;
            let matches_name =
                a.get("name").and_then(Value::as_str).is_some_and(|n| text::norm(n) == want_norm);
            let matches_alias = a.get("aliases").and_then(Value::as_array).is_some_and(|al| {
                al.iter().any(|x| {
                    x.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| text::norm(n) == want_norm)
                })
            });
            if matches_name || matches_alias {
                return Some(id.to_owned());
            }
        }
        let first = rows.first()?;
        let name = first.get("name")?.as_str()?;
        (strsim::jaro_winkler(&text::norm(name), want_norm) >= 0.88)
            .then(|| first.get("id").and_then(Value::as_str).map(str::to_owned))
            .flatten()
    }

    pub(super) fn parse_recordings(root: &Value, limit: usize) -> Vec<Candidate> {
        let Some(rows) = root.get("recordings").and_then(Value::as_array) else {
            return Vec::new();
        };
        rows.iter()
            .filter_map(|r| {
                let title = r.get("title")?.as_str()?.trim().to_owned();
                let artist: String = r
                    .get("artist-credit")?
                    .as_array()?
                    .iter()
                    .filter_map(|c| {
                        let name = c
                            .get("name")
                            .or_else(|| c.pointer("/artist/name"))
                            .and_then(Value::as_str)?;
                        let join = c.get("joinphrase").and_then(Value::as_str).unwrap_or("");
                        Some(format!("{name}{join}"))
                    })
                    .collect();
                let artist = artist.trim().to_owned();
                if title.is_empty() || artist.is_empty() {
                    return None;
                }
                let album = r
                    .get("releases")
                    .and_then(Value::as_array)
                    .and_then(|rels| {
                        rels.iter()
                            .find(|rel| {
                                rel.get("status")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| s.eq_ignore_ascii_case("Official"))
                            })
                            .or_else(|| rels.first())
                    })
                    .and_then(|rel| rel.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let duration_secs =
                    r.get("length").and_then(Value::as_u64).map(|ms| ms / 1000).filter(|&d| d > 0);
                Some(Candidate { title, artist, album, duration_secs, thumbnail: None })
            })
            .take(limit)
            .collect()
    }
}

pub mod listenbrainz {
    use std::collections::HashMap;

    use super::*;

    const ROOT: &str = "https://api.listenbrainz.org";
    const LABS_ROOT: &str = "https://labs.api.listenbrainz.org";
    const SIMILAR_ARTISTS_ALGO: &str =
        "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30";
    const SIMILAR_RECORDINGS_ALGO: &str =
        "session_based_days_7500_session_300_contribution_5_threshold_15_limit_50_skip_30_top_n_listeners_1000";

    fn api_root(db: &Db) -> String {
        db.get_setting("listenbrainz_url")
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ROOT.to_owned())
    }

    fn token(db: &Db) -> Option<String> {
        db.get_setting("listenbrainz_token").map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }

    fn username(db: &Db) -> Option<String> {
        db.get_setting("listenbrainz_username")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    /// Public ListenBrainz Labs collaborative-filtering similar artists (no auth required), built
    /// from 7,500 days of real user co-listening sessions.
    pub async fn similar_artists_scored(db: &Db, artist: &str, limit: usize) -> Vec<(String, f64)> {
        let clean = text::norm(artist);
        if clean.is_empty() || limit == 0 {
            return Vec::new();
        }
        let cache_key = format!("lb_rel:{clean}");
        if let Some(mut cached) = cached_json::<Vec<(String, f64)>>(db, &cache_key, GRAPH_CACHE_TTL)
        {
            cached.truncate(limit);
            return cached;
        }
        let Some(mbid) = super::musicbrainz::artist_mbid(db, artist).await else {
            return Vec::new();
        };
        let body = json!([{
            "artist_mbids": [mbid],
            "algorithm": SIMILAR_ARTISTS_ALGO,
        }]);
        let url = format!("{LABS_ROOT}/similar-artists/json");
        let Some(v) = post_json(&url, &body).await else { return Vec::new() };
        let mut parsed =
            parse_similar_artists_labs(&v, &text::primary_artist(artist), limit.max(40));
        if !parsed.is_empty() {
            store_json(db, &cache_key, &parsed);
        }
        parsed.truncate(limit);
        parsed
    }

    /// Public ListenBrainz Labs session-based collaborative-filtering similar recordings (no auth
    /// required).
    pub async fn similar_recordings_scored(
        db: &Db,
        title: &str,
        artist: &str,
        limit: usize,
    ) -> Vec<(Candidate, f64)> {
        let key = text::song_key(title, artist);
        if key.is_empty() || limit == 0 {
            return Vec::new();
        }
        let cache_key = format!("lb_rec:{key}");
        if let Some(mut cached) =
            cached_json::<Vec<(Candidate, f64)>>(db, &cache_key, GRAPH_CACHE_TTL)
        {
            cached.truncate(limit);
            return cached;
        }
        let Some(mbid) = super::musicbrainz::recording_mbid(db, title, artist).await else {
            return Vec::new();
        };
        let body = json!([{
            "recording_mbids": [mbid],
            "algorithm": SIMILAR_RECORDINGS_ALGO,
        }]);
        let url = format!("{LABS_ROOT}/similar-recordings/json");
        let Some(v) = post_json(&url, &body).await else { return Vec::new() };
        let mut parsed = parse_similar_recordings_labs(&v, limit.max(25));
        if !parsed.is_empty() {
            store_json(db, &cache_key, &parsed);
        }
        parsed.truncate(limit);
        parsed
    }

    /// Artist radio tracks from ListenBrainz: uses authenticated `lb-radio` when a token is
    /// configured, otherwise turns public Labs CF similar artists into real playable tracks.
    pub async fn artist_radio(db: &Db, artist: &str, limit: usize) -> Vec<Candidate> {
        if artist.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        let Some(mbid) = super::musicbrainz::artist_mbid(db, artist).await else {
            return Vec::new();
        };
        if let Some(tok) = token(db) {
            let root = api_root(db);
            let prompt = format!("artist:({mbid})");
            let url = format!(
                "{root}/1/explore/lb-radio?prompt={}&mode=medium",
                urlencoding::encode(&prompt)
            );
            if let Some(v) = get_json_token(&url, &tok).await {
                let tracks = parse_jspf(&v, limit);
                if !tracks.is_empty() {
                    return tracks;
                }
            }
        }
        // Unauthenticated fallback: sample top tracks from ListenBrainz's public session-CF
        // similar artists so ListenBrainz contributes even without a user token.
        let sim = similar_artists_scored(db, artist, 5).await;
        let per_artist = (limit / sim.len().max(1)).clamp(2, 3);
        let mut out = Vec::new();
        for (sim_artist, _) in sim {
            out.extend(super::deezer::artist_top_tracks(db, &sim_artist, per_artist).await);
            if out.len() >= limit {
                break;
            }
        }
        out.truncate(limit);
        out
    }

    /// Authenticated ListenBrainz collaborative-filtering recording recommendations for the
    /// connected user (`/1/cf/recommendation/user/{user}/recording`).
    pub async fn user_cf_candidates(db: &Db, limit: usize) -> Vec<(Candidate, f64)> {
        let (Some(user), Some(tok)) = (username(db), token(db)) else {
            return Vec::new();
        };
        if limit == 0 {
            return Vec::new();
        }
        let cache_key = format!("lb_user_cf:{}", user.to_lowercase());
        if let Some(mut cached) =
            cached_json::<Vec<(Candidate, f64)>>(db, &cache_key, USER_CACHE_TTL)
        {
            cached.truncate(limit);
            return cached;
        }
        let root = api_root(db);
        let url = format!(
            "{root}/1/cf/recommendation/user/{}/recording?count={}",
            urlencoding::encode(&user),
            limit.clamp(10, 40)
        );
        let Some(v) = get_json_token(&url, &tok).await else { return Vec::new() };
        let mbids_scores: Vec<(String, f64)> = v
            .pointer("/payload/mbids")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|r| {
                        let id = r.get("recording_mbid")?.as_str()?.trim().to_owned();
                        let sc = r.get("score").and_then(Value::as_f64).unwrap_or(0.5);
                        (!id.is_empty()).then_some((id, sc))
                    })
                    .take(25)
                    .collect()
            })
            .unwrap_or_default();
        if mbids_scores.is_empty() {
            return Vec::new();
        }
        let csv = mbids_scores.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(",");
        let meta_url =
            format!("{root}/1/metadata/recording/?recording_mbids={}", urlencoding::encode(&csv));
        let Some(meta) = get_json_token(&meta_url, &tok).await else { return Vec::new() };
        let Some(map) = meta.as_object() else { return Vec::new() };

        let max_s = mbids_scores.iter().map(|(_, s)| *s).fold(1.0_f64, f64::max);
        let mut out = Vec::new();
        for (mbid, score) in mbids_scores {
            let Some(rec) = map.get(&mbid) else { continue };
            let Some(title) = rec.pointer("/recording/name").and_then(Value::as_str) else {
                continue;
            };
            let Some(artist) = rec.pointer("/artist/name").and_then(Value::as_str) else {
                continue;
            };
            let title = title.trim().to_owned();
            let artist = artist.trim().to_owned();
            if title.is_empty() || artist.is_empty() {
                continue;
            }
            let album = rec
                .pointer("/release/name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let duration_secs = rec
                .pointer("/recording/length")
                .and_then(Value::as_u64)
                .map(|ms| ms / 1000)
                .filter(|&d| d > 0);
            let norm_score = ((score / max_s) * 0.85).clamp(0.25, 0.85);
            out.push((
                Candidate { title, artist, album, duration_secs, thumbnail: None },
                norm_score,
            ));
        }
        if !out.is_empty() {
            store_json(db, &cache_key, &out);
        }
        out.truncate(limit);
        out
    }

    /// Authenticated ListenBrainz taste neighbors: fetches the connected user's top similar-taste
    /// listeners (`/1/user/{user}/similar-users`) and aggregates their half-yearly top artists
    /// weighted by user-user taste similarity.
    pub async fn user_similar_taste_artists(db: &Db, limit: usize) -> Vec<(String, f64)> {
        let (Some(user), Some(tok)) = (username(db), token(db)) else {
            return Vec::new();
        };
        if limit == 0 {
            return Vec::new();
        }
        let cache_key = format!("lb_user_taste:{}", user.to_lowercase());
        if let Some(mut cached) = cached_json::<Vec<(String, f64)>>(db, &cache_key, USER_CACHE_TTL)
        {
            cached.truncate(limit);
            return cached;
        }
        let root = api_root(db);
        let sim_url = format!("{root}/1/user/{}/similar-users", urlencoding::encode(&user));
        let mut peers: Vec<(String, f64)> = vec![(user.clone(), 1.0)];
        if let Some(v) = get_json_token(&sim_url, &tok).await {
            if let Some(rows) = v.get("payload").and_then(Value::as_array) {
                for row in rows.iter().take(3) {
                    let Some(peer) = row.get("user_name").and_then(Value::as_str) else {
                        continue;
                    };
                    let sim = row.get("similarity").and_then(Value::as_f64).unwrap_or(0.35);
                    if !peer.trim().is_empty() && sim > 0.05 {
                        peers.push((peer.trim().to_owned(), sim.clamp(0.1, 1.0) * 0.65));
                    }
                }
            }
        }

        let mut agg: HashMap<String, (String, f64)> = HashMap::new();
        for (peer, peer_w) in peers {
            let stats_url = format!(
                "{root}/1/stats/user/{}/artists?range=half_yearly&count=25",
                urlencoding::encode(&peer)
            );
            let Some(v) = get_json_token(&stats_url, &tok).await else { continue };
            let Some(rows) = v.pointer("/payload/artists").and_then(Value::as_array) else {
                continue;
            };
            let max_log = rows
                .iter()
                .filter_map(|r| r.get("listen_count").and_then(Value::as_u64))
                .map(|c| (c as f64).ln_1p())
                .fold(1.0_f64, f64::max);
            for r in rows {
                let Some(name) = r.get("artist_name").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                if name.is_empty() || is_karaoke_artist(name) {
                    continue;
                }
                let count = r.get("listen_count").and_then(Value::as_u64).unwrap_or(1);
                let share = ((count as f64).ln_1p() / max_log).clamp(0.1, 1.0);
                let norm = text::primary_artist(name);
                if norm.is_empty() {
                    continue;
                }
                let entry = agg.entry(norm).or_insert_with(|| (name.to_owned(), 0.0));
                entry.1 += peer_w * share * 1.8;
            }
        }

        let mut out: Vec<(String, f64)> =
            agg.into_values().map(|(name, w)| (name, w.clamp(0.15, 3.5))).collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        if !out.is_empty() {
            store_json(db, &cache_key, &out);
        }
        out.truncate(limit);
        out
    }

    pub(super) fn parse_similar_artists_labs(
        root: &Value,
        seed_norm: &str,
        limit: usize,
    ) -> Vec<(String, f64)> {
        let Some(rows) = root.as_array() else { return Vec::new() };
        rows.iter()
            .filter_map(|r| {
                let name = r.get("name")?.as_str()?.trim().to_owned();
                if name.is_empty()
                    || is_karaoke_artist(&name)
                    || text::primary_artist(&name) == seed_norm
                {
                    return None;
                }
                let raw_score = r.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                if raw_score <= 0.0 {
                    return None;
                }
                // Saturating calibration: raw LB session CF scores typically range 10..200.
                let score = (raw_score / (raw_score + 20.0)).clamp(0.15, 0.95);
                Some((name, score))
            })
            .take(limit)
            .collect()
    }

    pub(super) fn parse_similar_recordings_labs(
        root: &Value,
        limit: usize,
    ) -> Vec<(Candidate, f64)> {
        let Some(rows) = root.as_array() else { return Vec::new() };
        rows.iter()
            .filter_map(|r| {
                let title = r.get("recording_name")?.as_str()?.trim().to_owned();
                let artist = r.get("artist_credit_name")?.as_str()?.trim().to_owned();
                if title.is_empty()
                    || artist.is_empty()
                    || is_karaoke_artist(&artist)
                    || text::is_karaoke_or_cover_spam(&title)
                {
                    return None;
                }
                let album = r
                    .get("release_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let raw_score = r.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                if raw_score <= 0.0 {
                    return None;
                }
                let score = (raw_score / (raw_score + 15.0)).clamp(0.15, 0.95);
                Some((
                    Candidate { title, artist, album, duration_secs: None, thumbnail: None },
                    score,
                ))
            })
            .take(limit)
            .collect()
    }

    pub(super) fn parse_jspf(root: &Value, limit: usize) -> Vec<Candidate> {
        let tracks = root
            .pointer("/payload/jspf/playlist/track")
            .or_else(|| root.pointer("/playlist/track"))
            .and_then(Value::as_array);
        let Some(rows) = tracks else { return Vec::new() };
        rows.iter()
            .filter_map(|t| {
                let title = t.get("title")?.as_str()?.trim().to_owned();
                let artist = t.get("creator")?.as_str()?.trim().to_owned();
                if title.is_empty() || artist.is_empty() {
                    return None;
                }
                let album = t
                    .get("album")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let duration_secs = t
                    .get("duration")
                    .and_then(Value::as_u64)
                    .map(|ms| if ms > 10_000 { ms / 1000 } else { ms })
                    .filter(|&d| d > 0);
                Some(Candidate { title, artist, album, duration_secs, thumbnail: None })
            })
            .take(limit)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn deezer_tracks_and_artist_match() {
        let raw = json!({
            "data": [
                {
                    "title": "Supernova",
                    "duration": 179,
                    "artist": { "id": 113547672, "name": "aespa" },
                    "album": { "title": "Armageddon - The 1st Album", "cover_big": "https://cdn/1.jpg" }
                }
            ]
        });
        let tracks = deezer::parse_tracks(&raw, 10);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Supernova");
        assert_eq!(tracks[0].artist, "aespa");
        assert_eq!(tracks[0].album.as_deref(), Some("Armageddon - The 1st Album"));
        assert_eq!(tracks[0].duration_secs, Some(179));

        let artists = json!({
            "data": [
                { "id": 999, "name": "AESPA Tribute" },
                { "id": 113547672, "name": "aespa" }
            ]
        });
        assert_eq!(deezer::pick_artist_id(&artists, "aespa").as_deref(), Some("113547672"));
    }

    #[test]
    fn lastfm_similar_tracks_parsing() {
        let raw = json!({
            "similartracks": {
                "track": [
                    { "name": "Whiplash", "duration": 183, "artist": { "name": "aespa" } },
                    { "name": "IAM", "duration": "207", "artist": { "name": "IVE" } }
                ]
            }
        });
        let tracks = lastfm::parse_similar_tracks(&raw, 5);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "Whiplash");
        assert_eq!(tracks[0].duration_secs, Some(183));
        assert_eq!(tracks[1].artist, "IVE");
        assert_eq!(tracks[1].duration_secs, Some(207));
    }

    #[test]
    fn musicbrainz_alias_and_recording_parsing() {
        let artists = json!({
            "artists": [
                {
                    "id": "dc7ca08c-f0e7-4d06-b675-87d215208106",
                    "name": "IU",
                    "aliases": [{ "name": "아이유" }]
                }
            ]
        });
        assert_eq!(
            musicbrainz::pick_mbid(&artists, "아이유").as_deref(),
            Some("dc7ca08c-f0e7-4d06-b675-87d215208106")
        );

        let recs = json!({
            "recordings": [
                {
                    "title": "밤편지",
                    "length": 253000,
                    "artist-credit": [{ "name": "아이유" }],
                    "releases": [{ "title": "Palette", "status": "Official" }]
                }
            ]
        });
        let parsed = musicbrainz::parse_recordings(&recs, 5);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "밤편지");
        assert_eq!(parsed[0].artist, "아이유");
        assert_eq!(parsed[0].album.as_deref(), Some("Palette"));
        assert_eq!(parsed[0].duration_secs, Some(253));
    }

    #[test]
    fn listenbrainz_jspf_parsing() {
        let raw = json!({
            "payload": {
                "jspf": {
                    "playlist": {
                        "track": [
                            {
                                "title": "Drama",
                                "creator": "aespa",
                                "album": "Drama - The 4th Mini Album",
                                "duration": 215000
                            }
                        ]
                    }
                }
            }
        });
        let parsed = listenbrainz::parse_jspf(&raw, 10);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "Drama");
        assert_eq!(parsed[0].artist, "aespa");
        assert_eq!(parsed[0].duration_secs, Some(215));
    }

    #[test]
    fn listenbrainz_labs_cf_and_lastfm_match_scores() {
        let artists = json!([
            { "name": "Orangestar", "score": 120 },
            { "name": "DECO*27", "score": 66 },
            { "name": "歌っちゃ王", "score": 50 },
            { "name": "ヨルシカ", "score": 38 }
        ]);
        let parsed = listenbrainz::parse_similar_artists_labs(&artists, "orangestar", 10);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, "DECO*27");
        assert_eq!(parsed[1].0, "ヨルシカ");
        assert!(parsed[0].1 > parsed[1].1 && parsed[0].1 > 0.7);

        let recs = json!([
            {
                "recording_name": "Ghost Rule",
                "artist_credit_name": "DECO*27",
                "release_name": "GHOST",
                "score": 45
            },
            {
                "recording_name": "Night Sky Patrol (Karaoke)",
                "artist_credit_name": "Various",
                "score": 40
            }
        ]);
        let parsed_recs = listenbrainz::parse_similar_recordings_labs(&recs, 10);
        assert_eq!(parsed_recs.len(), 1);
        assert_eq!(parsed_recs[0].0.title, "Ghost Rule");
        assert_eq!(parsed_recs[0].0.album.as_deref(), Some("GHOST"));
        assert!(parsed_recs[0].1 > 0.7);

        let lfm = json!({
            "similartracks": {
                "track": [
                    { "name": "Hibana", "match": 0.91, "artist": { "name": "DECO*27" } },
                    { "name": "Sunny", "match": "0.64", "artist": { "name": "Yorushika" } }
                ]
            }
        });
        let scored = lastfm::parse_similar_tracks_scored(&lfm, 5);
        assert_eq!(scored.len(), 2);
        assert!((scored[0].1 - 0.91).abs() < 1e-6);
        assert!((scored[1].1 - 0.64).abs() < 1e-6);
    }
}

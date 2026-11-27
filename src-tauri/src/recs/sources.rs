//! Third-party music metadata and recommendation sources: Deezer, Last.fm, MusicBrainz, and
//! ListenBrainz. Every call uses the shared outbound HTTP client (`crate::http::client`) with a
//! short per-request timeout and fails soft to an empty list.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::{cache, text};
use crate::db::Db;

const USER_AGENT: &str =
    concat!("Limusic/", env!("CARGO_PKG_VERSION"), " (https://github.com/Neulus/limusic)");
const TIMEOUT: Duration = Duration::from_secs(8);

/// A canonical track from a third-party catalog, before resolution to a YouTube `videoId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<u64>,
    pub thumbnail: Option<String>,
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
        let radio_url = format!("{ROOT}/artist/{id}/radio?limit={limit}");
        if let Some(v) = get_json(&radio_url).await {
            let tracks = parse_tracks(&v, limit);
            if !tracks.is_empty() {
                return tracks;
            }
        }
        let top_url = format!("{ROOT}/artist/{id}/top?limit={limit}");
        get_json(&top_url).await.map(|v| parse_tracks(&v, limit)).unwrap_or_default()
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
        if !available() || artist.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        let url = format!(
            "{API_ROOT}?method=artist.getSimilar&artist={}&autocorrect=1&limit={limit}&api_key={API_KEY}&format=json",
            urlencoding::encode(artist.trim()),
        );
        get_json(&url)
            .await
            .and_then(|v| {
                Some(
                    v.pointer("/similarartists/artist")?
                        .as_array()?
                        .iter()
                        .filter_map(|a| a.get("name")?.as_str().map(str::trim))
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .take(limit)
                        .collect(),
                )
            })
            .unwrap_or_default()
    }

    pub(super) fn parse_similar_tracks(root: &Value, limit: usize) -> Vec<Candidate> {
        parse_track_list(root.pointer("/similartracks/track"), limit)
    }

    pub(super) fn parse_top_tracks(root: &Value, limit: usize) -> Vec<Candidate> {
        parse_track_list(root.pointer("/toptracks/track"), limit)
    }

    fn parse_track_list(node: Option<&Value>, limit: usize) -> Vec<Candidate> {
        let Some(rows) = node.and_then(Value::as_array) else { return Vec::new() };
        rows.iter()
            .filter_map(|t| {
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
                    .and_then(|d| {
                        d.as_u64().or_else(|| d.as_str().and_then(|s| s.parse::<u64>().ok()))
                    })
                    .filter(|&d| d > 0 && d < 3600);
                Some(Candidate { title, artist, album: None, duration_secs, thumbnail: None })
            })
            .take(limit)
            .collect()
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
    use super::*;

    const ROOT: &str = "https://api.listenbrainz.org";

    pub async fn artist_radio(db: &Db, artist: &str, limit: usize) -> Vec<Candidate> {
        if artist.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        let Some(mbid) = super::musicbrainz::artist_mbid(db, artist).await else {
            return Vec::new();
        };
        let prompt = format!("artist:({mbid})");
        let url =
            format!("{ROOT}/1/explore/lb-radio?prompt={}&mode=easy", urlencoding::encode(&prompt));
        get_json(&url).await.map(|v| parse_jspf(&v, limit)).unwrap_or_default()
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
}

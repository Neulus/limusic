//! Fork: audio metadata tagging (`lofty`), cover artwork fetching, lyrics formatting, and optional
//! sidecar files (`.lrc`/`.txt`, cover image, `.info.json`).

use std::path::Path;
use std::time::Duration;

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, Tag};
use serde::Serialize;

use crate::lyrics::{Lyrics, LyricsRequest};
use crate::state::AppState;

use super::config::{CoverSidecarMode, LyricsSidecarFormat, MetadataConfig};

/// Normalized metadata assembled for a single downloaded track.
#[derive(Debug, Clone)]
pub struct TrackMetadata {
    pub video_id: String,
    pub title: String,
    pub artists: String,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub artist_id: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<u32>,
    pub total_tracks: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<String>,
    pub genre: Option<String>,
    pub duration_secs: Option<u64>,
    pub thumbnail_url: Option<String>,
    pub playlist_id: Option<String>,
    pub playlist_title: Option<String>,
    pub format: String,
    pub bitrate: Option<i64>,
    pub downloaded_at: i64,
}

#[derive(Debug, Clone)]
pub struct CoverBytes {
    pub data: Vec<u8>,
    pub is_png: bool,
}

/// Rewrite a YouTube / Googleusercontent thumbnail URL to request high-resolution square artwork.
pub fn high_res_cover_url(url: &str, size: u32) -> String {
    if url.contains("googleusercontent.com") || url.contains("ggpht.com") {
        let suffix = if size == 0 {
            "=s0".to_owned()
        } else {
            format!("=w{size}-h{size}-l90-rj")
        };
        if let Some(eq) = url.rfind('=') {
            return format!("{}{}", &url[..eq], suffix);
        }
        return format!("{url}{suffix}");
    }
    // `i.ytimg.com`: prefer `maxresdefault` or `hqdefault` as given.
    url.to_owned()
}

/// Download cover artwork bytes over HTTP (best-effort; returns `None` on failure).
pub async fn fetch_cover(url: &str, size: u32) -> Option<CoverBytes> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        // Local file path fallback.
        let data = tokio::fs::read(url).await.ok()?;
        let is_png = data.starts_with(&[0x89, b'P', b'N', b'G']);
        return Some(CoverBytes { data, is_png });
    }
    let target = high_res_cover_url(url, size);
    let client = crate::http::client();
    let resp = match client.get(&target).timeout(Duration::from_secs(15)).send().await {
        Ok(r) if r.status().is_success() => r,
        _ if target != url => client.get(url).timeout(Duration::from_secs(15)).send().await.ok()?,
        _ => return None,
    };
    if !resp.status().is_success() {
        return None;
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let data = resp.bytes().await.ok()?.to_vec();
    if data.is_empty() {
        return None;
    }
    let is_png = ct.contains("png") || data.starts_with(&[0x89, b'P', b'N', b'G']);
    Some(CoverBytes { data, is_png })
}

/// Fetch lyrics via Limusic's own provider pipeline (best-effort, bounded).
pub async fn fetch_lyrics_for_track(state: &AppState, meta: &TrackMetadata) -> Option<Lyrics> {
    let req = LyricsRequest {
        video_id: meta.video_id.clone(),
        title: meta.title.clone(),
        artists: meta.artists.clone(),
        album: meta.album.clone(),
        duration: meta.duration_secs.map(|s| s as f64),
        searched: false,
    };
    match tokio::time::timeout(Duration::from_secs(15), crate::lyrics::get_lyrics(state, req, None))
        .await
    {
        Ok(Ok(l)) => l,
        _ => None,
    }
}

/// Render `Lyrics` as synced `.lrc` (if timestamps exist) and as plain text.
pub fn format_lyrics(lyrics: &Lyrics) -> (Option<String>, String) {
    let has_sync = lyrics.synced && lyrics.lines.iter().any(|l| l.time_ms.is_some());
    let lrc = if has_sync {
        let mut out = String::new();
        for line in &lyrics.lines {
            if let Some(ms) = line.time_ms {
                let mins = ms / 60_000;
                let secs = (ms % 60_000) / 1000;
                let cs = (ms % 1000) / 10;
                out.push_str(&format!("[{mins:02}:{secs:02}.{cs:02}]{}\n", line.text));
            }
        }
        (!out.trim().is_empty()).then_some(out)
    } else {
        None
    };
    let plain = lyrics
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (lrc, plain)
}

/// Write embedded metadata tags into `audio_path` using `lofty`.
///
/// Blocking (disk IO) — call inside `spawn_blocking`. Containers that `lofty` cannot write to
/// (such as raw `.webm`) return `Ok(false)` rather than failing the download.
pub fn write_tags(
    audio_path: &Path,
    meta: &TrackMetadata,
    cfg: &MetadataConfig,
    cover: Option<&CoverBytes>,
    lyrics_text: Option<&str>,
) -> Result<bool, String> {
    if !cfg.embed_metadata {
        return Ok(false);
    }
    let ext = audio_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "webm" {
        // lofty 0.22 does not write Matroska/WebM tags; skip cleanly.
        return Ok(false);
    }

    let mut tagged = match lofty::probe::Probe::open(audio_path)
        .map_err(|e| format!("open for tagging: {e}"))?
        .read()
    {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(path = %audio_path.display(), error = %e, "lofty could not probe file for tagging");
            return Ok(false);
        }
    };

    let tag_type = tagged.primary_tag_type();
    if tagged.primary_tag_mut().is_none() {
        tagged.insert_tag(Tag::new(tag_type));
    }
    let Some(tag) = tagged.primary_tag_mut() else {
        return Ok(false);
    };

    if cfg.save_title && !meta.title.trim().is_empty() {
        tag.set_title(meta.title.trim().to_owned());
    }
    if cfg.save_artist && !meta.artists.trim().is_empty() {
        tag.set_artist(meta.artists.trim().to_owned());
    }
    if cfg.save_album {
        if let Some(album) = meta.album.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            tag.set_album(album.to_owned());
        }
    }
    if cfg.save_album_artist {
        let aa = meta
            .album_artist
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| crate::local::primary_artist(&meta.artists));
        if !aa.is_empty() {
            tag.insert_text(ItemKey::AlbumArtist, aa.to_owned());
        }
    }
    if cfg.save_track_number {
        if let Some(n) = meta.track_number.filter(|&n| n > 0) {
            tag.set_track(n);
        }
        if let Some(tot) = meta.total_tracks.filter(|&n| n > 0) {
            tag.set_track_total(tot);
        }
    }
    if cfg.save_disc_number {
        if let Some(d) = meta.disc_number.filter(|&n| n > 0) {
            tag.set_disk(d);
        }
    }
    if cfg.save_year {
        if let Some(y) = meta.year.as_deref().and_then(parse_year_u32) {
            tag.set_year(y);
        }
    }
    if cfg.save_genre {
        if let Some(g) = meta.genre.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            tag.set_genre(g.to_owned());
        }
    }

    let source_url = format!("https://music.youtube.com/watch?v={}", meta.video_id);
    if cfg.save_comment || cfg.save_source_url {
        let comment = build_comment(cfg, &source_url, meta);
        if !comment.is_empty() {
            tag.set_comment(comment);
        }
        if cfg.save_source_url {
            tag.insert_text(ItemKey::AudioSourceUrl, source_url);
        }
    }

    if cfg.embed_lyrics {
        if let Some(text) = lyrics_text.map(str::trim).filter(|s| !s.is_empty()) {
            tag.insert_text(ItemKey::Lyrics, text.to_owned());
        }
    }

    if cfg.embed_cover_art {
        if let Some(c) = cover {
            let mime = if c.is_png { MimeType::Png } else { MimeType::Jpeg };
            let pic = Picture::new_unchecked(
                PictureType::CoverFront,
                Some(mime),
                None,
                c.data.clone(),
            );
            tag.push_picture(pic);
        }
    }

    tagged
        .save_to_path(audio_path, WriteOptions::default())
        .map_err(|e| format!("writing audio tags: {e}"))?;
    Ok(true)
}

fn build_comment(cfg: &MetadataConfig, source_url: &str, meta: &TrackMetadata) -> String {
    let custom = cfg.comment_template.trim();
    if cfg.save_comment && !custom.is_empty() {
        return custom
            .replace("{url}", source_url)
            .replace("{video_id}", &meta.video_id)
            .replace("{title}", &meta.title)
            .replace("{artist}", &meta.artists)
            .replace("{album}", meta.album.as_deref().unwrap_or(""));
    }
    if cfg.save_source_url {
        return source_url.to_owned();
    }
    String::new()
}

/// Extract a 4-digit year (`1900..=2100`) from strings like `"Album • 2021"` or `"2021"`.
pub fn parse_year_str(raw: &str) -> Option<String> {
    parse_year_u32(raw).map(|y| y.to_string())
}

pub fn parse_year_u32(raw: &str) -> Option<u32> {
    let bytes = raw.as_bytes();
    for win in bytes.windows(4) {
        if win.iter().all(|b| b.is_ascii_digit()) {
            if let Ok(s) = std::str::from_utf8(win) {
                if let Ok(y) = s.parse::<u32>() {
                    if (1900..=2100).contains(&y) {
                        return Some(y);
                    }
                }
            }
        }
    }
    None
}

/// Write optional sidecar files next to `audio_path` (`.lrc`/`.txt`, cover image, `.info.json`).
pub async fn write_sidecars(
    audio_path: &Path,
    meta: &TrackMetadata,
    cfg: &MetadataConfig,
    cover: Option<&CoverBytes>,
    lyrics: Option<&Lyrics>,
) {
    // 1. Lyrics sidecar
    if cfg.save_lyrics_sidecar {
        if let Some(l) = lyrics {
            let (lrc, plain) = format_lyrics(l);
            let target = match cfg.lyrics_sidecar_format {
                LyricsSidecarFormat::LrcOnly => lrc.map(|c| ("lrc", c)),
                LyricsSidecarFormat::TxtPlain => {
                    (!plain.trim().is_empty()).then_some(("txt", plain))
                }
                LyricsSidecarFormat::LrcOrTxt => match lrc {
                    Some(c) => Some(("lrc", c)),
                    None => (!plain.trim().is_empty()).then_some(("txt", plain)),
                },
            };
            if let Some((ext, content)) = target {
                let sidecar = audio_path.with_extension(ext);
                if let Err(e) = tokio::fs::write(&sidecar, content).await {
                    tracing::warn!(path = %sidecar.display(), error = %e, "failed to write lyrics sidecar");
                }
            }
        }
    }

    // 2. Cover image sidecar
    if cfg.save_cover_sidecar {
        if let Some(c) = cover {
            let ext = if c.is_png { "png" } else { "jpg" };
            let target = match cfg.cover_sidecar_mode {
                CoverSidecarMode::PerFolder => {
                    audio_path.parent().map(|d| d.join(format!("cover.{ext}")))
                }
                CoverSidecarMode::PerTrack => Some(audio_path.with_extension(ext)),
            };
            if let Some(p) = target {
                let should_write =
                    cfg.cover_sidecar_mode == CoverSidecarMode::PerTrack || !p.exists();
                if should_write {
                    if let Err(e) = tokio::fs::write(&p, &c.data).await {
                        tracing::warn!(path = %p.display(), error = %e, "failed to write cover sidecar");
                    }
                }
            }
        }
    }

    // 3. Structured `.info.json` sidecar
    if cfg.save_metadata_json {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct InfoJson<'a> {
            video_id: &'a str,
            source_url: String,
            title: &'a str,
            artists: &'a str,
            album: Option<&'a str>,
            album_id: Option<&'a str>,
            artist_id: Option<&'a str>,
            album_artist: Option<&'a str>,
            track_number: Option<u32>,
            total_tracks: Option<u32>,
            disc_number: Option<u32>,
            year: Option<&'a str>,
            genre: Option<&'a str>,
            duration_secs: Option<u64>,
            thumbnail_url: Option<&'a str>,
            playlist_id: Option<&'a str>,
            playlist_title: Option<&'a str>,
            format: &'a str,
            bitrate: Option<i64>,
            downloaded_at: i64,
        }
        let info = InfoJson {
            video_id: &meta.video_id,
            source_url: format!("https://music.youtube.com/watch?v={}", meta.video_id),
            title: &meta.title,
            artists: &meta.artists,
            album: meta.album.as_deref(),
            album_id: meta.album_id.as_deref(),
            artist_id: meta.artist_id.as_deref(),
            album_artist: meta.album_artist.as_deref(),
            track_number: meta.track_number,
            total_tracks: meta.total_tracks,
            disc_number: meta.disc_number,
            year: meta.year.as_deref(),
            genre: meta.genre.as_deref(),
            duration_secs: meta.duration_secs,
            thumbnail_url: meta.thumbnail_url.as_deref(),
            playlist_id: meta.playlist_id.as_deref(),
            playlist_title: meta.playlist_title.as_deref(),
            format: &meta.format,
            bitrate: meta.bitrate,
            downloaded_at: meta.downloaded_at,
        };
        if let Ok(json) = serde_json::to_string_pretty(&info) {
            let mut os = audio_path.as_os_str().to_owned();
            os.push(".info.json");
            let sidecar = std::path::PathBuf::from(os);
            if let Err(e) = tokio::fs::write(&sidecar, json).await {
                tracing::warn!(path = %sidecar.display(), error = %e, "failed to write info.json sidecar");
            }
        }
    }
}

/// Remove any sidecars belonging strictly to one track (never deletes folder-wide `cover.jpg`).
pub fn remove_track_sidecars(audio_path: &Path) {
    for ext in ["lrc", "txt"] {
        let p = audio_path.with_extension(ext);
        let _ = std::fs::remove_file(p);
    }
    let mut info = audio_path.as_os_str().to_owned();
    info.push(".info.json");
    let _ = std::fs::remove_file(std::path::PathBuf::from(info));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::LyricLine;

    #[test]
    fn rewrites_googleusercontent_cover_resolution() {
        assert_eq!(
            high_res_cover_url("https://lh3.googleusercontent.com/abc=w120-h120-l90-rj", 1000),
            "https://lh3.googleusercontent.com/abc=w1000-h1000-l90-rj"
        );
        assert_eq!(
            high_res_cover_url("https://lh3.googleusercontent.com/abc=w60-h60", 0),
            "https://lh3.googleusercontent.com/abc=s0"
        );
    }

    #[test]
    fn extracts_release_year_from_subtitles() {
        assert_eq!(parse_year_str("Album • 2001"), Some("2001".into()));
        assert_eq!(parse_year_str("Single • 1998 • 12 songs"), Some("1998".into()));
        assert_eq!(parse_year_str("No year here"), None);
    }

    #[test]
    fn formats_synced_lrc_and_plain_lyrics() {
        let lyrics = Lyrics {
            source: "LRCLIB".into(),
            synced: true,
            lines: vec![
                LyricLine {
                    time_ms: Some(12_340),
                    text: "One more time".into(),
                    ..Default::default()
                },
                LyricLine {
                    time_ms: Some(65_090),
                    text: "We're gonna celebrate".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let (lrc, plain) = format_lyrics(&lyrics);
        assert_eq!(
            lrc.as_deref(),
            Some("[00:12.34]One more time\n[01:05.09]We're gonna celebrate\n")
        );
        assert_eq!(plain, "One more time\nWe're gonna celebrate");
    }
}

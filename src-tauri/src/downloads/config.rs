//! Fork: song download settings, stored as one JSON blob in the `downloads_config` settings row.

use std::path::{Path, PathBuf};

use innertube::{AudioContainerPref, AudioQuality};
use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::db::Db;

const SETTING: &str = "downloads_config";

/// Audio container / codec for saved tracks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    /// AAC inside `.m4a` (MP4 container). Native YouTube stream, zero external tools, full lofty
    /// embedded tags + cover art + lyrics, universal playback compatibility.
    #[default]
    M4a,
    /// YouTube's highest-quality stream as-is (`.webm` Opus or `.m4a` AAC). If `.m4a`, tagged
    /// natively with lofty; if `.webm` and ffmpeg is available, remuxed cleanly to `.opus` when
    /// `embed_metadata` is enabled, otherwise saved as `.webm`.
    BestOriginal,
    /// Opus inside Ogg `.opus` (lossless remux from YouTube's Opus WebM via ffmpeg) with full
    /// VorbisComment tags + cover art.
    Opus,
    /// MP3 transcoded via ffmpeg with full ID3v2 tags + cover art.
    Mp3,
    /// FLAC transcoded via ffmpeg with full VorbisComment tags + cover art.
    Flac,
}

impl AudioFormat {
    pub fn container_pref(self) -> AudioContainerPref {
        match self {
            Self::M4a => AudioContainerPref::M4a,
            Self::Opus => AudioContainerPref::Opus,
            Self::BestOriginal | Self::Mp3 | Self::Flac => AudioContainerPref::Any,
        }
    }

    pub fn needs_ffmpeg(self) -> bool {
        matches!(self, Self::Opus | Self::Mp3 | Self::Flac)
    }

    pub fn extension_for_mime(self, mime: &str) -> &'static str {
        match self {
            Self::M4a => "m4a",
            Self::Opus => "opus",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::BestOriginal => {
                if mime.contains("mp4") || mime.contains("m4a") {
                    "m4a"
                } else if mime.contains("mpeg") {
                    "mp3"
                } else if mime.contains("ogg") {
                    "ogg"
                } else {
                    "webm"
                }
            }
        }
    }
}

/// Target audio quality tier for downloads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadQuality {
    #[default]
    Best,
    Medium,
    Low,
}

impl DownloadQuality {
    pub fn audio_quality(self) -> AudioQuality {
        match self {
            Self::Best => AudioQuality::High,
            Self::Medium | Self::Low => AudioQuality::Low,
        }
    }

    pub fn max_bitrate(self) -> Option<i64> {
        match self {
            Self::Best => None,
            Self::Medium => Some(160_000),
            Self::Low => Some(96_000),
        }
    }
}

/// What to do when the resolved target file already exists on disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    Skip,
    Overwrite,
    Rename,
}

/// Built-in folder + filename layout presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathPreset {
    Flat,
    #[default]
    ArtistAlbum,
    ArtistTitle,
    AlbumArtistAlbum,
    Playlist,
    Custom,
}

impl PathPreset {
    pub fn template(self) -> &'static str {
        match self {
            Self::Flat => "{artist} - {title}",
            Self::ArtistAlbum => "{artist}/{album}/{track_num} - {title}",
            Self::ArtistTitle => "{artist}/{title}",
            Self::AlbumArtistAlbum => "{album_artist}/{album}/{track_num} - {title}",
            Self::Playlist => "{playlist}/{artist} - {title}",
            Self::Custom => "{artist}/{album}/{track_num} - {title}",
        }
    }
}

/// Format for optional sidecar lyric files written next to downloaded tracks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsSidecarFormat {
    /// Save synced `.lrc` when timestamps exist, else plain `.txt`.
    #[default]
    LrcOrTxt,
    /// Only save when synced `.lrc` timestamps are available.
    LrcOnly,
    /// Always save plain `.txt` without timestamps.
    TxtPlain,
}

/// How optional cover image sidecars are written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverSidecarMode {
    /// `cover.jpg` once per album/track directory.
    #[default]
    PerFolder,
    /// `<track_stem>.jpg` alongside each track.
    PerTrack,
}

/// Granular metadata & sidecar configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MetadataConfig {
    /// Master toggle for writing embedded tags into the audio file.
    pub embed_metadata: bool,
    pub save_title: bool,
    pub save_artist: bool,
    pub save_album: bool,
    pub save_album_artist: bool,
    pub save_track_number: bool,
    pub save_disc_number: bool,
    pub save_year: bool,
    pub save_genre: bool,
    pub save_comment: bool,
    /// Include the YouTube Music source URL (`https://music.youtube.com/watch?v=…`) in the tag.
    pub save_source_url: bool,
    /// Optional custom comment text (when empty and `save_source_url` is on, writes the URL).
    pub comment_template: String,
    /// Embed fetched lyrics into the audio tag (`©lyr` / `USLT` / `LYRICS`).
    pub embed_lyrics: bool,
    /// Fetch and embed album artwork as `CoverFront`.
    pub embed_cover_art: bool,
    /// Target cover image resolution in pixels (`600`, `1000`, or `0` for max original).
    pub cover_size: u32,
    /// Fetch album details (track number, release year, album artist) when missing on a row.
    pub enrich_from_album: bool,
    /// Save sidecar `.lrc` / `.txt` lyrics file next to the audio file.
    pub save_lyrics_sidecar: bool,
    pub lyrics_sidecar_format: LyricsSidecarFormat,
    /// Save sidecar cover image next to the audio file.
    pub save_cover_sidecar: bool,
    pub cover_sidecar_mode: CoverSidecarMode,
    /// Save a `.info.json` metadata sidecar next to the audio file.
    pub save_metadata_json: bool,
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            embed_metadata: true,
            save_title: true,
            save_artist: true,
            save_album: true,
            save_album_artist: true,
            save_track_number: true,
            save_disc_number: true,
            save_year: true,
            save_genre: true,
            save_comment: true,
            save_source_url: true,
            comment_template: String::new(),
            embed_lyrics: true,
            embed_cover_art: true,
            cover_size: 1000,
            enrich_from_album: true,
            save_lyrics_sidecar: false,
            lyrics_sidecar_format: LyricsSidecarFormat::LrcOrTxt,
            save_cover_sidecar: false,
            cover_sidecar_mode: CoverSidecarMode::PerFolder,
            save_metadata_json: false,
        }
    }
}

/// A playlist marked for automatic syncing / downloading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedPlaylist {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub last_synced_at: Option<i64>,
}

/// Auto-download rules and guardrails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutoDownloadConfig {
    /// Automatically download songs when they play.
    pub on_play: bool,
    /// Seconds the track must play before auto-downloading (`0` = immediately on start).
    pub on_play_min_seconds: u32,
    /// Skip songs appended by radio/autoplay or dynamic shuffle when auto-downloading on play.
    pub skip_autoplay_tracks: bool,
    /// Automatically download a song when liked.
    pub on_like: bool,
    /// Automatically download a song when saved to Library ▸ Songs.
    pub on_save_to_library: bool,
    /// Automatically download a song when added to any playlist.
    pub on_add_to_playlist: bool,
    /// Automatically sync watched playlists shortly after app startup.
    pub sync_watched_on_startup: bool,
    /// Playlists kept in sync on disk.
    pub watched_playlists: Vec<WatchedPlaylist>,
    /// Maximum disk space (in MiB) auto-downloads may occupy (`0` = unlimited).
    pub max_storage_mb: u64,
}

impl Default for AutoDownloadConfig {
    fn default() -> Self {
        Self {
            on_play: false,
            on_play_min_seconds: 15,
            skip_autoplay_tracks: true,
            on_like: false,
            on_save_to_library: false,
            on_add_to_playlist: false,
            sync_watched_on_startup: true,
            watched_playlists: Vec::new(),
            max_storage_mb: 0,
        }
    }
}

/// Complete downloads configuration persisted in SQLite settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DownloadConfig {
    /// Target directory on disk. Empty means the OS default (`<Music>/Limusic Downloads`).
    pub download_dir: String,
    pub path_preset: PathPreset,
    /// Relative path template without extension (used when `path_preset == Custom`, and kept in
    /// sync when switching presets).
    pub path_template: String,
    pub conflict_policy: ConflictPolicy,
    /// Automatically register `download_dir` as a Local Music folder so downloads also appear in
    /// Library ▸ Local.
    pub add_to_local_folders: bool,
    /// Play completed downloads directly from disk instead of streaming from YouTube.
    pub prefer_downloaded_playback: bool,
    pub format: AudioFormat,
    pub quality: DownloadQuality,
    /// MP3 bitrate in kbps when `format == Mp3` (128, 192, 256, 320).
    pub mp3_bitrate_kbps: u32,
    /// Optional custom path to the `ffmpeg` binary (empty = auto-detect on PATH).
    pub ffmpeg_path: String,
    /// Simultaneous downloads (clamped to 1..=5).
    pub max_concurrent: usize,
    pub metadata: MetadataConfig,
    pub auto_download: AutoDownloadConfig,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            download_dir: String::new(),
            path_preset: PathPreset::ArtistAlbum,
            path_template: PathPreset::ArtistAlbum.template().to_owned(),
            conflict_policy: ConflictPolicy::Skip,
            add_to_local_folders: false,
            prefer_downloaded_playback: true,
            format: AudioFormat::M4a,
            quality: DownloadQuality::Best,
            mp3_bitrate_kbps: 320,
            ffmpeg_path: String::new(),
            max_concurrent: 2,
            metadata: MetadataConfig::default(),
            auto_download: AutoDownloadConfig::default(),
        }
    }
}

impl DownloadConfig {
    pub fn load(db: &Db) -> Self {
        db.get_setting(SETTING)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, db: &Db) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        db.set_setting(SETTING, &json);
        Ok(())
    }

    /// Effective template string (preset or custom).
    pub fn effective_template(&self) -> &str {
        match self.path_preset {
            PathPreset::Custom => {
                let t = self.path_template.trim();
                if t.is_empty() {
                    PathPreset::ArtistAlbum.template()
                } else {
                    t
                }
            }
            preset => preset.template(),
        }
    }

    /// Resolved target directory, falling back to `<Music>/Limusic Downloads` or
    /// `<app_data>/downloads`.
    pub fn resolved_dir(&self, app: &tauri::AppHandle) -> PathBuf {
        let raw = self.download_dir.trim();
        if !raw.is_empty() {
            return expand_tilde(raw);
        }
        default_download_dir(app)
    }

    /// Validate and normalize values coming from the UI.
    pub fn validated(mut self) -> Result<Self, String> {
        self.download_dir = self.download_dir.trim().to_owned();
        if self.download_dir.chars().any(|c| c.is_control()) {
            return Err("download directory contains invalid control characters".into());
        }
        self.path_template = self.path_template.trim().to_owned();
        if self.path_preset != PathPreset::Custom {
            self.path_template = self.path_preset.template().to_owned();
        } else if self.path_template.is_empty() {
            return Err("custom path template cannot be empty".into());
        }
        self.ffmpeg_path = self.ffmpeg_path.trim().to_owned();
        self.max_concurrent = self.max_concurrent.clamp(1, 5);
        self.mp3_bitrate_kbps = match self.mp3_bitrate_kbps {
            ..=144 => 128,
            145..=224 => 192,
            225..=288 => 256,
            _ => 320,
        };
        self.metadata.cover_size = match self.metadata.cover_size {
            0 => 0,
            1..=700 => 600,
            _ => 1000,
        };
        self.metadata.comment_template = self.metadata.comment_template.trim().to_owned();
        self.auto_download.on_play_min_seconds = self.auto_download.on_play_min_seconds.min(300);
        // Deduplicate watched playlists by id while keeping order.
        let mut seen = std::collections::HashSet::new();
        self.auto_download.watched_playlists.retain(|p| {
            let id = p.id.trim();
            !id.is_empty() && seen.insert(id.to_owned())
        });
        Ok(self)
    }
}

/// Default downloads folder: `<OS Audio/Music dir>/Limusic Downloads`, else `<app_data>/downloads`.
pub fn default_download_dir(app: &tauri::AppHandle) -> PathBuf {
    if let Ok(music) = app.path().audio_dir() {
        return music.join("Limusic Downloads");
    }
    if let Ok(dl) = app.path().download_dir() {
        return dl.join("Limusic");
    }
    app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir()).join("downloads")
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return Path::new(&home).join(rest);
        }
    } else if raw == "~" {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_partial_deserialization() {
        let d = DownloadConfig::default();
        assert_eq!(d.format, AudioFormat::M4a);
        assert_eq!(d.quality, DownloadQuality::Best);
        assert_eq!(d.conflict_policy, ConflictPolicy::Skip);
        assert_eq!(d.max_concurrent, 2);
        assert!(d.prefer_downloaded_playback);
        assert!(d.metadata.embed_metadata);
        assert!(d.metadata.embed_cover_art);
        assert!(!d.auto_download.on_play);

        let partial: DownloadConfig =
            serde_json::from_str(r#"{"format":"mp3","autoDownload":{"onLike":true}}"#).unwrap();
        assert_eq!(partial.format, AudioFormat::Mp3);
        assert!(partial.auto_download.on_like);
        assert!(partial.metadata.embed_metadata);
    }

    #[test]
    fn validation_clamps_and_deduplicates() {
        let cfg = DownloadConfig {
            max_concurrent: 99,
            mp3_bitrate_kbps: 200,
            path_preset: PathPreset::Custom,
            path_template: "  {artist}/{title}  ".into(),
            auto_download: AutoDownloadConfig {
                on_play_min_seconds: 999,
                watched_playlists: vec![
                    WatchedPlaylist { id: "PL1".into(), title: "A".into(), last_synced_at: None },
                    WatchedPlaylist { id: "PL1".into(), title: "B".into(), last_synced_at: None },
                    WatchedPlaylist { id: "".into(), title: "Empty".into(), last_synced_at: None },
                ],
                ..AutoDownloadConfig::default()
            },
            ..DownloadConfig::default()
        }
        .validated()
        .unwrap();

        assert_eq!(cfg.max_concurrent, 5);
        assert_eq!(cfg.mp3_bitrate_kbps, 192);
        assert_eq!(cfg.path_template, "{artist}/{title}");
        assert_eq!(cfg.auto_download.on_play_min_seconds, 300);
        assert_eq!(cfg.auto_download.watched_playlists.len(), 1);
        assert_eq!(cfg.auto_download.watched_playlists[0].id, "PL1");

        let empty_custom = DownloadConfig {
            path_preset: PathPreset::Custom,
            path_template: "   ".into(),
            ..DownloadConfig::default()
        };
        assert!(empty_custom.validated().is_err());
    }
}

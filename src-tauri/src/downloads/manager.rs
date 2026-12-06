//! Fork: background download manager — concurrency pool, bounded-range fast downloader,
//! album metadata enrichment, tagging, auto-download triggers, and watched-playlist sync.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use innertube::{SongItem, METADATA_CLIENT};
use serde::{Deserialize, Serialize};
use tauri::Emitter;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, Notify};

use crate::db::now_secs;
use crate::state::AppState;

use super::config::{AudioFormat, ConflictPolicy, DownloadConfig, WatchedPlaylist};
use super::ffmpeg;
use super::store::{self, DownloadRecord};
use super::tagger::{self, TrackMetadata};
use super::template::{self, TemplateContext};

/// Bounded chunk size for googlevideo Range requests (matches `audioproxy.rs` to avoid 32 KB/s
/// open-ended throttling).
const CHUNK_BYTES: u64 = 4 * 1024 * 1024;
const STALL_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CHUNK_RETRIES: usize = 3;

/// Caller-supplied download item with optional album/playlist context.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRequest {
    pub song: SongItem,
    #[serde(default)]
    pub album_artist: Option<String>,
    #[serde(default)]
    pub track_number: Option<u32>,
    #[serde(default)]
    pub total_tracks: Option<u32>,
    #[serde(default)]
    pub disc_number: Option<u32>,
    #[serde(default)]
    pub year: Option<String>,
    #[serde(default)]
    pub playlist_id: Option<String>,
    #[serde(default)]
    pub playlist_title: Option<String>,
    #[serde(default)]
    pub auto_downloaded: bool,
}

/// Live in-memory progress for an active download job.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveProgress {
    pub video_id: String,
    /// `resolving` | `downloading` | `converting` | `tagging`
    pub phase: String,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
}

/// Snapshot pushed to the UI over the `downloads-changed` event and returned by `downloads_list`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadsSnapshot {
    pub paused: bool,
    pub items: Vec<DownloadRecord>,
    pub active: HashMap<String, ActiveProgress>,
    pub total_bytes: u64,
    pub completed_count: usize,
    pub active_count: usize,
    pub queued_count: usize,
    pub failed_count: usize,
}

#[derive(Debug, Clone)]
struct AlbumEnrichment {
    album_title: Option<String>,
    album_artist: Option<String>,
    year: Option<String>,
    total_tracks: u32,
    /// video_id -> 1-based track number
    track_numbers: HashMap<String, u32>,
}

#[derive(Clone)]
struct RunningJob {
    cancel: Arc<AtomicBool>,
    /// Set by `remove` / `delete_all` so a finishing worker never resurrects the deleted DB row
    /// or leaves freshly moved files/sidecars behind on disk.
    removed: Arc<AtomicBool>,
    /// When `removed` is set, also delete any pre-existing skipped file if requested.
    delete_file: Arc<AtomicBool>,
}

impl RunningJob {
    fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            removed: Arc::new(AtomicBool::new(false)),
            delete_file: Arc::new(AtomicBool::new(false)),
        }
    }
}

struct QueueInner {
    pending: VecDeque<DownloadRequest>,
    pending_ids: HashSet<String>,
    running: HashMap<String, RunningJob>, // video_id -> active job flags
    progress: HashMap<String, ActiveProgress>,
    paused: bool,
    shutting_down: bool,
}

pub struct DownloadManager {
    app: tauri::AppHandle,
    state: Arc<AppState>,
    inner: Mutex<QueueInner>,
    wakeup: Notify,
    album_cache: Mutex<HashMap<String, AlbumEnrichment>>,
    /// Tracks recently scheduled by `on_track_started` so re-emits don't spawn duplicate timers.
    play_timer_gen: std::sync::atomic::AtomicU64,
}

impl DownloadManager {
    pub fn new(app: tauri::AppHandle, state: Arc<AppState>) -> Arc<Self> {
        if let Err(e) = state.db.with_raw_conn(store::create) {
            tracing::warn!(error = %e, "downloads: creating downloads table failed");
        }
        let _ = state.db.with_raw_conn(store::reset_interrupted);

        let mgr = Arc::new(Self {
            app,
            state,
            inner: Mutex::new(QueueInner {
                pending: VecDeque::new(),
                pending_ids: HashSet::new(),
                running: HashMap::new(),
                progress: HashMap::new(),
                paused: false,
                shutting_down: false,
            }),
            wakeup: Notify::new(),
            album_cache: Mutex::new(HashMap::new()),
            play_timer_gen: std::sync::atomic::AtomicU64::new(0),
        });

        // Re-hydrate any previously queued items from SQLite.
        let queued: Vec<DownloadRecord> = mgr
            .state
            .db
            .with_raw_conn(store::list_all)
            .into_iter()
            .filter(|r| r.status == "queued")
            .collect();
        if !queued.is_empty() {
            let mgr_init = mgr.clone();
            tauri::async_runtime::spawn(async move {
                let mut g = mgr_init.inner.lock().await;
                for rec in queued {
                    if g.pending_ids.insert(rec.video_id.clone()) {
                        g.pending.push_back(DownloadRequest {
                            song: rec.song,
                            album_artist: rec.album_artist,
                            track_number: rec.track_number,
                            total_tracks: rec.total_tracks,
                            disc_number: rec.disc_number,
                            year: rec.year,
                            playlist_id: rec.playlist_id,
                            playlist_title: rec.playlist_title,
                            auto_downloaded: rec.auto_downloaded,
                        });
                    }
                }
                drop(g);
                mgr_init.wakeup.notify_one();
            });
        }

        // Spawn the coordinator loop.
        let runner = mgr.clone();
        tauri::async_runtime::spawn(async move {
            runner.coordinator_loop().await;
        });

        // Optional startup sync for watched playlists (delayed so login/session heals first).
        let syncer = mgr.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(12)).await;
            let cfg = DownloadConfig::load(&syncer.state.db);
            if cfg.auto_download.sync_watched_on_startup
                && !cfg.auto_download.watched_playlists.is_empty()
            {
                let _ = syncer.sync_all_watched().await;
            }
        });

        mgr
    }

    pub async fn shutdown(&self) {
        let mut g = self.inner.lock().await;
        g.shutting_down = true;
        for job in g.running.values() {
            job.cancel.store(true, Ordering::SeqCst);
        }
        drop(g);
        self.wakeup.notify_waiters();
    }

    /// Build the full snapshot for UI rendering.
    pub async fn snapshot(&self) -> DownloadsSnapshot {
        let items = self.state.db.with_raw_conn(store::list_all);
        let (paused, active) = {
            let g = self.inner.lock().await;
            (g.paused, g.progress.clone())
        };
        let mut total_bytes = 0u64;
        let mut completed_count = 0usize;
        let mut active_count = 0usize;
        let mut queued_count = 0usize;
        let mut failed_count = 0usize;
        for it in &items {
            match it.status.as_str() {
                "completed" => {
                    completed_count += 1;
                    total_bytes += it.file_size;
                }
                "downloading" => active_count += 1,
                "queued" => queued_count += 1,
                "failed" => failed_count += 1,
                _ => {}
            }
        }
        DownloadsSnapshot {
            paused,
            items,
            active,
            total_bytes,
            completed_count,
            active_count,
            queued_count,
            failed_count,
        }
    }

    pub async fn emit_snapshot(&self) {
        let snap = self.snapshot().await;
        let _ = self.app.emit("downloads-changed", snap);
    }

    /// Enqueue one or more songs for download. Returns how many were newly queued.
    pub async fn enqueue(&self, requests: Vec<DownloadRequest>) -> usize {
        let cfg = DownloadConfig::load(&self.state.db);
        let mut added = 0usize;
        {
            let mut g = self.inner.lock().await;
            for req in requests {
                let vid = req.song.video_id.trim();
                if vid.is_empty() || crate::local::is_local_song(vid) {
                    continue;
                }
                if g.running.contains_key(vid) || g.pending_ids.contains(vid) {
                    continue;
                }
                // Check storage cap for auto-downloads.
                if req.auto_downloaded && cfg.auto_download.max_storage_mb > 0 {
                    let used = self.state.db.with_raw_conn(store::total_completed_bytes);
                    let limit = cfg.auto_download.max_storage_mb.saturating_mul(1024 * 1024);
                    if used >= limit {
                        tracing::info!(
                            video_id = vid,
                            used,
                            limit,
                            "downloads: auto-download skipped (storage cap reached)"
                        );
                        continue;
                    }
                }
                // Skip if already completed and file still exists on disk (unless Overwrite on manual).
                if let Some(existing) = self.state.db.with_raw_conn(|c| store::get(c, vid)) {
                    if existing.status == "completed"
                        && !existing.file_path.is_empty()
                        && Path::new(&existing.file_path).is_file()
                        && (req.auto_downloaded || cfg.conflict_policy == ConflictPolicy::Skip)
                    {
                        continue;
                    }
                }
                let rec = DownloadRecord {
                    video_id: vid.to_owned(),
                    title: req.song.title.clone(),
                    artists: req.song.artists.clone(),
                    album: req.song.album.clone(),
                    album_id: req.song.album_id.clone(),
                    album_artist: req.album_artist.clone(),
                    track_number: req.track_number,
                    total_tracks: req.total_tracks,
                    disc_number: req.disc_number,
                    year: req.year.clone(),
                    duration: req.song.duration.clone(),
                    thumbnail: req.song.thumbnail.clone(),
                    playlist_id: req.playlist_id.clone(),
                    playlist_title: req.playlist_title.clone(),
                    file_path: String::new(),
                    file_size: 0,
                    format: format!("{:?}", cfg.format).to_ascii_lowercase(),
                    bitrate: None,
                    status: "queued".into(),
                    error: None,
                    auto_downloaded: req.auto_downloaded,
                    created_at: now_secs(),
                    completed_at: None,
                    song: req.song.clone(),
                };
                let _ = self.state.db.with_raw_conn(|c| store::upsert(c, &rec));
                g.pending_ids.insert(vid.to_owned());
                g.pending.push_back(req);
                added += 1;
            }
        }
        if added > 0 {
            self.wakeup.notify_one();
            self.emit_snapshot().await;
        }
        added
    }

    pub async fn set_paused(&self, paused: bool) {
        {
            let mut g = self.inner.lock().await;
            g.paused = paused;
        }
        if !paused {
            self.wakeup.notify_one();
        }
        self.emit_snapshot().await;
    }

    pub async fn cancel(&self, video_id: &str) {
        {
            let mut g = self.inner.lock().await;
            if g.pending_ids.remove(video_id) {
                g.pending.retain(|r| r.song.video_id != video_id);
            }
            if let Some(job) = g.running.get(video_id) {
                job.cancel.store(true, Ordering::SeqCst);
            }
            g.progress.remove(video_id);
            if let Some(mut rec) = self.state.db.with_raw_conn(|c| store::get(c, video_id)) {
                if rec.status != "completed" {
                    rec.status = "cancelled".into();
                    rec.error = None;
                    let _ = self.state.db.with_raw_conn(|c| store::upsert(c, &rec));
                }
            }
        }
        self.emit_snapshot().await;
    }

    pub async fn retry(&self, video_id: &str) -> bool {
        let Some(rec) = self.state.db.with_raw_conn(|c| store::get(c, video_id)) else {
            return false;
        };
        let req = DownloadRequest {
            song: rec.song,
            album_artist: rec.album_artist,
            track_number: rec.track_number,
            total_tracks: rec.total_tracks,
            disc_number: rec.disc_number,
            year: rec.year,
            playlist_id: rec.playlist_id,
            playlist_title: rec.playlist_title,
            auto_downloaded: rec.auto_downloaded,
        };
        // Remove old failed/cancelled row so enqueue accepts it even if conflict policy is Skip.
        let _ = self.state.db.with_raw_conn(|c| store::delete(c, video_id));
        self.enqueue(vec![req]).await > 0
    }

    pub async fn retry_all_failed(&self) -> usize {
        let failed: Vec<DownloadRecord> = self
            .state
            .db
            .with_raw_conn(store::list_all)
            .into_iter()
            .filter(|r| matches!(r.status.as_str(), "failed" | "cancelled"))
            .collect();
        let mut reqs = Vec::with_capacity(failed.len());
        for rec in failed {
            let _ = self.state.db.with_raw_conn(|c| store::delete(c, &rec.video_id));
            reqs.push(DownloadRequest {
                song: rec.song,
                album_artist: rec.album_artist,
                track_number: rec.track_number,
                total_tracks: rec.total_tracks,
                disc_number: rec.disc_number,
                year: rec.year,
                playlist_id: rec.playlist_id,
                playlist_title: rec.playlist_title,
                auto_downloaded: rec.auto_downloaded,
            });
        }
        self.enqueue(reqs).await
    }

    pub async fn remove(&self, video_id: &str, delete_file: bool) -> Result<(), String> {
        {
            let mut g = self.inner.lock().await;
            if g.pending_ids.remove(video_id) {
                g.pending.retain(|r| r.song.video_id != video_id);
            }
            if let Some(job) = g.running.get(video_id) {
                job.cancel.store(true, Ordering::SeqCst);
                job.removed.store(true, Ordering::SeqCst);
                if delete_file {
                    job.delete_file.store(true, Ordering::SeqCst);
                }
            }
            g.progress.remove(video_id);
            if let Some(rec) = self.state.db.with_raw_conn(|c| store::get(c, video_id)) {
                if delete_file && !rec.file_path.is_empty() {
                    let p = Path::new(&rec.file_path);
                    if p.exists() {
                        let _ = std::fs::remove_file(p);
                    }
                    tagger::remove_track_sidecars(p);
                }
            }
            self.state
                .db
                .with_raw_conn(|c| store::delete(c, video_id))
                .map_err(|e| e.to_string())?;
        }
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn clear_failed(&self) -> usize {
        let n = self
            .state
            .db
            .with_raw_conn(|c| store::clear_by_status(c, &["failed", "cancelled"]))
            .unwrap_or(0);
        self.emit_snapshot().await;
        n
    }

    pub async fn delete_all(&self, delete_files: bool) -> Result<usize, String> {
        let n = {
            let mut g = self.inner.lock().await;
            g.pending.clear();
            g.pending_ids.clear();
            for job in g.running.values() {
                job.cancel.store(true, Ordering::SeqCst);
                job.removed.store(true, Ordering::SeqCst);
                if delete_files {
                    job.delete_file.store(true, Ordering::SeqCst);
                }
            }
            g.progress.clear();
            let all = self.state.db.with_raw_conn(store::list_all);
            if delete_files {
                for rec in &all {
                    if !rec.file_path.is_empty() {
                        let p = Path::new(&rec.file_path);
                        let _ = std::fs::remove_file(p);
                        tagger::remove_track_sidecars(p);
                    }
                }
            }
            self.state.db.with_raw_conn(store::delete_all).map_err(|e| e.to_string())?
        };
        self.emit_snapshot().await;
        Ok(n)
    }

    /// Check all completed records against disk and drop entries whose files were removed.
    pub async fn verify_files(&self) -> usize {
        let all = self.state.db.with_raw_conn(store::list_all);
        let mut missing = 0usize;
        for rec in all {
            if rec.status == "completed" {
                let ok = !rec.file_path.is_empty() && Path::new(&rec.file_path).is_file();
                if !ok {
                    let _ = self.state.db.with_raw_conn(|c| store::delete(c, &rec.video_id));
                    missing += 1;
                }
            }
        }
        if missing > 0 {
            self.emit_snapshot().await;
        }
        missing
    }

    /// Apply side effects when config is updated (e.g. optionally register download dir with Local
    /// Music, notify worker pool if concurrency increased).
    pub async fn on_config_updated(&self, cfg: &DownloadConfig) {
        if cfg.add_to_local_folders {
            let dir = cfg.resolved_dir(&self.app);
            let _ = std::fs::create_dir_all(&dir);
            crate::local::add_folder(&self.state.db, dir.to_string_lossy().into_owned());
            crate::local::allow_music_paths(&self.app, &self.state.db);
        }
        self.wakeup.notify_one();
    }

    // --- Auto-download triggers ----------------------------------------------------------------

    /// Triggered when a track starts playing (`AppState::emit_now_playing`).
    pub fn on_track_started(self: &Arc<Self>, item: SongItem) {
        if crate::local::is_local_song(&item.video_id) {
            return;
        }
        let cfg = DownloadConfig::load(&self.state.db);
        if !cfg.auto_download.on_play {
            return;
        }
        if cfg.auto_download.skip_autoplay_tracks && (item.autoplay || item.suggested) {
            return;
        }
        let delay = cfg.auto_download.on_play_min_seconds;
        let gen = self.play_timer_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            if delay > 0 {
                tokio::time::sleep(Duration::from_secs(delay as u64)).await;
                if me.play_timer_gen.load(Ordering::SeqCst) != gen {
                    return; // user moved to another track
                }
                // Re-check setting & verify this track is still current.
                let cfg = DownloadConfig::load(&me.state.db);
                if !cfg.auto_download.on_play {
                    return;
                }
                if me.state.current_item().await.is_none_or(|cur| cur.video_id != item.video_id) {
                    return;
                }
            }
            me.enqueue(vec![DownloadRequest {
                song: item,
                album_artist: None,
                track_number: None,
                total_tracks: None,
                disc_number: None,
                year: None,
                playlist_id: None,
                playlist_title: None,
                auto_downloaded: true,
            }])
            .await;
        });
    }

    /// Triggered when a user likes a track (`commands::rate`).
    pub fn on_track_liked(self: &Arc<Self>, video_id: String) {
        if crate::local::is_local_song(&video_id) {
            return;
        }
        let cfg = DownloadConfig::load(&self.state.db);
        if !cfg.auto_download.on_like {
            return;
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(song) = me.lookup_song(&video_id).await {
                me.enqueue(vec![DownloadRequest {
                    song,
                    album_artist: None,
                    track_number: None,
                    total_tracks: None,
                    disc_number: None,
                    year: None,
                    playlist_id: None,
                    playlist_title: None,
                    auto_downloaded: true,
                }])
                .await;
            }
        });
    }

    /// Triggered when a user adds a track to a playlist (`commands::add_to_playlist` /
    /// `add_to_local_playlist`).
    pub fn on_playlist_added(
        self: &Arc<Self>,
        playlist_id: String,
        video_id: String,
        song_hint: Option<SongItem>,
    ) {
        if crate::local::is_local_song(&video_id) {
            return;
        }
        let cfg = DownloadConfig::load(&self.state.db);
        let watched = cfg.auto_download.watched_playlists.iter().find(|p| p.id == playlist_id);
        if !cfg.auto_download.on_add_to_playlist && watched.is_none() {
            return;
        }
        let playlist_title = watched.map(|w| w.title.clone());
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            let song = match song_hint {
                Some(s) => Some(s),
                None => me.lookup_song(&video_id).await,
            };
            if let Some(song) = song {
                me.enqueue(vec![DownloadRequest {
                    song,
                    album_artist: None,
                    track_number: None,
                    total_tracks: None,
                    disc_number: None,
                    year: None,
                    playlist_id: Some(playlist_id),
                    playlist_title,
                    auto_downloaded: true,
                }])
                .await;
            }
        });
    }

    /// Triggered when a user saves a song to Library ▸ Songs (`commands::set_song_saved` / UI hook).
    pub async fn on_song_saved(&self, song: SongItem) {
        if crate::local::is_local_song(&song.video_id) {
            return;
        }
        let cfg = DownloadConfig::load(&self.state.db);
        if !cfg.auto_download.on_save_to_library {
            return;
        }
        self.enqueue(vec![DownloadRequest {
            song,
            album_artist: None,
            track_number: None,
            total_tracks: None,
            disc_number: None,
            year: None,
            playlist_id: None,
            playlist_title: None,
            auto_downloaded: true,
        }])
        .await;
    }

    /// Fetch all tracks of a playlist (YouTube or local) and enqueue any missing ones.
    pub async fn sync_playlist(
        &self,
        playlist_id: &str,
        playlist_title_hint: Option<String>,
        auto_downloaded: bool,
    ) -> Result<usize, String> {
        let (title, songs) = self.fetch_playlist_songs(playlist_id, playlist_title_hint).await?;
        let reqs: Vec<DownloadRequest> = songs
            .into_iter()
            .filter(|s| !crate::local::is_local_song(&s.video_id))
            .map(|song| DownloadRequest {
                song,
                album_artist: None,
                track_number: None,
                total_tracks: None,
                disc_number: None,
                year: None,
                playlist_id: Some(playlist_id.to_owned()),
                playlist_title: title.clone(),
                auto_downloaded,
            })
            .collect();
        let queued = self.enqueue(reqs).await;

        // Stamp `last_synced_at` if this playlist is watched.
        let mut cfg = DownloadConfig::load(&self.state.db);
        if let Some(w) =
            cfg.auto_download.watched_playlists.iter_mut().find(|p| p.id == playlist_id)
        {
            if let Some(t) = title {
                if !t.is_empty() {
                    w.title = t;
                }
            }
            w.last_synced_at = Some(now_secs());
            let _ = cfg.save(&self.state.db);
        }
        Ok(queued)
    }

    pub async fn sync_all_watched(&self) -> Result<usize, String> {
        let cfg = DownloadConfig::load(&self.state.db);
        let list: Vec<WatchedPlaylist> = cfg.auto_download.watched_playlists.clone();
        let mut total = 0usize;
        for wp in list {
            match self.sync_playlist(&wp.id, Some(wp.title.clone()), true).await {
                Ok(n) => total += n,
                Err(e) => {
                    tracing::warn!(playlist_id = %wp.id, error = %e, "downloads: watched playlist sync failed");
                }
            }
        }
        Ok(total)
    }

    async fn fetch_playlist_songs(
        &self,
        playlist_id: &str,
        title_hint: Option<String>,
    ) -> Result<(Option<String>, Vec<SongItem>), String> {
        if let Some(raw_id) = playlist_id.strip_prefix(crate::state::LOCAL_PLAYLIST_PREFIX) {
            let row_id: i64 = raw_id.parse().map_err(|_| "invalid local playlist id".to_owned())?;
            let meta = self.state.db.local_playlist(row_id);
            let title = meta.map(|m| m.title).or(title_hint);
            let rows = self.state.db.local_playlist_tracks(row_id);
            let songs = rows
                .into_iter()
                .filter_map(|(_, json, _)| serde_json::from_str::<SongItem>(&json).ok())
                .collect();
            return Ok((title, songs));
        }

        let client = self
            .state
            .clients
            .get(METADATA_CLIENT)
            .ok_or_else(|| "metadata client unavailable".to_owned())?;
        let browse_id = if playlist_id.starts_with("VL")
            || playlist_id.starts_with("RD")
            || playlist_id.starts_with("MPRE")
            || playlist_id.starts_with("OLAK")
        {
            playlist_id.to_owned()
        } else {
            format!("VL{playlist_id}")
        };
        let page = crate::recs::playlist(&self.state, &browse_id, None).await?;
        let title = page.title.or(title_hint);
        let mut songs = page.items;
        let mut cont = page.continuation;
        let mut pages = 0usize;
        while let Some(tok) = cont {
            if pages >= 50 {
                break; // safety cap (5,000 tracks)
            }
            pages += 1;
            match self.state.it.playlist_continuation(client, &tok).await {
                Ok(next) => {
                    songs.extend(next.items);
                    cont = next.continuation;
                }
                Err(e) => {
                    tracing::warn!(playlist_id, error = %e, "downloads: playlist continuation stopped");
                    break;
                }
            }
        }
        Ok((title, songs))
    }

    async fn lookup_song(&self, video_id: &str) -> Option<SongItem> {
        // 1. Currently playing item
        if let Some(cur) = self.state.current_item().await {
            if cur.video_id == video_id {
                return Some(cur);
            }
        }
        // 2. Listening history table (`listen_songs`)
        let from_db: Option<SongItem> = self.state.db.with_raw_conn(|c| {
            c.query_row(
                "SELECT song_json FROM listen_songs WHERE video_id = ?1",
                rusqlite::params![video_id],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|j| serde_json::from_str(&j).ok())
        });
        if from_db.is_some() {
            return from_db;
        }
        // 3. Fallback: ask YouTube's `/next` via InnerTube
        if let Some(client) = self.state.clients.get(METADATA_CLIENT) {
            if let Ok(next) = self.state.it.next(client, Some(video_id), None).await {
                if let Some(s) = next.items.into_iter().find(|s| s.video_id == video_id) {
                    return Some(s);
                }
            }
        }
        None
    }

    // --- Worker coordinator --------------------------------------------------------------------

    async fn coordinator_loop(self: Arc<Self>) {
        loop {
            let mut to_spawn: Vec<(DownloadRequest, RunningJob)> = Vec::new();
            {
                let cfg = DownloadConfig::load(&self.state.db);
                let max_c = cfg.max_concurrent.clamp(1, 5);
                let mut g = self.inner.lock().await;
                if g.shutting_down {
                    return;
                }
                if !g.paused {
                    while g.running.len() < max_c {
                        let Some(req) = g.pending.pop_front() else { break };
                        let vid = req.song.video_id.clone();
                        g.pending_ids.remove(&vid);
                        let job = RunningJob::new();
                        g.running.insert(vid.clone(), job.clone());
                        g.progress.insert(
                            vid.clone(),
                            ActiveProgress {
                                video_id: vid,
                                phase: "resolving".into(),
                                bytes_downloaded: 0,
                                total_bytes: None,
                                speed_bps: 0,
                            },
                        );
                        to_spawn.push((req, job));
                    }
                }
            }

            if to_spawn.is_empty() {
                self.wakeup.notified().await;
                continue;
            }

            self.emit_snapshot().await;
            for (req, job) in to_spawn {
                let me = self.clone();
                tauri::async_runtime::spawn(async move {
                    me.run_job(req, job).await;
                });
            }
        }
    }

    async fn run_job(self: Arc<Self>, req: DownloadRequest, job: RunningJob) {
        let vid = req.song.video_id.clone();
        let cfg = DownloadConfig::load(&self.state.db);
        let res = if job.cancel.load(Ordering::SeqCst) {
            Err(JobError::Cancelled)
        } else {
            self.set_db_status(&vid, "downloading", None);
            self.emit_snapshot().await;
            self.execute_download(&req, &cfg, &job.cancel).await
        };

        let mut completed_ok = false;
        {
            let mut g = self.inner.lock().await;
            if g.running.get(&vid).is_some_and(|cur| Arc::ptr_eq(&cur.cancel, &job.cancel)) {
                g.running.remove(&vid);
            }
            g.progress.remove(&vid);

            let cancelled = job.cancel.load(Ordering::SeqCst);
            let removed = job.removed.load(Ordering::SeqCst);
            let delete_file = job.delete_file.load(Ordering::SeqCst);

            match res {
                Ok((rec, wrote_file)) if cancelled || removed => {
                    if (wrote_file || (removed && delete_file)) && !rec.file_path.is_empty() {
                        let p = Path::new(&rec.file_path);
                        let _ = std::fs::remove_file(p);
                        tagger::remove_track_sidecars(p);
                    }
                    if !removed {
                        self.set_db_status(&vid, "cancelled", None);
                    }
                    tracing::info!(video_id = %vid, removed, "download cancelled after completion");
                }
                Ok((rec, _)) => {
                    let _ = self.state.db.with_raw_conn(|c| store::upsert(c, &rec));
                    completed_ok = true;
                    tracing::info!(video_id = %vid, path = %rec.file_path, "download completed");
                }
                Err(JobError::Cancelled) => {
                    if !removed {
                        self.set_db_status(&vid, "cancelled", None);
                    }
                    tracing::info!(video_id = %vid, removed, "download cancelled");
                }
                Err(JobError::Failed(msg)) => {
                    if !removed {
                        if cancelled {
                            self.set_db_status(&vid, "cancelled", None);
                        } else {
                            self.set_db_status(&vid, "failed", Some(msg.clone()));
                        }
                    }
                    tracing::warn!(video_id = %vid, error = %msg, "download failed");
                }
            }
        }

        if completed_ok && cfg.add_to_local_folders {
            let dir = cfg.resolved_dir(&self.app);
            crate::local::add_folder(&self.state.db, dir.to_string_lossy().into_owned());
            crate::local::allow_music_paths(&self.app, &self.state.db);
        }

        self.emit_snapshot().await;
        self.wakeup.notify_one();
    }

    fn set_db_status(&self, video_id: &str, status: &str, error: Option<String>) {
        if let Some(mut rec) = self.state.db.with_raw_conn(|c| store::get(c, video_id)) {
            rec.status = status.to_owned();
            rec.error = error;
            let _ = self.state.db.with_raw_conn(|c| store::upsert(c, &rec));
        }
    }

    async fn update_progress(
        &self,
        video_id: &str,
        phase: &str,
        bytes: u64,
        total: Option<u64>,
        speed: u64,
        emit: bool,
    ) {
        {
            let mut g = self.inner.lock().await;
            g.progress.insert(
                video_id.to_owned(),
                ActiveProgress {
                    video_id: video_id.to_owned(),
                    phase: phase.to_owned(),
                    bytes_downloaded: bytes,
                    total_bytes: total,
                    speed_bps: speed,
                },
            );
        }
        if emit {
            self.emit_snapshot().await;
        }
    }

    async fn execute_download(
        &self,
        req: &DownloadRequest,
        cfg: &DownloadConfig,
        cancel: &AtomicBool,
    ) -> Result<(DownloadRecord, bool), JobError> {
        let vid = &req.song.video_id;
        check_cancel(cancel)?;

        // Check ffmpeg upfront if the chosen output format requires it.
        let ffmpeg_bin = ffmpeg::resolve_binary(&cfg.ffmpeg_path);
        if cfg.format.needs_ffmpeg() && ffmpeg_bin.is_none() {
            return Err(JobError::Failed(format!(
                "{:?} output requires ffmpeg, which was not found. Install ffmpeg or switch format to M4A (native).",
                cfg.format
            )));
        }

        // 1. Resolve audio stream URL with container preference + quality tier.
        self.update_progress(vid, "resolving", 0, None, 0, true).await;
        let disabled = self.state.disabled_clients();
        let stream = self
            .state
            .orchestrator
            .resolve_download(
                vid,
                req.song.is_upload,
                cfg.quality.audio_quality(),
                cfg.quality.max_bitrate(),
                cfg.format.container_pref(),
                &disabled,
            )
            .await
            .map_err(|e| JobError::Failed(e.to_string()))?;
        tracing::debug!(
            video_id = %vid,
            client = %stream.stream_client,
            itag = stream.itag,
            mime = %stream.mime_type,
            bitrate = stream.bitrate,
            "downloads: resolved stream"
        );
        check_cancel(cancel)?;

        // 2. Enrich metadata (album artist, track number, total tracks, year).
        let (mut album, mut album_artist, mut track_num, mut total_tracks, mut year) = (
            req.song.album.clone(),
            req.album_artist.clone(),
            req.track_number,
            req.total_tracks,
            req.year.clone(),
        );
        if cfg.metadata.enrich_from_album {
            if let Some(album_id) = req.song.album_id.as_deref() {
                if track_num.is_none() || year.is_none() || album_artist.is_none() {
                    if let Some(enr) = self.fetch_album_enrichment(album_id).await {
                        if album.is_none() {
                            album = enr.album_title;
                        }
                        if album_artist.is_none() {
                            album_artist = enr.album_artist;
                        }
                        if year.is_none() {
                            year = enr.year;
                        }
                        if total_tracks.is_none() && enr.total_tracks > 0 {
                            total_tracks = Some(enr.total_tracks);
                        }
                        if track_num.is_none() {
                            track_num = enr.track_numbers.get(vid).copied();
                        }
                    }
                }
            }
        }

        let title = if req.song.title.trim().is_empty() {
            stream.title.clone().unwrap_or_else(|| vid.clone())
        } else {
            req.song.title.clone()
        };
        let artists = if req.song.artists.trim().is_empty() {
            stream.artists.clone().unwrap_or_else(|| "Unknown Artist".into())
        } else {
            req.song.artists.clone()
        };
        let thumbnail = req.song.thumbnail.clone().or_else(|| stream.thumbnail.clone());

        // Determine actual final extension & whether ffmpeg conversion/remux will run.
        let src_is_m4a = stream.mime_type.contains("mp4") || stream.mime_type.contains("m4a");
        let src_is_webm = stream.mime_type.contains("webm");
        let (final_ext, run_ffmpeg, target_fmt) = match cfg.format {
            AudioFormat::M4a => {
                if src_is_m4a {
                    ("m4a", false, AudioFormat::M4a)
                } else if ffmpeg_bin.is_some() {
                    ("m4a", true, AudioFormat::M4a)
                } else {
                    (
                        cfg.format.extension_for_mime(&stream.mime_type),
                        false,
                        AudioFormat::BestOriginal,
                    )
                }
            }
            AudioFormat::BestOriginal => {
                if src_is_webm && cfg.metadata.embed_metadata && ffmpeg_bin.is_some() {
                    // Losslessly remux WebM Opus -> Ogg Opus so lofty can embed tags & artwork!
                    ("opus", true, AudioFormat::Opus)
                } else {
                    (
                        AudioFormat::BestOriginal.extension_for_mime(&stream.mime_type),
                        false,
                        AudioFormat::BestOriginal,
                    )
                }
            }
            AudioFormat::Opus => ("opus", true, AudioFormat::Opus),
            AudioFormat::Mp3 => ("mp3", true, AudioFormat::Mp3),
            AudioFormat::Flac => ("flac", true, AudioFormat::Flac),
        };

        // 3. Render target path and resolve conflicts.
        let base_dir = cfg.resolved_dir(&self.app);
        let tpl_ctx = TemplateContext {
            video_id: vid.clone(),
            title: title.clone(),
            artists: artists.clone(),
            album_artist: album_artist.clone(),
            album: album.clone(),
            track_number: track_num,
            disc_number: req.disc_number,
            year: year.clone(),
            playlist: req.playlist_title.clone(),
        };
        let rendered =
            template::render_path(&base_dir, cfg.effective_template(), &tpl_ctx, final_ext);
        let final_path = match template::resolve_conflict(rendered.clone(), cfg.conflict_policy) {
            Some(p) => p,
            None => {
                check_cancel(cancel)?;
                // Skip policy and file already exists on disk — record it as completed!
                let size = std::fs::metadata(&rendered).map(|m| m.len()).unwrap_or(0);
                let mut song = req.song.clone();
                song.title = title.clone();
                song.artists = artists.clone();
                song.album = album.clone();
                song.thumbnail = thumbnail.clone();
                return Ok((
                    DownloadRecord {
                        video_id: vid.clone(),
                        title,
                        artists,
                        album,
                        album_id: req.song.album_id.clone(),
                        album_artist,
                        track_number: track_num,
                        total_tracks,
                        disc_number: req.disc_number,
                        year,
                        duration: req.song.duration.clone(),
                        thumbnail,
                        playlist_id: req.playlist_id.clone(),
                        playlist_title: req.playlist_title.clone(),
                        file_path: rendered.to_string_lossy().into_owned(),
                        file_size: size,
                        format: final_ext.to_owned(),
                        bitrate: (stream.bitrate > 0).then_some(stream.bitrate),
                        status: "completed".into(),
                        error: None,
                        auto_downloaded: req.auto_downloaded,
                        created_at: now_secs(),
                        completed_at: Some(now_secs()),
                        song,
                    },
                    false,
                ));
            }
        };

        if let Some(parent) = final_path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                JobError::Failed(format!("cannot create directory {}: {e}", parent.display()))
            })?;
        }

        // Write into a temporary `.part` file first so interrupted downloads never corrupt files.
        let part_path = temp_path_with_suffix(&final_path, ".limusic.part");
        let work_path = if run_ffmpeg {
            temp_path_with_suffix(&final_path, &format!(".limusic.out.{final_ext}"))
        } else {
            part_path.clone()
        };

        // Ensure cleanup on error/cancel.
        let cleanup = || {
            let _ = std::fs::remove_file(&part_path);
            if run_ffmpeg {
                let _ = std::fs::remove_file(&work_path);
            }
        };

        // 4. Stream audio bytes to disk (chunked bounded Range requests for YouTube streams).
        if let Err(e) = self
            .download_stream_to_file(
                vid,
                &stream.url,
                &stream.headers,
                stream.content_length,
                &part_path,
                cancel,
            )
            .await
        {
            cleanup();
            return Err(e);
        }
        if cancel.load(Ordering::SeqCst) {
            cleanup();
            return Err(JobError::Cancelled);
        }

        // 5. Optional ffmpeg remux/transcode.
        if run_ffmpeg {
            self.update_progress(vid, "converting", 0, None, 0, true).await;
            let bin = ffmpeg_bin.as_ref().unwrap();
            if let Err(e) = ffmpeg::convert(
                bin,
                &part_path,
                &work_path,
                target_fmt,
                &stream.mime_type,
                cfg.mp3_bitrate_kbps,
            )
            .await
            {
                cleanup();
                return Err(JobError::Failed(e));
            }
            let _ = tokio::fs::remove_file(&part_path).await;
        }
        if cancel.load(Ordering::SeqCst) {
            cleanup();
            return Err(JobError::Cancelled);
        }

        // 6. Metadata tagging + artwork + lyrics + sidecars.
        self.update_progress(vid, "tagging", 0, None, 0, true).await;
        let now = now_secs();
        let meta = TrackMetadata {
            video_id: vid.clone(),
            title: title.clone(),
            artists: artists.clone(),
            album: album.clone(),
            album_id: req.song.album_id.clone(),
            artist_id: req.song.artist_id.clone(),
            album_artist: album_artist.clone(),
            track_number: track_num,
            total_tracks,
            disc_number: req.disc_number,
            year: year.clone(),
            genre: None,
            duration_secs: stream
                .duration_secs
                .or_else(|| parse_duration_secs(req.song.duration.as_deref())),
            thumbnail_url: thumbnail.clone(),
            playlist_id: req.playlist_id.clone(),
            playlist_title: req.playlist_title.clone(),
            format: final_ext.to_owned(),
            bitrate: (stream.bitrate > 0).then_some(stream.bitrate),
            downloaded_at: now,
        };

        let need_cover = cfg.metadata.embed_cover_art || cfg.metadata.save_cover_sidecar;
        let need_lyrics = cfg.metadata.embed_lyrics || cfg.metadata.save_lyrics_sidecar;

        let cover = match (need_cover, thumbnail.as_deref()) {
            (true, Some(u)) => tagger::fetch_cover(u, cfg.metadata.cover_size).await,
            _ => None,
        };
        let lyrics = if need_lyrics {
            tagger::fetch_lyrics_for_track(&self.state, &meta).await
        } else {
            None
        };
        let embedded_lyrics = lyrics.as_ref().map(|l| {
            let (lrc, plain) = tagger::format_lyrics(l);
            lrc.unwrap_or(plain)
        });

        if cancel.load(Ordering::SeqCst) {
            cleanup();
            return Err(JobError::Cancelled);
        }

        // Tag the working file in `spawn_blocking` (note: rename/move to final path first or tag
        // with proper extension so lofty recognizes the container!).
        if let Err(e) = rename_replacing(&work_path, &final_path).await {
            cleanup();
            return Err(JobError::Failed(format!("could not move file to destination: {e}")));
        }

        let cleanup_final = || {
            let _ = std::fs::remove_file(&final_path);
            tagger::remove_track_sidecars(&final_path);
        };

        let tag_path = final_path.clone();
        let tag_meta = meta.clone();
        let tag_cfg = cfg.metadata.clone();
        let tag_cover = cover.clone();
        let tag_lyrics = embedded_lyrics.clone();
        let tag_res = tokio::task::spawn_blocking(move || {
            tagger::write_tags(
                &tag_path,
                &tag_meta,
                &tag_cfg,
                tag_cover.as_ref(),
                tag_lyrics.as_deref(),
            )
        })
        .await;
        match tag_res {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                tracing::warn!(video_id = %vid, error = %e, "downloads: tagging failed (audio kept)")
            }
            Err(e) => {
                tracing::warn!(video_id = %vid, error = %e, "downloads: tagging task panicked")
            }
        }
        if cancel.load(Ordering::SeqCst) {
            cleanup_final();
            return Err(JobError::Cancelled);
        }

        tagger::write_sidecars(&final_path, &meta, &cfg.metadata, cover.as_ref(), lyrics.as_ref())
            .await;
        if cancel.load(Ordering::SeqCst) {
            cleanup_final();
            return Err(JobError::Cancelled);
        }

        let file_size = tokio::fs::metadata(&final_path).await.map(|m| m.len()).unwrap_or(0);
        let mut song = req.song.clone();
        song.title = title.clone();
        song.artists = artists.clone();
        song.album = album.clone();
        song.thumbnail = thumbnail.clone();

        Ok((
            DownloadRecord {
                video_id: vid.clone(),
                title,
                artists,
                album,
                album_id: req.song.album_id.clone(),
                album_artist,
                track_number: track_num,
                total_tracks,
                disc_number: req.disc_number,
                year,
                duration: req.song.duration.clone(),
                thumbnail,
                playlist_id: req.playlist_id.clone(),
                playlist_title: req.playlist_title.clone(),
                file_path: final_path.to_string_lossy().into_owned(),
                file_size,
                format: final_ext.to_owned(),
                bitrate: (stream.bitrate > 0).then_some(stream.bitrate),
                status: "completed".into(),
                error: None,
                auto_downloaded: req.auto_downloaded,
                created_at: now,
                completed_at: Some(now_secs()),
                song,
            },
            true,
        ))
    }

    async fn fetch_album_enrichment(&self, album_id: &str) -> Option<AlbumEnrichment> {
        {
            let cache = self.album_cache.lock().await;
            if let Some(hit) = cache.get(album_id) {
                return Some(hit.clone());
            }
        }
        let client = self.state.clients.get(METADATA_CLIENT)?;
        let page = self.state.it.album(client, album_id).await.ok()?;
        let year = page
            .subtitle
            .as_deref()
            .and_then(tagger::parse_year_str)
            .or_else(|| page.second_subtitle.as_deref().and_then(tagger::parse_year_str));
        let mut track_numbers = HashMap::new();
        for (idx, item) in page.items.iter().enumerate() {
            track_numbers.insert(item.video_id.clone(), (idx + 1) as u32);
        }
        let enr = AlbumEnrichment {
            album_title: page.title,
            album_artist: page.artist,
            year,
            total_tracks: page.items.len() as u32,
            track_numbers,
        };
        let mut cache = self.album_cache.lock().await;
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(album_id.to_owned(), enr.clone());
        Some(enr)
    }

    /// Download `url` into `dest` using 4 MiB bounded Range requests for YouTube streams (avoiding
    /// googlevideo's open-ended throttle) and plain streaming GET for non-YouTube hosts.
    async fn download_stream_to_file(
        &self,
        video_id: &str,
        url: &str,
        headers: &HashMap<String, String>,
        known_len: Option<u64>,
        dest: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), JobError> {
        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|e| JobError::Failed(format!("create temp file: {e}")))?;
        let client = crate::http::client();
        let is_yt = crate::orchestrator::is_youtube_stream(url);

        // Learn total length if YouTube stream didn't report it.
        let total = if is_yt {
            match known_len {
                Some(n) if n > 0 => Some(n),
                _ => probe_total_len(client, url, headers).await,
            }
        } else {
            known_len
        };

        let started = Instant::now();
        let mut last_emit = Instant::now();
        let mut downloaded = 0u64;

        if is_yt {
            if let Some(total_len) = total {
                let mut pos = 0u64;
                while pos < total_len {
                    check_cancel(cancel)?;
                    let end = (pos + CHUNK_BYTES - 1).min(total_len - 1);
                    let chunk_bytes = fetch_range_with_retry(
                        client,
                        url,
                        headers,
                        pos,
                        end,
                        total_len,
                        cancel,
                        |n| {
                            downloaded += n as u64;
                        },
                    )
                    .await?;
                    file.write_all(&chunk_bytes)
                        .await
                        .map_err(|e| JobError::Failed(format!("write file: {e}")))?;
                    pos += chunk_bytes.len() as u64;
                    let elapsed = started.elapsed().as_secs_f64().max(0.05);
                    let speed = (downloaded as f64 / elapsed) as u64;
                    let should_emit =
                        last_emit.elapsed() >= Duration::from_millis(200) || pos >= total_len;
                    if should_emit {
                        last_emit = Instant::now();
                    }
                    self.update_progress(
                        video_id,
                        "downloading",
                        downloaded,
                        Some(total_len),
                        speed,
                        should_emit,
                    )
                    .await;
                }
                file.flush().await.map_err(|e| JobError::Failed(format!("flush file: {e}")))?;
                return Ok(());
            }
        }

        // Plain streaming GET (non-YouTube hosts, or when range probe couldn't determine length).
        let mut req = client.get(url);
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = tokio::time::timeout(STALL_TIMEOUT, req.send())
            .await
            .map_err(|_| JobError::Failed("download timed out".into()))?
            .map_err(|e| JobError::Failed(format!("network error: {e}")))?;
        if !resp.status().is_success() {
            return Err(JobError::Failed(format!("upstream HTTP {}", resp.status())));
        }
        let total_opt = total.or_else(|| resp.content_length());
        let mut body = resp.bytes_stream();
        while let Some(item) = tokio::time::timeout(STALL_TIMEOUT, body.next())
            .await
            .map_err(|_| JobError::Failed("download stalled".into()))?
        {
            check_cancel(cancel)?;
            let bytes = item.map_err(|e| JobError::Failed(format!("stream read error: {e}")))?;
            file.write_all(&bytes)
                .await
                .map_err(|e| JobError::Failed(format!("write file: {e}")))?;
            downloaded += bytes.len() as u64;
            if last_emit.elapsed() >= Duration::from_millis(200) {
                last_emit = Instant::now();
                let elapsed = started.elapsed().as_secs_f64().max(0.05);
                let speed = (downloaded as f64 / elapsed) as u64;
                self.update_progress(video_id, "downloading", downloaded, total_opt, speed, true)
                    .await;
            }
        }
        file.flush().await.map_err(|e| JobError::Failed(format!("flush file: {e}")))?;
        Ok(())
    }
}

enum JobError {
    Cancelled,
    Failed(String),
}

fn check_cancel(flag: &AtomicBool) -> Result<(), JobError> {
    if flag.load(Ordering::SeqCst) {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

async fn probe_total_len(
    client: &reqwest::Client,
    url: &str,
    headers: &HashMap<String, String>,
) -> Option<u64> {
    let mut req =
        client.get(url).header("Range", "bytes=0-0").header("Accept-Encoding", "identity");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = tokio::time::timeout(STALL_TIMEOUT, req.send()).await.ok()?.ok()?;
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return None;
    }
    resp.headers()
        .get(reqwest::header::CONTENT_RANGE)?
        .to_str()
        .ok()?
        .rsplit_once('/')?
        .1
        .trim()
        .parse()
        .ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeExpectation {
    /// A valid `206 Partial Content` response delivering `usize` bytes starting at `start`.
    Partial(usize),
    /// A `200 OK` full-resource response at `start == 0` delivering the whole `u64` stream.
    Full(u64),
}

impl RangeExpectation {
    fn expected_bytes(self) -> usize {
        match self {
            RangeExpectation::Partial(n) => n,
            RangeExpectation::Full(total) => total as usize,
        }
    }
}

/// Parse `Content-Range: bytes <start>-<end>/<total|*>` into `(start, end, total)`.
fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.trim().split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if end < start {
        return None;
    }
    let total =
        if total_part.trim() == "*" { None } else { Some(total_part.trim().parse::<u64>().ok()?) };
    Some((start, end, total))
}

/// Verify HTTP status, `Content-Range`, and `Content-Length` for a bounded range request.
/// Rejects `200 OK` mid-stream (which would duplicate bytes from offset 0) and mismatched offsets.
fn validate_range_headers(
    status: reqwest::StatusCode,
    content_range: Option<&str>,
    content_length: Option<u64>,
    start: u64,
    end: u64,
    total_len: u64,
) -> Result<RangeExpectation, String> {
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let expected_u64 = match content_range {
            Some(cr) => {
                let (r_start, r_end, r_total) = parse_content_range(cr)
                    .ok_or_else(|| format!("invalid Content-Range header: {cr}"))?;
                if r_start != start || r_end > end {
                    return Err(format!(
                        "unexpected Content-Range {cr} for requested bytes={start}-{end}"
                    ));
                }
                if let Some(rt) = r_total {
                    if rt != total_len {
                        return Err(format!(
                            "Content-Range total {rt} disagreed with expected {total_len}"
                        ));
                    }
                }
                r_end - r_start + 1
            }
            None => end - start + 1,
        };
        if let Some(cl) = content_length {
            if cl != expected_u64 {
                return Err(format!(
                    "Content-Length {cl} disagreed with expected chunk size {expected_u64}"
                ));
            }
        }
        let expected = usize::try_from(expected_u64)
            .map_err(|_| format!("chunk size {expected_u64} overflows usize"))?;
        return Ok(RangeExpectation::Partial(expected));
    }

    if status == reqwest::StatusCode::OK {
        if start == 0 && content_length.is_none_or(|cl| cl == total_len) {
            usize::try_from(total_len)
                .map_err(|_| format!("full response size {total_len} overflows usize"))?;
            return Ok(RangeExpectation::Full(total_len));
        }
        return Err(format!("upstream ignored Range bytes={start}-{end} (HTTP 200 OK)"));
    }

    Err(format!("upstream HTTP {status}"))
}

async fn fetch_range_with_retry<F>(
    client: &reqwest::Client,
    url: &str,
    headers: &HashMap<String, String>,
    start: u64,
    end: u64,
    total_len: u64,
    cancel: &AtomicBool,
    mut on_bytes: F,
) -> Result<Vec<u8>, JobError>
where
    F: FnMut(usize),
{
    let mut last_err = String::new();
    for attempt in 0..MAX_CHUNK_RETRIES {
        check_cancel(cancel)?;
        let mut req = client
            .get(url)
            .header("Range", format!("bytes={start}-{end}"))
            .header("Accept-Encoding", "identity");
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        match tokio::time::timeout(STALL_TIMEOUT, req.send()).await {
            Ok(Ok(resp)) => {
                let status = resp.status();
                let content_range = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let content_length = resp.content_length();
                let expectation = match validate_range_headers(
                    status,
                    content_range.as_deref(),
                    content_length,
                    start,
                    end,
                    total_len,
                ) {
                    Ok(exp) => exp,
                    Err(e) => {
                        last_err = e;
                        if attempt + 1 < MAX_CHUNK_RETRIES {
                            tokio::time::sleep(Duration::from_millis(400 * (attempt as u64 + 1)))
                                .await;
                        }
                        continue;
                    }
                };
                let expected_len = expectation.expected_bytes();
                let mut buf = Vec::with_capacity(expected_len.min(CHUNK_BYTES as usize));
                let mut stream = resp.bytes_stream();
                let mut ok = true;
                loop {
                    check_cancel(cancel)?;
                    match tokio::time::timeout(STALL_TIMEOUT, stream.next()).await {
                        Ok(Some(Ok(b))) => {
                            if buf.len().saturating_add(b.len()) > expected_len {
                                last_err = format!(
                                    "chunk exceeded expected length ({} > {expected_len} bytes)",
                                    buf.len().saturating_add(b.len())
                                );
                                ok = false;
                                break;
                            }
                            buf.extend_from_slice(&b);
                        }
                        Ok(Some(Err(e))) => {
                            last_err = e.to_string();
                            ok = false;
                            break;
                        }
                        Ok(None) => break,
                        Err(_) => {
                            last_err = "chunk stalled".into();
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && buf.len() == expected_len {
                    on_bytes(buf.len());
                    return Ok(buf);
                }
                if ok {
                    last_err = format!(
                        "short chunk: got {} of {} bytes for bytes={start}-{end}",
                        buf.len(),
                        expected_len
                    );
                }
            }
            Ok(Err(e)) => {
                last_err = e.to_string();
            }
            Err(_) => {
                last_err = "request timed out".into();
            }
        }
        if attempt + 1 < MAX_CHUNK_RETRIES {
            tokio::time::sleep(Duration::from_millis(400 * (attempt as u64 + 1))).await;
        }
    }
    Err(JobError::Failed(last_err))
}

fn temp_path_with_suffix(target: &Path, suffix: &str) -> PathBuf {
    let mut os = target.as_os_str().to_owned();
    os.push(suffix);
    PathBuf::from(os)
}

async fn rename_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        if to.exists() {
            let _ = tokio::fs::remove_file(to).await;
        }
    }
    tokio::fs::rename(from, to).await
}

fn parse_duration_secs(raw: Option<&str>) -> Option<u64> {
    let s = raw?.trim();
    if let Ok(n) = s.parse::<u64>() {
        return Some(n);
    }
    let parts: Vec<u64> = s.split(':').filter_map(|p| p.parse().ok()).collect();
    match parts.as_slice() {
        [m, s] => Some(m * 60 + s),
        [h, m, s] => Some(h * 3600 + m * 60 + s),
        _ => None,
    }
}

/// Open a folder in the OS file manager (Finder / Explorer / xdg-open).
pub fn open_folder_in_os(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(path);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer");
        c.arg(path);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        c
    };
    cmd.spawn().map(|_| ()).map_err(|e| format!("could not open folder: {e}"))
}

/// Reveal a specific downloaded file in the OS file manager.
pub fn reveal_file_in_os(path: &Path) -> Result<(), String> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            return open_folder_in_os(parent);
        }
        return Err("file no longer exists on disk".into());
    }
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg("-R").arg(path);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer");
        c.arg(format!("/select,{}", path.display()));
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path.parent().unwrap_or(path));
        c
    };
    cmd.spawn().map(|_| ()).map_err(|e| format!("could not reveal file: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn parses_valid_and_rejects_malformed_content_range() {
        assert_eq!(parse_content_range("bytes 0-99/1000"), Some((0, 99, Some(1000))));
        assert_eq!(parse_content_range("bytes 100-199/*"), Some((100, 199, None)));
        assert_eq!(parse_content_range("bytes 50-10/100"), None);
        assert_eq!(parse_content_range("items 0-10/100"), None);
        assert_eq!(parse_content_range("bytes */100"), None);
    }

    #[test]
    fn range_validation_enforces_206_bounds_and_rejects_midstream_200() {
        // Exact 206 Partial Content
        assert_eq!(
            validate_range_headers(
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 0-99/500"),
                Some(100),
                0,
                99,
                500,
            ),
            Ok(RangeExpectation::Partial(100))
        );
        // Server-capped shorter 206 Partial Content starting at exact offset
        assert_eq!(
            validate_range_headers(
                StatusCode::PARTIAL_CONTENT,
                Some("bytes 100-149/500"),
                Some(50),
                100,
                199,
                500,
            ),
            Ok(RangeExpectation::Partial(50))
        );
        // 206 with mismatched start offset is rejected
        assert!(validate_range_headers(
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 0-99/500"),
            Some(100),
            100,
            199,
            500,
        )
        .is_err());
        // 206 with mismatched Content-Length is rejected
        assert!(validate_range_headers(
            StatusCode::PARTIAL_CONTENT,
            Some("bytes 0-99/500"),
            Some(90),
            0,
            99,
            500,
        )
        .is_err());
        // 200 OK at start == 0 with matching total_len is accepted as a full response
        assert_eq!(
            validate_range_headers(StatusCode::OK, None, Some(500), 0, 99, 500),
            Ok(RangeExpectation::Full(500))
        );
        // 200 OK mid-stream (start > 0) is rejected so bytes aren't duplicated from 0
        assert!(validate_range_headers(StatusCode::OK, None, Some(500), 100, 199, 500).is_err());
        // Other 2xx/4xx statuses are rejected
        assert!(validate_range_headers(StatusCode::NO_CONTENT, None, None, 0, 99, 500).is_err());
        assert!(validate_range_headers(StatusCode::FORBIDDEN, None, None, 0, 99, 500).is_err());
    }
}

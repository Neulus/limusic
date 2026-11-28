// Fork: typed wrappers for the Rust download commands (`src-tauri/src/downloads/commands.rs`)
// and live `downloads-changed` events.
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { SongItem } from '$lib/api';

export type AudioFormat = 'm4a' | 'best_original' | 'opus' | 'mp3' | 'flac';
export type DownloadQuality = 'best' | 'medium' | 'low';
export type ConflictPolicy = 'skip' | 'overwrite' | 'rename';
export type PathPreset =
	| 'flat'
	| 'artist_album'
	| 'artist_title'
	| 'album_artist_album'
	| 'playlist'
	| 'custom';
export type LyricsSidecarFormat = 'lrc_or_txt' | 'lrc_only' | 'txt_plain';
export type CoverSidecarMode = 'per_folder' | 'per_track';

export interface MetadataConfig {
	embedMetadata: boolean;
	saveTitle: boolean;
	saveArtist: boolean;
	saveAlbum: boolean;
	saveAlbumArtist: boolean;
	saveTrackNumber: boolean;
	saveDiscNumber: boolean;
	saveYear: boolean;
	saveGenre: boolean;
	saveComment: boolean;
	saveSourceUrl: boolean;
	commentTemplate: string;
	embedLyrics: boolean;
	embedCoverArt: boolean;
	coverSize: number;
	enrichFromAlbum: boolean;
	saveLyricsSidecar: boolean;
	lyricsSidecarFormat: LyricsSidecarFormat;
	saveCoverSidecar: boolean;
	coverSidecarMode: CoverSidecarMode;
	saveMetadataJson: boolean;
}

export interface WatchedPlaylist {
	id: string;
	title: string;
	lastSyncedAt?: number | null;
}

export interface AutoDownloadConfig {
	onPlay: boolean;
	onPlayMinSeconds: number;
	skipAutoplayTracks: boolean;
	onLike: boolean;
	onSaveToLibrary: boolean;
	onAddToPlaylist: boolean;
	syncWatchedOnStartup: boolean;
	watchedPlaylists: WatchedPlaylist[];
	maxStorageMb: number;
}

export interface DownloadConfig {
	downloadDir: string;
	pathPreset: PathPreset;
	pathTemplate: string;
	conflictPolicy: ConflictPolicy;
	addToLocalFolders: boolean;
	preferDownloadedPlayback: boolean;
	format: AudioFormat;
	quality: DownloadQuality;
	mp3BitrateKbps: number;
	ffmpegPath: string;
	maxConcurrent: number;
	metadata: MetadataConfig;
	autoDownload: AutoDownloadConfig;
}

export interface DownloadConfigResponse {
	config: DownloadConfig;
	defaultDir: string;
	resolvedDir: string;
}

export interface FfmpegInfo {
	available: boolean;
	path: string | null;
	version: string | null;
}

export interface DownloadRequest {
	song: SongItem;
	albumArtist?: string | null;
	trackNumber?: number | null;
	totalTracks?: number | null;
	discNumber?: number | null;
	year?: string | null;
	playlistId?: string | null;
	playlistTitle?: string | null;
	autoDownloaded?: boolean;
}

export type DownloadStatus = 'queued' | 'downloading' | 'completed' | 'failed' | 'cancelled';

export interface DownloadRecord {
	videoId: string;
	title: string;
	artists: string;
	album?: string | null;
	albumId?: string | null;
	albumArtist?: string | null;
	trackNumber?: number | null;
	totalTracks?: number | null;
	discNumber?: number | null;
	year?: string | null;
	duration?: string | null;
	thumbnail?: string | null;
	playlistId?: string | null;
	playlistTitle?: string | null;
	filePath: string;
	fileSize: number;
	format: string;
	bitrate?: number | null;
	status: DownloadStatus;
	error?: string | null;
	autoDownloaded: boolean;
	createdAt: number;
	completedAt?: number | null;
	song: SongItem;
}

export interface ActiveProgress {
	videoId: string;
	phase: 'resolving' | 'downloading' | 'converting' | 'tagging' | string;
	bytesDownloaded: number;
	totalBytes?: number | null;
	speedBps: number;
}

export interface DownloadsSnapshot {
	paused: boolean;
	items: DownloadRecord[];
	active: Record<string, ActiveProgress>;
	totalBytes: number;
	completedCount: number;
	activeCount: number;
	queuedCount: number;
	failedCount: number;
}

export const downloadsGetConfig = () => invoke<DownloadConfigResponse>('downloads_get_config');
export const downloadsSetConfig = (config: DownloadConfig) =>
	invoke<DownloadConfigResponse>('downloads_set_config', { config });
export const downloadsPreviewPath = (config: DownloadConfig) =>
	invoke<string>('downloads_preview_path', { config });
export const downloadsFfmpegStatus = (customPath?: string) =>
	invoke<FfmpegInfo>('downloads_ffmpeg_status', { customPath: customPath || null });
export const downloadsList = () => invoke<DownloadsSnapshot>('downloads_list');
export const downloadsEnqueue = (requests: DownloadRequest[]) =>
	invoke<number>('downloads_enqueue', { requests });
export const downloadsEnqueuePlaylist = (playlistId: string, playlistTitle?: string) =>
	invoke<number>('downloads_enqueue_playlist', {
		playlistId,
		playlistTitle: playlistTitle ?? null
	});
export const downloadsCancel = (videoId: string) => invoke<void>('downloads_cancel', { videoId });
export const downloadsRetry = (videoId: string) => invoke<boolean>('downloads_retry', { videoId });
export const downloadsRetryAllFailed = () => invoke<number>('downloads_retry_all_failed');
export const downloadsRemove = (videoId: string, deleteFile: boolean) =>
	invoke<void>('downloads_remove', { videoId, deleteFile });
export const downloadsClearFailed = () => invoke<number>('downloads_clear_failed');
export const downloadsDeleteAll = (deleteFiles: boolean) =>
	invoke<number>('downloads_delete_all', { deleteFiles });
export const downloadsSetPaused = (paused: boolean) =>
	invoke<void>('downloads_set_paused', { paused });
export const downloadsVerify = () => invoke<number>('downloads_verify');
export const downloadsOpenFolder = (path?: string) =>
	invoke<void>('downloads_open_folder', { path: path ?? null });
export const downloadsRevealFile = (path: string) =>
	invoke<void>('downloads_reveal_file', { path });
export const downloadsWatchPlaylist = (playlistId: string, title: string, syncNow = true) =>
	invoke<number>('downloads_watch_playlist', { playlistId, title, syncNow });
export const downloadsUnwatchPlaylist = (playlistId: string) =>
	invoke<void>('downloads_unwatch_playlist', { playlistId });
export const downloadsSyncWatched = () => invoke<number>('downloads_sync_watched');
export const downloadsOnSongSaved = (song: SongItem) =>
	invoke<void>('downloads_on_song_saved', { song });

export const onDownloadsChanged = (cb: (snap: DownloadsSnapshot) => void): Promise<UnlistenFn> =>
	listen<DownloadsSnapshot>('downloads-changed', (e) => cb(e.payload));

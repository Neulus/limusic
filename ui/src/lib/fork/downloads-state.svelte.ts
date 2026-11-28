// Fork: reactive Svelte 5 store for downloads config, live progress, and lookup helpers.
import type { UnlistenFn } from '@tauri-apps/api/event';
import { goto } from '$app/navigation';
import type { SongItem } from '$lib/api';
import { toast } from '$lib/player.svelte';
import * as dl from './downloads';
import { ft } from './i18n';

const EMPTY_SNAPSHOT: dl.DownloadsSnapshot = {
	paused: false,
	items: [],
	active: {},
	totalBytes: 0,
	completedCount: 0,
	activeCount: 0,
	queuedCount: 0,
	failedCount: 0
};

export const downloadsState = $state({
	config: null as dl.DownloadConfig | null,
	defaultDir: '',
	resolvedDir: '',
	ffmpeg: null as dl.FfmpegInfo | null,
	snapshot: EMPTY_SNAPSHOT as dl.DownloadsSnapshot,
	byId: {} as Record<string, dl.DownloadRecord>,
	error: null as string | null
});

let unlisten: UnlistenFn | null = null;
let initialized = false;
let hasSnapshot = false;
/** Track manual batch completions so single downloads toast immediately while multi-track batches
 *  report one clean summary once the queue finishes instead of spamming dozens of toasts. */
let manualBatchMode = false;
let batchCompleted: dl.DownloadRecord[] = [];
let batchFailed: dl.DownloadRecord[] = [];

function notifyManualTransitions(prev: Record<string, dl.DownloadRecord>, snap: dl.DownloadsSnapshot) {
	const justDone: dl.DownloadRecord[] = [];
	const justFailed: dl.DownloadRecord[] = [];

	for (const item of snap.items) {
		if (item.autoDownloaded) continue;
		const old = prev[item.videoId]?.status;
		// Transition into terminal state (from queued/downloading, or newly seen already completed).
		const wasActive = old === 'queued' || old === 'downloading';
		if (item.status === 'completed' && (wasActive || old === undefined)) {
			justDone.push(item);
		} else if (item.status === 'failed' && wasActive) {
			justFailed.push(item);
		}
	}

	if (!justDone.length && !justFailed.length) {
		// Reset batch mode once nothing manual is still active.
		const manualActive = snap.items.some(
			(i) => !i.autoDownloaded && (i.status === 'queued' || i.status === 'downloading')
		);
		if (!manualActive) {
			manualBatchMode = false;
			batchCompleted = [];
			batchFailed = [];
		}
		return;
	}

	const manualRemaining = snap.items.filter(
		(i) => !i.autoDownloaded && (i.status === 'queued' || i.status === 'downloading')
	).length;

	if (manualBatchMode) {
		batchCompleted.push(...justDone);
		batchFailed.push(...justFailed);
		if (manualRemaining > 0) return;

		const done = batchCompleted;
		const failed = batchFailed;
		manualBatchMode = false;
		batchCompleted = [];
		batchFailed = [];

		if (done.length === 1 && failed.length === 0) {
			const rec = done[0];
			toast.success(ft('downloads.toast_completed_one', { title: rec.title }), {
				label: ft('downloads.action_reveal'),
				run: () => revealDownload(rec.filePath)
			});
		} else if (done.length > 0 && failed.length === 0) {
			toast.success(ft('downloads.toast_completed_many', { count: done.length }), {
				label: ft('downloads.folder_open'),
				run: () => openDownloadsFolder()
			});
		} else if (done.length > 0 && failed.length > 0) {
			toast.info(
				ft('downloads.toast_completed_partial', {
					completed: done.length,
					failed: failed.length
				}),
				{
					label: ft('downloads.open_library'),
					run: () => goto('/library?tab=downloads')
				}
			);
		} else if (failed.length === 1) {
			const rec = failed[0];
			toast.error(
				ft('downloads.toast_failed_one', {
					title: rec.title,
					error: rec.error || 'unknown error'
				})
			);
		} else if (failed.length > 1) {
			toast.error(ft('downloads.toast_failed_many', { count: failed.length }));
		}
		return;
	}

	// Single-track manual download feedback: report immediately.
	if (justDone.length === 1) {
		const rec = justDone[0];
		toast.success(ft('downloads.toast_completed_one', { title: rec.title }), {
			label: ft('downloads.action_reveal'),
			run: () => revealDownload(rec.filePath)
		});
	} else if (justDone.length > 1) {
		toast.success(ft('downloads.toast_completed_many', { count: justDone.length }), {
			label: ft('downloads.folder_open'),
			run: () => openDownloadsFolder()
		});
	}
	if (justFailed.length === 1) {
		const rec = justFailed[0];
		toast.error(
			ft('downloads.toast_failed_one', {
				title: rec.title,
				error: rec.error || 'unknown error'
			})
		);
	} else if (justFailed.length > 1) {
		toast.error(ft('downloads.toast_failed_many', { count: justFailed.length }));
	}
}

function applySnapshot(snap: dl.DownloadsSnapshot, notify = true) {
	const prev = downloadsState.byId;
	downloadsState.snapshot = snap;
	const map: Record<string, dl.DownloadRecord> = {};
	for (const item of snap.items) {
		map[item.videoId] = item;
	}
	downloadsState.byId = map;
	if (notify && hasSnapshot) {
		notifyManualTransitions(prev, snap);
	}
	hasSnapshot = true;
}

/** Start listening to `downloads-changed` and load initial config + download list. */
export function initDownloads(): () => void {
	if (!initialized) {
		initialized = true;
		loadDownloadsConfig();
		refreshDownloads(false);
		dl.onDownloadsChanged((snap) => applySnapshot(snap, true))
			.then((fn) => {
				unlisten = fn;
			})
			.catch((e) => console.warn('downloads listener failed', e));
	}
	return () => {
		unlisten?.();
		unlisten = null;
		initialized = false;
	};
}

export async function loadDownloadsConfig(): Promise<void> {
	try {
		const res = await dl.downloadsGetConfig();
		downloadsState.config = res.config;
		downloadsState.defaultDir = res.defaultDir;
		downloadsState.resolvedDir = res.resolvedDir;
		downloadsState.error = null;
	} catch (e) {
		downloadsState.error = String(e);
	}
}

export async function saveDownloadsConfig(patch: Partial<dl.DownloadConfig>): Promise<void> {
	const prev = downloadsState.config;
	if (!prev) return;
	const next: dl.DownloadConfig = { ...$state.snapshot(prev), ...patch };
	downloadsState.config = next;
	try {
		const res = await dl.downloadsSetConfig(next);
		downloadsState.config = res.config;
		downloadsState.defaultDir = res.defaultDir;
		downloadsState.resolvedDir = res.resolvedDir;
	} catch (e) {
		downloadsState.config = prev;
		throw e;
	}
}

export async function probeFfmpeg(customPath?: string): Promise<dl.FfmpegInfo> {
	const info = await dl.downloadsFfmpegStatus(customPath);
	downloadsState.ffmpeg = info;
	return info;
}

export async function refreshDownloads(notify = false): Promise<void> {
	try {
		applySnapshot(await dl.downloadsList(), notify);
	} catch (e) {
		console.warn('downloads_list', e);
	}
}

export function downloadRecordOf(videoId: string): dl.DownloadRecord | undefined {
	return downloadsState.byId[videoId];
}

export function downloadStatusOf(videoId: string): dl.DownloadStatus | null {
	return downloadsState.byId[videoId]?.status ?? null;
}

export function downloadProgressOf(videoId: string): dl.ActiveProgress | undefined {
	return downloadsState.snapshot.active[videoId];
}

export function isPlaylistWatched(playlistId: string): boolean {
	return (
		downloadsState.config?.autoDownload.watchedPlaylists.some((p) => p.id === playlistId) ?? false
	);
}

export async function downloadSong(
	song: SongItem,
	extra?: Omit<dl.DownloadRequest, 'song'>
): Promise<void> {
	try {
		const n = await dl.downloadsEnqueue([{ song, ...extra }]);
		if (n > 0) {
			toast.success(ft('downloads.toast_queued_one', { title: song.title }));
		} else {
			toast(ft('downloads.toast_already_downloaded', { title: song.title }));
		}
	} catch (e) {
		toast.error(String(e));
	}
}

export async function downloadSongs(
	songs: SongItem[],
	extra?: Omit<dl.DownloadRequest, 'song'>
): Promise<void> {
	if (!songs.length) return;
	if (songs.length > 1) manualBatchMode = true;
	try {
		const reqs: dl.DownloadRequest[] = songs.map((song) => ({ song, ...extra }));
		const n = await dl.downloadsEnqueue(reqs);
		if (n > 0) {
			toast.success(ft('downloads.toast_queued_many', { count: n }));
		} else {
			toast(ft('downloads.toast_all_already_downloaded'));
		}
	} catch (e) {
		toast.error(String(e));
	}
}

export async function downloadAlbum(album: {
	title?: string | null;
	artist?: string | null;
	subtitle?: string | null;
	secondSubtitle?: string | null;
	items: SongItem[];
}): Promise<void> {
	if (!album.items.length) return;
	if (album.items.length > 1) manualBatchMode = true;
	const yearMatch = `${album.subtitle ?? ''} ${album.secondSubtitle ?? ''}`.match(/\b(19|20)\d{2}\b/);
	const year = yearMatch ? yearMatch[0] : null;
	const totalTracks = album.items.length;
	const reqs: dl.DownloadRequest[] = album.items.map((song, idx) => ({
		song: { ...song, album: song.album ?? album.title ?? undefined },
		albumArtist: album.artist ?? null,
		trackNumber: idx + 1,
		totalTracks,
		discNumber: 1,
		year
	}));
	try {
		const n = await dl.downloadsEnqueue(reqs);
		if (n > 0) {
			toast.success(ft('downloads.toast_queued_many', { count: n }));
		} else {
			toast(ft('downloads.toast_all_already_downloaded'));
		}
	} catch (e) {
		toast.error(String(e));
	}
}

export async function downloadPlaylist(playlistId: string, title?: string | null): Promise<void> {
	manualBatchMode = true;
	try {
		const n = await dl.downloadsEnqueuePlaylist(playlistId, title ?? undefined);
		if (n > 0) {
			toast.success(ft('downloads.toast_queued_many', { count: n }));
		} else {
			manualBatchMode = false;
			toast(ft('downloads.toast_all_already_downloaded'));
		}
	} catch (e) {
		manualBatchMode = false;
		toast.error(String(e));
	}
}

export async function toggleWatchPlaylist(playlistId: string, title: string): Promise<void> {
	try {
		if (isPlaylistWatched(playlistId)) {
			await dl.downloadsUnwatchPlaylist(playlistId);
			await loadDownloadsConfig();
			toast(ft('downloads.toast_unwatched', { title }));
		} else {
			const n = await dl.downloadsWatchPlaylist(playlistId, title, true);
			await loadDownloadsConfig();
			toast.success(
				n > 0
					? ft('downloads.toast_watched_queued', { title, count: n })
					: ft('downloads.toast_watched', { title })
			);
		}
	} catch (e) {
		toast.error(String(e));
	}
}

export async function cancelDownload(videoId: string): Promise<void> {
	try {
		await dl.downloadsCancel(videoId);
	} catch (e) {
		toast.error(String(e));
	}
}

export async function retryDownload(videoId: string): Promise<void> {
	try {
		await dl.downloadsRetry(videoId);
	} catch (e) {
		toast.error(String(e));
	}
}

export async function removeDownload(videoId: string, deleteFile = true): Promise<void> {
	try {
		await dl.downloadsRemove(videoId, deleteFile);
		toast.success(
			deleteFile ? ft('downloads.toast_deleted_file') : ft('downloads.toast_removed_record')
		);
	} catch (e) {
		toast.error(String(e));
	}
}

export async function revealDownload(path: string): Promise<void> {
	try {
		await dl.downloadsRevealFile(path);
	} catch (e) {
		toast.error(String(e));
	}
}

export async function openDownloadsFolder(path?: string): Promise<void> {
	try {
		await dl.downloadsOpenFolder(path);
	} catch (e) {
		toast.error(String(e));
	}
}

export function formatBytes(bytes: number): string {
	if (!bytes || bytes < 1024) return `${bytes || 0} B`;
	const units = ['KB', 'MB', 'GB', 'TB'];
	let val = bytes / 1024;
	let i = 0;
	while (val >= 1024 && i < units.length - 1) {
		val /= 1024;
		i++;
	}
	return `${val.toFixed(val >= 100 ? 0 : 1)} ${units[i]}`;
}

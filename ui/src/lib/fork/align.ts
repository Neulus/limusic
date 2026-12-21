// On-device lyrics aligner (fork): typed wrappers for the Rust commands in `src-tauri/src/align/`
// and the events it emits.
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

/**
 * `off`: never. `unsynced`: only lyrics with no timing. `line`: also line-synced lyrics (adds word
 * timing). `all`: also lyrics that already have word timing (re-times them).
 */
export type AlignMode = 'off' | 'unsynced' | 'line' | 'all';
export type AlignQuant = 'auto' | 'fp32' | 'fp16' | 'int8' | 'q4';
export type AlignDevice = 'auto' | 'cpu' | 'gpu';

export interface AlignConfig {
	mode: AlignMode;
	/** Compare every lyrics provider's answer with the audio and use the one that fits best. */
	pickSource: boolean;
	/** A model folder path, or a Hugging Face repo `owner/name[@revision]`; '' when unset. */
	model: string;
	quant: AlignQuant;
	device: AlignDevice;
	/** Align again with each line nudged toward where most of it landed. */
	lineZones: boolean;
}

export type AlignStage = 'audio' | 'encode' | 'pick' | 'align';

export interface AlignStatus {
	/** ONNX Runtime, shared with karaoke. */
	runtime: 'ready' | 'missing' | 'downloading' | 'unavailable';
	runtimeError: string | null;
	model: 'ready' | 'missing' | 'downloading' | 'invalid' | 'unset';
	modelError: string | null;
	/** `progress` is 0..1. */
	job: { videoId: string; stage: AlignStage; progress: number } | null;
	gpuSupported: boolean;
	autoSupported: boolean;
	cachedSongs: number;
	/** Precisions the configured model offers (never 'auto'); empty until the model is ready. */
	quants: AlignQuant[];
}

/** Bytes of a runtime or model download. */
export interface AlignProgress {
	what: 'runtime' | 'model';
	done: number;
	total: number;
}

/** Automatic lyrics selection for a song; providers by display name. */
export interface AlignPick {
	shown: string;
	/** The provider switched to; null when the shown lyric was kept. */
	chosen: string | null;
	verdict: 'best' | 'same_lyric' | 'close_enough' | 'wrong_song' | 'better';
}

/** Sync status shown in the lyrics source picker. */
export interface AlignSongState {
	videoId: string;
	/** Queued or being worked on; `AlignStatus.job` has the stage when it is the one running. */
	busy: boolean;
	/** Lines of the lyric last shown for the song that carry the aligner's timing, of `lines`. */
	timedLines: number;
	lines: number;
	pick: AlignPick | null;
	/** Why the last attempt failed; it is not retried until settings change or `alignRetry`. */
	error: string | null;
}

export const alignGetConfig = () => invoke<AlignConfig>('align_get_config');
/** Resolves to the config as Rust validated and stored it; rejects with a message (e.g. a bad model spec). */
export const alignSetConfig = (config: AlignConfig) => invoke<AlignConfig>('align_set_config', { config });
export const alignStatus = () => invoke<AlignStatus>('align_status');
/** Downloads the runtime and the model now; progress comes as `align-progress` events. */
export const alignPrepare = () => invoke<void>('align_prepare');
/** Drops every saved alignment; resolves to how many there were. */
export const alignClearCache = () => invoke<number>('align_clear_cache');
export const alignSongState = (videoId: string) => invoke<AlignSongState>('align_song_state', { videoId });
/** Lets a song that failed run again; its lyrics are fetched anew, which queues it. */
export const alignRetry = (videoId: string) => invoke<void>('align_retry', { videoId });

export const onAlignStatus = (cb: (s: AlignStatus) => void): Promise<UnlistenFn> =>
	listen<AlignStatus>('align-status', (e) => cb(e.payload));
export const onAlignProgress = (cb: (p: AlignProgress) => void): Promise<UnlistenFn> =>
	listen<AlignProgress>('align-progress', (e) => cb(e.payload));
export const onAlignSong = (cb: (s: AlignSongState) => void): Promise<UnlistenFn> =>
	listen<AlignSongState>('align-song', (e) => cb(e.payload));

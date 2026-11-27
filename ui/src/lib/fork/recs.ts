// Region fallback and recommendations (fork): typed wrappers for `src-tauri/src/recs/commands.rs`.
// Shapes follow the fork's integration contract, §5.
import { invoke } from '@tauri-apps/api/core';

export type RecsMode = 'auto' | 'prefer' | 'off';

export interface RecsConfig {
	/** `auto`: fall back only when YouTube Music comes back empty or blocked. `prefer`: other
	 *  services feed radio and autoplay first. `off`: YouTube Music alone. */
	mode: RecsMode;
	/** Asked in this order; a `-` prefix switches a source off. */
	sources: string[];
	searchFallback: boolean;
	homeFallback: boolean;
}

export interface RecsStatus {
	/** YouTube Music said "Premium only in your region" this session. */
	restricted: boolean;
	/** A Last.fm API key is compiled into this build. */
	lastfm: boolean;
	/** The source that fed the last fallback batch. */
	lastSource: string | null;
}

/** The backend's default order, for Reset. */
export const DEFAULT_RECS_SOURCES = ['youtube', 'deezer', 'lastfm', 'listenbrainz'];

export const recsGetConfig = () => invoke<RecsConfig>('recs_get_config');
export const recsSetConfig = (config: RecsConfig) => invoke<void>('recs_set_config', { config });
export const recsStatus = () => invoke<RecsStatus>('recs_status');

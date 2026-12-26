// What upstream components import from the fork: one import line per hook site keeps merges from
// upstream conflict-free.
export { default as AiSettings } from './AiSettings.svelte';
export { default as AlignSettings } from './AlignSettings.svelte';
export { default as AiLyricsButton } from './AiLyricsButton.svelte';
export { default as LyricsAutoSync } from './LyricsAutoSync.svelte';
export { default as RecsSettings } from './RecsSettings.svelte';
export { default as DownloadSettings } from './DownloadSettings.svelte';
export { default as DownloadsLibrary } from './DownloadsLibrary.svelte';
export { default as DownloadTrackMenuItems } from './DownloadTrackMenuItems.svelte';
export { default as DownloadBadge } from './DownloadBadge.svelte';
export { default as DownloadSidebarPill } from './DownloadSidebarPill.svelte';
export { default as MenuBarPlayer } from './MenuBarPlayer.svelte';
export { default as ListenAlongSettings } from './ListenAlongSettings.svelte';
export {
	initDownloads,
	downloadSong,
	downloadSongs,
	downloadAlbum,
	downloadPlaylist,
	toggleWatchPlaylist,
	isPlaylistWatched
} from './downloads-state.svelte';
export { downloadsOnSongSaved } from './downloads';
export { ft } from './i18n';
export { forkTabs, takeForkSettingsTab, openForkSettings } from './nav';
export { themeOffered } from './glass.svelte';

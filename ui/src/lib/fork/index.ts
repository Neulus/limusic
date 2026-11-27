// What upstream components import from the fork: one import line per hook site keeps merges from
// upstream conflict-free.
export { default as AiSettings } from './AiSettings.svelte';
export { default as AiLyricsButton } from './AiLyricsButton.svelte';
export { default as RecsSettings } from './RecsSettings.svelte';
export { forkTabs, takeForkSettingsTab, openForkSettings } from './nav';

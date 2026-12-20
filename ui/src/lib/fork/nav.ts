// Opening Settings on a fork tab. Upstream's `ui.settingsFocus` is a closed union in
// player.svelte.ts, so the fork keeps its own one-shot request, which SettingsDialog takes when it
// opens (`takeForkSettingsTab`).
import { AiMagicIcon, AudioWave01Icon, Download01Icon } from '@hugeicons/core-free-icons';
import { ui } from '$lib/player.svelte';
import { ft } from './i18n';

export type ForkSettingsTab = 'ai' | 'align' | 'downloads';

let requested: ForkSettingsTab | null = null;

export function openForkSettings(tab: ForkSettingsTab): void {
	requested = tab;
	ui.settingsOpen = true;
}

/** The tab asked for by `openForkSettings`, once. */
export function takeForkSettingsTab(): ForkSettingsTab | null {
	const tab = requested;
	requested = null;
	return tab;
}

/** The fork's entries for SettingsDialog's tab rail. Call inside its `$derived` so labels follow the language. */
export function forkTabs() {
	return [
		{ id: 'downloads' as const, label: ft('downloads.tab'), hint: ft('downloads.tab_hint'), icon: Download01Icon },
		{ id: 'ai' as const, label: ft('ai.tab'), hint: ft('ai.tab_hint'), icon: AiMagicIcon },
		{ id: 'align' as const, label: ft('align.tab'), hint: ft('align.tab_hint'), icon: AudioWave01Icon }
	];
}

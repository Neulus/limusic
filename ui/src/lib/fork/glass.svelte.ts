// Fork: the Liquid Glass theme (`glass` in theme.svelte.ts). The palette is CSS like every other
// preset (`.theme-glass` in layout.css); what this adds is the native half, an NSGlassEffectView
// under the webview (src-tauri/src/glass.rs), which exists on macOS 26 and later only.
//
// The shell (titlebar, sidebar, player bar) only turns see-through once Rust says the glass is up:
// `glass-live` on <html> gates those rules. Until then, and on a machine that can't show it, the
// theme paints opaque like any other, so nothing ever shows the bare desktop.
import { invoke } from '@tauri-apps/api/core';
import { untrack } from 'svelte';
import { mode, userPrefersMode } from 'mode-watcher';
import { logUi } from '../errlog';

const LIVE_CLASS = 'glass-live';

/** Whether the theme picker offers Liquid Glass. Settles right after startup. */
export const glass = $state({ supported: false });

/** For the theme picker: every preset but Liquid Glass, which only where it can be shown. */
export const themeOffered = (t: { id: string }) => t.id !== 'glass' || glass.supported;

let wanted = false;
let applied: { on: boolean; appearance: string | null } = { on: false, appearance: null };
let queue = Promise.resolve();
let onUnsupported = () => {};

// Queued, so a fast theme flip can't land out of order, and read at run time, so a burst of
// changes collapses into one call with the latest state.
function sync(): void {
	queue = queue
		.then(async () => {
			// The mode the user forced; `null` while the app follows the system, as the glass does.
			const forced = userPrefersMode.current === 'system' ? null : (mode.current ?? null);
			const want = { on: wanted, appearance: wanted ? forced : null };
			if (want.on === applied.on && want.appearance === applied.appearance) return;
			const on = await invoke<boolean>('glass_set', want);
			applied = { on, appearance: on ? want.appearance : null };
			// The theme may have moved on while the call was in flight.
			document.documentElement.classList.toggle(LIVE_CLASS, on && wanted);
			if (want.on && !on) onUnsupported();
		})
		.catch((e) => logUi('error', `Liquid Glass: ${String(e)}`));
}

/** Called by every theme apply, so it only does something when the answer changes. */
export function setGlass(on: boolean): void {
	if (on === wanted) return;
	wanted = on;
	// Off is immediate: the shell is opaque again before the window is.
	if (!on) document.documentElement.classList.remove(LIVE_CLASS);
	sync();
}

/** Once, before the first theme apply. `fallback` swaps the theme out where glass can't be shown. */
export function initGlass(fallback: () => void): void {
	onUnsupported = fallback;
	invoke<boolean>('glass_supported')
		.then((s) => (glass.supported = s))
		.catch((e) => logUi('error', `Liquid Glass: ${String(e)}`));
	// Light/dark decides the glass's own tint: see `glass_set` in glass.rs.
	$effect.root(() => {
		$effect(() => {
			void userPrefersMode.current;
			void mode.current;
			untrack(sync);
		});
	});
}

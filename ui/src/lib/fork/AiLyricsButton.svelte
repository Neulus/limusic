<script lang="ts">
	// The lyrics footer's AI translation control (fork). Shows where this song's AI translation is
	// (queued, translating, done, failed) from `ai_translation_state` and `ai-translation` events, and
	// translates on demand when `auto` is off or the last attempt failed. The translation itself shows
	// through the footer's Translation switch: Rust merges it into `line.translation` and emits
	// `lyrics-updated`, which LyricsView already refetches on.
	//
	// Styled like the footer's other toggles: the state is the colour, nothing moves or resizes
	// (docs/UI-PERFORMANCE.md). The loader is LimusicLoader, which paints without a transform.
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import { AiMagicIcon } from '@hugeicons/core-free-icons';
	import LimusicLoader from '$lib/components/LimusicLoader.svelte';
	import type { Lyrics, LyricsTrack } from '$lib/api';
	import { toast } from '$lib/player.svelte';
	import { currentLocale, LOCALES } from '$lib/i18n.svelte';
	import * as ai from './ai';
	import { aiState, loadAiConfig } from './ai-state.svelte';
	import { openForkSettings } from './nav';
	import { ft } from './i18n';

	let { track, lyrics }: { track: LyricsTrack; lyrics: Lyrics | null } = $props();

	loadAiConfig();

	let st = $state<ai.AiTranslationState | null>(null);
	let starting = $state(false);

	const enabled = $derived(aiState.config?.enabled === true);
	/** Nothing to translate on an instrumental or a lyric with no words. */
	const hasText = $derived(!!lyrics && !lyrics.instrumental && lyrics.lines.some((l) => l.text.trim() !== ''));
	const phase = $derived<ai.AiTranslationPhase>(
		st && st.state !== 'idle' ? st.state : starting ? 'queued' : 'idle'
	);
	const busy = $derived(phase === 'queued' || phase === 'translating');

	const target = $derived.by(() => {
		const id = aiState.config?.targetLang || currentLocale.id;
		return LOCALES.find((l) => l.id === id)?.nativeLabel ?? id;
	});

	const tone = $derived.by(() => {
		if (phase === 'error') return 'text-destructive';
		if (phase === 'done' || phase === 'cached' || busy) return 'text-primary';
		if (phase === 'same_language') return 'text-muted-foreground/50 hover:text-foreground';
		return 'hover:text-foreground';
	});

	const label = $derived.by(() => {
		switch (phase) {
			case 'queued':
				return ft('lyrics.queued');
			case 'translating':
				return ft('lyrics.translating');
			case 'done':
			case 'cached': {
				const model = st?.model ?? '?';
				const what = st?.origin === 'shared' ? ft('lyrics.done_shared', { model }) : ft('lyrics.done', { model });
				return `${what} ${ft('lyrics.settings_hint')}`;
			}
			case 'same_language':
				return `${ft('lyrics.same_language', { language: target })} ${ft('lyrics.settings_hint')}`;
			case 'error':
				return `${ft('lyrics.error', { error: st?.error ?? ft('login.unknown') })} ${ft('lyrics.retry')}`;
			default:
				return ft('lyrics.translate');
		}
	});

	// One listener for this footer; events for other songs are ignored.
	$effect(() => {
		const sub = ai.onAiTranslation((s) => {
			if (s.videoId === track.videoId) st = s;
		});
		return () => void sub.then((u) => u());
	});

	// Where this song stands, whenever the song changes or AI is switched on.
	$effect(() => {
		const id = track.videoId;
		if (!enabled) return;
		let live = true;
		st = null;
		ai.aiTranslationState(id)
			.then((s) => {
				if (live && s.videoId === id) st = s;
			})
			.catch((e) => console.warn('ai_translation_state', e));
		return () => {
			live = false;
		};
	});

	async function translate() {
		st = null;
		starting = true;
		try {
			await ai.aiTranslateNow(track);
		} catch (e) {
			toast.info(ft('lyrics.error', { error: String(e) }), {
				label: ft('lyrics.open_settings'),
				run: () => openForkSettings('ai')
			});
		} finally {
			starting = false;
		}
	}

	function onclick() {
		if (busy) return;
		if (phase === 'idle' || phase === 'error') translate();
		else openForkSettings('ai');
	}
</script>

{#if enabled && hasText}
	<button
		type="button"
		{onclick}
		aria-busy={busy}
		aria-label={label}
		title={label}
		class="flex shrink-0 items-center rounded-full px-2 py-0.5 transition-colors hover:bg-foreground/10 {busy
			? 'cursor-default'
			: 'cursor-pointer'} {tone}"
	>
		{#if busy}
			<LimusicLoader class="size-3.5 text-current" />
		{:else}
			<HugeiconsIcon icon={AiMagicIcon} class="h-3.5 w-3.5" />
		{/if}
	</button>
{/if}

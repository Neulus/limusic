<script lang="ts">
	// The lyrics footer's AI translation control (fork). Shows where this song's AI translation is
	// (queued, translating, done, failed) from `ai_translation_state` and `ai-translation` events,
	// translates on demand when `auto` is off or the last attempt failed, and lets the user force a
	// fresh machine translation (bypassing caches, same-language detection, and built-in provider
	// translations). The translation itself shows through the footer's Translation switch: Rust
	// merges it into `line.translation` and emits `lyrics-updated`, which LyricsView refetches on.
	//
	// Styled like the footer's other toggles: the state is the colour, nothing moves or resizes
	// (docs/UI-PERFORMANCE.md). The loader is LimusicLoader, which paints without a transform.
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import { AiMagicIcon, RefreshIcon, Settings02Icon } from '@hugeicons/core-free-icons';
	import * as Popover from '$lib/components/ui/popover';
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
	let menuOpen = $state(false);
	let lastForce = $state(false);

	const enabled = $derived(aiState.config?.enabled === true);
	/** Nothing to translate on an instrumental or a lyric with no words. */
	const hasText = $derived(!!lyrics && !lyrics.instrumental && lyrics.lines.some((l) => l.text.trim() !== ''));
	const hasTranslation = $derived(!!lyrics?.lines.some((l) => !!l.translation));
	const phase = $derived<ai.AiTranslationPhase>(
		st && st.state !== 'idle' ? st.state : starting ? 'queued' : 'idle'
	);
	const busy = $derived(phase === 'queued' || phase === 'translating');
	const hasMenu = $derived(phase === 'done' || phase === 'cached' || phase === 'same_language');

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

	const statusText = $derived.by(() => {
		switch (phase) {
			case 'done':
			case 'cached': {
				const model = st?.model ?? '?';
				return st?.origin === 'shared' ? ft('lyrics.done_shared', { model }) : ft('lyrics.done', { model });
			}
			case 'same_language':
				return ft('lyrics.same_language', { language: target });
			default:
				return '';
		}
	});

	const label = $derived.by(() => {
		switch (phase) {
			case 'queued':
				return ft('lyrics.queued');
			case 'translating':
				return ft('lyrics.translating');
			case 'done':
			case 'cached':
			case 'same_language':
				return `${statusText} ${ft('lyrics.settings_hint')}`;
			case 'error':
				return `${ft('lyrics.error', { error: st?.error ?? ft('login.unknown') })} ${ft('lyrics.retry')}`;
			default:
				return hasTranslation ? ft('lyrics.force_replace_hint') : ft('lyrics.translate');
		}
	});

	// One listener for this footer; events for other songs are ignored.
	$effect(() => {
		const sub = ai.onAiTranslation((s) => {
			if (s.videoId === track.videoId) st = s;
		});
		return () => void sub.then((u) => u());
	});

	// Close the popover whenever a translation starts running.
	$effect(() => {
		if (busy) menuOpen = false;
	});

	// Where this song stands, whenever the song changes or AI is switched on.
	$effect(() => {
		const id = track.videoId;
		menuOpen = false;
		lastForce = false;
		starting = false;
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

	async function translate(force: boolean) {
		if (busy) return;
		const vid = track.videoId;
		menuOpen = false;
		lastForce = force;
		st = null;
		starting = true;
		try {
			await ai.aiTranslateNow(track, force);
		} catch (e) {
			toast.info(ft('lyrics.error', { error: String(e) }), {
				label: ft('lyrics.open_settings'),
				run: () => openForkSettings('ai')
			});
		} finally {
			if (track.videoId === vid) starting = false;
		}
	}

	function onclick() {
		if (busy) return;
		if (phase === 'idle') translate(hasTranslation);
		else if (phase === 'error') translate(lastForce);
	}
</script>

{#if enabled && hasText}
	{#if hasMenu}
		<Popover.Root bind:open={menuOpen}>
			<Popover.Trigger
				aria-label={label}
				title={label}
				class="flex shrink-0 cursor-pointer items-center rounded-full px-2 py-0.5 transition-colors hover:bg-foreground/10 data-[state=open]:bg-foreground/10 {tone}"
			>
				<HugeiconsIcon icon={AiMagicIcon} class="h-3.5 w-3.5" />
			</Popover.Trigger>
			<Popover.Content side="top" align="end" sideOffset={8} class="w-64 gap-0 p-1.5">
				<p class="px-2.5 py-1.5 text-xs leading-snug text-muted-foreground">{statusText}</p>
				<div class="my-1 h-px bg-border/60"></div>
				<button
					type="button"
					disabled={busy}
					onclick={() => translate(true)}
					title={ft('lyrics.force_translate_hint')}
					class="flex w-full cursor-pointer items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs font-medium text-foreground transition-colors hover:bg-accent hover:text-accent-foreground disabled:pointer-events-none disabled:opacity-50"
				>
					<HugeiconsIcon icon={RefreshIcon} class="h-3.5 w-3.5 shrink-0" />
					<span>{ft('lyrics.force_translate')}</span>
				</button>
				<button
					type="button"
					onclick={() => {
						menuOpen = false;
						openForkSettings('ai');
					}}
					class="flex w-full cursor-pointer items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-accent-foreground"
				>
					<HugeiconsIcon icon={Settings02Icon} class="h-3.5 w-3.5 shrink-0" />
					<span>{ft('lyrics.open_settings')}</span>
				</button>
			</Popover.Content>
		</Popover.Root>
	{:else}
		<button
			type="button"
			{onclick}
			disabled={busy}
			aria-busy={busy}
			aria-label={label}
			title={label}
			class="flex shrink-0 items-center rounded-full px-2 py-0.5 transition-colors hover:bg-foreground/10 disabled:pointer-events-none {busy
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
{/if}

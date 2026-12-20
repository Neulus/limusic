<script lang="ts">
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import { AudioWave01Icon, Settings02Icon } from '@hugeicons/core-free-icons';
	import { Button } from '$lib/components/ui/button';
	import LimusicLoader from '$lib/components/LimusicLoader.svelte';
	import type { Lyrics } from '$lib/api';
	import * as align from './align';
	import { alignState, loadAlign } from './align-state.svelte';
	import { openForkSettings } from './nav';
	import { ft, type ForkKey } from './i18n';

	let { videoId, lyrics, onclose }: { videoId: string; lyrics: Lyrics; onclose: () => void } = $props();

	if (!alignState.config) void loadAlign();

	let st = $state<align.AlignSongState | null>(null);

	const cfg = $derived(alignState.config);
	const active = $derived(!!cfg && cfg.model !== '' && (cfg.mode !== 'off' || cfg.pickSource));
	const job = $derived(active && alignState.status?.job?.videoId === videoId ? alignState.status.job : null);
	const busy = $derived(!!job || !!st?.busy);
	const error = $derived(!busy && st?.error ? st.error : null);
	const status = $derived.by(() => {
		if (!active) return ft('align.mode_off');
		if (job) {
			const stage = ft(`align.stage_${job.stage}` as ForkKey);
			return job.stage === 'encode'
				? ft('align.job_line', { stage, percent: Math.round(job.progress * 100) })
				: stage;
		}
		if (busy) return ft('align.sync.queued');
		if (error) return ft('align.sync.error', { error });
		if (st?.timedLines) return ft('align.sync.timed', { timed: st.timedLines, lines: st.lines });
		return st && cfg?.mode !== 'off' ? ft('align.sync.untimed') : null;
	});

	const pickText = $derived(
		!busy && !error && st?.pick
			? ft(`align.sync.pick_${st.pick.verdict}` as ForkKey, {
					shown: st.pick.shown,
					chosen: st.pick.chosen ?? ''
				})
			: null
	);

	// Subscribe only while the picker is open. A newer event supersedes the initial read.
	$effect(() => {
		st = null;
		if (!active) return;
		const id = videoId;
		let live = true;
		let received = false;
		const sub = align.onAlignSong((s) => {
			if (live && s.videoId === id) {
				received = true;
				st = s;
			}
		});
		// A source change can change how many lines have model timing.
		void lyrics;
		align
			.alignSongState(id)
			.then((s) => {
				if (live && !received && s.videoId === id) st = s;
			})
			.catch((e) => console.warn('align_song_state', e));
		return () => {
			live = false;
			void sub.then((unlisten) => unlisten());
		};
	});

	async function retry() {
		if (!st) return;
		const song = st;
		st = { ...song, error: null, busy: true };
		try {
			await align.alignRetry(song.videoId);
		} catch (e) {
			if (videoId === song.videoId) st = { ...song, error: String(e) };
		}
	}
</script>

{#if cfg}
	<div class="flex shrink-0 items-center gap-3 border-t px-4 py-2.5">
		{#if busy}
			<LimusicLoader class="size-4 shrink-0 text-primary" />
		{:else}
			<HugeiconsIcon icon={AudioWave01Icon} class="size-4 shrink-0 {st?.timedLines ? 'text-primary' : 'text-muted-foreground'}" />
		{/if}
		<div class="min-w-0 flex-1">
			<p class="text-sm font-medium">{ft('align.sync.label')}</p>
			<div class="text-xs leading-snug text-muted-foreground" role="status">
				{#if status}
					<p class="truncate tabular-nums" class:text-destructive={!!error} title={status}>{status}</p>
				{/if}
				{#if pickText}
					<p class="truncate" title={pickText}>{pickText}</p>
				{/if}
			</div>
		</div>
		{#if error}
			<Button size="sm" variant="outline" onclick={retry}>{ft('align.sync.retry')}</Button>
		{/if}
		<Button
			variant="ghost"
			size="icon-sm"
			class="-mr-1.5 shrink-0 text-muted-foreground"
			aria-label={ft('align.sync.settings')}
			title={ft('align.sync.settings')}
			onclick={() => {
				onclose();
				openForkSettings('align');
			}}
		>
			<HugeiconsIcon icon={Settings02Icon} class="size-4" />
		</Button>
	</div>
{/if}

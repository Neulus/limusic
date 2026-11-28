<script lang="ts">
	// Fork: compact sidebar activity pill when downloads are running or queued (mirrors the
	// Spotify import pill in Sidebar.svelte).
	import { goto } from '$app/navigation';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import { Download01Icon } from '@hugeicons/core-free-icons';
	import { downloadsState } from './downloads-state.svelte';
	import { ft } from './i18n';

	let { collapsed = false }: { collapsed?: boolean } = $props();

	const snap = $derived(downloadsState.snapshot);
	const remaining = $derived(snap.activeCount + snap.queuedCount);
	const label = $derived(
		snap.paused
			? ft('downloads.sidebar_paused', { count: remaining })
			: ft('downloads.sidebar_downloading', { count: remaining })
	);
	const avgPct = $derived.by(() => {
		const entries = Object.values(snap.active).filter(
			(a) => a.phase === 'downloading' && a.totalBytes && a.totalBytes > 0
		);
		if (!entries.length) return null;
		const sum = entries.reduce((acc, a) => acc + a.bytesDownloaded / a.totalBytes!, 0);
		return Math.min(1, sum / entries.length);
	});
</script>

{#if remaining > 0}
	<button
		type="button"
		onclick={() => goto('/library?tab=downloads')}
		title={label}
		class="mt-2 flex cursor-pointer items-center justify-center gap-2.5 rounded-lg border border-primary/25 bg-primary/10 px-2.5 py-2 text-left text-xs font-medium text-primary transition hover:bg-primary/15 {collapsed
			? ''
			: 'lg:justify-start'}"
	>
		<HugeiconsIcon
			icon={Download01Icon}
			class="h-4 w-4 shrink-0 {snap.paused ? 'opacity-60' : 'animate-pulse'}"
		/>
		<span class="hidden min-w-0 flex-1 {collapsed ? '' : 'lg:block'}">
			<span class="block truncate">{label}</span>
			{#if avgPct !== null}
				<span class="mt-1 block h-1 w-full overflow-hidden rounded-full bg-primary/20">
					<span class="block h-full rounded-full bg-primary" style="width:{Math.round(avgPct * 100)}%"></span>
				</span>
			{/if}
		</span>
	</button>
{/if}

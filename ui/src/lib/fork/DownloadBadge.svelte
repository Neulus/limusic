<script lang="ts">
	// Fork: subtle download status badge shown on TrackRow when a song is downloaded or in flight.
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import { CheckmarkCircle02Icon, Download01Icon } from '@hugeicons/core-free-icons';
	import { downloadProgressOf, downloadStatusOf } from './downloads-state.svelte';
	import { ft } from './i18n';

	let { videoId }: { videoId: string } = $props();

	const status = $derived(downloadStatusOf(videoId));
	const prog = $derived(downloadProgressOf(videoId));
	const pct = $derived(
		prog?.phase === 'downloading' && prog.totalBytes && prog.totalBytes > 0
			? Math.min(100, Math.round((prog.bytesDownloaded / prog.totalBytes) * 100))
			: null
	);
</script>

{#if status === 'completed'}
	<span
		class="shrink-0 text-primary"
		title={ft('downloads.action_downloaded')}
		aria-label={ft('downloads.action_downloaded')}
	>
		<HugeiconsIcon icon={CheckmarkCircle02Icon} class="h-3.5 w-3.5" />
	</span>
{:else if status === 'downloading' || status === 'queued'}
	<span
		class="inline-flex shrink-0 items-center gap-0.5 text-[10px] tabular-nums text-primary"
		title={status === 'queued' ? ft('downloads.action_queued') : ft('downloads.action_downloading')}
	>
		<HugeiconsIcon
			icon={Download01Icon}
			class="h-3.5 w-3.5 {status === 'downloading' ? 'animate-pulse' : 'opacity-60'}"
		/>
		{#if pct !== null}<span>{pct}%</span>{/if}
	</span>
{/if}

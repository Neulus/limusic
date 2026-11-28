<script lang="ts">
	// Fork: download menu items embedded cleanly inside TrackMenu.svelte.
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import {
		Cancel01Icon,
		Delete02Icon,
		Download01Icon,
		FolderOpenIcon,
		RefreshIcon
	} from '@hugeicons/core-free-icons';
	import type { SongItem } from '$lib/api';
	import {
		cancelDownload,
		downloadRecordOf,
		downloadSong,
		removeDownload,
		retryDownload,
		revealDownload
	} from './downloads-state.svelte';
	import { ft } from './i18n';

	let {
		song,
		onDone
	}: {
		song: SongItem;
		onDone: () => void;
	} = $props();

	const rec = $derived(downloadRecordOf(song.video_id));

	function exec(e: MouseEvent, fn: () => void) {
		e.stopPropagation();
		onDone();
		fn();
	}
</script>

{#if rec?.status === 'completed'}
	<button
		class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent/10"
		onclick={(e) => exec(e, () => revealDownload(rec.filePath))}
	>
		<HugeiconsIcon icon={FolderOpenIcon} class="h-4 w-4" />
		{ft('downloads.action_reveal')}
	</button>
	<button
		class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm text-destructive hover:bg-destructive/10"
		onclick={(e) => exec(e, () => removeDownload(song.video_id, true))}
	>
		<HugeiconsIcon icon={Delete02Icon} class="h-4 w-4" />
		{ft('downloads.action_delete')}
	</button>
{:else if rec?.status === 'downloading' || rec?.status === 'queued'}
	<button
		class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent/10"
		onclick={(e) => exec(e, () => cancelDownload(song.video_id))}
	>
		<HugeiconsIcon icon={Cancel01Icon} class="h-4 w-4" />
		{ft('downloads.action_cancel')}
	</button>
{:else if rec?.status === 'failed' || rec?.status === 'cancelled'}
	<button
		class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent/10"
		onclick={(e) => exec(e, () => retryDownload(song.video_id))}
	>
		<HugeiconsIcon icon={RefreshIcon} class="h-4 w-4" />
		{ft('downloads.action_retry')}
	</button>
{:else}
	<button
		class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent/10"
		onclick={(e) => exec(e, () => downloadSong(song))}
	>
		<HugeiconsIcon icon={Download01Icon} class="h-4 w-4" />
		{ft('downloads.action_download')}
	</button>
{/if}

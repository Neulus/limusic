<script lang="ts">
	// Fork: Library ▸ Downloads tab — active download queue with live progress bars, failed
	// retries, and a searchable offline-ready list of completed downloaded songs.
	import { onMount } from 'svelte';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import {
		Cancel01Icon,
		Delete02Icon,
		Download01Icon,
		FolderOpenIcon,
		PauseIcon,
		PlayIcon,
		RefreshIcon,
		Settings01Icon,
		ShuffleIcon
	} from '@hugeicons/core-free-icons';
	import { Button } from '$lib/components/ui/button';
	import TrackFilter from '$lib/components/TrackFilter.svelte';
	import TrackRow from '$lib/components/TrackRow.svelte';
	import * as api from '$lib/api';
	import { openAddToPlaylist, openPlayer, playback } from '$lib/player.svelte';
	import { thumb } from '$lib/thumb';
	import { t } from '$lib/i18n.svelte';
	import * as dl from './downloads';
	import {
		cancelDownload,
		downloadsState,
		formatBytes,
		loadDownloadsConfig,
		openDownloadsFolder,
		refreshDownloads,
		removeDownload,
		retryDownload,
		revealDownload
	} from './downloads-state.svelte';
	import { openForkSettings } from './nav';
	import { ft } from './i18n';

	onMount(() => {
		loadDownloadsConfig();
		refreshDownloads();
	});

	let query = $state('');
	const q = $derived(query.trim().toLowerCase());
	const snap = $derived(downloadsState.snapshot);
	const nowId = $derived(playback.now?.videoId);

	const activeItems = $derived(
		snap.items.filter((i) => i.status === 'downloading' || i.status === 'queued')
	);
	const failedItems = $derived(
		snap.items.filter((i) => i.status === 'failed' || i.status === 'cancelled')
	);
	const completedItems = $derived(snap.items.filter((i) => i.status === 'completed'));
	const filteredCompleted = $derived(
		q
			? completedItems.filter(
					(i) =>
						i.title.toLowerCase().includes(q) ||
						i.artists.toLowerCase().includes(q) ||
						(i.album ?? '').toLowerCase().includes(q)
				)
			: completedItems
	);
	const completedSongs = $derived(filteredCompleted.map((r) => r.song));

	function phaseLabel(rec: dl.DownloadRecord): string {
		if (rec.status === 'queued') return ft('downloads.phase_queued');
		const p = snap.active[rec.videoId];
		if (!p) return ft('downloads.phase_resolving');
		switch (p.phase) {
			case 'resolving':
				return ft('downloads.phase_resolving');
			case 'converting':
				return ft('downloads.phase_converting');
			case 'tagging':
				return ft('downloads.phase_tagging');
			default: {
				const pct =
					p.totalBytes && p.totalBytes > 0
						? Math.min(100, Math.round((p.bytesDownloaded / p.totalBytes) * 100))
						: null;
				const speed = p.speedBps > 0 ? ` · ${formatBytes(p.speedBps)}/s` : '';
				if (pct !== null) {
					return `${pct}% · ${formatBytes(p.bytesDownloaded)} / ${formatBytes(p.totalBytes!)}${speed}`;
				}
				return `${ft('downloads.phase_downloading')} · ${formatBytes(p.bytesDownloaded)}${speed}`;
			}
		}
	}

	function pctOf(rec: dl.DownloadRecord): number | null {
		const p = snap.active[rec.videoId];
		if (!p || p.phase !== 'downloading' || !p.totalBytes || p.totalBytes <= 0) return null;
		return Math.min(100, Math.round((p.bytesDownloaded / p.totalBytes) * 100));
	}

	function playAll(shuffle: boolean) {
		if (!completedSongs.length) return;
		openPlayer();
		api.playPlaylist(completedSongs, null, undefined, ft('downloads.library_tab'), shuffle);
	}
</script>

<div class="flex flex-col gap-5">
	<!-- Summary bar -->
	<div class="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card/40 p-4">
		<div class="min-w-0">
			<div class="flex items-center gap-2 font-medium">
				<HugeiconsIcon icon={Download01Icon} class="h-4 w-4 text-primary" />
				<span>
					{ft('downloads.storage_summary', {
						count: snap.completedCount,
						size: formatBytes(snap.totalBytes)
					})}
				</span>
			</div>
			{#if downloadsState.resolvedDir}
				<p
					class="mt-0.5 truncate font-mono text-xs text-muted-foreground"
					title={downloadsState.resolvedDir}
				>
					{downloadsState.resolvedDir}
				</p>
			{/if}
		</div>
		<div class="flex flex-wrap items-center gap-2">
			{#if activeItems.length > 0 || snap.paused}
				<Button
					variant="outline"
					size="sm"
					class="gap-1.5"
					onclick={() => dl.downloadsSetPaused(!snap.paused)}
				>
					<HugeiconsIcon
						icon={PauseIcon}
						altIcon={PlayIcon}
						showAlt={snap.paused}
						class="h-4 w-4"
					/>
					{snap.paused ? ft('downloads.resume_queue') : ft('downloads.pause_queue')}
				</Button>
			{/if}
			{#if failedItems.length > 0}
				<Button
					variant="outline"
					size="sm"
					class="gap-1.5"
					onclick={() => dl.downloadsRetryAllFailed()}
				>
					<HugeiconsIcon icon={RefreshIcon} class="h-4 w-4" />
					{ft('downloads.retry_all_failed', { count: failedItems.length })}
				</Button>
			{/if}
			<Button variant="outline" size="sm" class="gap-1.5" onclick={() => openDownloadsFolder()}>
				<HugeiconsIcon icon={FolderOpenIcon} class="h-4 w-4" />
				{ft('downloads.folder_open')}
			</Button>
			<Button
				variant="outline"
				size="sm"
				class="gap-1.5"
				onclick={() => openForkSettings('downloads')}
			>
				<HugeiconsIcon icon={Settings01Icon} class="h-4 w-4" />
				{ft('downloads.open_settings')}
			</Button>
		</div>
	</div>

	<!-- Active & queued downloads -->
	{#if activeItems.length > 0}
		<section class="flex flex-col gap-2">
			<h2 class="px-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
				{ft('downloads.active_heading', { count: activeItems.length })}
			</h2>
			<div class="divide-y divide-border/60 overflow-hidden rounded-xl border bg-card">
				{#each activeItems as rec (rec.videoId)}
					{@const pct = pctOf(rec)}
					<div class="flex items-center gap-3 px-4 py-3">
						{#if rec.thumbnail}
							<img
								src={thumb(rec.thumbnail, 96)}
								alt=""
								class="h-10 w-10 shrink-0 rounded-md object-cover"
							/>
						{/if}
						<div class="min-w-0 flex-1">
							<div class="flex items-center gap-2">
								<span class="truncate text-sm font-medium">{rec.title}</span>
								{#if rec.autoDownloaded}
									<span class="shrink-0 rounded-full bg-primary/10 px-1.5 py-0.5 text-[10px] font-medium text-primary">
										{ft('downloads.badge_auto')}
									</span>
								{/if}
							</div>
							<p class="truncate text-xs text-muted-foreground">
								{rec.artists} · {phaseLabel(rec)}
							</p>
							<div class="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-muted">
								{#if pct !== null}
									<div
										class="h-full rounded-full bg-primary transition-[width] duration-200"
										style="width:{pct}%"
									></div>
								{:else if rec.status === 'downloading'}
									<div class="h-full w-1/3 animate-pulse rounded-full bg-primary/70"></div>
								{/if}
							</div>
						</div>
						<Button
							size="icon-sm"
							variant="ghost"
							title={ft('downloads.action_cancel')}
							aria-label={ft('downloads.action_cancel')}
							onclick={() => cancelDownload(rec.videoId)}
						>
							<HugeiconsIcon icon={Cancel01Icon} class="h-4 w-4" />
						</Button>
					</div>
				{/each}
			</div>
		</section>
	{/if}

	<!-- Failed / cancelled -->
	{#if failedItems.length > 0}
		<section class="flex flex-col gap-2">
			<div class="flex items-center justify-between px-1">
				<h2 class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
					{ft('downloads.failed_heading', { count: failedItems.length })}
				</h2>
				<Button size="xs" variant="ghost" onclick={() => dl.downloadsClearFailed()}>
					{ft('downloads.clear_failed')}
				</Button>
			</div>
			<div class="divide-y divide-border/60 overflow-hidden rounded-xl border bg-card">
				{#each failedItems as rec (rec.videoId)}
					<div class="flex items-center gap-3 px-4 py-2.5">
						<div class="min-w-0 flex-1">
							<p class="truncate text-sm font-medium">{rec.title}</p>
							<p class="truncate text-xs text-destructive">
								{rec.artists}{rec.error ? ` · ${rec.error}` : ''}
							</p>
						</div>
						<div class="flex shrink-0 items-center gap-1">
							<Button
								size="xs"
								variant="outline"
								onclick={() => retryDownload(rec.videoId)}
							>
								<HugeiconsIcon icon={RefreshIcon} size={13} />
								{ft('downloads.action_retry')}
							</Button>
							<Button
								size="icon-sm"
								variant="ghost"
								title={ft('downloads.action_remove_record')}
								onclick={() => removeDownload(rec.videoId, false)}
							>
								<HugeiconsIcon icon={Cancel01Icon} class="h-4 w-4" />
							</Button>
						</div>
					</div>
				{/each}
			</div>
		</section>
	{/if}

	<!-- Completed songs -->
	{#if completedItems.length > 0}
		<section class="flex flex-col gap-3">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<div class="flex items-center gap-2">
					<Button
						size="sm"
						class="gap-2 rounded-full"
						disabled={!completedSongs.length}
						onclick={() => playAll(false)}
					>
						<HugeiconsIcon icon={PlayIcon} class="h-4 w-4" />
						{t('common.play_all')}
					</Button>
					<Button
						size="sm"
						variant="outline"
						class="gap-2 rounded-full"
						disabled={!completedSongs.length}
						onclick={() => playAll(true)}
					>
						<HugeiconsIcon icon={ShuffleIcon} class="h-4 w-4" />
						{t('common.shuffle')}
					</Button>
					<span class="ml-1 text-xs text-muted-foreground">
						{ft('downloads.completed_heading', { count: filteredCompleted.length })}
					</span>
				</div>
				<TrackFilter bind:value={query} placeholder={t('common.search_your_music')} />
			</div>

			<div class="content-in">
				{#each filteredCompleted as rec, i (rec.videoId)}
					<TrackRow
						song={rec.song}
						index={i}
						lazy
						active={rec.videoId === nowId}
						onplay={() => {
							openPlayer();
							api.playPlaylist(completedSongs, i, undefined, ft('downloads.library_tab'));
						}}
						onAdd={() => openAddToPlaylist(rec.song)}
					>
						{#snippet trailing()}
							<span
								class="hidden shrink-0 rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] uppercase text-muted-foreground sm:inline"
								title={rec.filePath}
							>
								{rec.format} · {formatBytes(rec.fileSize)}
							</span>
							<button
								type="button"
								class="cursor-pointer rounded-md p-1.5 text-muted-foreground hover:bg-accent/20 hover:text-foreground"
								title={ft('downloads.action_reveal')}
								aria-label={ft('downloads.action_reveal')}
								onclick={(e) => {
									e.stopPropagation();
									revealDownload(rec.filePath);
								}}
							>
								<HugeiconsIcon icon={FolderOpenIcon} class="h-4 w-4" />
							</button>
							<button
								type="button"
								class="cursor-pointer rounded-md p-1.5 text-muted-foreground hover:bg-destructive/15 hover:text-destructive"
								title={ft('downloads.action_delete')}
								aria-label={ft('downloads.action_delete')}
								onclick={(e) => {
									e.stopPropagation();
									removeDownload(rec.videoId, true);
								}}
							>
								<HugeiconsIcon icon={Delete02Icon} class="h-4 w-4" />
							</button>
						{/snippet}
					</TrackRow>
				{/each}
			</div>
		</section>
	{:else if activeItems.length === 0 && failedItems.length === 0}
		<div class="flex flex-col items-center justify-center rounded-xl border border-dashed px-6 py-12 text-center">
			<HugeiconsIcon icon={Download01Icon} class="mb-3 h-8 w-8 text-muted-foreground/50" />
			<p class="text-sm font-medium">{ft('downloads.empty_title')}</p>
			<p class="mt-1 max-w-md text-xs text-muted-foreground">{ft('downloads.empty_hint')}</p>
			<Button
				size="sm"
				variant="outline"
				class="mt-4 gap-1.5"
				onclick={() => openForkSettings('downloads')}
			>
				<HugeiconsIcon icon={Settings01Icon} class="h-4 w-4" />
				{ft('downloads.open_settings')}
			</Button>
		</div>
	{/if}
</div>

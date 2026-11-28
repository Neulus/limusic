<script lang="ts">
	// Fork: Settings ▸ Downloads tab. Configures storage location, folder/filename templates,
	// audio format & quality, granular metadata tags & sidecar files, auto-download triggers,
	// watched playlists, and storage maintenance.
	import { onMount, type Snippet } from 'svelte';
	import { open } from '@tauri-apps/plugin-dialog';
	import { goto } from '$app/navigation';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import {
		CheckmarkCircle02Icon,
		Alert02Icon,
		Delete02Icon,
		Folder01Icon,
		FolderOpenIcon,
		RefreshIcon
	} from '@hugeicons/core-free-icons';
	import { Button } from '$lib/components/ui/button';
	import { Checkbox } from '$lib/components/ui/checkbox';
	import { Input } from '$lib/components/ui/input';
	import { Switch } from '$lib/components/ui/switch';
	import * as Select from '$lib/components/ui/select';
	import { toast, ui } from '$lib/player.svelte';
	import * as dl from './downloads';
	import {
		downloadsState,
		formatBytes,
		loadDownloadsConfig,
		openDownloadsFolder,
		probeFfmpeg,
		refreshDownloads,
		saveDownloadsConfig
	} from './downloads-state.svelte';
	import { ft, type ForkKey } from './i18n';

	const GROUP = 'mb-7 last:mb-1';
	const LABEL =
		'mb-2 px-1 text-[11px] font-semibold uppercase tracking-[0.08em] text-muted-foreground';
	const CARD = 'divide-y divide-border/60 overflow-hidden rounded-xl border bg-card';

	const cfg = $derived(downloadsState.config);
	const snap = $derived(downloadsState.snapshot);

	const TOKENS = [
		'{artist}',
		'{album_artist}',
		'{album}',
		'{track_num}',
		'{title}',
		'{year}',
		'{disc_num}',
		'{playlist}',
		'{artists}',
		'{video_id}'
	];

	const PRESETS: { value: dl.PathPreset; label: ForkKey }[] = [
		{ value: 'artist_album', label: 'downloads.preset_artist_album' },
		{ value: 'flat', label: 'downloads.preset_flat' },
		{ value: 'artist_title', label: 'downloads.preset_artist_title' },
		{ value: 'album_artist_album', label: 'downloads.preset_album_artist_album' },
		{ value: 'playlist', label: 'downloads.preset_playlist' },
		{ value: 'custom', label: 'downloads.preset_custom' }
	];

	const FORMATS: { value: dl.AudioFormat; label: ForkKey }[] = [
		{ value: 'm4a', label: 'downloads.format_m4a' },
		{ value: 'best_original', label: 'downloads.format_best_original' },
		{ value: 'opus', label: 'downloads.format_opus' },
		{ value: 'mp3', label: 'downloads.format_mp3' },
		{ value: 'flac', label: 'downloads.format_flac' }
	];

	const QUALITIES: { value: dl.DownloadQuality; label: ForkKey }[] = [
		{ value: 'best', label: 'downloads.quality_best' },
		{ value: 'medium', label: 'downloads.quality_medium' },
		{ value: 'low', label: 'downloads.quality_low' }
	];

	const CONFLICTS: { value: dl.ConflictPolicy; label: ForkKey }[] = [
		{ value: 'skip', label: 'downloads.conflict_skip' },
		{ value: 'overwrite', label: 'downloads.conflict_overwrite' },
		{ value: 'rename', label: 'downloads.conflict_rename' }
	];

	const MP3_BITRATES = [
		{ value: '320', label: '320 kbps' },
		{ value: '256', label: '256 kbps' },
		{ value: '192', label: '192 kbps' },
		{ value: '128', label: '128 kbps' }
	];

	const COVER_SIZES: { value: string; label: ForkKey }[] = [
		{ value: '600', label: 'downloads.cover_600' },
		{ value: '1000', label: 'downloads.cover_1000' },
		{ value: '0', label: 'downloads.cover_max' }
	];

	const MIN_SECS = [
		{ value: '0', label: () => ft('downloads.auto_immediate') },
		{ value: '5', label: () => ft('downloads.auto_secs', { secs: 5 }) },
		{ value: '15', label: () => ft('downloads.auto_secs', { secs: 15 }) },
		{ value: '30', label: () => ft('downloads.auto_secs', { secs: 30 }) },
		{ value: '60', label: () => ft('downloads.auto_secs', { secs: 60 }) }
	];

	const STORAGE_CAPS = [
		{ value: '0', label: () => ft('downloads.max_storage_unlimited') },
		{ value: '1024', label: () => '1 GB' },
		{ value: '2048', label: () => '2 GB' },
		{ value: '5120', label: () => '5 GB' },
		{ value: '10240', label: () => '10 GB' },
		{ value: '25600', label: () => '25 GB' },
		{ value: '51200', label: () => '50 GB' }
	];

	const TAG_FIELDS: { key: keyof dl.MetadataConfig; label: ForkKey }[] = [
		{ key: 'saveTitle', label: 'downloads.field_title' },
		{ key: 'saveArtist', label: 'downloads.field_artist' },
		{ key: 'saveAlbum', label: 'downloads.field_album' },
		{ key: 'saveAlbumArtist', label: 'downloads.field_album_artist' },
		{ key: 'saveTrackNumber', label: 'downloads.field_track_number' },
		{ key: 'saveDiscNumber', label: 'downloads.field_disc_number' },
		{ key: 'saveYear', label: 'downloads.field_year' },
		{ key: 'saveGenre', label: 'downloads.field_genre' },
		{ key: 'saveComment', label: 'downloads.field_comment' },
		{ key: 'saveSourceUrl', label: 'downloads.field_source_url' },
		{ key: 'embedCoverArt', label: 'downloads.field_cover_art' },
		{ key: 'embedLyrics', label: 'downloads.field_lyrics' }
	];

	let templateInput = $state('');
	let ffmpegInput = $state('');
	let commentInput = $state('');
	let previewPath = $state('');
	let checkingFfmpeg = $state(false);
	let syncingWatched = $state(false);
	let verifying = $state(false);
	let confirmDeleteAll = $state(false);
	let confirmTimer: ReturnType<typeof setTimeout> | null = null;

	async function save(patch: Partial<dl.DownloadConfig>) {
		try {
			await saveDownloadsConfig(patch);
			if (downloadsState.config) {
				templateInput = downloadsState.config.pathTemplate;
				refreshPreview(downloadsState.config);
			}
		} catch (e) {
			toast.error(String(e));
		}
	}

	async function saveMeta(patch: Partial<dl.MetadataConfig>) {
		if (!cfg) return;
		await save({ metadata: { ...$state.snapshot(cfg.metadata), ...patch } });
	}

	async function saveAuto(patch: Partial<dl.AutoDownloadConfig>) {
		if (!cfg) return;
		await save({ autoDownload: { ...$state.snapshot(cfg.autoDownload), ...patch } });
	}

	async function refreshPreview(c: dl.DownloadConfig) {
		try {
			previewPath = await dl.downloadsPreviewPath($state.snapshot(c));
		} catch {
			previewPath = '';
		}
	}

	async function pickFolder() {
		const picked = await open({
			directory: true,
			multiple: false,
			title: ft('downloads.folder_pick_dialog')
		});
		if (typeof picked === 'string') {
			await save({ downloadDir: picked });
		}
	}

	function insertToken(tok: string) {
		if (!cfg) return;
		templateInput = templateInput ? `${templateInput}${tok}` : tok;
		save({ pathPreset: 'custom', pathTemplate: templateInput });
	}

	async function commitTemplate() {
		if (!cfg) return;
		const trimmed = templateInput.trim();
		if (!trimmed) {
			templateInput = cfg.pathTemplate;
			return;
		}
		await save({ pathPreset: 'custom', pathTemplate: trimmed });
	}

	async function checkFfmpeg() {
		checkingFfmpeg = true;
		try {
			if (cfg && ffmpegInput.trim() !== cfg.ffmpegPath) {
				await save({ ffmpegPath: ffmpegInput.trim() });
			}
			await probeFfmpeg(ffmpegInput.trim());
		} finally {
			checkingFfmpeg = false;
		}
	}

	async function syncWatched() {
		syncingWatched = true;
		try {
			const n = await dl.downloadsSyncWatched();
			await loadDownloadsConfig();
			toast.success(
				n > 0 ? ft('downloads.synced_count', { count: n }) : ft('downloads.synced_up_to_date')
			);
		} catch (e) {
			toast.error(String(e));
		} finally {
			syncingWatched = false;
		}
	}

	async function unwatch(id: string) {
		try {
			await dl.downloadsUnwatchPlaylist(id);
			await loadDownloadsConfig();
		} catch (e) {
			toast.error(String(e));
		}
	}

	async function verifyFiles() {
		verifying = true;
		try {
			const pruned = await dl.downloadsVerify();
			toast.success(
				pruned > 0
					? ft('downloads.verified_pruned', { count: pruned })
					: ft('downloads.verified_ok')
			);
		} catch (e) {
			toast.error(String(e));
		} finally {
			verifying = false;
		}
	}

	async function deleteAll() {
		if (!confirmDeleteAll) {
			confirmDeleteAll = true;
			if (confirmTimer) clearTimeout(confirmTimer);
			confirmTimer = setTimeout(() => (confirmDeleteAll = false), 4000);
			return;
		}
		confirmDeleteAll = false;
		try {
			const n = await dl.downloadsDeleteAll(true);
			toast.success(ft('downloads.deleted_all', { count: n }));
		} catch (e) {
			toast.error(String(e));
		}
	}

	function openDownloadsTab() {
		ui.settingsOpen = false;
		goto('/library?tab=downloads');
	}

	onMount(() => {
		loadDownloadsConfig().then(() => {
			if (!downloadsState.config) return;
			templateInput = downloadsState.config.pathTemplate;
			ffmpegInput = downloadsState.config.ffmpegPath;
			commentInput = downloadsState.config.metadata.commentTemplate;
			refreshPreview(downloadsState.config);
			probeFfmpeg(downloadsState.config.ffmpegPath);
		});
		refreshDownloads();
	});
</script>

{#snippet row(o: {
	title: string;
	desc?: string;
	control?: Snippet;
	below?: Snippet;
	tall?: boolean;
})}
	<div data-setting-row class="px-4 py-3.5">
		<div class="flex {o.tall ? 'items-start' : 'items-center'} justify-between gap-6">
			<div class="min-w-0">
				<span class="text-sm font-medium">{o.title}</span>
				{#if o.desc}
					<p class="mt-1 max-w-prose text-xs leading-relaxed text-muted-foreground">{o.desc}</p>
				{/if}
			</div>
			{#if o.control}
				<div class="shrink-0">{@render o.control()}</div>
			{/if}
		</div>
		{#if o.below}
			<div class="mt-3">{@render o.below()}</div>
		{/if}
	</div>
{/snippet}

<div class="relative min-w-0 flex-1 overflow-y-auto overflow-x-hidden px-6 py-5">
	{#if !cfg && downloadsState.error}
		<p class="text-sm break-words text-destructive">{downloadsState.error}</p>
	{:else if !cfg}
		<p class="text-sm text-muted-foreground">{ft('common.loading')}</p>
	{:else}
		<!-- 1. Location & Naming -->
		<section class={GROUP}>
			<h3 class={LABEL}>{ft('downloads.sections.location')}</h3>
			<div class={CARD}>
				{@render row({
					title: ft('downloads.folder'),
					desc: ft('downloads.folder_hint'),
					tall: true,
					control: folderButtons,
					below: folderPathView
				})}
				{@render row({
					title: ft('downloads.preset'),
					desc: ft('downloads.preset_hint'),
					control: presetSelect
				})}
				{@render row({
					title: ft('downloads.template'),
					desc: ft('downloads.template_hint'),
					below: templateEditor
				})}
				{@render row({
					title: ft('downloads.conflict'),
					desc: ft('downloads.conflict_hint'),
					control: conflictSelect
				})}
				{@render row({
					title: ft('downloads.prefer_offline'),
					desc: ft('downloads.prefer_offline_hint'),
					control: preferOfflineSwitch
				})}
				{@render row({
					title: ft('downloads.add_to_local'),
					desc: ft('downloads.add_to_local_hint'),
					control: addToLocalSwitch
				})}
			</div>
		</section>

		<!-- 2. Audio Format & Quality -->
		<section class={GROUP}>
			<h3 class={LABEL}>{ft('downloads.sections.format')}</h3>
			<div class={CARD}>
				{@render row({
					title: ft('downloads.format'),
					desc: ft('downloads.format_hint'),
					control: formatSelect
				})}
				{@render row({
					title: ft('downloads.quality'),
					desc: ft('downloads.quality_hint'),
					control: qualitySelect
				})}
				{#if cfg.format === 'mp3'}
					{@render row({
						title: ft('downloads.mp3_bitrate'),
						desc: ft('downloads.mp3_bitrate_hint'),
						control: mp3BitrateSelect
					})}
				{/if}
				{@render row({
					title: ft('downloads.concurrency'),
					desc: ft('downloads.concurrency_hint'),
					control: concurrencySelect
				})}
				{@render row({
					title: ft('downloads.ffmpeg'),
					desc: ft('downloads.ffmpeg_hint'),
					tall: true,
					control: ffmpegBadge,
					below: ffmpegPathEditor
				})}
			</div>
		</section>

		<!-- 3. Metadata & Tags -->
		<section class={GROUP}>
			<h3 class={LABEL}>{ft('downloads.sections.metadata')}</h3>
			<div class={CARD}>
				{@render row({
					title: ft('downloads.embed_metadata'),
					desc: ft('downloads.embed_metadata_hint'),
					control: embedMetadataSwitch
				})}
				{#if cfg.metadata.embedMetadata}
					{@render row({
						title: ft('downloads.fields'),
						desc: ft('downloads.fields_hint'),
						below: tagFieldsGrid
					})}
					{#if cfg.metadata.saveComment}
						{@render row({
							title: ft('downloads.comment_template'),
							desc: ft('downloads.comment_template_hint'),
							below: commentEditor
						})}
					{/if}
				{/if}
				{@render row({
					title: ft('downloads.cover_size'),
					desc: ft('downloads.cover_size_hint'),
					control: coverSizeSelect
				})}
				{@render row({
					title: ft('downloads.enrich_album'),
					desc: ft('downloads.enrich_album_hint'),
					control: enrichAlbumSwitch
				})}
			</div>
		</section>

		<!-- 4. Sidecar Files -->
		<section class={GROUP}>
			<h3 class={LABEL}>{ft('downloads.sections.sidecars')}</h3>
			<div class={CARD}>
				{@render row({
					title: ft('downloads.lyrics_sidecar'),
					desc: ft('downloads.lyrics_sidecar_hint'),
					control: lyricsSidecarSwitch
				})}
				{#if cfg.metadata.saveLyricsSidecar}
					{@render row({
						title: ft('downloads.lyrics_format'),
						control: lyricsFormatSelect
					})}
				{/if}
				{@render row({
					title: ft('downloads.cover_sidecar'),
					desc: ft('downloads.cover_sidecar_hint'),
					control: coverSidecarSwitch
				})}
				{#if cfg.metadata.saveCoverSidecar}
					{@render row({
						title: ft('downloads.cover_mode'),
						control: coverModeSelect
					})}
				{/if}
				{@render row({
					title: ft('downloads.metadata_json'),
					desc: ft('downloads.metadata_json_hint'),
					control: metadataJsonSwitch
				})}
			</div>
		</section>

		<!-- 5. Auto-Download -->
		<section class={GROUP}>
			<h3 class={LABEL}>{ft('downloads.sections.auto')}</h3>
			<div class={CARD}>
				{@render row({
					title: ft('downloads.auto_on_play'),
					desc: ft('downloads.auto_on_play_hint'),
					control: autoPlaySwitch
				})}
				{#if cfg.autoDownload.onPlay}
					{@render row({
						title: ft('downloads.auto_min_secs'),
						desc: ft('downloads.auto_min_secs_hint'),
						control: autoMinSecsSelect
					})}
					{@render row({
						title: ft('downloads.auto_skip_autoplay'),
						desc: ft('downloads.auto_skip_autoplay_hint'),
						control: skipAutoplaySwitch
					})}
				{/if}
				{@render row({
					title: ft('downloads.auto_on_like'),
					desc: ft('downloads.auto_on_like_hint'),
					control: autoLikeSwitch
				})}
				{@render row({
					title: ft('downloads.auto_on_save'),
					desc: ft('downloads.auto_on_save_hint'),
					control: autoSaveSwitch
				})}
				{@render row({
					title: ft('downloads.auto_on_playlist'),
					desc: ft('downloads.auto_on_playlist_hint'),
					control: autoPlaylistSwitch
				})}
				{@render row({
					title: ft('downloads.sync_startup'),
					desc: ft('downloads.sync_startup_hint'),
					control: syncStartupSwitch
				})}
				{@render row({
					title: ft('downloads.max_storage'),
					desc: ft('downloads.max_storage_hint'),
					control: maxStorageSelect
				})}
			</div>
		</section>

		<!-- 6. Watched Playlists -->
		<section class={GROUP}>
			<div class="mb-2 flex items-center justify-between px-1">
				<h3 class="text-[11px] font-semibold uppercase tracking-[0.08em] text-muted-foreground">
					{ft('downloads.sections.watched')}
				</h3>
				{#if cfg.autoDownload.watchedPlaylists.length > 0}
					<Button size="xs" variant="outline" disabled={syncingWatched} onclick={syncWatched}>
						<HugeiconsIcon icon={RefreshIcon} size={13} class={syncingWatched ? 'animate-spin' : ''} />
						{syncingWatched ? ft('downloads.syncing') : ft('downloads.sync_now')}
					</Button>
				{/if}
			</div>
			<div class={CARD}>
				{#if cfg.autoDownload.watchedPlaylists.length === 0}
					<p class="px-4 py-3.5 text-xs text-muted-foreground">{ft('downloads.watched_empty')}</p>
				{:else}
					{#each cfg.autoDownload.watchedPlaylists as wp (wp.id)}
						<div class="flex items-center justify-between gap-3 px-4 py-3">
							<div class="min-w-0">
								<p class="truncate text-sm font-medium">{wp.title || wp.id}</p>
								<p class="truncate font-mono text-[11px] text-muted-foreground">{wp.id}</p>
							</div>
							<Button size="xs" variant="ghost" onclick={() => unwatch(wp.id)}>
								<HugeiconsIcon icon={Delete02Icon} size={13} />
								{ft('downloads.unwatch')}
							</Button>
						</div>
					{/each}
				{/if}
			</div>
		</section>

		<!-- 7. Storage & Maintenance -->
		<section class={GROUP}>
			<h3 class={LABEL}>{ft('downloads.sections.storage')}</h3>
			<div class={CARD}>
				<div class="flex flex-wrap items-center justify-between gap-3 px-4 py-3.5">
					<div class="min-w-0">
						<p class="text-sm font-medium">
							{ft('downloads.storage_summary', {
								count: snap.completedCount,
								size: formatBytes(snap.totalBytes)
							})}
						</p>
						<p class="mt-0.5 truncate font-mono text-[11px] text-muted-foreground">
							{downloadsState.resolvedDir}
						</p>
					</div>
					<div class="flex flex-wrap items-center gap-2">
						<Button size="xs" variant="outline" onclick={openDownloadsTab}>
							{ft('downloads.open_library')}
						</Button>
						<Button size="xs" variant="outline" disabled={verifying} onclick={verifyFiles}>
							{ft('downloads.verify')}
						</Button>
						{#if snap.failedCount > 0}
							<Button size="xs" variant="outline" onclick={() => dl.downloadsClearFailed()}>
								{ft('downloads.clear_failed')}
							</Button>
						{/if}
						{#if snap.items.length > 0}
							<Button
								size="xs"
								variant={confirmDeleteAll ? 'destructive' : 'outline'}
								onclick={deleteAll}
							>
								{confirmDeleteAll ? ft('downloads.delete_all_confirm') : ft('downloads.delete_all')}
							</Button>
						{/if}
					</div>
				</div>
			</div>
		</section>
	{/if}
</div>

<!-- Snippets -->
{#snippet folderButtons()}
	<div class="flex items-center gap-1.5">
		<Button size="xs" variant="outline" onclick={pickFolder}>
			<HugeiconsIcon icon={Folder01Icon} size={13} />
			{ft('downloads.folder_pick')}
		</Button>
		<Button size="xs" variant="ghost" onclick={() => openDownloadsFolder()}>
			<HugeiconsIcon icon={FolderOpenIcon} size={13} />
			{ft('downloads.folder_open')}
		</Button>
		{#if cfg?.downloadDir}
			<Button size="xs" variant="ghost" onclick={() => save({ downloadDir: '' })}>
				{ft('common.reset')}
			</Button>
		{/if}
	</div>
{/snippet}

{#snippet folderPathView()}
	<div class="rounded-lg border bg-muted/40 px-3 py-2 font-mono text-xs text-muted-foreground break-all">
		{downloadsState.resolvedDir}
	</div>
{/snippet}

{#snippet presetSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={cfg.pathPreset}
			onValueChange={(v) => {
				if (v) save({ pathPreset: v as dl.PathPreset });
			}}
		>
			<Select.Trigger class="w-60 text-xs">
				{ft(PRESETS.find((p) => p.value === cfg.pathPreset)?.label ?? 'downloads.preset_custom')}
			</Select.Trigger>
			<Select.Content>
				{#each PRESETS as p (p.value)}
					<Select.Item value={p.value} label={ft(p.label)} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet templateEditor()}
	{#if cfg}
		<div class="space-y-2.5">
			<div class="flex items-center gap-2">
				<Input
					bind:value={templateInput}
					class="font-mono text-xs"
					onblur={commitTemplate}
					onkeydown={(e) => {
						if (e.key === 'Enter') commitTemplate();
					}}
				/>
				<Button size="xs" variant="outline" onclick={commitTemplate}>
					{ft('common.save')}
				</Button>
			</div>
			<div class="flex flex-wrap gap-1.5">
				{#each TOKENS as tok (tok)}
					<button
						type="button"
						class="cursor-pointer rounded-md border bg-muted/50 px-2 py-0.5 font-mono text-[11px] text-muted-foreground transition hover:border-primary/40 hover:text-foreground"
						onclick={() => insertToken(tok)}
					>
						{tok}
					</button>
				{/each}
			</div>
			{#if previewPath}
				<p class="rounded-lg bg-muted/40 px-3 py-1.5 font-mono text-[11px] text-muted-foreground break-all">
					<span class="font-sans font-medium text-foreground">{ft('downloads.preview')}:</span>
					{previewPath}
				</p>
			{/if}
		</div>
	{/if}
{/snippet}

{#snippet conflictSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={cfg.conflictPolicy}
			onValueChange={(v) => {
				if (v) save({ conflictPolicy: v as dl.ConflictPolicy });
			}}
		>
			<Select.Trigger class="w-52 text-xs">
				{ft(CONFLICTS.find((c) => c.value === cfg.conflictPolicy)?.label ?? 'downloads.conflict_skip')}
			</Select.Trigger>
			<Select.Content>
				{#each CONFLICTS as c (c.value)}
					<Select.Item value={c.value} label={ft(c.label)} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet preferOfflineSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.preferDownloadedPlayback}
			onCheckedChange={(v) => save({ preferDownloadedPlayback: v })}
		/>
	{/if}
{/snippet}

{#snippet addToLocalSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.addToLocalFolders}
			onCheckedChange={(v) => save({ addToLocalFolders: v })}
		/>
	{/if}
{/snippet}

{#snippet formatSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={cfg.format}
			onValueChange={(v) => {
				if (v) save({ format: v as dl.AudioFormat });
			}}
		>
			<Select.Trigger class="w-64 text-xs">
				{ft(FORMATS.find((f) => f.value === cfg.format)?.label ?? 'downloads.format_m4a')}
			</Select.Trigger>
			<Select.Content>
				{#each FORMATS as f (f.value)}
					<Select.Item value={f.value} label={ft(f.label)} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet qualitySelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={cfg.quality}
			onValueChange={(v) => {
				if (v) save({ quality: v as dl.DownloadQuality });
			}}
		>
			<Select.Trigger class="w-52 text-xs">
				{ft(QUALITIES.find((q) => q.value === cfg.quality)?.label ?? 'downloads.quality_best')}
			</Select.Trigger>
			<Select.Content>
				{#each QUALITIES as q (q.value)}
					<Select.Item value={q.value} label={ft(q.label)} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet mp3BitrateSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={String(cfg.mp3BitrateKbps)}
			onValueChange={(v) => {
				if (v) save({ mp3BitrateKbps: Number(v) });
			}}
		>
			<Select.Trigger class="w-36 text-xs">{cfg.mp3BitrateKbps} kbps</Select.Trigger>
			<Select.Content>
				{#each MP3_BITRATES as b (b.value)}
					<Select.Item value={b.value} label={b.label} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet concurrencySelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={String(cfg.maxConcurrent)}
			onValueChange={(v) => {
				if (v) save({ maxConcurrent: Number(v) });
			}}
		>
			<Select.Trigger class="w-24 text-xs">{cfg.maxConcurrent}</Select.Trigger>
			<Select.Content>
				{#each ['1', '2', '3', '4', '5'] as n (n)}
					<Select.Item value={n} label={n} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet ffmpegBadge()}
	{#if downloadsState.ffmpeg?.available}
		<span class="inline-flex items-center gap-1.5 rounded-full bg-emerald-500/15 px-2.5 py-1 text-xs font-medium text-emerald-600 dark:text-emerald-400">
			<HugeiconsIcon icon={CheckmarkCircle02Icon} size={13} />
			{ft('downloads.ffmpeg_found', { version: downloadsState.ffmpeg.version ?? 'ok' })}
		</span>
	{:else}
		<span class="inline-flex items-center gap-1.5 rounded-full bg-amber-500/15 px-2.5 py-1 text-xs font-medium text-amber-600 dark:text-amber-400">
			<HugeiconsIcon icon={Alert02Icon} size={13} />
			{ft('downloads.ffmpeg_missing')}
		</span>
	{/if}
{/snippet}

{#snippet ffmpegPathEditor()}
	<div class="flex items-center gap-2">
		<Input
			bind:value={ffmpegInput}
			placeholder={ft('downloads.ffmpeg_placeholder')}
			class="font-mono text-xs"
			onkeydown={(e) => {
				if (e.key === 'Enter') checkFfmpeg();
			}}
		/>
		<Button size="xs" variant="outline" disabled={checkingFfmpeg} onclick={checkFfmpeg}>
			{ft('downloads.ffmpeg_check')}
		</Button>
	</div>
{/snippet}

{#snippet embedMetadataSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.metadata.embedMetadata}
			onCheckedChange={(v) => saveMeta({ embedMetadata: v })}
		/>
	{/if}
{/snippet}

{#snippet tagFieldsGrid()}
	{#if cfg}
		<div class="grid grid-cols-2 gap-x-4 gap-y-2.5 sm:grid-cols-3">
			{#each TAG_FIELDS as f (f.key)}
				<label class="flex cursor-pointer items-center gap-2 text-xs">
					<Checkbox
						checked={Boolean(cfg.metadata[f.key])}
						onCheckedChange={(v) => saveMeta({ [f.key]: Boolean(v) })}
					/>
					<span>{ft(f.label)}</span>
				</label>
			{/each}
		</div>
	{/if}
{/snippet}

{#snippet commentEditor()}
	<div class="flex items-center gap-2">
		<Input
			bind:value={commentInput}
			placeholder={ft('downloads.comment_placeholder')}
			class="text-xs"
			onblur={() => saveMeta({ commentTemplate: commentInput })}
			onkeydown={(e) => {
				if (e.key === 'Enter') saveMeta({ commentTemplate: commentInput });
			}}
		/>
		<Button size="xs" variant="outline" onclick={() => saveMeta({ commentTemplate: commentInput })}>
			{ft('common.save')}
		</Button>
	</div>
{/snippet}

{#snippet coverSizeSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={String(cfg.metadata.coverSize)}
			onValueChange={(v) => {
				if (v !== undefined) saveMeta({ coverSize: Number(v) });
			}}
		>
			<Select.Trigger class="w-52 text-xs">
				{ft(
					COVER_SIZES.find((c) => c.value === String(cfg.metadata.coverSize))?.label ??
						'downloads.cover_1000'
				)}
			</Select.Trigger>
			<Select.Content>
				{#each COVER_SIZES as c (c.value)}
					<Select.Item value={c.value} label={ft(c.label)} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet enrichAlbumSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.metadata.enrichFromAlbum}
			onCheckedChange={(v) => saveMeta({ enrichFromAlbum: v })}
		/>
	{/if}
{/snippet}

{#snippet lyricsSidecarSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.metadata.saveLyricsSidecar}
			onCheckedChange={(v) => saveMeta({ saveLyricsSidecar: v })}
		/>
	{/if}
{/snippet}

{#snippet lyricsFormatSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={cfg.metadata.lyricsSidecarFormat}
			onValueChange={(v) => {
				if (v) saveMeta({ lyricsSidecarFormat: v as dl.LyricsSidecarFormat });
			}}
		>
			<Select.Trigger class="w-56 text-xs">
				{ft(
					cfg.metadata.lyricsSidecarFormat === 'lrc_only'
						? 'downloads.lyrics_lrc_only'
						: cfg.metadata.lyricsSidecarFormat === 'txt_plain'
							? 'downloads.lyrics_txt_plain'
							: 'downloads.lyrics_lrc_or_txt'
				)}
			</Select.Trigger>
			<Select.Content>
				<Select.Item value="lrc_or_txt" label={ft('downloads.lyrics_lrc_or_txt')} />
				<Select.Item value="lrc_only" label={ft('downloads.lyrics_lrc_only')} />
				<Select.Item value="txt_plain" label={ft('downloads.lyrics_txt_plain')} />
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet coverSidecarSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.metadata.saveCoverSidecar}
			onCheckedChange={(v) => saveMeta({ saveCoverSidecar: v })}
		/>
	{/if}
{/snippet}

{#snippet coverModeSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={cfg.metadata.coverSidecarMode}
			onValueChange={(v) => {
				if (v) saveMeta({ coverSidecarMode: v as dl.CoverSidecarMode });
			}}
		>
			<Select.Trigger class="w-56 text-xs">
				{ft(
					cfg.metadata.coverSidecarMode === 'per_track'
						? 'downloads.cover_per_track'
						: 'downloads.cover_per_folder'
				)}
			</Select.Trigger>
			<Select.Content>
				<Select.Item value="per_folder" label={ft('downloads.cover_per_folder')} />
				<Select.Item value="per_track" label={ft('downloads.cover_per_track')} />
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet metadataJsonSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.metadata.saveMetadataJson}
			onCheckedChange={(v) => saveMeta({ saveMetadataJson: v })}
		/>
	{/if}
{/snippet}

{#snippet autoPlaySwitch()}
	{#if cfg}
		<Switch checked={cfg.autoDownload.onPlay} onCheckedChange={(v) => saveAuto({ onPlay: v })} />
	{/if}
{/snippet}

{#snippet autoMinSecsSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={String(cfg.autoDownload.onPlayMinSeconds)}
			onValueChange={(v) => {
				if (v !== undefined) saveAuto({ onPlayMinSeconds: Number(v) });
			}}
		>
			<Select.Trigger class="w-40 text-xs">
				{cfg.autoDownload.onPlayMinSeconds === 0
					? ft('downloads.auto_immediate')
					: ft('downloads.auto_secs', { secs: cfg.autoDownload.onPlayMinSeconds })}
			</Select.Trigger>
			<Select.Content>
				{#each MIN_SECS as m (m.value)}
					<Select.Item value={m.value} label={m.label()} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

{#snippet skipAutoplaySwitch()}
	{#if cfg}
		<Switch
			checked={cfg.autoDownload.skipAutoplayTracks}
			onCheckedChange={(v) => saveAuto({ skipAutoplayTracks: v })}
		/>
	{/if}
{/snippet}

{#snippet autoLikeSwitch()}
	{#if cfg}
		<Switch checked={cfg.autoDownload.onLike} onCheckedChange={(v) => saveAuto({ onLike: v })} />
	{/if}
{/snippet}

{#snippet autoSaveSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.autoDownload.onSaveToLibrary}
			onCheckedChange={(v) => saveAuto({ onSaveToLibrary: v })}
		/>
	{/if}
{/snippet}

{#snippet autoPlaylistSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.autoDownload.onAddToPlaylist}
			onCheckedChange={(v) => saveAuto({ onAddToPlaylist: v })}
		/>
	{/if}
{/snippet}

{#snippet syncStartupSwitch()}
	{#if cfg}
		<Switch
			checked={cfg.autoDownload.syncWatchedOnStartup}
			onCheckedChange={(v) => saveAuto({ syncWatchedOnStartup: v })}
		/>
	{/if}
{/snippet}

{#snippet maxStorageSelect()}
	{#if cfg}
		<Select.Root
			type="single"
			value={String(cfg.autoDownload.maxStorageMb)}
			onValueChange={(v) => {
				if (v !== undefined) saveAuto({ maxStorageMb: Number(v) });
			}}
		>
			<Select.Trigger class="w-40 text-xs">
				{STORAGE_CAPS.find((s) => s.value === String(cfg.autoDownload.maxStorageMb))?.label() ??
					`${cfg.autoDownload.maxStorageMb} MB`}
			</Select.Trigger>
			<Select.Content>
				{#each STORAGE_CAPS as s (s.value)}
					<Select.Item value={s.value} label={s.label()} />
				{/each}
			</Select.Content>
		</Select.Root>
	{/if}
{/snippet}

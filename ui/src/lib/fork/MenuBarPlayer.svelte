<script lang="ts">
	// The macOS menu bar player's whole UI (fork, Rust `menubar.rs`): a click on the menu bar icon
	// drops this card under it. Same SPA and same `playback` store as the main window and the mini
	// player.
	//
	// It paints no background: the window behind it is Liquid Glass, and the card is only what sits
	// on it. So the surfaces it does draw are the text colour at a low alpha (`GLASS`), not the
	// theme's opaque greys, and "on" is a chip of that rather than an accent-coloured icon: glass
	// takes on whatever is behind it, and a dark accent on it can't be read. The sliders fill in the
	// text colour for the same reason. The window takes its height from this component, never the
	// other way round.
	import { onMount } from 'svelte';
	import { userPrefersMode } from 'mode-watcher';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import {
		GoBackward15SecIcon,
		GoForward15SecIcon,
		MaximizeScreenIcon,
		NextIcon,
		PauseIcon,
		PlayIcon,
		Playlist03Icon,
		PreviousIcon,
		RepeatIcon,
		RepeatOne01Icon,
		ThumbsUpIcon,
		VolumeHighIcon,
		VolumeMute02Icon
	} from '@hugeicons/core-free-icons';
	import * as api from '$lib/api';
	import {
		commitVolume,
		cycleRepeat,
		dragVolume,
		playback,
		SKIP_SECS,
		skipBy,
		toggleMute,
		toggleNowPlayingRating,
		wheelVolume
	} from '$lib/player.svelte';
	import LiveBadge from '$lib/components/LiveBadge.svelte';
	import LogoMark from '$lib/components/LogoMark.svelte';
	import M3SeekWave from '$lib/components/M3SeekWave.svelte';
	import Marquee from '$lib/components/Marquee.svelte';
	import ShuffleMark from '$lib/components/ShuffleMark.svelte';
	import { t } from '$lib/i18n.svelte';
	import { theme } from '$lib/theme.svelte';
	import { thumb } from '$lib/thumb';
	import { formatClock } from '$lib/timecode';
	import { ft } from './i18n';
	import { menubarAppearance, menubarHide, menubarResize } from './menubar';

	const GLASS = [
		'--muted:color-mix(in oklab,var(--foreground) 14%,transparent)',
		'--secondary:color-mix(in oklab,var(--foreground) 20%,transparent)',
		'--muted-foreground:color-mix(in oklab,var(--foreground) 68%,transparent)'
	].join(';');
	/** The sliders' fill (`.range` in layout.css draws it in `--primary`). */
	const FILL = '--primary:var(--foreground)';

	/** Rows in the Up next list. It is a glance at the queue; the app has all of it. */
	const UPCOMING = 25;

	const now = $derived(playback.now);
	const shuffleOn = $derived(playback.queue.shuffle ?? false);
	const dynamicOn = $derived(shuffleOn && !!playback.queue.dynamic);
	const shuffleLabel = $derived(t(dynamicOn ? 'player.dynamic_shuffle' : 'player.shuffle'));
	const repeat = $derived(playback.queue.repeat ?? 'off');
	// A podcast episode's shuffle and repeat become the 15-second skips, as in the mini player.
	const episode = $derived(!!now?.isEpisode);
	// A local file has no YouTube identity, so there is nothing to like.
	const likeable = $derived(!!now && !api.isLocalId(now.videoId));
	const liked = $derived(playback.rating === 'like');

	let queueOpen = $state(false);
	// Real queue indices, so a click can jump to them.
	const upcoming = $derived.by(() => {
		if (!queueOpen) return [];
		const { items, currentIndex } = playback.queue;
		return items
			.slice(currentIndex + 1, currentIndex + 1 + UPCOMING)
			.map((item, k) => ({ item, index: currentIndex + 1 + k }));
	});

	// Held locally while dragging, so a position tick can't pull the thumb out from under the
	// pointer; mpv only hears about the release. Shown at the playing tempo, like every player here.
	let seekDrag = $state<number | null>(null);
	const position = $derived((seekDrag ?? playback.position) / playback.speed);
	const duration = $derived(playback.duration / playback.speed);
	const played = $derived(duration > 0 ? Math.min(1, Math.max(0, position / duration)) : 0);

	const seekValue = (e: Event) => Number((e.target as HTMLInputElement).value) * playback.speed;
	function commitSeek(e: Event) {
		const to = seekValue(e);
		playback.position = to;
		seekDrag = null;
		api.seek(to);
	}

	let height = $state(0);
	$effect(() => {
		if (!height) return;
		const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
		menubarResize(height, !still).catch(() => {});
	});

	// AMOLED is dark whatever the mode says.
	$effect(() => {
		const mode = theme.id === 'amoled' ? 'dark' : userPrefersMode.current;
		menubarAppearance(mode === 'system' ? null : mode === 'dark').catch(() => {});
	});

	// Theme and language live in localStorage and are read once, at load. This window outlives every
	// change to them (it hides, it is never closed), so it loads again. Not on each write: dragging a
	// colour slider in Settings is dozens of them.
	const READ_AT_LOAD = ['primary-theme', 'custom-theme', 'appearance', 'limusic_locale', 'mode-watcher-mode'];
	onMount(() => {
		let timer: ReturnType<typeof setTimeout> | undefined;
		const onStorage = (e: StorageEvent) => {
			if (!e.key || !READ_AT_LOAD.includes(e.key)) return;
			clearTimeout(timer);
			timer = setTimeout(() => location.reload(), 500);
		};
		window.addEventListener('storage', onStorage);
		return () => {
			clearTimeout(timer);
			window.removeEventListener('storage', onStorage);
		};
	});

	function onKey(e: KeyboardEvent) {
		if (e.key !== 'Escape') return;
		e.preventDefault();
		menubarHide().catch(() => {});
	}

	const btn =
		'flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-full transition-colors hover:bg-muted';
	const tone = (on: boolean) => (on ? 'bg-muted text-foreground' : 'text-muted-foreground');
</script>

<svelte:window onkeydown={onKey} />

<!-- The outer box is the window; the card inside keeps its own height while the window catches up. -->
<div class="fixed inset-0 select-none overflow-hidden text-foreground" style={GLASS}>
	<div bind:offsetHeight={height} class="flex flex-col gap-2 p-3">
		<div class="flex gap-3">
			{#if now?.thumbnail}
				<img
					src={thumb(now.thumbnail, 240)}
					alt=""
					draggable="false"
					class="size-24 shrink-0 rounded-[10px] object-cover shadow-md"
				/>
			{:else}
				<div
					class="flex size-24 shrink-0 items-center justify-center rounded-[10px] bg-muted text-muted-foreground"
				>
					<LogoMark class="size-1/2" />
				</div>
			{/if}

			<div class="flex min-w-0 flex-1 flex-col justify-between">
				<div class="flex items-start gap-1">
					<div class="min-w-0 flex-1">
						<Marquee
							text={now?.title ?? t('player.not_playing')}
							class="font-heading text-sm font-semibold leading-tight"
						/>
						<Marquee text={now?.artists ?? ''} class="text-xs leading-snug text-muted-foreground" />
					</div>
					{#if likeable}
						<button
							class="{btn} -mr-1 -mt-1 {tone(liked)}"
							onclick={() => toggleNowPlayingRating()}
							aria-label={liked ? t('player.remove_from_liked') : t('player.save_to_liked')}
							aria-pressed={liked}
						>
							<HugeiconsIcon icon={ThumbsUpIcon} class="h-4 w-4 {liked ? 'fill-current' : ''}" />
						</button>
					{/if}
				</div>

				{#if now?.live}
					<div class="flex h-4 items-center"><LiveBadge /></div>
				{:else}
					<div class="flex items-center gap-1.5 text-[0.625rem] tabular-nums text-muted-foreground">
						<span class="min-w-6">{formatClock(position)}</span>
						<div class="m3-seek relative flex min-w-0 flex-1 items-center" style={FILL}>
							<M3SeekWave
								pct={played}
								paused={playback.paused}
								{duration}
								dragging={seekDrag !== null}
							/>
							<input
								type="range"
								class="range min-w-0 flex-1"
								style="--pct:{played * 100}%"
								min="0"
								max={duration || 0}
								value={position}
								disabled={!now}
								oninput={(e) => (seekDrag = seekValue(e))}
								onchange={commitSeek}
								aria-label={t('a11y.seek')}
							/>
						</div>
						<span class="min-w-6 text-right">{formatClock(duration)}</span>
					</div>
				{/if}

				<div class="-mx-1 flex items-center justify-between">
					{#if episode}
						<button
							class={btn}
							onclick={() => skipBy(-SKIP_SECS)}
							aria-label={t('player.skip_back', { seconds: SKIP_SECS })}
						>
							<HugeiconsIcon icon={GoBackward15SecIcon} class="h-4 w-4" />
						</button>
					{:else}
						<button
							class="{btn} {tone(shuffleOn)}"
							onclick={() => api.toggleShuffle()}
							aria-label={shuffleLabel}
							aria-pressed={shuffleOn}
						>
							<ShuffleMark dynamic={dynamicOn} class="h-4 w-4" />
						</button>
					{/if}
					<button class={btn} onclick={() => api.prevTrack()} aria-label={t('a11y.previous')}>
						<HugeiconsIcon icon={PreviousIcon} class="h-[1.125rem] w-[1.125rem]" />
					</button>
					<button
						class="flex size-9 shrink-0 cursor-pointer items-center justify-center rounded-full bg-primary text-primary-foreground transition-colors hover:bg-primary/80"
						onclick={() => api.togglePause()}
						aria-label={playback.paused ? t('player.play') : t('player.pause')}
					>
						<!-- HugeiconsIcon freezes `icon` at mount, so the swap goes through altIcon. -->
						<HugeiconsIcon
							icon={PauseIcon}
							altIcon={PlayIcon}
							showAlt={playback.paused}
							class="h-4 w-4"
						/>
					</button>
					<button class={btn} onclick={() => api.nextTrack()} aria-label={t('a11y.next')}>
						<HugeiconsIcon icon={NextIcon} class="h-[1.125rem] w-[1.125rem]" />
					</button>
					{#if episode}
						<button
							class={btn}
							onclick={() => skipBy(SKIP_SECS)}
							aria-label={t('player.skip_forward', { seconds: SKIP_SECS })}
						>
							<HugeiconsIcon icon={GoForward15SecIcon} class="h-4 w-4" />
						</button>
					{:else}
						<button
							class="{btn} {tone(repeat !== 'off')}"
							onclick={cycleRepeat}
							aria-label={t('player.repeat_state', {
								state: t(
									repeat === 'off'
										? 'player.repeat_off'
										: repeat === 'one'
											? 'player.repeat_one'
											: 'player.repeat_all'
								)
							})}
							aria-pressed={repeat !== 'off'}
						>
							<HugeiconsIcon
								icon={RepeatIcon}
								altIcon={RepeatOne01Icon}
								showAlt={repeat === 'one'}
								class="h-4 w-4"
							/>
						</button>
					{/if}
				</div>
			</div>
		</div>

		<div class="-mx-1 flex items-center gap-1">
			<button
				class="{btn} text-muted-foreground"
				onclick={toggleMute}
				aria-label={playback.volume === 0 ? t('player.unmute') : t('player.mute')}
			>
				<HugeiconsIcon
					icon={VolumeHighIcon}
					altIcon={VolumeMute02Icon}
					showAlt={playback.volume === 0}
					class="h-4 w-4"
				/>
			</button>
			<input
				type="range"
				class="range mr-2 min-w-0 flex-1"
				style="{FILL};--pct:{playback.volume}%"
				min="0"
				max="100"
				value={playback.volume}
				oninput={(e) => dragVolume(Number(e.currentTarget.value))}
				onchange={(e) => commitVolume(Number(e.currentTarget.value))}
				onwheel={wheelVolume}
				aria-label={t('a11y.volume')}
			/>
			<button
				class="{btn} {tone(queueOpen)}"
				onclick={() => (queueOpen = !queueOpen)}
				title={t('player.up_next')}
				aria-label={t('player.up_next')}
				aria-expanded={queueOpen}
			>
				<HugeiconsIcon icon={Playlist03Icon} class="h-4 w-4" />
			</button>
			<!-- `closeMini` is Rust's one "bring the app back" path; the card closes itself as the main
			     window takes focus. -->
			<button
				class="{btn} text-muted-foreground"
				onclick={() => api.closeMini().catch(() => {})}
				title={ft('menubar.open_app')}
				aria-label={ft('menubar.open_app')}
			>
				<HugeiconsIcon icon={MaximizeScreenIcon} class="h-4 w-4" />
			</button>
		</div>

		{#if queueOpen}
			<div class="flex flex-col gap-1 border-t border-muted pt-2">
				<h2 class="px-1.5 text-[0.6875rem] font-medium text-muted-foreground">{t('player.up_next')}</h2>
				<div class="-mx-1 flex max-h-[13.75rem] flex-col overflow-y-auto">
					{#each upcoming as { item, index } (item.video_id + index)}
						<button
							class="flex shrink-0 cursor-pointer items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-muted"
							onclick={() => api.playIndex(index)}
						>
							{#if item.thumbnail}
								<img
									src={thumb(item.thumbnail, 64)}
									alt=""
									draggable="false"
									class="size-8 shrink-0 rounded-md object-cover"
								/>
							{:else}
								<div
									class="flex size-8 shrink-0 items-center justify-center rounded-md bg-muted text-muted-foreground"
								>
									<LogoMark class="size-1/2" />
								</div>
							{/if}
							<span class="min-w-0 flex-1">
								<span class="block truncate text-xs font-medium">{item.title}</span>
								<span class="block truncate text-[0.6875rem] text-muted-foreground">{item.artists}</span>
							</span>
						</button>
					{:else}
						<p class="px-2 py-1.5 text-xs text-muted-foreground">{t('player.empty_queue')}</p>
					{/each}
				</div>
			</div>
		{/if}
	</div>
</div>

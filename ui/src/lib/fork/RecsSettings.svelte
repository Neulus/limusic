<script lang="ts">
	// Settings ▸ Playback ▸ Region & recommendations (fork). Where radio, autoplay, search and Home
	// turn when YouTube Music has nothing to give, as it has for listeners without Premium in Korea.
	// The source list reorders the way the lyrics sources do (LyricsSourcesSettings.svelte): drag a
	// row, or move its grip with the arrow keys; saved as it changes.
	import { onMount, tick, type Snippet } from 'svelte';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import {
		Alert02Icon,
		ArrowTurnBackwardIcon,
		DragDropVerticalIcon,
		Globe02Icon
	} from '@hugeicons/core-free-icons';
	import { Button } from '$lib/components/ui/button';
	import { Switch } from '$lib/components/ui/switch';
	import { toast } from '$lib/player.svelte';
	import * as recs from './recs';
	import { ft, type ForkKey } from './i18n';

	let { group, label }: { group: string; label: string } = $props();

	const CARD = 'divide-y divide-border/60 overflow-hidden rounded-xl border bg-card';
	const SOURCE_MIME = 'application/x-limusic-recs-source';
	/** Service names are brands, not translated. */
	const NAMES: Record<string, string> = {
		youtube: 'YouTube Music',
		deezer: 'Deezer',
		lastfm: 'Last.fm',
		listenbrainz: 'ListenBrainz'
	};
	const ABOUT: Record<string, ForkKey> = {
		youtube: 'recs.source.youtube',
		deezer: 'recs.source.deezer',
		lastfm: 'recs.source.lastfm',
		listenbrainz: 'recs.source.listenbrainz'
	};
	const MODES: { id: recs.RecsMode; key: ForkKey; hint: ForkKey }[] = [
		{ id: 'auto', key: 'recs.mode_auto', hint: 'recs.mode_auto_hint' },
		{ id: 'prefer', key: 'recs.mode_prefer', hint: 'recs.mode_prefer_hint' },
		{ id: 'off', key: 'recs.mode_off', hint: 'recs.mode_off_hint' }
	];

	type Row = { id: string; on: boolean };

	let cfg = $state<recs.RecsConfig | null>(null);
	let status = $state<recs.RecsStatus | null>(null);
	let failed = $state('');
	let rows = $state<Row[]>([]);
	let dragging = $state<number | null>(null);
	let list = $state<HTMLElement | null>(null);
	let announce = $state('');

	const name = (id: string) => NAMES[id] ?? id;
	const rank = $derived.by(() => {
		let n = 0;
		return rows.map((r) => (r.on ? ++n : null));
	});
	const noneOn = $derived(rows.length > 0 && rows.every((r) => !r.on));
	const encoded = $derived(rows.map((r) => (r.on ? r.id : `-${r.id}`)));
	const customized = $derived(encoded.join(',') !== recs.DEFAULT_RECS_SOURCES.join(','));
	const modeHint = $derived(MODES.find((m) => m.id === cfg?.mode)?.hint ?? 'recs.mode_auto_hint');

	function toRows(sources: string[]): Row[] {
		return sources.map((s) => (s.startsWith('-') ? { id: s.slice(1), on: false } : { id: s, on: true }));
	}

	async function save(patch: Partial<recs.RecsConfig>) {
		if (!cfg) return;
		const prev = $state.snapshot(cfg);
		const next = { ...prev, ...patch };
		cfg = next;
		try {
			await recs.recsSetConfig(next);
		} catch (e) {
			cfg = prev;
			rows = toRows(prev.sources);
			toast.error(String(e));
		}
	}

	function commit() {
		save({ sources: encoded });
	}

	function reset() {
		rows = toRows(recs.DEFAULT_RECS_SOURCES);
		commit();
	}

	function moveTo(to: number) {
		if (dragging === null || dragging === to) return;
		const next = rows.slice();
		next.splice(to, 0, ...next.splice(dragging, 1));
		rows = next;
		dragging = to;
	}

	async function nudge(i: number, by: number) {
		const to = i + by;
		if (to < 0 || to >= rows.length) return;
		const next = rows.slice();
		next.splice(to, 0, ...next.splice(i, 1));
		rows = next;
		commit();
		const row = rows[to];
		announce = ft('recs.moved_source', { name: name(row.id), position: to + 1, total: rows.length });
		await tick();
		list?.querySelector<HTMLElement>(`[data-grip="${row.id}"]`)?.focus();
	}

	function setOn(row: Row, on: boolean) {
		row.on = on;
		commit();
	}

	onMount(() => {
		Promise.allSettled([recs.recsGetConfig(), recs.recsStatus()]).then(([c, s]) => {
			if (c.status === 'fulfilled') {
				cfg = c.value;
				rows = toRows(c.value.sources);
			} else {
				failed = String(c.reason);
			}
			if (s.status === 'fulfilled') status = s.value;
		});
	});
</script>

{#snippet row(o: { title: string; desc?: string; control?: Snippet; tall?: boolean })}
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
	</div>
{/snippet}

<section class={group} id="settings-region">
	<h3 class={label}>{ft('recs.section')}</h3>
	{#if failed}
		<p class="px-1 text-xs text-destructive">{failed}</p>
	{:else if cfg}
		<div data-settings-card class={CARD}>
			{#if status}
				{@const active = status.restricted && cfg.mode !== 'off'}
				<div class="flex items-start gap-2.5 px-4 py-3">
					<HugeiconsIcon
						icon={status.restricted ? Alert02Icon : Globe02Icon}
						size={16}
						class="mt-px shrink-0 {active ? 'text-primary' : status.restricted ? 'text-destructive' : 'text-muted-foreground'}"
					/>
					<div class="min-w-0 text-xs leading-relaxed">
						<p class="font-medium {status.restricted ? '' : 'text-muted-foreground'}">
							{status.restricted
								? active
									? ft('recs.status_restricted')
									: ft('recs.status_restricted_off')
								: ft('recs.status_ok')}
						</p>
						<p class="text-muted-foreground">
							{status.lastfm ? ft('recs.lastfm_on') : ft('recs.lastfm_off')}{#if status.lastSource}
								· {ft('recs.last_source', { source: name(status.lastSource) })}{/if}
						</p>
					</div>
				</div>
			{/if}
			{@render row({ title: ft('recs.mode'), desc: ft(modeHint), control: modePicker, tall: true })}
			{@render row({
				title: ft('recs.search_fallback'),
				desc: ft('recs.search_fallback_hint'),
				control: searchSwitch,
				tall: true
			})}
			{@render row({
				title: ft('recs.home_fallback'),
				desc: ft('recs.home_fallback_hint'),
				control: homeSwitch,
				tall: true
			})}
		</div>

		<div data-settings-card class="mt-3 overflow-hidden rounded-xl border bg-card">
			<div data-setting-row class="flex items-start justify-between gap-6 px-4 py-3.5">
				<div class="min-w-0">
					<span class="text-sm font-medium">{ft('recs.sources')}</span>
					<p class="mt-1 max-w-prose text-xs leading-relaxed text-muted-foreground">{ft('recs.sources_hint')}</p>
				</div>
				<Button variant="ghost" size="sm" class="shrink-0 text-muted-foreground" disabled={!customized} onclick={reset}>
					<HugeiconsIcon icon={ArrowTurnBackwardIcon} size={15} strokeWidth={2} />
					{ft('common.reset')}
				</Button>
			</div>

			<div bind:this={list} role="list" class="divide-y divide-border/60 border-t border-border/60">
				{#each rows as r, i (r.id)}
					{@const unavailable = r.id === 'lastfm' && status !== null && !status.lastfm}
					<!-- No `animate:flip`, as in the lyrics sources: a moving hit box ping-pongs under the pointer. -->
					<div
						role="listitem"
						draggable="true"
						ondragstart={(e) => {
							dragging = i;
							if (!e.dataTransfer) return;
							e.dataTransfer.setData(SOURCE_MIME, r.id);
							e.dataTransfer.effectAllowed = 'move';
						}}
						ondragover={(e) => {
							if (dragging === null || !e.dataTransfer?.types.includes(SOURCE_MIME)) return;
							e.preventDefault();
							e.dataTransfer.dropEffect = 'move';
							const box = (e.currentTarget as HTMLElement).getBoundingClientRect();
							const past = e.clientY > box.top + box.height / 2;
							if (i > dragging ? past : !past) moveTo(i);
						}}
						ondragend={() => {
							dragging = null;
							commit();
						}}
						class="flex cursor-grab items-center gap-2 py-2.5 pl-1.5 pr-4 transition-colors {dragging === i
							? 'bg-muted opacity-60'
							: 'hover:bg-muted/40'}"
					>
						<button
							data-grip={r.id}
							aria-label={ft('recs.move_source', { name: name(r.id) })}
							onkeydown={(e) => {
								if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return;
								e.preventDefault();
								nudge(i, e.key === 'ArrowUp' ? -1 : 1);
							}}
							class="flex h-8 w-6 shrink-0 cursor-grab items-center justify-center rounded-md text-muted-foreground/50 outline-none transition-colors hover:text-foreground focus-visible:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
						>
							<HugeiconsIcon icon={DragDropVerticalIcon} class="h-4 w-4" />
						</button>
						<span
							class="flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-[11px] font-semibold tabular-nums transition-colors {r.on
								? 'bg-primary/12 text-primary'
								: 'bg-muted text-muted-foreground/50'}"
							aria-hidden="true"
						>
							{rank[i] ?? '–'}
						</span>
						<div class="min-w-0 flex-1 pl-1">
							<div class="flex items-center gap-2">
								<span class="truncate text-sm font-medium {r.on ? '' : 'text-muted-foreground'}">{name(r.id)}</span>
								{#if unavailable}
									<span
										class="shrink-0 rounded-full bg-muted px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-muted-foreground"
									>
										{ft('recs.unavailable')}
									</span>
								{/if}
							</div>
							{#if ABOUT[r.id]}
								<p class="mt-0.5 text-xs leading-snug text-muted-foreground {r.on ? '' : 'opacity-60'}">
									{ft(ABOUT[r.id])}
								</p>
							{/if}
						</div>
						<Switch
							size="sm"
							checked={r.on}
							onCheckedChange={(on) => setOn(r, on)}
							aria-label={ft('recs.use_source', { name: name(r.id) })}
						/>
					</div>
				{/each}
			</div>

			{#if noneOn}
				<p class="border-t border-border/60 bg-destructive/8 px-4 py-2.5 text-xs text-destructive">
					{ft('recs.sources_none')}
				</p>
			{/if}
			<div class="sr-only" aria-live="polite">{announce}</div>
		</div>
	{:else}
		<p class="px-1 text-sm text-muted-foreground">{ft('common.loading')}</p>
	{/if}
</section>

<!-- Segmented, like the audio quality picker: one exclusive choice. -->
{#snippet modePicker()}
	<div class="flex rounded-lg bg-muted p-0.5">
		{#each MODES as m (m.id)}
			<button
				type="button"
				onclick={() => save({ mode: m.id })}
				aria-pressed={cfg?.mode === m.id}
				class="cursor-pointer rounded-md px-3 py-1.5 text-xs font-medium whitespace-nowrap transition-colors {cfg?.mode ===
				m.id
					? 'bg-background text-foreground shadow-sm'
					: 'text-muted-foreground hover:text-foreground'}"
			>
				{ft(m.key)}
			</button>
		{/each}
	</div>
{/snippet}

{#snippet searchSwitch()}
	<Switch checked={cfg?.searchFallback ?? false} onCheckedChange={(v) => save({ searchFallback: v })} />
{/snippet}

{#snippet homeSwitch()}
	<Switch checked={cfg?.homeFallback ?? false} onCheckedChange={(v) => save({ homeFallback: v })} />
{/snippet}

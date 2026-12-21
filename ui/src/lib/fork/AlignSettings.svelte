<script lang="ts">
	// Settings ▸ Lyrics timing (fork): the on-device aligner that times lyrics word by word by
	// listening to the song. Every change writes the whole config at once (`align_set_config`) and
	// keeps the copy Rust validated; status comes live from `align-status`.
	import { onMount, type Snippet } from 'svelte';
	import { Button } from '$lib/components/ui/button';
	import { Input } from '$lib/components/ui/input';
	import { Switch } from '$lib/components/ui/switch';
	import * as Select from '$lib/components/ui/select';
	import { toast } from '$lib/player.svelte';
	import * as align from './align';
	import { alignState, loadAlign, saveAlignConfig } from './align-state.svelte';
	import { ft, type ForkKey } from './i18n';

	const GROUP = 'mb-7 last:mb-1';
	const LABEL = 'mb-2 px-1 text-[11px] font-semibold uppercase tracking-[0.08em] text-muted-foreground';
	const CARD = 'divide-y divide-border/60 overflow-hidden rounded-xl border bg-card';

	const MODES: align.AlignMode[] = ['off', 'unsynced', 'line', 'all'];

	const cfg = $derived(alignState.config);
	const status = $derived(alignState.status);
	let modelInput = $state('');
	let preparing = $state(false);
	let clearing = $state(false);

	const downloading = $derived(
		preparing || status?.runtime === 'downloading' || status?.model === 'downloading'
	);
	// The download row only shows while the runtime or the model still isn't ready.
	const needsPrepare = $derived(
		preparing || status?.runtime !== 'ready' || status?.model !== 'ready'
	);

	const quantOptions = $derived.by(() => {
		const list: align.AlignQuant[] = ['auto', ...(status?.quants ?? [])];
		// A precision saved earlier that the model doesn't (yet) list still shows as what is set.
		if (cfg && !list.includes(cfg.quant)) list.push(cfg.quant);
		return list.map((q) => ({ value: q, label: ft(`align.quant_${q}` as ForkKey) }));
	});

	const deviceOptions = $derived.by(() => {
		const list: align.AlignDevice[] = [];
		if (status?.autoSupported || cfg?.device === 'auto') list.push('auto');
		list.push('cpu');
		if (status?.gpuSupported || cfg?.device === 'gpu') list.push('gpu');
		return list.map((d) => ({ value: d, label: ft(`align.device_${d}` as ForkKey) }));
	});

	async function save(patch: Partial<align.AlignConfig>) {
		if (!(await saveAlignConfig(patch)) && alignState.saveError) toast.error(alignState.saveError);
	}

	async function saveModel() {
		const spec = modelInput.trim();
		if (!cfg || spec === cfg.model) return;
		// A refused spec stays in the box so it can be fixed; the reason shows under it.
		if (await saveAlignConfig({ model: spec })) modelInput = alignState.config?.model ?? spec;
	}

	async function prepare() {
		preparing = true;
		try {
			await align.alignPrepare();
		} catch (e) {
			toast.error(String(e));
		} finally {
			preparing = false;
		}
	}

	async function clearCache() {
		clearing = true;
		try {
			const n = await align.alignClearCache();
			toast.success(ft('align.cleared', { count: n }));
		} catch (e) {
			toast.error(String(e));
		} finally {
			clearing = false;
		}
	}

	function mb(bytes: number): string {
		return (bytes / 1_000_000).toFixed(1);
	}

	function progressText(): string {
		const parts: string[] = [];
		for (const what of ['runtime', 'model'] as const) {
			const p = alignState.progress[what];
			if (!p) continue;
			const name = ft(`align.progress_${what}` as ForkKey);
			parts.push(
				p.total > 0
					? ft('align.progress_of', { what: name, done: mb(p.done), total: mb(p.total) })
					: ft('align.progress_bytes', { what: name, done: mb(p.done) })
			);
		}
		return parts.join(' · ');
	}

	function jobText(job: NonNullable<align.AlignStatus['job']>): string {
		return ft('align.job_line', {
			stage: ft(`align.stage_${job.stage}` as ForkKey),
			percent: Math.round(job.progress * 100)
		});
	}

	onMount(() => {
		loadAlign().then(() => {
			modelInput = alignState.config?.model ?? '';
		});
	});
</script>

<!-- The dialog's row shape (SettingsDialog.svelte), so this tab looks like the others. -->
{#snippet row(o: { title: string; desc?: string; control?: Snippet; below?: Snippet; tall?: boolean })}
	<div data-setting-row class="px-4 py-3.5">
		<div class="flex {o.tall ? 'items-start' : 'items-center'} justify-between gap-6">
			<div class="min-w-0">
				<span class="text-sm font-medium">{o.title}</span>
				{#if o.desc}
					<p class="mt-1 max-w-prose text-xs leading-relaxed break-words text-muted-foreground">{o.desc}</p>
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
	{#if (!cfg || !status) && alignState.error}
		<p class="text-sm break-words text-destructive">{alignState.error}</p>
	{:else if !cfg || !status}
		<p class="text-sm text-muted-foreground">{ft('common.loading')}</p>
	{:else}
		<section class={GROUP}>
			<h3 class={LABEL}>{ft('align.sections.timing')}</h3>
			<div data-settings-card class={CARD}>
				{@render row({ title: ft('align.mode'), control: modeSelect })}
				{@render row({ title: ft('align.pick'), desc: ft('align.pick_hint'), control: pickSwitch, tall: true })}
				{@render row({ title: ft('align.line_zones'), desc: ft('align.line_zones_hint'), control: zonesSwitch, tall: true })}
			</div>
		</section>

		<section class={GROUP}>
			<h3 class={LABEL}>{ft('align.sections.model')}</h3>
			<div data-settings-card class={CARD}>
				{@render row({ title: ft('align.model'), desc: ft('align.model_hint'), below: modelField })}
				{@render row({
					title: ft('align.model_status'),
					desc: ft(`align.model_${status.model}` as ForkKey),
					below: status.modelError ? modelErrorLine : undefined
				})}
				{@render row({
					title: ft('align.runtime'),
					desc: ft(`align.runtime_${status.runtime}` as ForkKey),
					below: status.runtimeError ? runtimeErrorLine : undefined
				})}
				{#if needsPrepare}
					{@render row({
						title: ft('align.prepare'),
						desc: downloading && progressText() ? progressText() : ft('align.prepare_hint'),
						control: prepareButton,
						tall: true
					})}
				{/if}
			</div>
		</section>

		<section class={GROUP}>
			<h3 class={LABEL}>{ft('align.sections.performance')}</h3>
			<div data-settings-card class={CARD}>
				{@render row({ title: ft('align.quant'), desc: ft('align.quant_hint'), control: quantSelect, tall: true })}
				{@render row({ title: ft('align.device'), control: deviceSelect })}
			</div>
		</section>

		<section class={GROUP}>
			<h3 class={LABEL}>{ft('align.sections.status')}</h3>
			<div data-settings-card class={CARD}>
				{#if status.job}
					{@render row({ title: ft('align.job'), desc: jobText(status.job) })}
				{/if}
				{@render row({
					title: ft('align.clear'),
					desc: ft('align.clear_hint', { count: status.cachedSongs }),
					control: clearButton,
					tall: true
				})}
			</div>
		</section>
	{/if}
</div>

{#snippet modeSelect()}
	<Select.Root
		type="single"
		value={cfg?.mode ?? 'off'}
		onValueChange={(v) => save({ mode: v as align.AlignMode })}
	>
		<Select.Trigger class="w-56 shrink-0" aria-label={ft('align.mode')}>
			<span class="flex-1 truncate text-left">{ft(`align.mode_${cfg?.mode ?? 'off'}` as ForkKey)}</span>
		</Select.Trigger>
		<Select.Content>
			{#each MODES as m (m)}
				{@const label = ft(`align.mode_${m}` as ForkKey)}
				<Select.Item value={m} {label}>{label}</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

{#snippet pickSwitch()}
	<Switch checked={cfg?.pickSource ?? false} onCheckedChange={(v) => save({ pickSource: v })} />
{/snippet}

{#snippet zonesSwitch()}
	<Switch checked={cfg?.lineZones ?? true} onCheckedChange={(v) => save({ lineZones: v })} />
{/snippet}

{#snippet modelField()}
	<form
		onsubmit={(e) => {
			e.preventDefault();
			saveModel();
		}}
	>
		<Input
			class="h-8 font-mono text-xs"
			bind:value={modelInput}
			onblur={saveModel}
			placeholder={ft('align.model_placeholder')}
			aria-label={ft('align.model')}
			autocomplete="off"
			spellcheck={false}
		/>
	</form>
	{#if alignState.saveError}
		<p class="mt-2 break-words text-xs text-destructive">{alignState.saveError}</p>
	{/if}
{/snippet}

{#snippet modelErrorLine()}
	<p class="break-words font-mono text-[11px] text-destructive">{status?.modelError}</p>
{/snippet}

{#snippet runtimeErrorLine()}
	<p class="break-words font-mono text-[11px] text-destructive">{status?.runtimeError}</p>
{/snippet}

{#snippet prepareButton()}
	<Button size="sm" variant="outline" disabled={downloading || status?.model === 'unset'} onclick={prepare}>
		{downloading ? ft('align.prepare_running') : ft('align.prepare_button')}
	</Button>
{/snippet}

{#snippet quantSelect()}
	<Select.Root
		type="single"
		value={cfg?.quant ?? 'auto'}
		onValueChange={(v) => save({ quant: v as align.AlignQuant })}
	>
		<Select.Trigger class="w-56 shrink-0" aria-label={ft('align.quant')}>
			<span class="flex-1 truncate text-left">
				{quantOptions.find((o) => o.value === cfg?.quant)?.label ?? cfg?.quant}
			</span>
		</Select.Trigger>
		<Select.Content>
			{#each quantOptions as opt (opt.value)}
				<Select.Item value={opt.value} label={opt.label}>{opt.label}</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

{#snippet deviceSelect()}
	<Select.Root
		type="single"
		value={cfg?.device ?? 'cpu'}
		onValueChange={(v) => save({ device: v as align.AlignDevice })}
	>
		<Select.Trigger class="w-56 shrink-0" aria-label={ft('align.device')}>
			<span class="flex-1 truncate text-left">
				{deviceOptions.find((o) => o.value === cfg?.device)?.label ?? cfg?.device}
			</span>
		</Select.Trigger>
		<Select.Content>
			{#each deviceOptions as opt (opt.value)}
				<Select.Item value={opt.value} label={opt.label}>{opt.label}</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

{#snippet clearButton()}
	<Button size="sm" variant="outline" disabled={clearing || status?.cachedSongs === 0} onclick={clearCache}>
		{clearing ? ft('common.loading') : ft('align.clear_button')}
	</Button>
{/snippet}

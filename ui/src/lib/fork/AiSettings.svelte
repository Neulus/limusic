<script lang="ts">
	// Settings ▸ AI translation (fork). Its own tab, like Scrobbling: a provider account to sign in
	// to, a model to pick and a cache server are too much for a corner of Playback ▸ Lyrics. Every
	// change writes the whole config at once (`ai_set_config`), as the other integrations do.
	import { onMount, type Snippet } from 'svelte';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import { Alert02Icon, RefreshIcon } from '@hugeicons/core-free-icons';
	import { Button } from '$lib/components/ui/button';
	import { Input } from '$lib/components/ui/input';
	import { Switch } from '$lib/components/ui/switch';
	import * as Select from '$lib/components/ui/select';
	import LimusicLoader from '$lib/components/LimusicLoader.svelte';
	import { toast } from '$lib/player.svelte';
	import { currentLocale, LOCALES } from '$lib/i18n.svelte';
	import * as ai from './ai';
	import { aiState, loadAiConfig, saveAiConfig } from './ai-state.svelte';
	import AiLoginPanel from './AiLoginPanel.svelte';
	import { ft } from './i18n';

	const GROUP = 'mb-7 last:mb-1';
	const LABEL = 'mb-2 px-1 text-[11px] font-semibold uppercase tracking-[0.08em] text-muted-foreground';
	const CARD = 'divide-y divide-border/60 overflow-hidden rounded-xl border bg-card';

	/** Offered whatever the UI language is; the app's own language is the first choice. */
	const TARGETS = ['ko', 'en', 'ja', 'zh-Hans', 'zh-Hant', 'es', 'fr', 'de', 'pt-BR', 'ru', 'vi', 'id', 'th'];
	/** Select values can't be empty, so the "follow something else" choices get a token. */
	const FOLLOW_APP = ':app';
	const DEFAULT_MODEL = ':default';
	const AUTO_REASONING = ':auto';
	const REASONING_LABELS: Record<string, () => string> = {
		off: () => ft('ai.reasoning_off'),
		minimal: () => ft('ai.reasoning_minimal'),
		low: () => ft('ai.reasoning_low'),
		medium: () => ft('ai.reasoning_medium'),
		high: () => ft('ai.reasoning_high'),
		xhigh: () => ft('ai.reasoning_xhigh'),
		max: () => ft('ai.reasoning_max')
	};

	const cfg = $derived(aiState.config);
	let runtime = $state<ai.AiRuntime | null>(null);
	let checking = $state(false);
	let providers = $state<ai.AiProvider[]>([]);
	let models = $state<ai.AiModel[]>([]);
	/** Whose models `models` are, so a slow answer for the previous provider is dropped. */
	let modelsFor = '';
	let loginFor = $state<string | null>(null);
	let apiKey = $state('');
	let savingKey = $state(false);
	let signingOut = $state(false);
	let sharedUrl = $state('');
	let sharedToken = $state('');
	let clearing = $state(false);

	const current = $derived(providers.find((p) => p.id === cfg?.provider) ?? null);

	function langName(id: string): string {
		const l = LOCALES.find((x) => x.id === id);
		if (!l) return id;
		return l.nativeLabel === l.englishLabel ? l.nativeLabel : `${l.nativeLabel} · ${l.englishLabel}`;
	}

	const targetOptions = $derived.by(() => {
		const app = LOCALES.find((l) => l.id === currentLocale.id)?.nativeLabel ?? currentLocale.id;
		const ids = cfg?.targetLang && !TARGETS.includes(cfg.targetLang) ? [...TARGETS, cfg.targetLang] : TARGETS;
		return [
			{ value: FOLLOW_APP, label: ft('ai.target_app', { language: app }) },
			...ids.map((id) => ({ value: id, label: langName(id) }))
		];
	});
	const targetValue = $derived(cfg?.targetLang || FOLLOW_APP);

	const modelOptions = $derived.by(() => {
		const def = current?.defaultModel;
		const list = models.map((m) => ({
			value: m.id,
			label: m.name && m.name !== m.id ? `${m.name} (${m.id})` : m.id,
			reasoning: m.reasoning
		}));
		// A model saved earlier that the provider no longer lists still shows as what is set.
		if (cfg?.model && !models.some((m) => m.id === cfg.model)) {
			list.unshift({ value: cfg.model, label: cfg.model, reasoning: false });
		}
		return [
			{
				value: DEFAULT_MODEL,
				label: def ? ft('ai.model_default', { model: def }) : ft('ai.model_default_plain'),
				reasoning: false
			},
			...list
		];
	});
	const modelValue = $derived(cfg?.model || DEFAULT_MODEL);

	const activeModel = $derived.by(() => {
		const id = cfg?.model || current?.defaultModel || '';
		return models.find((m) => m.id === id) ?? null;
	});

	const reasoningLevels = $derived.by(() => {
		const supported = activeModel?.thinkingLevels ?? [];
		if (supported.length > 0) return supported;
		return activeModel?.reasoning ? ['off', 'minimal', 'low', 'medium', 'high'] : [];
	});

	const showReasoning = $derived(reasoningLevels.length > 1 || !!cfg?.reasoningEffort);

	const reasoningOptions = $derived.by(() => {
		const levels = [...reasoningLevels];
		if (cfg?.reasoningEffort && !levels.includes(cfg.reasoningEffort)) {
			levels.push(cfg.reasoningEffort);
		}
		return [
			{ value: AUTO_REASONING, label: ft('ai.reasoning_auto') },
			...levels.map((l) => ({ value: l, label: REASONING_LABELS[l]?.() ?? l }))
		];
	});
	const reasoningValue = $derived(cfg?.reasoningEffort || AUTO_REASONING);

	async function save(patch: Partial<ai.AiConfig>) {
		try {
			await saveAiConfig(patch);
		} catch (e) {
			toast.error(String(e));
		}
	}

	async function checkRuntime() {
		checking = true;
		try {
			runtime = await ai.aiRuntime();
		} catch (e) {
			runtime = { available: false, version: null, piAi: null, error: String(e) };
		} finally {
			checking = false;
		}
		if (runtime.available) await loadProviders();
	}

	async function loadProviders() {
		try {
			providers = await ai.aiProviders();
		} catch (e) {
			providers = [];
			toast.error(String(e));
			return;
		}
		if (cfg) await loadModels(cfg.provider);
	}

	async function loadModels(provider: string) {
		modelsFor = provider;
		models = [];
		if (!providers.some((p) => p.id === provider)) return;
		try {
			const list = await ai.aiModels(provider);
			if (modelsFor === provider) models = list;
		} catch (e) {
			if (modelsFor === provider) toast.error(String(e));
		}
	}

	async function setProvider(id: string) {
		if (!cfg || id === cfg.provider) return;
		loginFor = null;
		apiKey = '';
		await save({ provider: id, model: '' });
		await loadModels(id);
	}

	async function saveApiKey() {
		if (!current || !apiKey.trim()) return;
		savingKey = true;
		try {
			await ai.aiSetApiKey(current.id, apiKey.trim());
			apiKey = '';
			toast.success(ft('ai.api_key_saved', { provider: current.name }));
			await loadProviders();
		} catch (e) {
			toast.error(String(e));
		} finally {
			savingKey = false;
		}
	}

	async function signOut() {
		if (!current) return;
		const name = current.name;
		signingOut = true;
		try {
			await ai.aiLogout(current.id);
			toast.success(ft('ai.signed_out', { provider: name }));
			await loadProviders();
		} catch (e) {
			toast.error(String(e));
		} finally {
			signingOut = false;
		}
	}

	async function loginFinished(ok: boolean) {
		loginFor = null;
		if (ok) await loadProviders();
	}

	async function saveShared() {
		await save({ sharedUrl: sharedUrl.trim(), sharedToken: sharedToken.trim() });
		toast.success(ft('ai.shared_saved'));
	}

	async function clearCache() {
		clearing = true;
		try {
			const n = await ai.aiClearCache();
			toast.success(ft('ai.cleared', { count: n }));
		} catch (e) {
			toast.error(String(e));
		} finally {
			clearing = false;
		}
	}

	function accountText(p: ai.AiProvider): string {
		if (!p.configured) {
			const out = ft('ai.account_signed_out', { provider: p.name });
			return p.oauthLabel ? `${out} · ${ft('ai.sign_in_with', { label: p.oauthLabel })}` : out;
		}
		const who = ft('ai.account_signed_in', { provider: p.name });
		return p.source ? `${who} · ${ft('ai.account_source', { source: p.source })}` : who;
	}

	function runtimeText(): string {
		if (!runtime) return ft('ai.runtime_checking');
		if (!runtime.available) return ft('ai.runtime_unavailable');
		return ft('ai.runtime_ok', { version: runtime.version ?? '?', piAi: runtime.piAi ?? '?' });
	}

	onMount(() => {
		loadAiConfig(true).then(() => {
			if (!aiState.config) return;
			sharedUrl = aiState.config.sharedUrl;
			sharedToken = aiState.config.sharedToken;
			checkRuntime();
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
	{#if !cfg && aiState.error}
		<p class="text-sm break-words text-destructive">{aiState.error}</p>
	{:else if !cfg}
		<p class="text-sm text-muted-foreground">{ft('common.loading')}</p>
	{:else}
		{#if runtime && !runtime.available}
			<div class="mb-5 flex items-start gap-2.5 rounded-xl border border-destructive/40 bg-destructive/8 px-4 py-3">
				<HugeiconsIcon icon={Alert02Icon} size={16} class="mt-px shrink-0 text-destructive" />
				<div class="min-w-0 flex-1">
					<p class="text-xs leading-relaxed text-destructive">{ft('ai.runtime_missing')}</p>
					{#if runtime.error}
						<p class="mt-1 break-words font-mono text-[11px] text-muted-foreground">{runtime.error}</p>
					{/if}
				</div>
				<Button size="xs" variant="outline" disabled={checking} onclick={checkRuntime}>
					<HugeiconsIcon icon={RefreshIcon} size={13} />
					{ft('ai.runtime_retry')}
				</Button>
			</div>
		{/if}

		<section class={GROUP}>
			<h3 class={LABEL}>{ft('ai.sections.translation')}</h3>
			<div data-settings-card class={CARD}>
				{@render row({ title: ft('ai.enable'), desc: ft('ai.enable_hint'), control: enableSwitch, tall: true })}
				{#if cfg.enabled}
					{@render row({ title: ft('ai.auto'), desc: ft('ai.auto_hint'), control: autoSwitch, tall: true })}
					{@render row({ title: ft('ai.target'), desc: ft('ai.target_hint'), control: targetSelect })}
					{@render row({ title: ft('ai.prefer'), desc: ft('ai.prefer_hint'), control: preferSwitch, tall: true })}
				{/if}
			</div>
		</section>

		{#if cfg.enabled}
			<section class={GROUP}>
				<h3 class={LABEL}>{ft('ai.sections.provider')}</h3>
				<div data-settings-card class={CARD}>
					{@render row({
						title: ft('ai.provider'),
						desc: providers.length ? ft('ai.provider_hint') : ft('ai.provider_none'),
						control: providerSelect,
						tall: true
					})}
					{#if current}
						{@render row({
							title: ft('ai.account'),
							desc: accountText(current),
							control: accountControl,
							below: loginFor === current.id || (current.apiKey && !current.configured) ? accountBelow : undefined,
							tall: true
						})}
						{@render row({ title: ft('ai.model'), desc: ft('ai.model_hint'), control: modelSelect })}
						{#if showReasoning}
							{@render row({
								title: ft('ai.reasoning_effort'),
								desc: ft('ai.reasoning_effort_hint'),
								control: reasoningSelect,
								tall: true
							})}
						{/if}
					{/if}
				</div>
			</section>

			<section class={GROUP}>
				<h3 class={LABEL}>{ft('ai.sections.shared')}</h3>
				<div data-settings-card class={CARD}>
					{@render row({
						title: ft('ai.shared_read'),
						desc: ft('ai.shared_read_hint'),
						control: sharedReadSwitch,
						tall: true
					})}
					{#if cfg.sharedRead}
						{@render row({
							title: ft('ai.accept_other'),
							desc: ft('ai.accept_other_hint'),
							control: acceptOtherSwitch,
							tall: true
						})}
					{/if}
					{@render row({
						title: ft('ai.shared_write'),
						desc: ft('ai.shared_write_hint'),
						control: sharedWriteSwitch,
						tall: true
					})}
					{@render row({ title: ft('ai.shared_server'), desc: ft('ai.shared_server_hint'), below: sharedForm })}
				</div>
			</section>
		{/if}

		<section class={GROUP}>
			<h3 class={LABEL}>{ft('ai.sections.status')}</h3>
			<div data-settings-card class={CARD}>
				{@render row({ title: ft('ai.runtime'), desc: runtimeText(), control: runtimeControl })}
				{@render row({ title: ft('ai.clear'), desc: ft('ai.clear_hint'), control: clearButton, tall: true })}
			</div>
		</section>
	{/if}
</div>

{#snippet enableSwitch()}
	<Switch checked={cfg?.enabled ?? false} onCheckedChange={(v) => save({ enabled: v })} />
{/snippet}

{#snippet autoSwitch()}
	<Switch checked={cfg?.auto ?? false} onCheckedChange={(v) => save({ auto: v })} />
{/snippet}

{#snippet preferSwitch()}
	<Switch checked={cfg?.preferOverProvider ?? false} onCheckedChange={(v) => save({ preferOverProvider: v })} />
{/snippet}

{#snippet sharedReadSwitch()}
	<Switch checked={cfg?.sharedRead ?? false} onCheckedChange={(v) => save({ sharedRead: v })} />
{/snippet}

{#snippet acceptOtherSwitch()}
	<Switch checked={cfg?.acceptOtherModels ?? false} onCheckedChange={(v) => save({ acceptOtherModels: v })} />
{/snippet}

{#snippet sharedWriteSwitch()}
	<Switch checked={cfg?.sharedWrite ?? false} onCheckedChange={(v) => save({ sharedWrite: v })} />
{/snippet}

{#snippet targetSelect()}
	<Select.Root
		type="single"
		value={targetValue}
		onValueChange={(v) => save({ targetLang: v === FOLLOW_APP ? '' : v })}
	>
		<Select.Trigger class="w-56 shrink-0" aria-label={ft('ai.target')}>
			<span class="flex-1 truncate text-left">
				{targetOptions.find((o) => o.value === targetValue)?.label ?? targetValue}
			</span>
		</Select.Trigger>
		<Select.Content>
			{#each targetOptions as opt (opt.value)}
				<Select.Item value={opt.value} label={opt.label}>{opt.label}</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

{#snippet providerSelect()}
	<Select.Root type="single" value={cfg?.provider ?? ''} onValueChange={setProvider}>
		<Select.Trigger class="w-56 shrink-0" aria-label={ft('ai.provider')}>
			<span class="flex-1 truncate text-left">{current?.name ?? cfg?.provider ?? ''}</span>
		</Select.Trigger>
		<Select.Content>
			{#each providers as p (p.id)}
				<Select.Item value={p.id} label={p.name}>
					<span class="flex min-w-0 flex-1 items-center gap-2">
						<span class="truncate">{p.name}</span>
						{#if p.subscription}
							<span class="shrink-0 rounded-full bg-muted px-1.5 text-[10px] text-muted-foreground">
								{ft('ai.provider_subscription')}
							</span>
						{/if}
						<span class="ml-auto shrink-0 text-[11px] {p.configured ? 'text-primary' : 'text-muted-foreground'}">
							{p.configured ? ft('ai.provider_signed_in') : ft('ai.provider_not_set_up')}
						</span>
					</span>
				</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

{#snippet modelSelect()}
	<Select.Root
		type="single"
		value={modelValue}
		onValueChange={(v) => save({ model: v === DEFAULT_MODEL ? '' : v })}
	>
		<Select.Trigger class="w-56 shrink-0" aria-label={ft('ai.model')}>
			<span class="flex-1 truncate text-left">
				{modelOptions.find((o) => o.value === modelValue)?.label ?? modelValue}
			</span>
		</Select.Trigger>
		<Select.Content>
			{#each modelOptions as opt (opt.value)}
				<Select.Item value={opt.value} label={opt.label}>
					<span class="truncate">{opt.label}</span>
					{#if opt.reasoning}
						<span class="ml-auto shrink-0 text-[10px] text-muted-foreground">{ft('ai.model_reasoning')}</span>
					{/if}
				</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

{#snippet reasoningSelect()}
	<Select.Root
		type="single"
		value={reasoningValue}
		onValueChange={(v) => save({ reasoningEffort: v === AUTO_REASONING ? '' : v })}
	>
		<Select.Trigger class="w-56 shrink-0" aria-label={ft('ai.reasoning_effort')}>
			<span class="flex-1 truncate text-left">
				{reasoningOptions.find((o) => o.value === reasoningValue)?.label ?? reasoningValue}
			</span>
		</Select.Trigger>
		<Select.Content>
			{#each reasoningOptions as opt (opt.value)}
				<Select.Item value={opt.value} label={opt.label}>{opt.label}</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

{#snippet accountControl()}
	{#if current?.configured}
		<Button size="sm" variant="outline" disabled={signingOut} onclick={signOut}>{ft('ai.sign_out')}</Button>
	{:else if current?.oauth && loginFor !== current.id}
		<Button size="sm" onclick={() => current && (loginFor = current.id)}>{ft('ai.sign_in')}</Button>
	{/if}
{/snippet}

{#snippet accountBelow()}
	<div class="space-y-3">
		{#if current && loginFor === current.id}
			<AiLoginPanel provider={current} onfinish={loginFinished} />
		{/if}
		{#if current?.apiKey && !current.configured}
			<div>
				<p class="mb-1.5 text-xs font-medium">{current.oauth ? ft('ai.api_key_or') : ft('ai.api_key')}</p>
				<form
					class="flex gap-2"
					onsubmit={(e) => {
						e.preventDefault();
						saveApiKey();
					}}
				>
					<Input
						class="h-8 font-mono text-xs"
						type="password"
						bind:value={apiKey}
						placeholder={ft('ai.api_key_placeholder')}
						aria-label={ft('ai.api_key')}
						autocomplete="off"
						spellcheck={false}
					/>
					<Button type="submit" size="sm" disabled={savingKey || !apiKey.trim()}>{ft('common.save')}</Button>
				</form>
				<p class="mt-1.5 text-xs text-muted-foreground">{ft('ai.api_key_hint')}</p>
			</div>
		{/if}
	</div>
{/snippet}

{#snippet sharedForm()}
	<form
		class="flex flex-col gap-2"
		onsubmit={(e) => {
			e.preventDefault();
			saveShared();
		}}
	>
		<Input
			class="h-8 font-mono text-xs"
			bind:value={sharedUrl}
			placeholder={ft('ai.shared_url_placeholder')}
			aria-label={ft('ai.shared_server')}
			autocomplete="off"
			spellcheck={false}
		/>
		<div class="flex gap-2">
			<Input
				class="h-8 font-mono text-xs"
				type="password"
				bind:value={sharedToken}
				placeholder={ft('ai.shared_token_placeholder')}
				aria-label={ft('ai.shared_token_placeholder')}
				autocomplete="off"
				spellcheck={false}
			/>
			<Button
				type="submit"
				variant="outline"
				size="sm"
				disabled={sharedUrl.trim() === (cfg?.sharedUrl ?? '') && sharedToken.trim() === (cfg?.sharedToken ?? '')}
			>
				{ft('common.save')}
			</Button>
		</div>
	</form>
{/snippet}

{#snippet runtimeControl()}
	{#if checking}
		<LimusicLoader class="size-5" />
	{:else}
		<Button size="icon-sm" variant="ghost" onclick={checkRuntime} title={ft('ai.runtime_retry')} aria-label={ft('ai.runtime_retry')}>
			<HugeiconsIcon icon={RefreshIcon} size={15} />
		</Button>
	{/if}
{/snippet}

{#snippet clearButton()}
	<Button size="sm" variant="outline" disabled={clearing} onclick={clearCache}>
		{clearing ? ft('common.loading') : ft('ai.clear_button')}
	</Button>
{/snippet}

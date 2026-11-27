<script lang="ts">
	// A provider sign-in as it happens, driven by `ai-login` events: the browser link (Rust has
	// already opened it), a device code, progress, and whatever the flow asks the user to type. Mounted
	// for one sign-in; unmounting before it ends cancels it.
	import { onMount } from 'svelte';
	import type { UnlistenFn } from '@tauri-apps/api/event';
	import { HugeiconsIcon } from '@hugeicons/svelte';
	import { Copy01Icon, LinkSquare02Icon, Alert02Icon } from '@hugeicons/core-free-icons';
	import { Button } from '$lib/components/ui/button';
	import { Input } from '$lib/components/ui/input';
	import LimusicLoader from '$lib/components/LimusicLoader.svelte';
	import { copyText } from '$lib/clipboard';
	import * as api from '$lib/api';
	import { toast } from '$lib/player.svelte';
	import * as ai from './ai';
	import { ft } from './i18n';

	let { provider, onfinish }: { provider: ai.AiProvider; onfinish: (ok: boolean) => void } = $props();

	let loginId = $state<string | null>(null);
	let authUrl = $state<{ url: string; instructions?: string } | null>(null);
	let device = $state<{ userCode: string; verificationUri: string } | null>(null);
	let progress = $state('');
	let notes = $state<{ message: string; links?: ai.AiLoginLink[] }[]>([]);
	let prompts = $state<ai.AiLoginPrompt[]>([]);
	let answers = $state<Record<string, string>>({});
	let sending = $state<string | null>(null);
	let error = $state<string | null>(null);
	let copied = $state<'link' | 'code' | null>(null);
	/** No more events matter: done, failed, or given up on. Not state: nothing renders from it. */
	let over = false;
	let abandoned = false;
	/** Which `start` is current, so a retry ignores the answer of the attempt it replaced. */
	let attempt = 0;
	/** `ai_login` may answer at once or only when the sign-in ends, so the id is taken from whichever
	 *  comes first: its return value or the first event while none is known. */
	function adopt(id: string) {
		if (loginId) return;
		loginId = id;
		if (abandoned) ai.aiLoginCancel(id).catch(() => {});
	}

	function onEvent(ev: ai.AiLoginEvent) {
		if (over) return;
		if (!loginId) adopt(ev.loginId);
		else if (ev.loginId !== loginId) return;
		switch (ev.type) {
			case 'auth_url':
				authUrl = { url: ev.url, instructions: ev.instructions };
				break;
			case 'device_code':
				device = { userCode: ev.userCode, verificationUri: ev.verificationUri };
				break;
			case 'progress':
				progress = ev.message;
				break;
			case 'info':
				notes = [...notes, { message: ev.message, links: ev.links }];
				break;
			case 'prompt':
				prompts = [...prompts.filter((p) => p.promptId !== ev.promptId), ev];
				break;
			case 'prompt_closed':
				prompts = prompts.filter((p) => p.promptId !== ev.promptId);
				break;
			case 'done':
				over = true;
				if (ev.ok) {
					toast.success(ft('ai.signed_in', { provider: provider.name }));
					onfinish(true);
				} else if (ev.error && /cancel/i.test(ev.error)) {
					onfinish(false);
				} else {
					error = ev.error || ft('login.unknown');
				}
				break;
		}
	}

	async function start() {
		const gen = ++attempt;
		over = false;
		loginId = null;
		authUrl = null;
		device = null;
		progress = '';
		notes = [];
		prompts = [];
		answers = {};
		error = null;
		try {
			const id = await ai.aiLogin(provider.id, 'oauth');
			if (gen === attempt) adopt(id);
		} catch (e) {
			if (gen !== attempt || over || abandoned) return;
			over = true;
			const msg = String(e);
			if (/cancel/i.test(msg)) onfinish(false);
			else error = msg;
		}
	}

	onMount(() => {
		let unlisten: UnlistenFn | null = null;
		let gone = false;
		// Listening first: the first events can arrive before `ai_login` returns.
		ai.onAiLogin(onEvent)
			.then((u) => {
				if (gone) return u();
				unlisten = u;
				start();
			})
			.catch((e) => {
				over = true;
				error = String(e);
			});
		return () => {
			gone = true;
			unlisten?.();
			if (!over) abandon();
		};
	});

	function abandon() {
		over = true;
		abandoned = true;
		if (loginId) ai.aiLoginCancel(loginId).catch(() => {});
	}

	function cancel() {
		abandon();
		onfinish(false);
	}

	async function respond(p: ai.AiLoginPrompt, value: string) {
		if (!value.trim() && p.kind !== 'select') return;
		sending = p.promptId;
		try {
			await ai.aiLoginRespond(p.promptId, p.kind === 'secret' ? value : value.trim());
			prompts = prompts.filter((x) => x.promptId !== p.promptId);
		} catch (e) {
			toast.error(String(e));
		} finally {
			sending = null;
		}
	}

	async function copy(what: 'link' | 'code', text: string) {
		try {
			await copyText(text);
			copied = what;
			setTimeout(() => {
				if (copied === what) copied = null;
			}, 2000);
		} catch (e) {
			toast.error(String(e));
		}
	}
</script>

<div class="space-y-3 rounded-lg border bg-muted/30 p-3">
	<div class="flex items-center gap-2">
		{#if !error}<LimusicLoader class="size-4" />{/if}
		<p class="min-w-0 flex-1 truncate text-sm font-medium">{ft('login.title', { provider: provider.name })}</p>
	</div>

	{#if authUrl}
		<div class="space-y-2">
			<p class="text-xs leading-relaxed text-muted-foreground">
				{authUrl.instructions || ft('login.browser_opened')}
			</p>
			<div class="flex flex-wrap gap-2">
				<Button size="xs" variant="secondary" onclick={() => authUrl && api.openExternal(authUrl.url)}>
					<HugeiconsIcon icon={LinkSquare02Icon} size={13} />
					{ft('login.open_page')}
				</Button>
				<Button size="xs" variant="outline" onclick={() => authUrl && copy('link', authUrl.url)}>
					<HugeiconsIcon icon={Copy01Icon} size={13} />
					{copied === 'link' ? ft('login.link_copied') : ft('login.copy_link')}
				</Button>
			</div>
			<p class="truncate font-mono text-[11px] text-muted-foreground" title={authUrl.url}>{authUrl.url}</p>
		</div>
	{/if}

	{#if device}
		<div class="space-y-2">
			<p class="text-xs text-muted-foreground">{ft('login.device_code')}</p>
			<div class="flex flex-wrap items-center gap-2">
				<code class="rounded-md border bg-background px-3 py-1.5 font-mono text-base font-semibold tracking-[0.2em] select-all">
					{device.userCode}
				</code>
				<Button size="xs" variant="outline" onclick={() => device && copy('code', device.userCode)}>
					<HugeiconsIcon icon={Copy01Icon} size={13} />
					{copied === 'code' ? ft('login.code_copied') : ft('login.copy_code')}
				</Button>
				<Button size="xs" variant="secondary" onclick={() => device && api.openExternal(device.verificationUri)}>
					<HugeiconsIcon icon={LinkSquare02Icon} size={13} />
					{ft('login.open_verification')}
				</Button>
			</div>
		</div>
	{/if}

	{#each notes as n, i (i)}
		<div class="space-y-1.5">
			<p class="text-xs leading-relaxed text-muted-foreground">{n.message}</p>
			{#if n.links?.length}
				<div class="flex flex-wrap gap-2">
					{#each n.links as l (l.url)}
						<Button size="xs" variant="outline" onclick={() => api.openExternal(l.url)}>
							<HugeiconsIcon icon={LinkSquare02Icon} size={13} />
							<span class="max-w-60 truncate">{l.label || l.url}</span>
						</Button>
					{/each}
				</div>
			{/if}
		</div>
	{/each}

	{#each prompts as p (p.promptId)}
		<div class="space-y-2">
			<p class="text-xs leading-relaxed">{p.message}</p>
			{#if p.kind === 'select'}
				<div class="flex flex-col gap-1">
					{#each p.options ?? [] as o (o.id)}
						<button
							type="button"
							disabled={sending === p.promptId}
							onclick={() => respond(p, o.id)}
							class="cursor-pointer rounded-md border bg-background px-3 py-2 text-left transition-colors hover:bg-muted disabled:pointer-events-none disabled:opacity-50"
						>
							<span class="block text-sm font-medium">{o.label}</span>
							{#if o.description}
								<span class="block text-xs text-muted-foreground">{o.description}</span>
							{/if}
						</button>
					{/each}
				</div>
			{:else}
				<form
					class="flex gap-2"
					onsubmit={(e) => {
						e.preventDefault();
						respond(p, answers[p.promptId] ?? '');
					}}
				>
					<Input
						class="h-8 text-xs {p.kind === 'text' ? '' : 'font-mono'}"
						type={p.kind === 'secret' ? 'password' : 'text'}
						bind:value={answers[p.promptId]}
						placeholder={p.placeholder ??
							(p.kind === 'manual_code' ? ft('login.manual_code_placeholder') : '')}
						aria-label={p.message}
						autocomplete="off"
						spellcheck={false}
					/>
					<Button
						type="submit"
						size="sm"
						disabled={sending === p.promptId || !(answers[p.promptId] ?? '').trim()}
					>
						{ft('common.continue')}
					</Button>
				</form>
			{/if}
		</div>
	{/each}

	{#if error}
		<p class="flex items-start gap-1.5 text-xs text-destructive">
			<HugeiconsIcon icon={Alert02Icon} size={14} class="mt-px shrink-0" />
			<span class="min-w-0 break-words">{ft('login.failed', { error })}</span>
		</p>
		<div class="flex gap-2">
			<Button size="sm" onclick={start}>{ft('login.try_again')}</Button>
			<Button size="sm" variant="ghost" onclick={() => onfinish(false)}>{ft('common.close')}</Button>
		</div>
	{:else}
		{#if !authUrl && !device && !prompts.length}
			<p class="text-xs text-muted-foreground">{progress || ft('login.waiting')}</p>
		{:else if progress}
			<p class="text-xs text-muted-foreground">{progress}</p>
		{/if}
		<Button size="sm" variant="ghost" onclick={cancel}>{ft('common.cancel')}</Button>
	{/if}
</div>

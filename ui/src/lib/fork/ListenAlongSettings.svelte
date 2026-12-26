<script lang="ts">
	import type { Snippet } from 'svelte';
	import { Input } from '$lib/components/ui/input';
	import { Switch } from '$lib/components/ui/switch';
	import * as api from '$lib/api';
	import { t } from '$lib/i18n.svelte';
	import { lt } from '$lib/lt.svelte';
	import { toast } from '$lib/player.svelte';
	import { setWebPref } from '$lib/webprefs';
	import { ft } from './i18n';

	type Row = { title: string; desc?: string; control?: Snippet };
	type Props = { group: string; label: string; card: string; row: Snippet<[Row]> };
	let { group, label, card, row }: Props = $props();

	let name = $state(lt.alwaysHostAs ?? localStorage.getItem('lt_name') ?? '');

	async function setAlwaysHost(on: boolean) {
		if (!on) return api.ltSetAlwaysHost(null);
		const username = name.trim();
		if (!username) return void toast.error(t('dialogs.listen_together.err_enter_name'));
		setWebPref('lt_name', username);
		await api.ltSetAlwaysHost(username);
	}
</script>

<section class={group}>
	<h3 class={label}>{ft('listen_along.section')}</h3>
	<div data-settings-card class={card}>
		{@render row({
			title: ft('listen_along.always_host'),
			desc: ft('listen_along.always_host_hint'),
			control: alwaysHostSwitch
		})}
		{@render row({ title: t('dialogs.listen_together.your_name'), control: nameInput })}
		{@render row({
			title: t('dialogs.listen_together.auto_admit'),
			desc: ft('listen_along.auto_admit_hint'),
			control: autoAdmitSwitch
		})}
	</div>
</section>

{#snippet alwaysHostSwitch()}
	<Switch
		bind:checked={() => lt.alwaysHostAs !== null, (on) => void setAlwaysHost(on)}
		aria-label={ft('listen_along.always_host')}
	/>
{/snippet}
{#snippet nameInput()}
	<Input
		class="w-48"
		bind:value={name}
		maxlength={24}
		disabled={lt.alwaysHostAs !== null}
		placeholder={t('dialogs.listen_together.your_name_placeholder')}
		aria-label={t('dialogs.listen_together.your_name')}
	/>
{/snippet}
{#snippet autoAdmitSwitch()}
	<Switch
		checked={lt.autoAdmit}
		onCheckedChange={(on) => api.ltSetAutoAdmit(on)}
		aria-label={t('dialogs.listen_together.auto_admit')}
	/>
{/snippet}

// Strings for the fork's own UI. Kept out of `$lib/locales/*.json`, which Weblate owns upstream: a
// key added there would conflict with every catalog update merged from upstream. Same rules as
// `t()`: keys are typed against the English catalog, anything missing or blank in the active
// language falls back to English, and `{name}` placeholders are filled from `params`.
import { currentLocale } from '$lib/i18n.svelte';
import en from './locales/en.json';
import ko from './locales/ko.json';

type Catalog = typeof en;
type DeepPartial<T> = { [K in keyof T]?: T[K] extends object ? DeepPartial<T[K]> : T[K] };
type NestedKeyOf<T extends object> = {
	[K in keyof T & string]: T[K] extends object ? `${K}.${NestedKeyOf<T[K]>}` : K;
}[keyof T & string];

export type ForkKey = NestedKeyOf<Catalog>;

const CATALOGS: Partial<Record<string, DeepPartial<Catalog>>> = { en, ko };

function lookup(cat: unknown, key: string): string | undefined {
	const v = key.split('.').reduce<unknown>((o, p) => (o as Record<string, unknown> | undefined)?.[p], cat);
	return typeof v === 'string' && v !== '' ? v : undefined;
}

/** Reactive like `t()`: reads `currentLocale.id`, so markup re-renders on a language change. */
export function ft(key: ForkKey, params?: Record<string, string | number>): string {
	const str = lookup(CATALOGS[currentLocale.id], key) ?? lookup(en, key) ?? key;
	if (!params) return str;
	return str.replace(/\{(\w+)\}/g, (_, k) => (params[k] !== undefined ? String(params[k]) : `{${k}}`));
}

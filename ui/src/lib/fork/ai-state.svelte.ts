// The AI translation config, shared by the settings tab and the lyrics footer's AI button, so
// switching AI off in Settings hides the button at once.
import { aiGetConfig, aiSetConfig, type AiConfig } from './ai';

/** `error`: why the last `ai_get_config` failed, for the settings tab to say instead of loading forever. */
export const aiState = $state({ config: null as AiConfig | null, error: null as string | null });

let pending: Promise<void> | null = null;

/** Loads the config once; `fresh` re-reads it (the settings tab does, on every open). */
export function loadAiConfig(fresh = false): Promise<void> {
	if (pending && !fresh) return pending;
	const p = aiGetConfig()
		.then((c) => {
			aiState.config = c;
			aiState.error = null;
		})
		.catch((e) => {
			console.warn('ai_get_config', e);
			aiState.error = String(e);
			if (pending === p) pending = null; // let the next caller try again
		});
	pending = p;
	return p;
}

/** Applies `patch` at once and writes the whole config; puts the old one back if Rust refuses. */
export async function saveAiConfig(patch: Partial<AiConfig>): Promise<void> {
	const prev = aiState.config;
	if (!prev) return;
	const next: AiConfig = { ...$state.snapshot(prev), ...patch };
	aiState.config = next;
	try {
		await aiSetConfig(next);
	} catch (e) {
		aiState.config = prev;
		throw e;
	}
}

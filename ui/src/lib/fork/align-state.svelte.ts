// The lyrics aligner's config and status, kept live by the backend's `align-status` and
// `align-progress` events once anything has loaded it.
import {
	alignGetConfig,
	alignSetConfig,
	alignStatus,
	onAlignProgress,
	onAlignStatus,
	type AlignConfig,
	type AlignProgress,
	type AlignStatus
} from './align';

type Bytes = Pick<AlignProgress, 'done' | 'total'>;

export const alignState = $state({
	config: null as AlignConfig | null,
	status: null as AlignStatus | null,
	/** Latest download progress of each part; dropped once that part stops downloading. */
	progress: { runtime: null as Bytes | null, model: null as Bytes | null },
	/** Why the last load failed, for the settings tab to say instead of loading forever. */
	error: null as string | null,
	/** Why the last `align_set_config` was refused; cleared by the next accepted save. */
	saveError: null as string | null
});

let listening = false;

function setStatus(s: AlignStatus) {
	alignState.status = s;
	if (s.runtime !== 'downloading') alignState.progress.runtime = null;
	if (s.model !== 'downloading') alignState.progress.model = null;
}

function listenOnce() {
	if (listening) return;
	listening = true;
	onAlignStatus(setStatus).catch((e) => console.warn('align-status', e));
	onAlignProgress((p) => {
		alignState.progress[p.what] = { done: p.done, total: p.total };
	}).catch((e) => console.warn('align-progress', e));
}

/** Reads the config and status (the settings tab does, on every open) and starts listening. */
export async function loadAlign(): Promise<void> {
	listenOnce();
	try {
		const [config, status] = await Promise.all([alignGetConfig(), alignStatus()]);
		alignState.config = config;
		setStatus(status);
		alignState.error = null;
	} catch (e) {
		console.warn('align load', e);
		alignState.error = String(e);
	}
}

/** Writes the whole config with `patch` applied and keeps Rust's validated copy. False if refused. */
export async function saveAlignConfig(patch: Partial<AlignConfig>): Promise<boolean> {
	const prev = alignState.config;
	if (!prev) return false;
	const next: AlignConfig = { ...$state.snapshot(prev), ...patch };
	alignState.config = next;
	try {
		alignState.config = await alignSetConfig(next);
		alignState.saveError = null;
		return true;
	} catch (e) {
		alignState.config = prev;
		alignState.saveError = String(e);
		return false;
	}
}

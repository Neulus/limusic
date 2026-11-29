// AI lyrics translation (fork): typed wrappers for the Rust commands in `src-tauri/src/ai/commands.rs`
// and the two events it emits. Shapes follow the fork's integration contract, §4.
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

export interface AiConfig {
	enabled: boolean;
	/** Translate as lyrics load. Off: only the lyrics footer's button does. */
	auto: boolean;
	provider: string;
	/** Empty: the provider's `defaultModel`. */
	model: string;
	/** Empty: fastest supported level; else `off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`. */
	reasoningEffort: string;
	/** BCP-47-ish (`ko`, `zh-Hans`, `pt-BR`). Empty: follow the app's UI language. */
	targetLang: string;
	/** AI replaces a translation the lyrics provider sent. */
	preferOverProvider: boolean;
	sharedRead: boolean;
	sharedWrite: boolean;
	acceptOtherModels: boolean;
	/** Empty: the server compiled into this build, if any. */
	sharedUrl: string;
	sharedToken: string;
}

export interface AiRuntime {
	available: boolean;
	version: string | null;
	piAi: string | null;
	error: string | null;
}

export interface AiProvider {
	id: string;
	name: string;
	apiKey: boolean;
	oauth: boolean;
	oauthLabel: string | null;
	subscription: boolean;
	configured: boolean;
	/** Where the credential comes from (the credential file, an environment variable). */
	source: string | null;
	defaultModel: string | null;
}

export interface AiModel {
	id: string;
	name: string;
	reasoning: boolean;
	thinkingLevels?: string[];
	contextWindow: number | null;
	/** $ per million tokens, when known. */
	input: number | null;
	output: number | null;
}

export type AiTranslationPhase =
	| 'idle'
	| 'queued'
	| 'translating'
	| 'done'
	| 'cached'
	| 'same_language'
	| 'error';

export interface AiTranslationState {
	videoId: string;
	state: AiTranslationPhase;
	/** `<provider>/<modelId>`. */
	model: string | null;
	error: string | null;
	origin: 'local' | 'shared' | 'fresh' | null;
}

export interface AiLoginLink {
	url: string;
	label?: string;
}

export interface AiLoginPromptOption {
	id: string;
	label: string;
	description?: string;
}

/** One step of a sign-in, as the sidecar reports it, and Rust's final `done`. */
export type AiLoginEvent = { loginId: string } & (
	| { type: 'auth_url'; url: string; instructions?: string }
	| { type: 'device_code'; userCode: string; verificationUri: string }
	| { type: 'progress'; message: string }
	| { type: 'info'; message: string; links?: AiLoginLink[] }
	| {
			type: 'prompt';
			promptId: string;
			kind: 'text' | 'secret' | 'select' | 'manual_code';
			message: string;
			placeholder?: string;
			options?: AiLoginPromptOption[];
	  }
	| { type: 'prompt_closed'; promptId: string }
	| { type: 'done'; ok: boolean; error?: string }
);

export type AiLoginPrompt = Extract<AiLoginEvent, { type: 'prompt' }>;

export const aiGetConfig = () => invoke<AiConfig>('ai_get_config');
export const aiSetConfig = (config: AiConfig) => invoke<void>('ai_set_config', { config });
/** Starts the sidecar if it isn't running and says hello. */
export const aiRuntime = () => invoke<AiRuntime>('ai_runtime');
export const aiProviders = () => invoke<AiProvider[]>('ai_providers');
export const aiModels = (provider: string) => invoke<AiModel[]>('ai_models', { provider });
/** Starts a sign-in; its steps arrive as `ai-login` events carrying the returned id. */
export const aiLogin = (provider: string, method: 'oauth' | 'api_key') =>
	invoke<string>('ai_login', { provider, method });
export const aiLoginRespond = (promptId: string, value: string) =>
	invoke<void>('ai_login_respond', { promptId, value });
export const aiLoginCancel = (loginId: string) => invoke<void>('ai_login_cancel', { loginId });
export const aiSetApiKey = (provider: string, key: string) =>
	invoke<void>('ai_set_api_key', { provider, key });
export const aiLogout = (provider: string) => invoke<void>('ai_logout', { provider });
/**
 * Translate this song now, whatever `auto` says. When `force` is true, bypasses local/shared
 * caches and same-language detection, calls the configured model freshly, and overrides any
 * built-in provider translation. Progress comes as `ai-translation` events.
 */
export const aiTranslateNow = (
	track: {
		videoId: string;
		title: string;
		artists: string;
		album?: string;
		duration?: number;
	},
	force = false
) =>
	invoke<void>('ai_translate_now', {
		videoId: track.videoId,
		title: track.title,
		artists: track.artists,
		album: track.album ?? null,
		duration: track.duration ?? null,
		force
	});
export const aiTranslationState = (videoId: string) =>
	invoke<AiTranslationState>('ai_translation_state', { videoId });
/** Drops every AI translation kept on this computer; resolves to how many there were. */
export const aiClearCache = () => invoke<number>('ai_clear_cache');

export interface AiTranslationStreamLine {
	index: number;
	text: string | null;
}

export interface AiTranslationStreamEvent {
	videoId: string;
	prefer: boolean;
	reset: boolean;
	updates: AiTranslationStreamLine[];
}

export const onAiLogin = (cb: (e: AiLoginEvent) => void): Promise<UnlistenFn> =>
	listen<AiLoginEvent>('ai-login', (e) => cb(e.payload));
export const onAiTranslation = (cb: (s: AiTranslationState) => void): Promise<UnlistenFn> =>
	listen<AiTranslationState>('ai-translation', (e) => cb(e.payload));
export const onAiTranslationStream = (cb: (e: AiTranslationStreamEvent) => void): Promise<UnlistenFn> =>
	listen<AiTranslationStreamEvent>('ai-translation-stream', (e) => cb(e.payload));

import {
  createModels,
  fauxAssistantMessage,
  fauxProvider,
  getSupportedThinkingLevels,
  isModelType,
  type Api,
  type ClassifierApi,
  type ClassifierModel,
  type CredentialStore,
  type FauxResponseFactory,
  type Model,
  type Models,
  type ModelThinkingLevel,
  type MutableModels,
  type Provider,
} from "@earendil-works/pi-ai";
import { builtinProviders } from "@earendil-works/pi-ai/providers/all";
import { fauxClassify, fauxTranslate } from "./faux.ts";
import { RpcError } from "./protocol.ts";

/** Never offered: Bedrock needs the AWS SDK, which the binary does not bundle. */
const EXCLUDED_PROVIDER = "amazon-bedrock";

export const FAUX_PROVIDER_ID = "faux";

export function buildModels(credentials: CredentialStore, options: { faux: boolean }): MutableModels {
  const models = createModels({ credentials });
  for (const provider of builtinProviders()) {
    if (provider.id === EXCLUDED_PROVIDER) continue;
    const usable = (provider.getAllModels?.() ?? provider.getModels()).some((model) => !isModelType(model, "image"));
    if (!usable && !provider.refreshModels) continue;
    models.setProvider(provider);
  }
  if (options.faux) models.setProvider(createFauxProvider());
  return models;
}

const FAUX_CLASSIFIER: ClassifierModel<ClassifierApi> = {
  type: "classifier",
  id: "faux-classifier",
  name: "Faux Classifier",
  api: "faux-classifier",
  provider: FAUX_PROVIDER_ID,
  baseUrl: "",
  input: ["text"],
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
  contextWindow: 64_000,
};

/**
 * Test-only provider (`LIMUSIC_AI_FAUX=1`): answers translation and word-matching requests
 * deterministically so the protocol can be exercised without network access.
 * It is keyless and always configured.
 */
function createFauxProvider(): Provider {
  const faux = fauxProvider({
    provider: FAUX_PROVIDER_ID,
    models: [{ id: "faux-translator", name: "Faux Translator", reasoning: false }],
  });
  // The faux queue is consumed per request; each step re-queues itself so it never runs dry.
  const step: FauxResponseFactory = (context) => {
    faux.appendResponses([step]);
    return fauxAssistantMessage(fauxTranslate(context));
  };
  faux.setResponses([step]);
  return {
    ...faux.provider,
    getAllModels: () => [...faux.provider.getModels(), FAUX_CLASSIFIER],
    classify: async (model, context) => fauxClassify(model, context),
  };
}

export interface ProviderInfo {
  id: string;
  name: string;
  apiKey: boolean;
  oauth: boolean;
  oauthLabel: string | null;
  subscription: boolean;
  configured: boolean;
  source: string | null;
  defaultModel: string | null;
}

export interface ClassifierProviderInfo extends ProviderInfo {
  models: Pick<ModelInfo, "id" | "name">[];
}

export interface ModelInfo {
  id: string;
  name: string;
  reasoning: boolean;
  thinkingLevels: ModelThinkingLevel[];
  contextWindow: number | null;
  input: number | null;
  output: number | null;
}

export function getProvider(models: Models, providerId: string): Provider {
  const provider = models.getProvider(providerId);
  if (!provider) throw new RpcError("unknown_provider", `Unknown provider: ${providerId}`);
  return provider;
}

async function authStatus(models: Models, providerId: string): Promise<{ configured: boolean; source: string | null }> {
  // checkAuth is local (no OAuth refresh); only providers that look configured pay for getAuth.
  const check = await models.checkAuth(providerId).catch(() => undefined);
  if (!check) return { configured: false, source: null };
  try {
    const auth = await models.getAuth(providerId);
    return { configured: auth !== undefined, source: auth?.source ?? check.source ?? null };
  } catch (error) {
    console.error(`[limusic-ai] auth for ${providerId} is broken: ${(error as Error).message}`);
    return { configured: false, source: check.source ?? null };
  }
}

async function describeProvider(models: Models, provider: Provider): Promise<Omit<ProviderInfo, "defaultModel">> {
  const status = await authStatus(models, provider.id);
  const oauth = provider.auth.oauth;
  return {
    id: provider.id,
    name: provider.name,
    apiKey: Boolean(provider.auth.apiKey?.login),
    oauth: Boolean(oauth),
    oauthLabel: oauth ? (oauth.loginLabel ?? oauth.name) : null,
    subscription: Boolean(oauth?.isSubscription),
    configured: status.configured,
    source: status.source,
  };
}

/** Every registered chat provider (the faux provider is only registered under `LIMUSIC_AI_FAUX=1`). */
export async function listProviders(models: Models): Promise<ProviderInfo[]> {
  const chat = models.getProviders().filter((provider) => provider.getModels().length > 0 || provider.refreshModels);
  return Promise.all(
    chat.map(async (provider) => ({
      ...(await describeProvider(models, provider)),
      defaultModel: pickDefaultModel(models.getModels(provider.id))?.id ?? null,
    })),
  );
}

const MIN_CLASSIFIER_CONTEXT = 32_000;

async function offeredClassifiers(
  models: Models,
  providerId: string,
  configured: boolean,
): Promise<ClassifierModel<ClassifierApi>[]> {
  const catalog = configured
    ? await models.getAvailableOfType("classifier", providerId)
    : models.getModelsOfType("classifier", providerId);
  return catalog.filter((model) => model.contextWindow >= MIN_CLASSIFIER_CONTEXT);
}

export async function listClassifierProviders(models: Models): Promise<ClassifierProviderInfo[]> {
  const classifying = models
    .getProviders()
    .filter((provider) => models.getModelsOfType("classifier", provider.id).length > 0);
  return Promise.all(
    classifying.map(async (provider) => {
      const info = await describeProvider(models, provider);
      const offered = await offeredClassifiers(models, provider.id, info.configured);
      return {
        ...info,
        defaultModel: pickDefaultClassifier(offered)?.id ?? null,
        models: offered.map(({ id, name }) => ({ id, name })),
      };
    }),
  );
}

export function pickDefaultClassifier(
  offered: readonly ClassifierModel<ClassifierApi>[],
): ClassifierModel<ClassifierApi> | undefined {
  const jevs = offered.filter((model) => /(^|\/)jev(-|$)/i.test(model.id) && !/free/i.test(model.id));
  const unversioned = jevs.find((model) => /(^|\/)jev(-latest)?$/i.test(model.id));
  const newest = jevs.toSorted((a, b) => b.id.localeCompare(a.id, "en", { numeric: true }))[0];
  return unversioned ?? newest ?? offered[0];
}

export async function resolveClassifier(
  models: Models,
  providerId: string,
  modelId: string,
): Promise<ClassifierModel<ClassifierApi>> {
  getProvider(models, providerId);
  if (modelId.trim().length === 0) {
    const { configured } = await authStatus(models, providerId);
    const fallback = pickDefaultClassifier(await offeredClassifiers(models, providerId, configured));
    if (!fallback) throw new RpcError("unknown_model", `Provider ${providerId} offers no classifier models`);
    return fallback;
  }
  const model = models.getModelOfType("classifier", providerId, modelId);
  if (!model) throw new RpcError("unknown_model", `Unknown classifier model ${providerId}/${modelId}`);
  return model;
}

export function listModels(models: Models, providerId: string): ModelInfo[] {
  getProvider(models, providerId);
  return models.getModels(providerId).map((model) => {
    const priced = model.cost.input > 0 || model.cost.output > 0;
    return {
      id: model.id,
      name: model.name,
      reasoning: model.reasoning,
      thinkingLevels: getSupportedThinkingLevels(model),
      contextWindow: model.contextWindow > 0 ? model.contextWindow : null,
      input: priced ? model.cost.input : null,
      output: priced ? model.cost.output : null,
    };
  });
}

/**
 * Variants that are poor defaults for short, latency-sensitive translation
 * jobs: batch/free tiers, premium "pro" tiers, routers, previews, and
 * special-purpose (code, audio, vision, research, safety) models.
 */
const UNSUITABLE =
  /([:-]batch|[:-]free|(^|[-/])pro($|[-:.])|deep-research|robotics|audio|realtime|tts|transcribe|embed|image|vision|(^|[-/])vl($|[-:])|ocr|search|safeguard|guard|cyber|custom ?tools|code|preview|contributor|ultraspeed|router|fusion|pareto|(^|\/)auto($|-)|^openrouter\/)/i;

/** Parameter-count tiers below ~10B and "nano"/"tiny" tiers are too weak for faithful lyric translation. */
const TOO_SMALL = /(nano|tiny|(^|[-_/])([1-9]|[1-9]\.\d+)b($|[-_:]))/i;

/** Families that are the provider's own fast/cheap tier: Claude Haiku, Gemini Flash (non-lite first). */
const FAST_FAMILIES = [/haiku/i, /flash(?!-lite)/i];

const blendedPrice = (model: Model<Api>) => model.cost.input + model.cost.output;

function compareForDefault(a: Model<Api>, b: Model<Api>): number {
  const price = blendedPrice(a) - blendedPrice(b);
  if (price !== 0) return price;
  // Prefer models that can run without reasoning (faster), then larger windows, then newer ids.
  const offA = getSupportedThinkingLevels(a).includes("off") ? 0 : 1;
  const offB = getSupportedThinkingLevels(b).includes("off") ? 0 : 1;
  if (offA !== offB) return offA - offB;
  if (a.contextWindow !== b.contextWindow) return b.contextWindow - a.contextWindow;
  return b.id.localeCompare(a.id, "en", { numeric: true });
}

/**
 * Picks a fast, cheap, capable model for lyric translation from the live
 * catalog: the provider's fast family (Haiku/Flash) when present, else the
 * cheapest priced model that is neither special-purpose nor tiny, else the
 * cheapest model, else the first one.
 */
export function pickDefaultModel(catalog: readonly Model<Api>[]): Model<Api> | undefined {
  const textModels = catalog.filter((model) => model.input.includes("text"));
  if (textModels.length === 0) return catalog[0];
  const suitable = textModels.filter((model) => !UNSUITABLE.test(model.id) && !TOO_SMALL.test(model.id));
  const pool = suitable.length > 0 ? suitable : textModels;
  const priced = pool.filter((model) => blendedPrice(model) > 0);
  const ranked = (priced.length > 0 ? priced : pool).toSorted(compareForDefault);
  for (const family of FAST_FAMILIES) {
    const match = ranked.find((model) => family.test(model.id));
    if (match) return match;
  }
  return ranked[0];
}

export function resolveModel(models: Models, providerId: string, modelId: string): Model<Api> {
  getProvider(models, providerId);
  if (modelId.trim().length === 0) {
    const fallback = pickDefaultModel(models.getModels(providerId));
    if (!fallback) throw new RpcError("unknown_model", `Provider ${providerId} has no models`);
    return fallback;
  }
  const model = models.getModel(providerId, modelId);
  if (!model) throw new RpcError("unknown_model", `Unknown model ${providerId}/${modelId}`);
  return model;
}

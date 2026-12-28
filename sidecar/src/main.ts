#!/usr/bin/env bun
/**
 * limusic-ai: stdio JSON-lines bridge between the Limusic Rust app and
 * @earendil-works/pi-ai (contract §1). Usage: `limusic-ai --data-dir <abs dir>`.
 */
import { mkdirSync } from "node:fs";
import { isAbsolute, resolve } from "node:path";
import { createInterface } from "node:readline";
import { ModelsError, PI_AI_VERSION } from "@earendil-works/pi-ai";
import { registerBunOAuthFlows } from "@earendil-works/pi-ai/bun-oauth";
import packageJson from "../package.json" with { type: "json" };
import {
  buildModels,
  getProvider,
  listClassifierProviders,
  listModels,
  listProviders,
  resolveClassifier,
  resolveModel,
} from "./catalog.ts";
import { deviceIdProvider } from "./device-id.ts";
import { LoginManager } from "./login.ts";
import {
  emit,
  flushAndExit,
  optionalNumber,
  optionalString,
  parseRequest,
  redirectConsoleToStderr,
  requireString,
  requireStringArray,
  RpcError,
  writeLine,
  type Params,
} from "./protocol.ts";
import { FileCredentialStore } from "./store.ts";
import { translate } from "./translate.ts";
import { matchWords, requirePhrasedLines } from "./word-match.ts";

const MAX_TRANSLATE_LINES = 2000;

function parseDataDir(argv: readonly string[]): string | undefined {
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === "--data-dir") return argv[i + 1];
    if (arg.startsWith("--data-dir=")) return arg.slice("--data-dir=".length);
  }
  return undefined;
}

redirectConsoleToStderr();
process.on("unhandledRejection", (reason) => console.error("[limusic-ai] unhandled rejection:", reason));

const dataDirArg = parseDataDir(process.argv.slice(2));
if (!dataDirArg) {
  console.error("usage: limusic-ai --data-dir <dir>");
  process.exit(2);
}
const dataDir = isAbsolute(dataDirArg) ? dataDirArg : resolve(dataDirArg);
mkdirSync(dataDir, { recursive: true });

// Standalone binaries cannot import pi-ai's OAuth flows from disk; embed them.
registerBunOAuthFlows();

const store = new FileCredentialStore(dataDir);
const models = buildModels(store, { faux: process.env.LIMUSIC_AI_FAUX === "1" });
const logins = new LoginManager(models, deviceIdProvider(dataDir));

const handlers: Record<string, (params: Params) => unknown> = {
  hello: () => ({ version: packageJson.version, piAi: PI_AI_VERSION }),
  providers: () => listProviders(models),
  classifier_providers: () => listClassifierProviders(models),
  models: (params) => listModels(models, requireString(params, "provider")),
  login: (params) =>
    logins.login(requireString(params, "provider"), requireString(params, "method"), requireString(params, "loginId")),
  login_respond: (params) =>
    logins.respond(requireString(params, "promptId"), requireString(params, "value", { allowEmpty: true })),
  login_cancel: (params) => logins.cancel(requireString(params, "loginId")),
  set_api_key: async (params) => {
    const provider = getProvider(models, requireString(params, "provider"));
    const key = requireString(params, "key").trim();
    if (!provider.auth.apiKey) throw new RpcError("bad_request", `${provider.name} does not accept API keys`);
    await store.modify(provider.id, async () => ({ type: "api_key", key }));
    return {};
  },
  logout: async (params) => {
    const provider = getProvider(models, requireString(params, "provider"));
    await models.logout(provider.id);
    return {};
  },
  translate: (params) => {
    const lines = requireStringArray(params, "lines");
    if (lines.length > MAX_TRANSLATE_LINES) {
      throw new RpcError("bad_request", `params.lines has more than ${MAX_TRANSLATE_LINES} entries`);
    }
    const model = resolveModel(models, requireString(params, "provider"), optionalString(params, "model"));
    const streamId = optionalString(params, "streamId");
    const offset = optionalNumber(params, "offset");
    return translate(models, model, {
      targetCode: requireString(params, "targetCode"),
      targetName: requireString(params, "targetName"),
      title: optionalString(params, "title"),
      artist: optionalString(params, "artist"),
      lines,
      reasoningEffort: optionalString(params, "reasoningEffort"),
      offset,
      onProgress: streamId
        ? (event) => emit("translate_progress", { streamId, ...event })
        : undefined,
    });
  },
  match_words: async (params) => {
    const lines = requirePhrasedLines(params);
    const model = await resolveClassifier(models, requireString(params, "provider"), optionalString(params, "model"));
    return matchWords(models, model, lines);
  },
};

function toRpcError(error: unknown): RpcError {
  if (error instanceof RpcError) return error;
  if (error instanceof ModelsError) {
    if (error.code === "provider") return new RpcError("unknown_provider", error.message);
    if (error.code === "auth" || error.code === "oauth") return new RpcError("auth_failed", error.message);
    return new RpcError("provider_error", error.message);
  }
  if (error instanceof Error && error.name === "AbortError") return new RpcError("cancelled", error.message);
  console.error("[limusic-ai] internal error:", error);
  return new RpcError("internal", error instanceof Error ? error.message : String(error));
}

function shutdown(): void {
  logins.cancelAll();
  flushAndExit(0);
}

const inflight = new Set<Promise<void>>();

async function handleLine(line: string): Promise<void> {
  if (line.trim().length === 0) return;
  const parsed = parseRequest(line);
  if (!parsed.ok) {
    if (parsed.id === null) {
      console.error(`[limusic-ai] dropping malformed line: ${parsed.message}`);
      return;
    }
    await writeLine({ id: parsed.id, ok: false, error: { code: "bad_request", message: parsed.message } });
    return;
  }
  const { id, method, params } = parsed.request;
  if (method === "shutdown") {
    await writeLine({ id, ok: true, result: {} });
    shutdown();
    return;
  }
  const handler = Object.hasOwn(handlers, method) ? handlers[method] : undefined;
  try {
    if (!handler) throw new RpcError("bad_request", `Unknown method: ${method}`);
    const result = await handler(params);
    await writeLine({ id, ok: true, result });
  } catch (error) {
    const { code, message } = toRpcError(error);
    await writeLine({ id, ok: false, error: { code, message } });
  }
}

// Requests run concurrently: a login waits on `login_respond` lines read meanwhile.
createInterface({ input: process.stdin, crlfDelay: Number.POSITIVE_INFINITY })
  .on("line", (line) => {
    const task = handleLine(line);
    inflight.add(task);
    void task.finally(() => inflight.delete(task));
  })
  .on("close", async () => {
    // Nobody can answer login prompts any more; let other in-flight requests reply, then exit.
    logins.cancelAll();
    await Promise.allSettled(inflight);
    flushAndExit(0);
  });

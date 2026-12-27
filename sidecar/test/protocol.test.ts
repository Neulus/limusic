import { afterAll, beforeAll, describe, expect, setSystemTime, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PI_AI_VERSION, type Api, type Model, type Models } from "@earendil-works/pi-ai";
import type { Subprocess } from "bun";
import {
  diagnoseTargetScript,
  extractCompletedEntries,
  matchesTargetScript,
  parsePairs,
  parseReply,
  translate,
} from "../src/translate.ts";

const MAIN = join(import.meta.dir, "..", "src", "main.ts");

interface RpcResponse {
  id: number;
  ok: boolean;
  result?: unknown;
  error?: { code: string; message: string };
}

interface ProviderInfo {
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

/** Speaks the JSON-lines protocol with a spawned sidecar. */
class Sidecar {
  readonly dataDir = mkdtempSync(join(tmpdir(), "limusic-ai-test-"));
  readonly events: { event: string; data: Record<string, unknown> }[] = [];
  readonly stray: string[] = [];
  private readonly proc: Subprocess<"pipe", "pipe", "pipe">;
  private readonly pending = new Map<number, (response: RpcResponse) => void>();
  private nextId = 1;
  private readonly eventWaiters = new Set<() => void>();
  readonly exited: Promise<number>;

  constructor(env: Record<string, string> = {}) {
    this.proc = Bun.spawn(["bun", MAIN, "--data-dir", this.dataDir], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env, LIMUSIC_AI_FAUX: "", ...env },
    });
    this.exited = this.proc.exited;
    void this.readStdout();
  }

  private async readStdout(): Promise<void> {
    const decoder = new TextDecoder();
    let buffer = "";
    for await (const chunk of this.proc.stdout) {
      buffer += decoder.decode(chunk, { stream: true });
      let newline = buffer.indexOf("\n");
      while (newline !== -1) {
        this.dispatch(buffer.slice(0, newline));
        buffer = buffer.slice(newline + 1);
        newline = buffer.indexOf("\n");
      }
    }
  }

  private dispatch(line: string): void {
    let message: unknown;
    try {
      message = JSON.parse(line);
    } catch {
      this.stray.push(line);
      return;
    }
    if (typeof message !== "object" || message === null) {
      this.stray.push(line);
    } else if ("event" in message && "data" in message) {
      this.events.push(message as { event: string; data: Record<string, unknown> });
      for (const waiter of this.eventWaiters) waiter();
    } else if ("id" in message && typeof message.id === "number" && this.pending.has(message.id)) {
      this.pending.get(message.id)!(message as RpcResponse);
      this.pending.delete(message.id);
    } else {
      this.stray.push(line);
    }
  }

  sendRaw(line: string): void {
    this.proc.stdin.write(`${line}\n`);
    this.proc.stdin.flush();
  }

  /** Sends a raw line whose response carries `id`. */
  rawRequest(id: number, line: string): Promise<RpcResponse> {
    const { promise, resolve } = Promise.withResolvers<RpcResponse>();
    this.pending.set(id, resolve);
    this.sendRaw(line);
    return promise;
  }

  request(method: string, params: Record<string, unknown> = {}): Promise<RpcResponse> {
    const id = this.nextId++;
    return this.rawRequest(id, JSON.stringify({ id, method, params }));
  }

  async ok<T>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    const response = await this.request(method, params);
    if (!response.ok) throw new Error(`${method} failed: ${JSON.stringify(response.error)}`);
    return response.result as T;
  }

  /** Resolves with the first (past or future) event data matching `predicate`; bun's test timeout bounds it. */
  waitForEvent(predicate: (data: Record<string, unknown>) => boolean): Promise<Record<string, unknown>> {
    const { promise, resolve } = Promise.withResolvers<Record<string, unknown>>();
    const check = () => {
      const found = this.events.find((event) => predicate(event.data));
      if (!found) return;
      this.eventWaiters.delete(check);
      resolve(found.data);
    };
    this.eventWaiters.add(check);
    check();
    return promise;
  }

  async close(): Promise<void> {
    this.proc.stdin.end();
    await this.proc.exited;
    rmSync(this.dataDir, { recursive: true, force: true });
  }
}

describe("limusic-ai protocol", () => {
  let sidecar: Sidecar;

  beforeAll(() => {
    // Ambient provider keys would make `configured` depend on the developer's shell.
    for (const key of Object.keys(process.env)) {
      if (/_API_KEY$|_OAUTH_TOKEN$|^HF_TOKEN$|^COPILOT_GITHUB_TOKEN$/.test(key)) delete process.env[key];
    }
    sidecar = new Sidecar();
  });

  afterAll(async () => {
    await sidecar.close();
  });

  test("hello reports sidecar and pi-ai versions", async () => {
    const result = await sidecar.ok<{ version: string; piAi: string }>("hello");
    expect(result.version).toBe("0.1.0");
    expect(result.piAi).toBe(PI_AI_VERSION);
  });

  test("providers lists openai-codex with OAuth and a default model", async () => {
    const providers = await sidecar.ok<ProviderInfo[]>("providers");
    const codex = providers.find((provider) => provider.id === "openai-codex");
    expect(codex).toBeDefined();
    expect(codex!.oauth).toBe(true);
    expect(codex!.subscription).toBe(true);
    expect(codex!.configured).toBe(false);
    expect(codex!.defaultModel).not.toBeNull();
    expect(providers.some((provider) => provider.id === "amazon-bedrock")).toBe(false);
    expect(providers.some((provider) => provider.id === "faux")).toBe(false);
    for (const provider of providers) {
      expect(Object.keys(provider).sort()).toEqual(
        ["apiKey", "configured", "defaultModel", "id", "name", "oauth", "oauthLabel", "source", "subscription"],
      );
    }
    const anthropic = providers.find((provider) => provider.id === "anthropic")!;
    expect(anthropic.defaultModel).toMatch(/haiku/);
    expect(providers.find((provider) => provider.id === "google")!.defaultModel).toMatch(/flash/);
  });

  test("models lists the openai-codex catalog", async () => {
    const providers = await sidecar.ok<ProviderInfo[]>("providers");
    const codexDefault = providers.find((provider) => provider.id === "openai-codex")!.defaultModel;
    const models = await sidecar.ok<
      {
        id: string;
        name: string;
        reasoning: boolean;
        thinkingLevels: string[];
        contextWindow: number | null;
        input: number | null;
        output: number | null;
      }[]
    >("models", { provider: "openai-codex" });
    expect(models.length).toBeGreaterThan(0);
    expect(models.map((model) => model.id)).toContain(codexDefault!);
    for (const model of models) {
      expect(typeof model.id).toBe("string");
      expect(typeof model.name).toBe("string");
      expect(typeof model.reasoning).toBe("boolean");
      expect(Array.isArray(model.thinkingLevels)).toBe(true);
    }
  });

  test("set_api_key and logout persist to auth.json", async () => {
    const authFile = join(sidecar.dataDir, "auth.json");
    expect(await sidecar.ok("set_api_key", { provider: "openrouter", key: "  sk-or-test  " })).toEqual({});
    expect(JSON.parse(readFileSync(authFile, "utf8"))).toEqual({ openrouter: { type: "api_key", key: "sk-or-test" } });
    if (process.platform !== "win32") expect(statSync(authFile).mode & 0o777).toBe(0o600);

    let openrouter = (await sidecar.ok<ProviderInfo[]>("providers")).find((provider) => provider.id === "openrouter")!;
    expect(openrouter.configured).toBe(true);
    expect(openrouter.source).not.toBeNull();

    expect(await sidecar.ok("logout", { provider: "openrouter" })).toEqual({});
    expect(JSON.parse(readFileSync(authFile, "utf8"))).toEqual({});
    openrouter = (await sidecar.ok<ProviderInfo[]>("providers")).find((provider) => provider.id === "openrouter")!;
    expect(openrouter.configured).toBe(false);
  });

  test("malformed requests answer bad_request", async () => {
    const noMethod = await sidecar.rawRequest(900, JSON.stringify({ id: 900, params: {} }));
    expect(noMethod).toMatchObject({ id: 900, ok: false, error: { code: "bad_request" } });
    const badParams = await sidecar.rawRequest(901, JSON.stringify({ id: 901, method: "models", params: [] }));
    expect(badParams.error?.code).toBe("bad_request");
    const unknownMethod = await sidecar.request("frobnicate");
    expect(unknownMethod.error?.code).toBe("bad_request");
    const missingParam = await sidecar.request("translate", { provider: "openai", lines: "nope" });
    expect(missingParam.error?.code).toBe("bad_request");
    // Unparseable lines carry no id: they are dropped and the process keeps serving.
    sidecar.sendRaw("{not json");
    expect((await sidecar.request("hello")).ok).toBe(true);
    expect(sidecar.stray).toEqual([]);
  });

  test("unknown provider and model are reported", async () => {
    expect((await sidecar.request("models", { provider: "nope" })).error?.code).toBe("unknown_provider");
    expect((await sidecar.request("set_api_key", { provider: "nope", key: "k" })).error?.code).toBe("unknown_provider");
    expect((await sidecar.request("logout", { provider: "nope" })).error?.code).toBe("unknown_provider");
    expect(
      (await sidecar.request("login", { provider: "nope", method: "oauth", loginId: "l0" })).error?.code,
    ).toBe("unknown_provider");
    const translate = await sidecar.request("translate", {
      provider: "openai",
      model: "no-such-model",
      targetCode: "ko",
      targetName: "Korean",
      title: "",
      artist: "",
      lines: ["hello"],
    });
    expect(translate.error?.code).toBe("unknown_model");
  });

  test("translate without credentials is not_configured", async () => {
    const response = await sidecar.request("translate", {
      provider: "openai-codex",
      model: "",
      targetCode: "ko",
      targetName: "Korean",
      title: "Song",
      artist: "Artist",
      lines: ["hello"],
    });
    expect(response.error?.code).toBe("not_configured");
  });

  test("login prompt round-trip and cancellation", async () => {
    // Codex OAuth first asks which login method to use (a select prompt) — no network needed yet.
    const login = sidecar.request("login", { provider: "openai-codex", method: "oauth", loginId: "login-1" });
    const prompt = await sidecar.waitForEvent((data) => data.loginId === "login-1" && data.type === "prompt");
    expect(prompt.kind).toBe("select");
    expect(typeof prompt.promptId).toBe("string");
    expect(Array.isArray(prompt.options)).toBe(true);
    expect(await sidecar.ok("login_cancel", { loginId: "login-1" })).toEqual({});
    const response = await login;
    expect(response.error?.code).toBe("cancelled");
    await sidecar.waitForEvent(
      (data) => data.loginId === "login-1" && data.type === "prompt_closed" && data.promptId === prompt.promptId,
    );
    expect((await sidecar.request("login_respond", { promptId: prompt.promptId, value: "x" })).error?.code).toBe(
      "bad_request",
    );
  });

  test("api_key login stores the entered key", async () => {
    const login = sidecar.request("login", { provider: "groq", method: "api_key", loginId: "login-2" });
    const prompt = await sidecar.waitForEvent((data) => data.loginId === "login-2" && data.type === "prompt");
    expect(prompt.kind).toBe("secret");
    expect(await sidecar.ok("login_respond", { promptId: prompt.promptId, value: "gsk-test" })).toEqual({});
    expect(await login).toMatchObject({ ok: true, result: {} });
    const auth = JSON.parse(readFileSync(join(sidecar.dataDir, "auth.json"), "utf8"));
    expect(auth.groq).toMatchObject({ type: "api_key", key: "gsk-test" });
    const groq = (await sidecar.ok<ProviderInfo[]>("providers")).find((provider) => provider.id === "groq")!;
    expect(groq.configured).toBe(true);
    await sidecar.ok("logout", { provider: "groq" });
  });
});

describe("limusic-ai translate (faux provider)", () => {
  let sidecar: Sidecar;

  beforeAll(() => {
    sidecar = new Sidecar({ LIMUSIC_AI_FAUX: "1" });
  });

  afterAll(async () => {
    await sidecar.close();
  });

  const request = (title: string, lines: string[]) => ({
    provider: "faux",
    model: "faux-translator",
    targetCode: "ko",
    targetName: "Korean",
    title,
    artist: "Tester",
    wantPairs: true,
    lines,
  });

  test("faux provider is registered only under LIMUSIC_AI_FAUX=1", async () => {
    const providers = await sidecar.ok<ProviderInfo[]>("providers");
    const faux = providers.find((provider) => provider.id === "faux");
    expect(faux).toMatchObject({ configured: true, defaultModel: "faux-translator" });
  });

  test("translates aligned lines and keeps nulls for empty/vocable lines", async () => {
    const result = await sidecar.ok<{
      lines: (string | null)[];
      pairs: [string, string][][];
      usage: { input: number; output: number; cost: number };
    }>(
      "translate",
      request("Song", ["Hello world", "", "♪ ♪", "La la la", "Goodbye   moon"]),
    );
    expect(result.lines).toEqual(["ko: Hello world", null, null, null, "ko: Goodbye moon"]);
    expect(result.pairs).toEqual([
      [["Hello", "ko: Hello"], ["world", "world"]],
      [],
      [],
      [],
      [["Goodbye", "ko: Goodbye"], ["moon", "moon"]],
    ]);
    expect(result.usage.input).toBeGreaterThan(0);
    expect(result.usage.output).toBeGreaterThan(0);
    expect(typeof result.usage.cost).toBe("number");
  });

  test("retries once after a misaligned reply", async () => {
    const result = await sidecar.ok<{ lines: (string | null)[] }>("translate", request("[faux:bad-once]", ["One", "Two"]));
    expect(result.lines).toEqual(["ko: One", "ko: Two"]);
  });

  test("gives up with bad_output after retries and names the missing line", async () => {
    const response = await sidecar.request("translate", request("[faux:bad]", ["One", "Two"]));
    expect(response.error?.code).toBe("bad_output");
    expect(response.error?.message).toContain("missing line(s) 1");
  });

  test("all-empty input needs no model call", async () => {
    const result = await sidecar.ok<{ lines: (string | null)[] }>("translate", request("Song", ["", "  ", "♪"]));
    expect(result.lines).toEqual([null, null, null]);
  });

  test("streams translate_progress updates when streamId is provided", async () => {
    const result = await sidecar.ok<{ lines: (string | null)[] }>("translate", {
      ...request("StreamSong", ["First line", "", "Second line"]),
      streamId: "stream-42",
      offset: 10,
      reasoningEffort: "low",
    });
    expect(result.lines).toEqual(["ko: First line", null, "ko: Second line"]);
    const streamEvents = sidecar.events.filter(
      (ev) => ev.event === "translate_progress" && ev.data.streamId === "stream-42",
    );
    expect(streamEvents.length).toBeGreaterThan(0);
    const updates = streamEvents.flatMap(
      (ev) => (ev.data.updates as { index: number; text: string | null }[] | undefined) ?? [],
    );
    expect(updates).toEqual([
      { index: 10, text: "ko: First line" },
      { index: 12, text: "ko: Second line" },
    ]);
  });

  test("rejects unknown reasoningEffort", async () => {
    const response = await sidecar.request("translate", {
      ...request("BadEffort", ["Hello"]),
      reasoningEffort: "turbo",
    });
    expect(response.error?.code).toBe("bad_request");
  });

  test("extractCompletedEntries parses streaming keyed and array JSON incrementally", () => {
    expect(extractCompletedEntries('{"lines": {"1": "안녕')).toEqual({ entries: [], closed: false });
    expect(extractCompletedEntries('{"lines": {"1": "안녕", "2": "세\\"계", "3": nu')).toEqual({
      entries: [
        { index: 0, text: "안녕" },
        { index: 1, text: '세"계' },
      ],
      closed: false,
    });
    expect(extractCompletedEntries('{"lines": {"1": "안녕", "2": null, "3": "끝"}}')).toEqual({
      entries: [
        { index: 0, text: "안녕" },
        { index: 1, text: null },
        { index: 2, text: "끝" },
      ],
      closed: true,
    });
    expect(extractCompletedEntries('```json\n{"lines": {"1": "a", "3": "c"}}\n```')).toEqual({
      entries: [
        { index: 0, text: "a" },
        { index: 2, text: "c" },
      ],
      closed: true,
    });
    // Legacy array fallback still streams cleanly
    expect(extractCompletedEntries('{"lines": ["안녕", null, "끝"]}')).toEqual({
      entries: [
        { index: 0, text: "안녕" },
        { index: 1, text: null },
        { index: 2, text: "끝" },
      ],
      closed: true,
    });
  });

  test("parseReply parses keyed maps and diagnoses exact missing or extra lines", () => {
    const sent = ["Line one", "Line two", "Line three"];
    expect(parseReply('{"lines": {"1": "하나", "2": null, "3": "셋"}}', sent)).toEqual({
      ok: true,
      lines: ["하나", null, "셋"],
    });
    // Top-level keyed map without "lines" wrapper
    expect(parseReply('{"1": "하나", "2": "둘", "3": "셋"}', sent)).toEqual({
      ok: true,
      lines: ["하나", "둘", "셋"],
    });
    // Legacy array of exact length still accepted
    expect(parseReply('{"lines": ["하나", "둘", "셋"]}', sent)).toEqual({
      ok: true,
      lines: ["하나", "둘", "셋"],
    });

    // Missing middle line names the exact line and its source text
    const missingMid = parseReply('{"lines": {"1": "하나", "3": "셋"}}', sent);
    expect(missingMid.ok).toBe(false);
    if (!missingMid.ok) {
      expect(missingMid.reason).toContain("missing line(s) 2");
      expect(missingMid.detail).toContain("[2] Line two");
    }

    // Missing tail line warns about possible earlier shift
    const missingTail = parseReply('{"lines": {"1": "하나", "2": "둘"}}', sent);
    expect(missingTail.ok).toBe(false);
    if (!missingTail.ok) {
      expect(missingTail.reason).toContain("missing line(s) 3");
      expect(missingTail.detail).toContain("[3] Line three");
      expect(missingTail.detail).toContain("shifting");
    }

    // Unexpected key is reported
    const extraKey = parseReply('{"lines": {"1": "하나", "2": "둘", "3": "셋", "4": "넷"}}', sent);
    expect(extraKey.ok).toBe(false);
    if (!extraKey.ok) {
      expect(extraKey.reason).toContain('unexpected key(s) "4"');
    }
  });

  test("a broken or cut-off align block costs its own lines only", () => {
    const sent = ["雨が止んだら", "Hello", "Bye"];
    const map = '"lines": {"1": "비가 그치면", "2": "안녕, \\"align\\": {}", "3": null}';
    const lines = ["비가 그치면", '안녕, "align": {}', null];
    const rain: [string, string][] = [["雨が", "비가"], ["止んだら", "그치면"]];
    const align = `"align": {"1": ${JSON.stringify(rain)}`;
    const silent: [string, string][] = [["雨が", "비가"], ["止んだら", ""]];

    for (const [reply, first] of [
      [`{${map}}`, []],
      [`{${map}, ${align}, "2": [["Hello", 3]]}}`, rain],
      [`{${map}, ${align}, "2": [["Hel`, rain],
      [`{${map}, ${align} "2": [["Hello" "안녕"]]}}`, rain],
      [`{${map}, "align": {"9": [["x", "y"]]}}`, []],
      [`{${map}, "align": {"1": [["雨が", "비가"], ["止んだら", null]]}}`, silent],
      [`{${map}}, ${align}}}`, rain],
      [`{${map}}\n{${align}}}`, rain],
      [`{${map} ${align}}}`, rain],
      [`{"align": {"1": [["雨が" "비가"]]}, ${map}}`, []],
      [`{${map.slice(0, -1)}, ${align}}}}`, rain],
    ] as const) {
      expect(parseReply(reply, sent)).toEqual({ ok: true, lines });
      expect(parsePairs(reply, sent.length)).toEqual([[...first], [], []]);
    }
    const unclosed = `{${map}, "align": {"1": [["雨が", "비가"], "2": [["Hello", "안녕"]]}}`;
    expect(parsePairs(unclosed, sent.length)).toEqual([[], [["Hello", "안녕"]], []]);
  });

  const ask = (reply: (signal: AbortSignal) => AsyncGenerator<string>) => {
    const model = { provider: "test", id: "m", reasoning: false } as unknown as Model<Api>;
    const models = {
      checkAuth: async () => ({ source: "test" }),
      streamSimple: async function* (_model: unknown, _context: unknown, { signal }: { signal: AbortSignal }) {
        for await (const delta of reply(signal)) yield { type: "text_delta", delta };
      },
    } as unknown as Models;
    return translate(models, model, {
      targetCode: "ko",
      targetName: "Korean",
      title: "",
      artist: "",
      lines: ["雨が止んだら", "Hello"],
      wantPairs: true,
    });
  };

  test("finished lines survive a connection that drops while words are matched", async () => {
    const droppingAfter = (text: string) =>
      ask(async function* () {
        yield text;
        throw new Error("socket closed");
      });
    const finished = await droppingAfter('{"lines": {"1": "비가 그치면", "2": "안녕"}, "align": {"1": [["雨が", "비가"], ["止んだら", "그치면"]], "2": [["He');
    expect(finished.lines).toEqual(["비가 그치면", "안녕"]);
    expect(finished.pairs).toEqual([[["雨が", "비가"], ["止んだら", "그치면"]], []]);
    const nested = await droppingAfter('{"lines": {"1": "비가 그치면", "2": "안녕", "align": {"1": [["雨');
    expect(nested.lines).toEqual(["비가 그치면", "안녕"]);
    await expect(droppingAfter('{"lines": {"1": "비가 그치면", "2": "안')).rejects.toThrow("socket closed");
  });

  test("a late reply is stopped once every line is complete, and the lines are kept", async () => {
    const lines = '{"lines": {"1": "비가 그치면", "2": "안녕"';
    for (const deltas of [
      [lines, "\n}", ', "align": {'],
      [lines, ', "align": {"1": [', '["雨が"'],
    ]) {
      const read: string[] = [];
      try {
        const late = await ask(async function* (signal) {
          setSystemTime(Date.now() + 200_000);
          for (const delta of deltas) {
            if (signal.aborted) throw new Error("aborted");
            read.push(delta);
            yield delta;
          }
        });
        expect(late.lines).toEqual(["비가 그치면", "안녕"]);
        expect(read).toHaveLength(2);
      } finally {
        setSystemTime();
      }
    }
  });

  test("lines that cannot be used are asked for again without waiting for their pairs", async () => {
    for (const unusable of [
      '"1": "只记得你一人", "2": "云影流向远方"',
      '"1": "비가 그치면"',
      '"1": "비가 그치면", "2": "안녕", "3": "잘 가"',
    ]) {
      const asked: string[][] = [];
      const retried = await ask(async function* (signal) {
        const read: string[] = [];
        asked.push(read);
        const lines = asked.length === 1 ? unusable : '"1": "비가 그치면", "2": "안녕"';
        for (const delta of [`{"lines": {${lines}}`, ', "align": {"1": [', '["雨が", "비가"]]}}']) {
          if (signal.aborted) throw new Error("aborted");
          read.push(delta);
          yield delta;
        }
      });
      expect(retried.lines).toEqual(["비가 그치면", "안녕"]);
      expect(asked.map((read) => read.length)).toEqual([1, 3]);
    }
    const extra = parseReply('{"lines": {"1": "비가 그치면", "2": "안녕", "3": "잘 가"}, "align": {', ["雨が止んだら", "Hello"]);
    expect(extra).toMatchObject({ ok: false, reason: 'unexpected key(s) "3"' });
  });

  test("a line cut short by an unescaped quote is never taken for its translation", () => {
    const sent = ["雨が止んだら", "He said hello"];
    for (const second of ['"그가 "안녕"이라 했어"', '"내 친구", 그가 말했다"', '"내 친구", "그가" 말했다"']) {
      const reply = `{"lines": {"1": "비가 그치면", "2": ${second}}}`;
      expect(parseReply(reply, sent).ok).toBe(false);
      expect(extractCompletedEntries(reply)).toEqual({ entries: [{ index: 0, text: "비가 그치면" }], closed: false });
      expect(parseReply(`{"lines": ["비가 그치면", ${second}]}`, sent).ok).toBe(false);
    }
    expect(parseReply('{"lines": {"1": "비가 그치면", "2": "안녕", "3": "끄', sent).ok).toBe(false);
  });

  test("matchesTargetScript and diagnoseTargetScript catch whole-song and per-line script drift", () => {
    expect(matchesTargetScript("ko", ["只记得你一人", "云影流向远方"])).toBe(false);
    expect(matchesTargetScript("ko", ["너만을 기억해", "구름 그림자가 흘러가"])).toBe(true);
    expect(matchesTargetScript("ko", [null, null])).toBe(true);
    expect(matchesTargetScript("en", ["Only remembering you", "Cloud shadows drift"])).toBe(true);
    expect(matchesTargetScript("en", ["只记得你一人"])).toBe(false);

    const wholeDrift = diagnoseTargetScript("ko", "Korean", ["只记得你一人", "云影流向远方"], ["a", "b"]);
    expect(wholeDrift?.reason).toContain("Han (Chinese/kanji)");
    expect(wholeDrift?.detail).toContain("Korean");

    const singleLineDrift = diagnoseTargetScript(
      "ko",
      "Korean",
      ["너만을 기억해", "何もかも捨ててしまえ", "구름 그림자가 흘러가"],
      ["a", "b", "c"],
    );
    expect(singleLineDrift?.reason).toContain("line(s) 2");
    expect(singleLineDrift?.detail).toContain('[2] "b" -> "何もかも捨ててしまえ"');

    // Latin proper nouns/loanwords in Korean are allowed
    expect(
      diagnoseTargetScript(
        "ko",
        "Korean",
        ["너만을 기억해 언제까지나", "OK Matasaburo", "바람이 불어오는 날에"],
        ["a", "b", "c"],
      ),
    ).toBeUndefined();
  });

  test("shutdown answers and exits", async () => {
    expect(await sidecar.ok("shutdown")).toEqual({});
    expect(await sidecar.exited).toBe(0);
  });
});

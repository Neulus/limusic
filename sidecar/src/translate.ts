import {
  clampThinkingLevel,
  getSupportedThinkingLevels,
  ModelsError,
  type Api,
  type AssistantMessage,
  type Context,
  type Model,
  type Models,
  type ModelThinkingLevel,
  type ThinkingLevel,
  type UserMessage,
} from "@earendil-works/pi-ai";
import { RpcError } from "./protocol.ts";

export interface StreamLineUpdate {
  index: number;
  text: string | null;
}

export interface StreamProgressEvent {
  updates?: StreamLineUpdate[];
  reset?: boolean;
}

export interface TranslateRequest {
  targetCode: string;
  targetName: string;
  title: string;
  artist: string;
  lines: string[];
  reasoningEffort?: string;
  offset?: number;
  onProgress?: (event: StreamProgressEvent) => void;
}

export interface TranslateResult {
  lines: (string | null)[];
  usage: { input: number; output: number; cost: number };
}

/** Prompt line format: `[n] text`, 1-based over the lines actually sent. */
export const NUMBERED_LINE = /^\[(\d+)\] ?(.*)$/;

/** Lines with no letters at all (blank, ♪, punctuation, numbers) are never sent. */
const HAS_LETTER = /\p{L}/u;

const NATIVE_NAMES: Record<string, string> = {
  ko: "한국어",
  ja: "日本語",
  "zh-Hans": "简体中文",
  "zh-Hant": "繁體中文",
  zh: "中文",
  ru: "Русский",
  uk: "Українська",
  bg: "Български",
  ar: "العربية",
  he: "עברית",
  th: "ไทย",
  hi: "हिन्दी",
  vi: "Tiếng Việt",
  es: "Español",
  fr: "Français",
  de: "Deutsch",
  "pt-BR": "Português",
  pt: "Português",
  it: "Italiano",
  id: "Bahasa Indonesia",
  tr: "Türkçe",
  pl: "Polski",
};

function targetLabel(targetName: string, targetCode: string): string {
  const native = NATIVE_NAMES[targetCode] ?? NATIVE_NAMES[targetCode.split("-")[0] ?? ""];
  return native ? `${targetName} (${native}, ${targetCode})` : `${targetName} (${targetCode})`;
}

export function systemPrompt(targetName: string, targetCode: string): string {
  const target = targetLabel(targetName, targetCode);
  return [
    `You are an expert literary translator of song lyrics into ${target}.`,
    "",
    "Rules:",
    "- Translate every numbered input line into exactly one output entry, in the same order. Never merge, split, skip or reorder lines, even when a sentence continues across lines.",
    `- Write EVERY translated entry strictly in ${target}. Never reply in another language, and never leave untranslated source-script characters (for example, when translating into Korean, write natural Hangul and never Chinese/Hanzi or Japanese kanji).`,
    "- Be faithful to the meaning, tone, register and imagery. Render idioms, slang and wordplay naturally rather than word for word. Prefer phrasing that flows and could be sung, but never trade accuracy for rhyme or rhythm.",
    `- Keep proper nouns, names, brand names and titles as written, or use their established ${targetName} form.`,
    "- Use the whole song as context to resolve ambiguity and pronouns; translate repeated lines consistently.",
    `- Use null for a line that needs no translation: pure vocables or sounds (oh, ooh, la la la, na na, yeah yeah, hey), or a line already entirely in ${targetName}. In a line that mixes languages, translate the parts that are not ${targetName}.`,
    "- Output only the translation itself: no line numbers, notes, romanization, explanations or surrounding quotation marks.",
    "",
    'Reply with a single JSON object and nothing else (no markdown fences): {"lines": [ ... ]}. The array must have exactly one entry per input line; entry i is the translation of line [i] as a string, or null.',
  ].join("\n");
}

export function userPrompt(request: TranslateRequest, sent: readonly string[]): string {
  const song = [request.title.trim() && `"${request.title.trim()}"`, request.artist.trim() && `by ${request.artist.trim()}`]
    .filter(Boolean)
    .join(" ");
  const target = targetLabel(request.targetName, request.targetCode);
  return [
    `Song: ${song || "(unknown)"}`,
    `Target language: ${request.targetName} (${request.targetCode})`,
    `Number of lines: ${sent.length}`,
    "",
    ...sent.map((line, index) => `[${index + 1}] ${line}`),
    "",
    `Reply with {"lines": [...]} containing exactly ${sent.length} entries, translated strictly into ${target}.`,
  ].join("\n");
}

const normalize = (text: string) => text.trim().replace(/\s+/gu, " ").toLocaleLowerCase();

function cleanEntry(entry: string | null, source: string): string | null {
  if (entry === null) return null;
  const translation = entry.replace(NUMBERED_LINE, "$2").trim();
  return translation.length === 0 || normalize(translation) === normalize(source) ? null : translation;
}

/**
 * Incrementally extracts already-completed `string | null` entries from a streaming
 * `{"lines": [...]}` (or `[...]`) JSON response. Incomplete trailing entries are ignored
 * until their closing quote/delimiter arrives.
 */
export function extractCompletedEntries(text: string): (string | null)[] {
  const body = text.replace(/^\s*```[a-z]*\s*/i, "");
  let pos = -1;
  const linesKey = /"lines"\s*:\s*\[/.exec(body);
  if (linesKey) {
    pos = linesKey.index + linesKey[0].length;
  } else {
    const trimmed = body.trimStart();
    if (trimmed.startsWith("[")) {
      pos = body.indexOf("[") + 1;
    }
  }
  if (pos === -1) return [];

  const out: (string | null)[] = [];
  const len = body.length;
  while (pos < len) {
    while (pos < len && /[\s,]/.test(body[pos]!)) pos++;
    if (pos >= len) break;
    const ch = body[pos]!;
    if (ch === "]") break;
    if (ch === '"') {
      const start = pos;
      pos++;
      let closed = false;
      while (pos < len) {
        const c = body[pos]!;
        if (c === "\\") {
          pos += 2;
          continue;
        }
        if (c === '"') {
          pos++;
          closed = true;
          break;
        }
        pos++;
      }
      if (!closed) break;
      try {
        const parsed = JSON.parse(body.slice(start, pos));
        if (typeof parsed !== "string") break;
        out.push(parsed);
      } catch {
        break;
      }
    } else if (body.startsWith("null", pos)) {
      const after = pos + 4;
      if (after >= len || !/[\s,\]]/.test(body[after]!)) break;
      out.push(null);
      pos = after;
    } else {
      break;
    }
  }
  return out;
}

/** Quick script check to catch language drift (e.g. model outputting Chinese for Korean). */
export function matchesTargetScript(targetCode: string, lines: readonly (string | null)[]): boolean {
  const joined = lines.filter((l): l is string => l !== null).join(" ");
  let letters = 0;
  let latin = 0;
  let hangul = 0;
  let kana = 0;
  let han = 0;
  let cyrillic = 0;
  let greek = 0;
  let arabic = 0;
  let hebrew = 0;
  let thai = 0;
  let devanagari = 0;
  let bengali = 0;
  let tamil = 0;
  let telugu = 0;
  let malayalam = 0;

  for (const ch of joined) {
    if (!HAS_LETTER.test(ch)) continue;
    const cp = ch.codePointAt(0)!;
    letters++;
    if ((cp >= 0x0041 && cp <= 0x024f) || (cp >= 0x1e00 && cp <= 0x1eff)) latin++;
    else if ((cp >= 0x1100 && cp <= 0x11ff) || (cp >= 0x3130 && cp <= 0x318f) || (cp >= 0xa960 && cp <= 0xa97f) || (cp >= 0xac00 && cp <= 0xd7af))
      hangul++;
    else if ((cp >= 0x3040 && cp <= 0x30ff) || (cp >= 0x31f0 && cp <= 0x31ff) || (cp >= 0xff66 && cp <= 0xff9d)) kana++;
    else if ((cp >= 0x3400 && cp <= 0x4dbf) || (cp >= 0x4e00 && cp <= 0x9fff) || (cp >= 0xf900 && cp <= 0xfaff) || (cp >= 0x20000 && cp <= 0x2fa1f))
      han++;
    else if (cp >= 0x0400 && cp <= 0x052f) cyrillic++;
    else if ((cp >= 0x0370 && cp <= 0x03ff) || (cp >= 0x1f00 && cp <= 0x1fff)) greek++;
    else if ((cp >= 0x0600 && cp <= 0x06ff) || (cp >= 0x0750 && cp <= 0x077f) || (cp >= 0xfb50 && cp <= 0xfdff) || (cp >= 0xfe70 && cp <= 0xfeff))
      arabic++;
    else if (cp >= 0x0590 && cp <= 0x05ff) hebrew++;
    else if (cp >= 0x0e00 && cp <= 0x0e7f) thai++;
    else if (cp >= 0x0900 && cp <= 0x097f) devanagari++;
    else if (cp >= 0x0980 && cp <= 0x09ff) bengali++;
    else if (cp >= 0x0b80 && cp <= 0x0bff) tamil++;
    else if (cp >= 0x0c00 && cp <= 0x0c7f) telugu++;
    else if (cp >= 0x0d00 && cp <= 0x0d7f) malayalam++;
  }
  if (letters === 0) return true;
  const most = (n: number) => n * 2 > letters;
  const lang = targetCode.split("-")[0] ?? targetCode;
  switch (lang) {
    case "ko":
      return most(hangul) && (han + kana) * 4 < letters;
    case "ja":
      return kana > 0 && (kana + han) * 2 > letters && hangul === 0;
    case "zh":
      return most(han) && kana === 0 && hangul === 0;
    case "ru":
    case "uk":
    case "bg":
    case "sr":
    case "mk":
    case "be":
    case "kk":
      return most(cyrillic);
    case "el":
      return most(greek);
    case "ar":
    case "fa":
    case "ur":
      return most(arabic);
    case "he":
    case "iw":
    case "yi":
      return most(hebrew);
    case "th":
      return most(thai);
    case "hi":
    case "mr":
    case "ne":
      return most(devanagari);
    case "bn":
      return most(bengali);
    case "ta":
      return most(tamil);
    case "te":
      return most(telugu);
    case "ml":
      return most(malayalam);
    default:
      return most(latin);
  }
}

/**
 * Parses and validates the model reply. Returns the aligned translations or a
 * human-readable reason the reply is unusable (fed back to the model on retry).
 */
export function parseReply(text: string, sent: readonly string[]): { ok: true; lines: (string | null)[] } | { ok: false; reason: string } {
  const body = text.replace(/^\s*```[a-z]*\s*/i, "").replace(/\s*```\s*$/, "");
  const start = body.search(/[[{]/);
  const end = Math.max(body.lastIndexOf("}"), body.lastIndexOf("]"));
  if (start === -1 || end < start) return { ok: false, reason: "the reply did not contain a JSON object" };
  let parsed: unknown;
  try {
    parsed = JSON.parse(body.slice(start, end + 1));
  } catch (error) {
    return { ok: false, reason: `the reply was not valid JSON (${(error as Error).message})` };
  }
  const entries = Array.isArray(parsed)
    ? parsed
    : typeof parsed === "object" && parsed !== null && "lines" in parsed
      ? parsed.lines
      : undefined;
  if (!Array.isArray(entries)) return { ok: false, reason: 'the JSON object had no "lines" array' };
  if (entries.length !== sent.length) {
    return {
      ok: false,
      reason: `"lines" had ${entries.length} entries but there are exactly ${sent.length} input lines`,
    };
  }
  const lines: (string | null)[] = [];
  for (const [index, entry] of entries.entries()) {
    if (entry === null) {
      lines.push(null);
      continue;
    }
    if (typeof entry !== "string") {
      return { ok: false, reason: `entry ${index + 1} is ${typeof entry}; every entry must be a string or null` };
    }
    lines.push(cleanEntry(entry, sent[index]!));
  }
  return { ok: true, lines };
}

const VALID_THINKING_LEVELS: readonly ModelThinkingLevel[] = [
  "off",
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
];

/** Resolves the requested reasoning effort against what the model supports; undefined = off. */
export function resolveReasoning(model: Model<Api>, requested?: string): ThinkingLevel | undefined {
  const levels = getSupportedThinkingLevels(model);
  if (levels.length === 0) return undefined;
  const trimmed = requested?.trim() ?? "";
  if (trimmed.length === 0) {
    const lowest = levels[0];
    return lowest === undefined || lowest === "off" ? undefined : lowest;
  }
  if (!(VALID_THINKING_LEVELS as readonly string[]).includes(trimmed)) {
    throw new RpcError("bad_request", `unknown reasoningEffort: ${trimmed}`);
  }
  const clamped = clampThinkingLevel(model, trimmed as ModelThinkingLevel);
  return clamped === "off" ? undefined : clamped;
}

const RATE_LIMIT_TEXT = /\b429\b|rate.?limit|too many requests|usage.?limit|quota|resource.?exhausted/i;
const AUTH_TEXT = /\b40[13]\b|unauthori[sz]ed|forbidden|invalid.{0,20}(api.?key|token|credential)|authenticat/i;

function failure(reply: AssistantMessage, status: number | undefined): RpcError {
  const message = reply.errorMessage || "provider request failed";
  if (reply.stopReason === "aborted") return new RpcError("cancelled", message);
  if (status === 429 || RATE_LIMIT_TEXT.test(message)) return new RpcError("rate_limited", message);
  if (status === 401 || status === 403 || AUTH_TEXT.test(message)) return new RpcError("auth_failed", message);
  return new RpcError("provider_error", message);
}

export async function translate(models: Models, model: Model<Api>, request: TranslateRequest): Promise<TranslateResult> {
  const usage = { input: 0, output: 0, cost: 0 };
  const sentIndexes: number[] = [];
  request.lines.forEach((line, index) => {
    if (HAS_LETTER.test(line)) sentIndexes.push(index);
  });
  const sent = sentIndexes.map((index) => request.lines[index]!.trim().replace(/\s+/gu, " "));
  const output: (string | null)[] = request.lines.map(() => null);
  if (sent.length === 0) return { lines: output, usage };

  try {
    if (!(await models.checkAuth(model.provider))) {
      throw new RpcError("not_configured", `No credentials for ${model.provider}; log in or set an API key`);
    }
  } catch (error) {
    if (error instanceof RpcError) throw error;
    throw new RpcError("auth_failed", (error as Error).message);
  }

  const context: Context = {
    systemPrompt: systemPrompt(request.targetName, request.targetCode),
    messages: [{ role: "user", content: userPrompt(request, sent), timestamp: Date.now() } satisfies UserMessage],
  };
  const reasoning = resolveReasoning(model, request.reasoningEffort);
  const offset = request.offset ?? 0;
  let lastReason = "";
  for (let attempt = 0; attempt < 2; attempt++) {
    if (attempt > 0) {
      request.onProgress?.({ reset: true });
    }
    let status: number | undefined;
    let reply: AssistantMessage | undefined;
    let streamedText = "";
    let emitted = 0;
    try {
      const stream = models.streamSimple(model, context, {
        reasoning,
        temperature: model.reasoning ? undefined : 0.3,
        onResponse: (response) => {
          if (response.status >= 400 || status === undefined) status = response.status;
        },
      });
      for await (const event of stream) {
        if (event.type === "text_delta") {
          streamedText += event.delta;
          if (request.onProgress) {
            const entries = extractCompletedEntries(streamedText);
            const limit = Math.min(entries.length, sent.length);
            if (limit > emitted) {
              const updates: StreamLineUpdate[] = [];
              for (let i = emitted; i < limit; i++) {
                updates.push({
                  index: offset + sentIndexes[i]!,
                  text: cleanEntry(entries[i]!, sent[i]!),
                });
              }
              emitted = limit;
              request.onProgress({ updates });
            }
          }
        } else if (event.type === "done") {
          reply = event.message;
        } else if (event.type === "error") {
          reply = event.error;
        }
      }
      if (!reply) reply = await stream.result();
    } catch (error) {
      if (error instanceof ModelsError && (error.code === "auth" || error.code === "oauth")) {
        throw new RpcError("auth_failed", error.message);
      }
      throw new RpcError("provider_error", (error as Error).message);
    }
    usage.input += reply.usage.input;
    usage.output += reply.usage.output;
    usage.cost += reply.usage.cost.total;
    if (reply.stopReason === "error" || reply.stopReason === "aborted") throw failure(reply, status);

    const text = reply.content.flatMap((block) => (block.type === "text" ? [block.text] : [])).join("");
    let parsed =
      reply.stopReason === "length"
        ? ({ ok: false, reason: "the reply was cut off before the JSON was complete" } as const)
        : parseReply(text, sent);
    if (parsed.ok && model.provider !== "faux" && !matchesTargetScript(request.targetCode, parsed.lines)) {
      parsed = {
        ok: false,
        reason: `the translations were written in the wrong language instead of ${targetLabel(request.targetName, request.targetCode)}`,
      };
    }
    if (parsed.ok) {
      parsed.lines.forEach((line, index) => {
        output[sentIndexes[index]!] = line;
      });
      return { lines: output, usage };
    }
    lastReason = parsed.reason;
    context.messages.push(reply, {
      role: "user",
      content: `Your reply is unusable: ${parsed.reason}. Reply again with only the JSON object {"lines": [...]} containing exactly ${sent.length} entries (string or null), one per numbered input line in order, translated strictly into ${targetLabel(request.targetName, request.targetCode)}.`,
      timestamp: Date.now(),
    });
  }
  throw new RpcError("bad_output", `Model output unusable after retry: ${lastReason}`);
}

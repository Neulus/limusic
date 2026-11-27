import {
  getSupportedThinkingLevels,
  ModelsError,
  type Api,
  type AssistantMessage,
  type Context,
  type Model,
  type Models,
  type ThinkingLevel,
  type UserMessage,
} from "@earendil-works/pi-ai";
import { RpcError } from "./protocol.ts";

export interface TranslateRequest {
  targetCode: string;
  targetName: string;
  title: string;
  artist: string;
  lines: string[];
}

export interface TranslateResult {
  lines: (string | null)[];
  usage: { input: number; output: number; cost: number };
}

/** Prompt line format: `[n] text`, 1-based over the lines actually sent. */
export const NUMBERED_LINE = /^\[(\d+)\] ?(.*)$/;

/** Lines with no letters at all (blank, ♪, punctuation, numbers) are never sent. */
const HAS_LETTER = /\p{L}/u;

export function systemPrompt(targetName: string, targetCode: string): string {
  return [
    `You are an expert literary translator of song lyrics into ${targetName} (${targetCode}).`,
    "",
    "Rules:",
    "- Translate every numbered input line into exactly one output entry, in the same order. Never merge, split, skip or reorder lines, even when a sentence continues across lines.",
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
  return [
    `Song: ${song || "(unknown)"}`,
    `Target language: ${request.targetName} (${request.targetCode})`,
    `Number of lines: ${sent.length}`,
    "",
    ...sent.map((line, index) => `[${index + 1}] ${line}`),
    "",
    `Reply with {"lines": [...]} containing exactly ${sent.length} entries.`,
  ].join("\n");
}

const normalize = (text: string) => text.trim().replace(/\s+/gu, " ").toLocaleLowerCase();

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
    const translation = entry.replace(NUMBERED_LINE, "$2").trim();
    // Empty or unchanged output means "no translation" for that line.
    lines.push(translation.length === 0 || normalize(translation) === normalize(sent[index]!) ? null : translation);
  }
  return { ok: true, lines };
}

/** Lowest-effort reasoning the model supports: undefined = off. */
function fastestReasoning(model: Model<Api>): ThinkingLevel | undefined {
  const lowest = getSupportedThinkingLevels(model)[0];
  return lowest === undefined || lowest === "off" ? undefined : lowest;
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
  const reasoning = fastestReasoning(model);
  let lastReason = "";
  for (let attempt = 0; attempt < 2; attempt++) {
    let status: number | undefined;
    let reply: AssistantMessage;
    try {
      reply = await models.completeSimple(model, context, {
        reasoning,
        temperature: model.reasoning ? undefined : 0.3,
        onResponse: (response) => {
          if (response.status >= 400 || status === undefined) status = response.status;
        },
      });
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
    const parsed =
      reply.stopReason === "length"
        ? ({ ok: false, reason: "the reply was cut off before the JSON was complete" } as const)
        : parseReply(text, sent);
    if (parsed.ok) {
      parsed.lines.forEach((line, index) => {
        output[sentIndexes[index]!] = line;
      });
      return { lines: output, usage };
    }
    lastReason = parsed.reason;
    context.messages.push(reply, {
      role: "user",
      content: `Your reply is unusable: ${parsed.reason}. Reply again with only the JSON object {"lines": [...]} containing exactly ${sent.length} entries (string or null), one per numbered input line, in order.`,
      timestamp: Date.now(),
    });
  }
  throw new RpcError("bad_output", `Model output unusable after retry: ${lastReason}`);
}

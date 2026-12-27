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

export type StreamProgressEvent = { updates: StreamLineUpdate[] } | { resetFrom: number };

export interface TranslateRequest {
  targetCode: string;
  targetName: string;
  title: string;
  artist: string;
  lines: string[];
  wantPairs: boolean;
  reasoningEffort?: string;
  offset?: number;
  onProgress?: (event: StreamProgressEvent) => void;
}

export type WordPair = [original: string, translated: string];

export interface TranslateResult {
  lines: (string | null)[];
  pairs: WordPair[][];
  usage: { input: number; output: number; cost: number };
}

export interface ExtractedEntry {
  /** 0-based index into `sent`. */
  index: number;
  text: string | null;
}

export type ParseReplyResult =
  | { ok: true; lines: (string | null)[] }
  | { ok: false; reason: string; detail: string };

/** Prompt line format: `[n] text`, 1-based over the lines actually sent. */
export const NUMBERED_LINE = /^\[(\d+)\] ?(.*)$/;

/** Lines with no letters at all (blank, ♪, punctuation, numbers) are never sent. */
const HAS_LETTER = /\p{L}/u;

/** Maximum number of model turns (initial attempt + multiturn correction retries). */
const MAX_ATTEMPTS = 3;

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

const LINES_REPLY = [
  'Reply with a single JSON object and nothing else (no markdown fences): {"lines": {"1": "...", "2": null, ...}}. Include every line number "1" through "N" as a string key in order; each value is the translation of line [i] as a string, or null.',
];

const ALIGNED_REPLY = [
  'Reply with a single JSON object and nothing else (no markdown fences): {"lines": {"1": "...", "2": null, ...}, "align": {"1": [["...", "..."], ["...", "..."]], ...}}.',
  '- "lines" includes every line number "1" through "N" as a string key in order; each value is the finished translation of line [i] as a string, or null.',
  '- "align" comes after every translation is finished and has an entry for each line that is not null: [original piece, translated piece] pairs in the order of the ORIGINAL line. Each piece is a word or short phrase with its particles, endings, articles and punctuation still attached; the second one is the exact words of your translation that carry its meaning. The translation often says things in a different order than the original; that is expected, so pair by meaning, never by position, and never change a translation to fit. The original pieces joined give the whole line, and every word of the translation is used once, copied exactly.',
  'For example, "雨が止んだら" translated as "비가 그치면" gives [["雨が", "비가"], ["止んだら", "그치면"]], and "I still love the rain" translated as "난 아직도 비를 사랑해" gives [["I", "난"], ["still", "아직도"], ["love", "사랑해"], ["the rain", "비를"]]: the pairs follow the original, so there the Korean words appear out of order.',
];

export function systemPrompt(targetName: string, targetCode: string, pairs: boolean): string {
  const target = targetLabel(targetName, targetCode);
  return [
    `You are an expert literary translator of song lyrics into ${target}.`,
    "",
    "Rules:",
    "- Translate every numbered input line into exactly one output entry, keeping its exact line number. Never merge, split, skip or reorder lines, even when a sentence continues across lines.",
    `- Write EVERY translated entry strictly in ${target}. Never reply in another language, and never leave untranslated source-script characters (for example, when translating into Korean, write natural Hangul and never Chinese/Hanzi or Japanese kanji).`,
    "- Be faithful to the meaning, tone, register and imagery. Render idioms, slang and wordplay naturally rather than word for word. Prefer phrasing that flows and could be sung, but never trade accuracy for rhyme or rhythm.",
    `- Keep proper nouns, names, brand names and titles as written, or use their established ${targetName} form.`,
    "- Use the whole song as context to resolve ambiguity and pronouns; translate repeated lines consistently.",
    `- Use null for a line that needs no translation: pure vocables or sounds (oh, ooh, la la la, na na, yeah yeah, hey), or a line already entirely in ${targetName}. In a line that mixes languages, translate the parts that are not ${targetName}.`,
    "- Output only the translation itself in each value: no line numbers, notes, romanization, explanations or surrounding quotation marks.",
    "",
    ...(pairs ? ALIGNED_REPLY : LINES_REPLY),
  ].join("\n");
}

function replyShape(count: number, pairs: boolean): string {
  const keys = count === 1 ? '{"1": ...}' : `{"1": ..., ..., "${count}": ...}`;
  return pairs ? `{"lines": ${keys}, "align": ${keys}}` : `{"lines": ${keys}}`;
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
    `Reply with ${replyShape(sent.length, request.wantPairs)} containing every key from "1" to "${sent.length}" (exactly ${sent.length} entries), translated strictly into ${target}.`,
  ].join("\n");
}

const normalize = (text: string) => text.trim().replace(/\s+/gu, " ").toLocaleLowerCase();

function cleanEntry(entry: string | null, source: string): string | null {
  if (entry === null) return null;
  const translation = entry.replace(NUMBERED_LINE, "$2").trim();
  return translation.length === 0 || normalize(translation) === normalize(source) ? null : translation;
}

/** Reads a JSON string literal starting at `body[pos] === '"'`; returns parsed value and next position, or undefined if incomplete/invalid. */
function readJsonString(body: string, pos: number): { value: string; next: number } | undefined {
  const len = body.length;
  if (pos >= len || body[pos] !== '"') return undefined;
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
  if (!closed) return undefined;
  try {
    const parsed = JSON.parse(body.slice(start, pos));
    if (typeof parsed !== "string") return undefined;
    return { value: parsed, next: pos };
  } catch {
    return undefined;
  }
}

const ENTRY_END = {
  "]": /\s*(?:,\s*(?:["\]]|null)|\])/y,
  "}": /\s*(?:,\s*(?:"(?:[^"\\]|\\.)*"\s*:|\})|\})/y,
};

/** Reads a completed `string | null` JSON value at `pos`. */
function readJsonStringOrNull(
  body: string,
  pos: number,
  closingChar: "]" | "}",
): { value: string | null; next: number } | undefined {
  const value = body.startsWith("null", pos) ? { value: null, next: pos + 4 } : readJsonString(body, pos);
  if (!value) return undefined;
  const end = ENTRY_END[closingChar];
  end.lastIndex = value.next;
  return end.test(body) ? value : undefined;
}

function parseLineKey(key: string): number | undefined {
  const match = /^\[?(\d+)\]?$/.exec(key.trim());
  if (!match) return undefined;
  const n = Number(match[1]);
  return Number.isSafeInteger(n) && n >= 1 ? n : undefined;
}

/**
 * Incrementally extracts already-completed `{ index, text }` entries from a streaming
 * keyed JSON response (`{"lines": {"1": "...", "2": null}}` or `{"1": "..."}`) as well as
 * legacy array responses (`{"lines": [...]}` or `[...]`). A trailing entry is ignored until the
 * next one, or the end of the lines (`closed`), arrives.
 */
export function extractCompletedEntries(text: string): { entries: ExtractedEntry[]; closed: boolean } {
  const body = text.replace(/^\s*```[a-z]*\s*/i, "");
  const linesObj = /"lines"\s*:\s*\{/.exec(body);
  const linesArr = /"lines"\s*:\s*\[/.exec(body);

  let mode: "object" | "array" | undefined;
  let pos = -1;
  if (linesObj && (!linesArr || linesObj.index < linesArr.index)) {
    mode = "object";
    pos = linesObj.index + linesObj[0].length;
  } else if (linesArr) {
    mode = "array";
    pos = linesArr.index + linesArr[0].length;
  } else {
    const trimmed = body.trimStart();
    if (trimmed.startsWith("[")) {
      mode = "array";
      pos = body.indexOf("[") + 1;
    } else if (trimmed.startsWith("{")) {
      // Top-level keyed object like {"1": "..."} (only if first key is numeric, not "lines").
      const openIdx = body.indexOf("{");
      const firstKey = /^\s*"([^"]+)"\s*:/.exec(body.slice(openIdx + 1));
      if (firstKey && parseLineKey(firstKey[1]!) !== undefined) {
        mode = "object";
        pos = openIdx + 1;
      }
    }
  }
  const entries: ExtractedEntry[] = [];
  if (!mode || pos === -1) return { entries, closed: false };

  const len = body.length;

  if (mode === "array") {
    while (pos < len) {
      while (pos < len && /[\s,]/.test(body[pos]!)) pos++;
      if (body[pos] === "]") return { entries, closed: true };
      const val = readJsonStringOrNull(body, pos, "]");
      if (!val) break;
      entries.push({ index: entries.length, text: val.value });
      pos = val.next;
    }
    return { entries, closed: false };
  }

  while (pos < len) {
    while (pos < len && /[\s,]/.test(body[pos]!)) pos++;
    if (body[pos] === "}") return { entries, closed: true };
    const keyToken = readJsonString(body, pos);
    if (!keyToken) break;
    if (keyToken.value === "align") return { entries, closed: true };
    pos = keyToken.next;
    while (pos < len && /\s/.test(body[pos]!)) pos++;
    if (pos >= len || body[pos] !== ":") break;
    pos++;
    while (pos < len && /\s/.test(body[pos]!)) pos++;
    const val = readJsonStringOrNull(body, pos, "}");
    if (!val) break;
    pos = val.next;
    const lineNum = parseLineKey(keyToken.value);
    if (lineNum !== undefined) {
      entries.push({ index: lineNum - 1, text: val.value });
    }
  }
  return { entries, closed: false };
}

interface ScriptCounts {
  letters: number;
  latin: number;
  hangul: number;
  kana: number;
  han: number;
  cyrillic: number;
  greek: number;
  arabic: number;
  hebrew: number;
  thai: number;
  devanagari: number;
  bengali: number;
  tamil: number;
  telugu: number;
  malayalam: number;
}

function countScripts(text: string): ScriptCounts {
  const c: ScriptCounts = {
    letters: 0,
    latin: 0,
    hangul: 0,
    kana: 0,
    han: 0,
    cyrillic: 0,
    greek: 0,
    arabic: 0,
    hebrew: 0,
    thai: 0,
    devanagari: 0,
    bengali: 0,
    tamil: 0,
    telugu: 0,
    malayalam: 0,
  };
  for (const ch of text) {
    if (!HAS_LETTER.test(ch)) continue;
    const cp = ch.codePointAt(0)!;
    c.letters++;
    if ((cp >= 0x0041 && cp <= 0x024f) || (cp >= 0x1e00 && cp <= 0x1eff)) c.latin++;
    else if (
      (cp >= 0x1100 && cp <= 0x11ff) ||
      (cp >= 0x3130 && cp <= 0x318f) ||
      (cp >= 0xa960 && cp <= 0xa97f) ||
      (cp >= 0xac00 && cp <= 0xd7af)
    )
      c.hangul++;
    else if (
      (cp >= 0x3040 && cp <= 0x30ff) ||
      (cp >= 0x31f0 && cp <= 0x31ff) ||
      (cp >= 0xff66 && cp <= 0xff9d)
    )
      c.kana++;
    else if (
      (cp >= 0x3400 && cp <= 0x4dbf) ||
      (cp >= 0x4e00 && cp <= 0x9fff) ||
      (cp >= 0xf900 && cp <= 0xfaff) ||
      (cp >= 0x20000 && cp <= 0x2fa1f)
    )
      c.han++;
    else if (cp >= 0x0400 && cp <= 0x052f) c.cyrillic++;
    else if ((cp >= 0x0370 && cp <= 0x03ff) || (cp >= 0x1f00 && cp <= 0x1fff)) c.greek++;
    else if (
      (cp >= 0x0600 && cp <= 0x06ff) ||
      (cp >= 0x0750 && cp <= 0x077f) ||
      (cp >= 0xfb50 && cp <= 0xfdff) ||
      (cp >= 0xfe70 && cp <= 0xfeff)
    )
      c.arabic++;
    else if (cp >= 0x0590 && cp <= 0x05ff) c.hebrew++;
    else if (cp >= 0x0e00 && cp <= 0x0e7f) c.thai++;
    else if (cp >= 0x0900 && cp <= 0x097f) c.devanagari++;
    else if (cp >= 0x0980 && cp <= 0x09ff) c.bengali++;
    else if (cp >= 0x0b80 && cp <= 0x0bff) c.tamil++;
    else if (cp >= 0x0c00 && cp <= 0x0c7f) c.telugu++;
    else if (cp >= 0x0d00 && cp <= 0x0d7f) c.malayalam++;
  }
  return c;
}

function dominantScriptName(c: ScriptCounts): string {
  const candidates: [string, number][] = [
    ["Latin", c.latin],
    ["Hangul (Korean)", c.hangul],
    ["Kana (Japanese)", c.kana],
    ["Han (Chinese/kanji)", c.han],
    ["Cyrillic", c.cyrillic],
    ["Greek", c.greek],
    ["Arabic", c.arabic],
    ["Hebrew", c.hebrew],
    ["Thai", c.thai],
    ["Devanagari", c.devanagari],
    ["Bengali", c.bengali],
    ["Tamil", c.tamil],
    ["Telugu", c.telugu],
    ["Malayalam", c.malayalam],
  ];
  if (c.kana > 0 && c.kana + c.han > c.latin && c.kana + c.han > c.hangul) {
    return "Japanese (Kana/Kanji)";
  }
  candidates.sort((a, b) => b[1] - a[1]);
  return candidates[0] && candidates[0][1] > 0 ? candidates[0][0] : "unknown script";
}

/** Quick script check to catch language drift (e.g. model outputting Chinese for Korean). */
export function matchesTargetScript(targetCode: string, lines: readonly (string | null)[]): boolean {
  const joined = lines.filter((l): l is string => l !== null).join(" ");
  const c = countScripts(joined);
  if (c.letters === 0) return true;
  const most = (n: number) => n * 2 > c.letters;
  const lang = targetCode.split("-")[0] ?? targetCode;
  switch (lang) {
    case "ko":
      return most(c.hangul) && (c.han + c.kana) * 4 < c.letters;
    case "ja":
      return c.kana > 0 && (c.kana + c.han) * 2 > c.letters && c.hangul === 0;
    case "zh":
      return most(c.han) && c.kana === 0 && c.hangul === 0;
    case "ru":
    case "uk":
    case "bg":
    case "sr":
    case "mk":
    case "be":
    case "kk":
      return most(c.cyrillic);
    case "el":
      return most(c.greek);
    case "ar":
    case "fa":
    case "ur":
      return most(c.arabic);
    case "he":
    case "iw":
    case "yi":
      return most(c.hebrew);
    case "th":
      return most(c.thai);
    case "hi":
    case "mr":
    case "ne":
      return most(c.devanagari);
    case "bn":
      return most(c.bengali);
    case "ta":
      return most(c.tamil);
    case "te":
      return most(c.telugu);
    case "ml":
      return most(c.malayalam);
    default:
      return most(c.latin);
  }
}

/**
 * Checks whether an individual translated line obviously leaked a foreign script
 * (for example, untranslated Hanzi/Kanji/Kana in a Korean translation, or non-Latin
 * text in an English translation). Latin loanwords/proper nouns are allowed in
 * non-Latin target languages.
 */
function lineHasWrongScript(targetCode: string, line: string): boolean {
  const c = countScripts(line);
  if (c.letters === 0) return false;
  const lang = targetCode.split("-")[0] ?? targetCode;
  const nonLatinForeign = (allowed: number) => c.letters - c.latin - allowed;
  switch (lang) {
    case "ko":
      return c.han + c.kana > 0 && (c.hangul === 0 || (c.han + c.kana) * 2 >= c.letters);
    case "ja":
      return c.hangul > 0 || (c.kana + c.han === 0 && nonLatinForeign(0) > 0);
    case "zh":
      return c.kana > 0 || c.hangul > 0 || (c.han === 0 && nonLatinForeign(0) > 0);
    case "ru":
    case "uk":
    case "bg":
    case "sr":
    case "mk":
    case "be":
    case "kk":
      return c.cyrillic === 0 && nonLatinForeign(0) > 0;
    case "el":
      return c.greek === 0 && nonLatinForeign(0) > 0;
    case "ar":
    case "fa":
    case "ur":
      return c.arabic === 0 && nonLatinForeign(0) > 0;
    case "he":
    case "iw":
    case "yi":
      return c.hebrew === 0 && nonLatinForeign(0) > 0;
    case "th":
      return c.thai === 0 && nonLatinForeign(0) > 0;
    case "hi":
    case "mr":
    case "ne":
      return c.devanagari === 0 && nonLatinForeign(0) > 0;
    case "bn":
      return c.bengali === 0 && nonLatinForeign(0) > 0;
    case "ta":
      return c.tamil === 0 && nonLatinForeign(0) > 0;
    case "te":
      return c.telugu === 0 && nonLatinForeign(0) > 0;
    case "ml":
      return c.malayalam === 0 && nonLatinForeign(0) > 0;
    default:
      return c.latin === 0 && c.letters > 0;
  }
}

export function diagnoseTargetScript(
  targetCode: string,
  targetName: string,
  lines: readonly (string | null)[],
  sent: readonly string[],
): { reason: string; detail: string } | undefined {
  const target = targetLabel(targetName, targetCode);
  const nonNullCount = lines.filter((l): l is string => l !== null).length;
  const badLines: number[] = [];
  for (let i = 0; i < lines.length; i++) {
    const text = lines[i];
    if (typeof text === "string" && lineHasWrongScript(targetCode, text)) {
      badLines.push(i);
    }
  }

  // If the whole reply drifted to another script (not just a subset of lines), report the whole-song mismatch first.
  if (!matchesTargetScript(targetCode, lines) && (badLines.length === 0 || badLines.length * 2 >= nonNullCount)) {
    const joined = lines.filter((l): l is string => l !== null).join(" ");
    const detected = dominantScriptName(countScripts(joined));
    const samples: string[] = [];
    for (let i = 0; i < lines.length && samples.length < 3; i++) {
      if (lines[i] !== null) {
        samples.push(`[${i + 1}] "${sent[i]}" -> "${lines[i]}"`);
      }
    }
    const sampleText = samples.length > 0 ? ` Examples:\n${samples.join("\n")}` : "";
    return {
      reason: `the translations were written in the wrong language (${detected}) instead of ${target}`,
      detail: `Your translations were written in the wrong language/script (detected ${detected} instead of ${target}).${sampleText}\nTranslate EVERY line strictly into ${target}.`,
    };
  }

  if (badLines.length > 0) {
    const listed = badLines.slice(0, 10).map((i) => `[${i + 1}] "${sent[i]}" -> "${lines[i]}"`);
    const extra = badLines.length > 10 ? `\n... and ${badLines.length - 10} more` : "";
    const nums = badLines
      .slice(0, 10)
      .map((i) => i + 1)
      .join(", ");
    return {
      reason: `line(s) ${nums}${badLines.length > 10 ? "…" : ""} were not written in ${target}`,
      detail: `These line(s) contain untranslated or wrong-script characters instead of ${target}:\n${listed.join("\n")}${extra}\nTranslate them strictly into ${target} (or use null if pure vocables).`,
    };
  }
  return undefined;
}

function formatMissingLines(missing: readonly number[], sent: readonly string[]): string {
  const shown = missing.slice(0, 15).map((n) => `[${n}] ${sent[n - 1]}`);
  const extra = missing.length > 15 ? `\n... and ${missing.length - 15} more` : "";
  return `${shown.join("\n")}${extra}`;
}

/**
 * Parses and validates the model reply. Supports the primary keyed object format
 * `{"lines": {"1": "...", "2": null, ...}}` (or top-level `{"1": "..."}`) as well as
 * legacy arrays `{"lines": [...]}` / `[...]`. Returns aligned translations or a specific
 * diagnostic reason + retry guidance fed back to the model on multiturn retry.
 */
export function parseReply(text: string, sent: readonly string[]): ParseReplyResult {
  const body = text.replace(/^\s*```[a-z]*\s*/i, "").replace(/\s*```\s*$/, "");
  const start = body.search(/[[{]/);
  const end = Math.max(body.lastIndexOf("}"), body.lastIndexOf("]"));
  if (start === -1 || end < start) {
    const reason = "the reply did not contain a JSON object";
    return completedLines(text, sent) ?? { ok: false, reason, detail: "Your reply did not contain a JSON object." };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(body.slice(start, end + 1));
  } catch (error) {
    const completed = completedLines(text, sent);
    if (completed) return completed;
    const reason = `the reply was not valid JSON (${(error as Error).message})`;
    return { ok: false, reason, detail: `Your reply was not valid JSON: ${(error as Error).message}.` };
  }

  let container: unknown;
  if (Array.isArray(parsed)) {
    container = parsed;
  } else if (typeof parsed === "object" && parsed !== null) {
    const record = parsed as Record<string, unknown>;
    if ("lines" in record) {
      container = record.lines;
    } else if (Object.keys(record).some((k) => parseLineKey(k) !== undefined)) {
      container = record;
    }
  }

  if (Array.isArray(container)) {
    if (container.length !== sent.length) {
      const reason = `"lines" had ${container.length} entries but there are exactly ${sent.length} input lines`;
      const detail = `You returned an unnumbered array with ${container.length} entries, but there are exactly ${sent.length} input lines. Use the numbered object format {"lines": {"1": ..., ..., "${sent.length}": ...}} with every key from "1" to "${sent.length}" so no line is skipped or merged.`;
      return { ok: false, reason, detail };
    }
    const lines: (string | null)[] = [];
    for (const [index, entry] of container.entries()) {
      if (entry === null) {
        lines.push(null);
        continue;
      }
      if (typeof entry !== "string") {
        const reason = `line [${index + 1}] is ${typeof entry}; every entry must be a string or null`;
        return { ok: false, reason, detail: `Line [${index + 1}] has type ${typeof entry}; every value must be a string or null.` };
      }
      lines.push(cleanEntry(entry, sent[index]!));
    }
    return { ok: true, lines };
  }

  if (typeof container !== "object" || container === null) {
    const reason = 'the JSON object had no "lines" map';
    return { ok: false, reason, detail: 'Your JSON object had no "lines" object.' };
  }

  const record = container as Record<string, unknown>;
  const byNumber = new Map<number, string | null>();
  const unexpectedKeys: string[] = [];
  const badTypes: { line: number; got: string }[] = [];

  for (const [rawKey, value] of Object.entries(record)) {
    if (rawKey === "align") continue;
    const num = parseLineKey(rawKey);
    if (num === undefined || num > sent.length) {
      unexpectedKeys.push(rawKey);
      continue;
    }
    if (value !== null && typeof value !== "string") {
      badTypes.push({ line: num, got: typeof value });
      continue;
    }
    byNumber.set(num, value);
  }

  if (badTypes.length > 0) {
    const first = badTypes[0]!;
    const reason = `line [${first.line}] is ${first.got}; every value must be a string or null`;
    const list = badTypes.slice(0, 10).map((b) => `[${b.line}] (${b.got})`).join(", ");
    return {
      ok: false,
      reason,
      detail: `Invalid value type at line(s) ${list}; every value must be a string or null.`,
    };
  }

  const missing: number[] = [];
  for (let n = 1; n <= sent.length; n++) {
    if (!byNumber.has(n)) missing.push(n);
  }

  if (missing.length > 0 || unexpectedKeys.length > 0) {
    const reasonParts: string[] = [];
    const detailParts: string[] = [];

    if (missing.length > 0) {
      const nums = missing.slice(0, 10).join(", ");
      reasonParts.push(
        `missing line(s) ${nums}${missing.length > 10 ? "…" : ""} (got ${byNumber.size} of ${sent.length} entries)`,
      );
      detailParts.push(`Missing line(s) (${missing.length} of ${sent.length}):\n${formatMissingLines(missing, sent)}`);
      const onlyTailMissing = missing.every((n) => n > sent.length - missing.length);
      if (onlyTailMissing && byNumber.size > 0) {
        const range = missing.length === 1 ? `"${missing[0]}"` : `"${missing[0]}"–"${sent.length}"`;
        detailParts.push(
          `Note: the missing key(s) are at the end (${range}). Check from line [1] through [${sent.length}] whether an earlier line was skipped or merged, shifting later line numbers up.`,
        );
      }
    }

    if (unexpectedKeys.length > 0) {
      const keys = unexpectedKeys.slice(0, 10).map((k) => JSON.stringify(k)).join(", ");
      reasonParts.push(`unexpected key(s) ${keys}`);
      detailParts.push(`Unexpected key(s): ${keys} (valid keys are "1" through "${sent.length}").`);
    }

    return {
      ok: false,
      reason: reasonParts.join("; "),
      detail: detailParts.join("\n\n"),
    };
  }

  const lines: (string | null)[] = [];
  for (let i = 0; i < sent.length; i++) {
    lines.push(cleanEntry(byNumber.get(i + 1) ?? null, sent[i]!));
  }
  return { ok: true, lines };
}

function completedLines(text: string, sent: readonly string[]): ParseReplyResult | undefined {
  const { entries, closed } = extractCompletedEntries(text);
  if (!closed) return undefined;
  const lines = Object.fromEntries(entries.map((entry) => [entry.index + 1, entry.text]));
  return parseReply(JSON.stringify({ lines }), sent);
}

const CUT_OFF: ParseReplyResult = {
  ok: false,
  reason: "the reply was cut off before the JSON was complete",
  detail:
    "Your previous reply was cut off before the JSON was complete. Reply with compact single-line JSON and no extra whitespace or commentary.",
};

const ALIGN_ENTRY = /"(\d+)"\s*:\s*(\[\s*\[(?:(?!"\d+"\s*:).)*?\]\s*\])/gs;

function isPairOrHalf(value: unknown): value is [string | null, string | null] {
  return Array.isArray(value) && value.length === 2 && value.every((side) => side === null || typeof side === "string");
}

function readPairs(json: string): WordPair[] {
  try {
    const pairs: unknown = JSON.parse(json);
    if (!Array.isArray(pairs) || !pairs.every(isPairOrHalf)) return [];
    return pairs.map(([original, translated]) => [original ?? "", translated ?? ""]);
  } catch {
    return [];
  }
}

export function parsePairs(text: string, count: number): WordPair[][] {
  const pairs = Array.from({ length: count }, (): WordPair[] => []);
  for (const [, line, json] of text.matchAll(ALIGN_ENTRY)) {
    const index = Number(line) - 1;
    if (index in pairs) pairs[index] = readPairs(json!);
  }
  return pairs;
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

const PAIRS_DEADLINE_MS = 150_000;

export async function translate(models: Models, model: Model<Api>, request: TranslateRequest): Promise<TranslateResult> {
  const deadline = Date.now() + PAIRS_DEADLINE_MS;
  const usage = { input: 0, output: 0, cost: 0 };
  const sentIndexes: number[] = [];
  request.lines.forEach((line, index) => {
    if (HAS_LETTER.test(line)) sentIndexes.push(index);
  });
  const sent = sentIndexes.map((index) => request.lines[index]!.trim().replace(/\s+/gu, " "));
  const output: (string | null)[] = request.lines.map(() => null);
  const pairs: WordPair[][] = request.lines.map(() => []);
  if (sent.length === 0) return { lines: output, pairs, usage };

  try {
    if (!(await models.checkAuth(model.provider))) {
      throw new RpcError("not_configured", `No credentials for ${model.provider}; log in or set an API key`);
    }
  } catch (error) {
    if (error instanceof RpcError) throw error;
    throw new RpcError("auth_failed", (error as Error).message);
  }

  const context: Context = {
    systemPrompt: systemPrompt(request.targetName, request.targetCode, request.wantPairs),
    messages: [{ role: "user", content: userPrompt(request, sent), timestamp: Date.now() } satisfies UserMessage],
  };
  const reasoning = resolveReasoning(model, request.reasoningEffort);
  const offset = request.offset ?? 0;
  const target = targetLabel(request.targetName, request.targetCode);
  let lastReason = "";
  const inTargetScript = (parsed: ParseReplyResult): ParseReplyResult => {
    if (!parsed.ok || model.provider === "faux") return parsed;
    const issue = diagnoseTargetScript(request.targetCode, request.targetName, parsed.lines, sent);
    return issue ? { ok: false, ...issue } : parsed;
  };

  for (let attempt = 0; attempt < MAX_ATTEMPTS; attempt++) {
    if (attempt > 0) {
      request.onProgress?.({ resetFrom: offset });
    }
    let status: number | undefined;
    let reply: AssistantMessage | undefined;
    let failed: RpcError | undefined;
    let streamedText = "";
    let finished = false;
    const emitted = new Set<number>();
    const pairing = new AbortController();
    const stopNeedlessPairing = () => {
      if (!request.wantPairs || !finished) return;
      if (Date.now() >= deadline || !inTargetScript(parseReply(streamedText, sent)).ok) pairing.abort();
    };
    const timer = setTimeout(stopNeedlessPairing, deadline - Date.now());
    try {
      const stream = models.streamSimple(model, context, {
        reasoning,
        temperature: model.reasoning ? undefined : 0.3,
        signal: pairing.signal,
        onResponse: (response) => {
          if (response.status >= 400 || status === undefined) status = response.status;
        },
      });
      for await (const event of stream) {
        if (event.type === "text_delta") {
          streamedText += event.delta;
          if (finished) continue;
          const updates: StreamLineUpdate[] = [];
          const { entries, closed } = extractCompletedEntries(streamedText);
          for (const entry of entries) {
            if (entry.index < 0 || entry.index >= sent.length || emitted.has(entry.index)) continue;
            emitted.add(entry.index);
            updates.push({
              index: offset + sentIndexes[entry.index]!,
              text: cleanEntry(entry.text, sent[entry.index]!),
            });
          }
          if (updates.length > 0) request.onProgress?.({ updates });
          finished = closed;
          stopNeedlessPairing();
        } else if (event.type === "done") {
          reply = event.message;
        } else if (event.type === "error") {
          reply = event.error;
        }
      }
      reply ??= await stream.result();
    } catch (error) {
      const denied = error instanceof ModelsError && (error.code === "auth" || error.code === "oauth");
      failed = new RpcError(denied ? "auth_failed" : "provider_error", (error as Error).message);
    } finally {
      clearTimeout(timer);
    }
    if (reply) {
      usage.input += reply.usage.input;
      usage.output += reply.usage.output;
      usage.cost += reply.usage.cost.total;
      if (reply.stopReason === "error" || reply.stopReason === "aborted") failed ??= failure(reply, status);
    }

    const text =
      failed || !reply
        ? streamedText
        : reply.content.flatMap((block) => (block.type === "text" ? [block.text] : [])).join("");
    let parsed = parseReply(text, sent);
    if (!parsed.ok && reply?.stopReason === "length") parsed = CUT_OFF;
    parsed = inTargetScript(parsed);

    if (parsed.ok) {
      const matched = parsePairs(text, sent.length);
      parsed.lines.forEach((line, index) => {
        output[sentIndexes[index]!] = line;
        if (line !== null) pairs[sentIndexes[index]!] = matched[index]!;
      });
      return { lines: output, pairs, usage };
    }
    if (failed && !pairing.signal.aborted) throw failed;

    lastReason = parsed.reason;
    const preview = text.length > 400 ? `${text.slice(0, 400)}…` : text;
    console.error(
      `[limusic-ai] translate attempt ${attempt + 1}/${MAX_ATTEMPTS} failed (${model.provider}/${model.id}): ${parsed.reason} | raw=${JSON.stringify(preview)}`,
    );

    if (reply) context.messages.push(failed ? { ...reply, stopReason: "stop" } : reply);
    context.messages.push({
      role: "user",
      content: [
        `Your previous reply is unusable:`,
        parsed.detail,
        "",
        `Fix the issue and reply again with ONLY the complete corrected JSON object ${replyShape(sent.length, request.wantPairs)} containing every key from "1" to "${sent.length}" (string or null), translated strictly into ${target}.`,
      ].join("\n"),
      timestamp: Date.now(),
    });
  }
  throw new RpcError("bad_output", `Model output unusable after retry: ${lastReason}`);
}

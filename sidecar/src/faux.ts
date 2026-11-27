import { contentText, type TranscriptContext } from "@earendil-works/pi-ai";
import { NUMBERED_LINE } from "./translate.ts";

const VOCABLE = /^(?:(?:oh|ooh|la|na|yeah|hey)[\s,!.-]*)+$/i;

/**
 * Deterministic stand-in for a translation model (test-only faux provider).
 * Reads the numbered lines and target code from the first user prompt and
 * answers `{"lines": ["<code>: <line>" | null, ...]}`. A title containing
 * `[faux:bad]` always answers with the wrong number of entries;
 * `[faux:bad-once]` does so only before the correction turn.
 */
export function fauxTranslate(context: TranscriptContext): string {
  const users = context.messages.filter((message) => message.role === "user");
  const prompt = users[0] ? contentText(users[0].content) : "";
  const isRetry = context.messages.some((message) => message.role === "assistant");
  const code = /^Target language: .* \(([^)]+)\)$/m.exec(prompt)?.[1] ?? "xx";
  const lines = prompt
    .split("\n")
    .flatMap((line) => {
      const match = NUMBERED_LINE.exec(line);
      return match ? [match[2] ?? ""] : [];
    })
    .map((line) => (VOCABLE.test(line) ? null : `${code}: ${line}`));
  const misbehave = prompt.includes("[faux:bad]") || (prompt.includes("[faux:bad-once]") && !isRetry);
  return JSON.stringify({ lines: misbehave ? lines.slice(1) : lines });
}

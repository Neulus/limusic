import { contentText, type TranscriptContext } from "@earendil-works/pi-ai";
import { NUMBERED_LINE } from "./translate.ts";

const VOCABLE = /^(?:(?:oh|ooh|la|na|yeah|hey)[\s,!.-]*)+$/i;

/**
 * Deterministic stand-in for a translation model (test-only faux provider).
 * Reads the numbered lines and target code from the first user prompt and
 * answers `{"lines": {"1": "<code>: <line>" | null, ...}, "align": ...}`, word for word. A title containing
 * `[faux:bad]` always omits line 1; `[faux:bad-once]` omits line 1 only on the
 * initial turn and succeeds once the multiturn retry prompt names line `[1]`.
 */
export function fauxTranslate(context: TranscriptContext): string {
  const users = context.messages.filter((message) => message.role === "user");
  const prompt = users[0] ? contentText(users[0].content) : "";
  const isRetry = context.messages.some((message) => message.role === "assistant");
  const lastUser = users.at(-1) ? contentText(users.at(-1)!.content) : "";
  const code = /^Target language: .* \(([^)]+)\)$/m.exec(prompt)?.[1] ?? "xx";
  const lines = prompt
    .split("\n")
    .flatMap((line) => {
      const match = NUMBERED_LINE.exec(line);
      return match ? [match[2] ?? ""] : [];
    })
    .map((line) => (VOCABLE.test(line) ? null : `${code}: ${line}`));

  const misbehave =
    prompt.includes("[faux:bad]") ||
    (prompt.includes("[faux:bad-once]") && (!isRetry || !lastUser.includes("[1]")));

  const map: Record<string, string | null> = {};
  const align: Record<string, [string, string][]> = {};
  lines.forEach((value, index) => {
    if (misbehave && index === 0) return;
    const line = String(index + 1);
    map[line] = value;
    if (value === null) return;
    const [prefix, ...words] = value.split(" ");
    align[line] = words.map((word, at) => [word, at === 0 ? `${prefix} ${word}` : word]);
  });
  return JSON.stringify({ lines: map, align });
}

import type {
  ClassifierApi,
  ClassifierContext,
  ClassifierModel,
  ClassifierQuestion,
  Models,
} from "@earendil-works/pi-ai";
import { requireStringArray, RpcError, type Params } from "./protocol.ts";
import { providerFailure, requireCredentials } from "./provider.ts";

export interface PhrasedLine {
  original: string[];
  translated: string[];
}

export interface WordMatches {
  matches: number[][];
  usage: { input: number; cost: number };
}

const DEADLINE_MS = 25_000;
const REQUEST_OPTIONS = { maxRetries: 3, timeoutMs: 8_000, maxRetryDelayMs: 10_000 };

export function requirePhrasedLines(params: Params): PhrasedLine[] {
  const lines = params.lines;
  if (!Array.isArray(lines)) throw new RpcError("bad_request", "params.lines must be an array");
  return lines.map((line: unknown) => {
    if (typeof line !== "object" || line === null) {
      throw new RpcError("bad_request", "params.lines must hold { original, translated } objects");
    }
    const record = line as Params;
    return { original: requireStringArray(record, "original"), translated: requireStringArray(record, "translated") };
  });
}

function questionId(line: number, phrase: number): string {
  return `${line}_${phrase}`;
}

function wordMatchContext(lines: readonly PhrasedLine[]): ClassifierContext {
  const state: ClassifierContext["state"] = {};
  const questions: Record<string, ClassifierQuestion> = {};
  lines.forEach(({ original, translated }, line) => {
    const phrases = Object.fromEntries(original.map((phrase, index) => [String(index + 1), phrase.trim()]));
    state[`line ${line + 1}`] = {
      original: original.join(""),
      original_phrases: phrases,
      translation: translated.join(""),
    };
    translated.forEach((phrase, index) => {
      questions[questionId(line, index)] = {
        type: "choice",
        instructions: `In line ${line + 1}, phrase ${index + 1} of the translation, "${phrase.trim()}", renders the meaning of which phrase of the original line?`,
        criteria: phrases,
      };
    });
  });
  return { state, questions };
}

export async function matchWords(
  models: Models,
  model: ClassifierModel<ClassifierApi>,
  lines: readonly PhrasedLine[],
): Promise<WordMatches> {
  await requireCredentials(models, model.provider);
  const deadline = AbortSignal.timeout(DEADLINE_MS);
  let status: number | undefined;
  const result = await models.classify(model, wordMatchContext(lines), {
    ...REQUEST_OPTIONS,
    signal: deadline,
    onResponse: (response) => {
      status = response.status;
    },
  });
  if (deadline.aborted) throw new RpcError("provider_error", `word matching took over ${DEADLINE_MS / 1000} s`);
  if (result.stopReason !== "stop") throw providerFailure(result, status);
  const matches = lines.map(({ original, translated }, line) =>
    translated.map((phrase, index) => {
      const answer = result.answers[questionId(line, index)];
      const match = answer?.type === "choice" ? Number(answer.choice) - 1 : -1;
      if (!(match in original)) throw new RpcError("bad_output", `no phrase of the original was chosen for "${phrase}"`);
      return match;
    }),
  );
  return { matches, usage: { input: result.usage?.input ?? 0, cost: result.usage?.cost.total ?? 0 } };
}

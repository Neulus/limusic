/**
 * Wire protocol (contract §1): one JSON object per line on stdin/stdout.
 * stdout carries only responses and events; everything else goes to stderr.
 */

export type ErrorCode =
  | "bad_request"
  | "unknown_provider"
  | "unknown_model"
  | "not_configured"
  | "auth_failed"
  | "rate_limited"
  | "provider_error"
  | "bad_output"
  | "cancelled"
  | "internal";

export class RpcError extends Error {
  readonly code: ErrorCode;
  constructor(code: ErrorCode, message: string) {
    super(message);
    this.name = "RpcError";
    this.code = code;
  }
}

export type Params = Record<string, unknown>;

export interface Request {
  id: number;
  method: string;
  params: Params;
}

export type Response =
  | { id: number; ok: true; result: unknown }
  | { id: number; ok: false; error: { code: ErrorCode; message: string } };

export interface Event {
  event: string;
  data: Record<string, unknown>;
}

const stdoutWrite = process.stdout.write.bind(process.stdout);

/** Writes one protocol line. Resolves once the line was handed to the OS. */
export function writeLine(message: Response | Event): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  stdoutWrite(`${JSON.stringify(message)}\n`, () => resolve());
  return promise;
}

export function emit(event: string, data: Record<string, unknown>): void {
  void writeLine({ event, data });
}

/** Exits once every queued stdout line has been handed to the OS. */
export function flushAndExit(code: number): void {
  stdoutWrite("", () => process.exit(code));
}

/** Keeps stray library logging off the protocol channel. */
export function redirectConsoleToStderr(): void {
  const toStderr = (...args: unknown[]) => console.error(...args);
  console.log = toStderr;
  console.info = toStderr;
  console.debug = toStderr;
  console.warn = toStderr;
}

export type ParsedLine = { ok: true; request: Request } | { ok: false; id: number | null; message: string };

function isRequestId(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export function parseRequest(line: string): ParsedLine {
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch (error) {
    return { ok: false, id: null, message: `invalid JSON: ${(error as Error).message}` };
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return { ok: false, id: null, message: "request must be a JSON object" };
  }
  const record = value as Record<string, unknown>;
  const id = isRequestId(record.id) ? record.id : null;
  if (id === null) return { ok: false, id: null, message: "request id must be a non-negative integer" };
  if (typeof record.method !== "string" || record.method.length === 0) {
    return { ok: false, id, message: "request method must be a non-empty string" };
  }
  const params = record.params ?? {};
  if (typeof params !== "object" || params === null || Array.isArray(params)) {
    return { ok: false, id, message: "request params must be a JSON object" };
  }
  return { ok: true, request: { id, method: record.method, params: params as Params } };
}

export function requireString(params: Params, key: string, options: { allowEmpty?: boolean } = {}): string {
  const value = params[key];
  if (typeof value !== "string") throw new RpcError("bad_request", `params.${key} must be a string`);
  if (!options.allowEmpty && value.trim().length === 0) {
    throw new RpcError("bad_request", `params.${key} must not be empty`);
  }
  return value;
}

export function optionalString(params: Params, key: string): string {
  const value = params[key];
  if (value === undefined || value === null) return "";
  if (typeof value !== "string") throw new RpcError("bad_request", `params.${key} must be a string`);
  return value;
}

export function optionalNumber(params: Params, key: string): number {
  const value = params[key];
  if (value === undefined || value === null) return 0;
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw new RpcError("bad_request", `params.${key} must be a non-negative integer`);
  }
  return value;
}

export function optionalBoolean(params: Params, key: string): boolean {
  const value = params[key];
  if (value === undefined || value === null) return false;
  if (typeof value !== "boolean") throw new RpcError("bad_request", `params.${key} must be a boolean`);
  return value;
}

export function requireStringArray(params: Params, key: string): string[] {
  const value = params[key];
  if (!Array.isArray(value) || !value.every((item) => typeof item === "string")) {
    throw new RpcError("bad_request", `params.${key} must be an array of strings`);
  }
  return value as string[];
}

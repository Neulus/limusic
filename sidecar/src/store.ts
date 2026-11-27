import { randomUUID } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type {
  AuthOperationOptions,
  Credential,
  CredentialInfo,
  CredentialStore,
} from "@earendil-works/pi-ai";

type CredentialMap = Record<string, Credential>;

const LOCK_STALE_MS = 60_000;
const LOCK_RETRY_MS = 25;

/**
 * `<data-dir>/auth.json` (mode 0600): `{ "<providerId>": Credential }`.
 *
 * Every mutation is a read-modify-write of the whole file under one lock:
 * an in-process promise chain plus a `auth.json.lock` directory so a second
 * sidecar process sharing the data dir cannot interleave (OAuth refresh runs
 * inside `modify`, and rotated refresh tokens must never be lost). Writes go
 * to a temp file that is renamed over `auth.json`, so readers never observe a
 * partial file.
 */
export class FileCredentialStore implements CredentialStore {
  private readonly file: string;
  private readonly lockDir: string;
  private chain: Promise<unknown> = Promise.resolve();

  constructor(dataDir: string) {
    this.file = join(dataDir, "auth.json");
    this.lockDir = join(dataDir, "auth.json.lock");
  }

  async read(providerId: string, options?: AuthOperationOptions): Promise<Credential | undefined> {
    options?.signal?.throwIfAborted();
    return this.load()[providerId];
  }

  async list(options?: AuthOperationOptions): Promise<readonly CredentialInfo[]> {
    options?.signal?.throwIfAborted();
    return Object.entries(this.load()).map(([providerId, credential]) => ({ providerId, type: credential.type }));
  }

  modify(
    providerId: string,
    fn: (current: Credential | undefined) => Promise<Credential | undefined>,
    options?: AuthOperationOptions,
  ): Promise<Credential | undefined> {
    return this.exclusive(options?.signal, async () => {
      const all = this.load();
      const next = await fn(all[providerId]);
      if (next === undefined) return all[providerId];
      // Re-read under the lock: `fn` may be a long network call (token refresh).
      const latest = this.load();
      latest[providerId] = next;
      this.save(latest);
      return next;
    });
  }

  delete(providerId: string, options?: AuthOperationOptions): Promise<void> {
    return this.exclusive(options?.signal, async () => {
      const all = this.load();
      if (!(providerId in all)) return;
      delete all[providerId];
      this.save(all);
    });
  }

  private load(): CredentialMap {
    let text: string;
    try {
      text = readFileSync(this.file, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") return {};
      throw error;
    }
    if (text.trim().length === 0) return {};
    const parsed: unknown = JSON.parse(text);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      throw new Error(`${this.file} is not a JSON object`);
    }
    return parsed as CredentialMap;
  }

  private save(all: CredentialMap): void {
    const tmp = `${this.file}.${process.pid}.${randomUUID()}.tmp`;
    try {
      writeFileSync(tmp, `${JSON.stringify(all, null, 2)}\n`, { mode: 0o600 });
      chmodSync(tmp, 0o600);
      renameSync(tmp, this.file);
    } catch (error) {
      rmSync(tmp, { force: true });
      throw error;
    }
  }

  /** Serializes `task` in-process and across processes (lock directory). */
  private exclusive<T>(signal: AbortSignal | undefined, task: () => Promise<T>): Promise<T> {
    const run = this.chain.then(async () => {
      await this.acquireFileLock(signal);
      try {
        return await task();
      } finally {
        rmSync(this.lockDir, { recursive: true, force: true });
      }
    });
    this.chain = run.catch(() => undefined);
    return run;
  }

  private async acquireFileLock(signal: AbortSignal | undefined): Promise<void> {
    for (;;) {
      signal?.throwIfAborted();
      try {
        mkdirSync(this.lockDir);
        return;
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
      }
      try {
        if (Date.now() - statSync(this.lockDir).mtimeMs > LOCK_STALE_MS) {
          rmSync(this.lockDir, { recursive: true, force: true });
          continue;
        }
      } catch {
        continue; // Released between mkdir and stat.
      }
      await Bun.sleep(LOCK_RETRY_MS);
    }
  }
}

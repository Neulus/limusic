import { randomUUID } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * Stable installation id kept in `<data-dir>/device-id`, created on first use.
 * OpenAI "Sign in with ChatGPT" registers it as the agent host id
 * (`urn:uuid:<id>`), so it must survive restarts and stay a UUID.
 */
export function deviceIdProvider(dataDir: string): () => string {
  const file = join(dataDir, "device-id");
  let cached: string | undefined;
  return () => {
    if (cached) return cached;
    try {
      const stored = readFileSync(file, "utf8").trim();
      if (UUID.test(stored)) {
        cached = stored.toLowerCase();
        return cached;
      }
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    }
    cached = randomUUID();
    writeFileSync(file, `${cached}\n`, { mode: 0o600 });
    return cached;
  };
}

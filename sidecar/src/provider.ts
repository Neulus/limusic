import type { AssistantMessage, ClassifierResult, Models } from "@earendil-works/pi-ai";
import { RpcError } from "./protocol.ts";

const RATE_LIMIT_TEXT = /\b429\b|rate.?limit|too many requests|usage.?limit|quota|resource.?exhausted/i;
const AUTH_TEXT = /\b40[13]\b|unauthori[sz]ed|forbidden|invalid.{0,20}(api.?key|token|credential)|authenticat/i;

export async function requireCredentials(models: Models, providerId: string): Promise<void> {
  const check = await models.checkAuth(providerId).catch((error: Error) => {
    throw new RpcError("auth_failed", error.message);
  });
  if (!check) throw new RpcError("not_configured", `No credentials for ${providerId}; log in or set an API key`);
}

export function providerFailure(
  reply: Pick<AssistantMessage | ClassifierResult, "stopReason" | "errorMessage">,
  status: number | undefined,
): RpcError {
  const message = reply.errorMessage || "provider request failed";
  if (reply.stopReason === "aborted") return new RpcError("cancelled", message);
  if (status === 429 || RATE_LIMIT_TEXT.test(message)) return new RpcError("rate_limited", message);
  if (status === 401 || status === 403 || AUTH_TEXT.test(message)) return new RpcError("auth_failed", message);
  return new RpcError("provider_error", message);
}

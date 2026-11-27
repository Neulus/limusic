import { randomUUID } from "node:crypto";
import type { AuthEvent, AuthInteraction, AuthPrompt, AuthType, LoginOptions, Models } from "@earendil-works/pi-ai";
import { getProvider } from "./catalog.ts";
import { emit, RpcError } from "./protocol.ts";

interface PendingPrompt {
  loginId: string;
  resolve: (value: string) => void;
  reject: (reason: unknown) => void;
  detach: () => void;
}

/** OpenAI's agent name hint for "Sign in with ChatGPT" (the Codex flow keeps pi's registered originator). */
const CHATGPT_AGENT_NAME = "Limusic";

/**
 * Bridges pi-ai's `AuthInteraction` to protocol `login` events:
 * prompts get unique ids answered by `login_respond`; a prompt whose own
 * signal aborts (e.g. the browser callback won the race) emits
 * `prompt_closed`; `login_cancel` aborts the whole flow.
 */
export class LoginManager {
  private readonly flows = new Map<string, AbortController>();
  private readonly prompts = new Map<string, PendingPrompt>();

  constructor(
    private readonly models: Models,
    private readonly getDeviceId: () => string,
  ) {}

  async login(providerId: string, method: string, loginId: string): Promise<Record<string, never>> {
    if (method !== "oauth" && method !== "api_key") {
      throw new RpcError("bad_request", 'params.method must be "oauth" or "api_key"');
    }
    const provider = getProvider(this.models, providerId);
    const supported = method === "oauth" ? provider.auth.oauth : provider.auth.apiKey?.login;
    if (!supported) throw new RpcError("bad_request", `${provider.name} does not support ${method} login`);
    if (this.flows.has(loginId)) throw new RpcError("bad_request", `login ${loginId} is already running`);

    const controller = new AbortController();
    this.flows.set(loginId, controller);
    const send = (type: string, data: Record<string, unknown>) => emit("login", { loginId, type, ...data });
    const interaction: AuthInteraction = {
      signal: controller.signal,
      prompt: (prompt) => this.prompt(loginId, prompt, controller.signal, send),
      notify: (event) => send(event.type, eventData(event)),
    };
    const options: LoginOptions = {
      getDeviceId: this.getDeviceId,
      ...(providerId === "openai" ? { agentName: CHATGPT_AGENT_NAME } : {}),
    };
    try {
      await this.models.login(providerId, method as AuthType, interaction, options);
      return {};
    } catch (error) {
      if (controller.signal.aborted) throw new RpcError("cancelled", "Login cancelled");
      if (error instanceof RpcError) throw error;
      throw new RpcError("auth_failed", error instanceof Error ? error.message : String(error));
    } finally {
      this.flows.delete(loginId);
      for (const [promptId, pending] of this.prompts) {
        if (pending.loginId !== loginId) continue;
        this.close(promptId, new Error("Login finished"));
        send("prompt_closed", { promptId });
      }
    }
  }

  respond(promptId: string, value: string): Record<string, never> {
    const pending = this.prompts.get(promptId);
    if (!pending) throw new RpcError("bad_request", `No open prompt ${promptId}`);
    this.prompts.delete(promptId);
    pending.detach();
    pending.resolve(value);
    return {};
  }

  /** Idempotent: cancelling a finished or unknown login is a no-op. */
  cancel(loginId: string): Record<string, never> {
    this.flows.get(loginId)?.abort(new DOMException("Login cancelled", "AbortError"));
    return {};
  }

  /** Aborts every running login (stdin closed / shutdown). */
  cancelAll(): void {
    for (const loginId of [...this.flows.keys()]) this.cancel(loginId);
  }

  private prompt(
    loginId: string,
    prompt: AuthPrompt,
    flowSignal: AbortSignal,
    send: (type: string, data: Record<string, unknown>) => void,
  ): Promise<string> {
    const signals = [flowSignal, prompt.signal].filter((signal): signal is AbortSignal => signal !== undefined);
    const aborted = signals.find((signal) => signal.aborted);
    if (aborted) return Promise.reject(aborted.reason);

    const promptId = randomUUID();
    const { promise, resolve, reject } = Promise.withResolvers<string>();
    // The flow may abandon a prompt it raced (e.g. against a callback server); never surface that as unhandled.
    promise.catch(() => undefined);
    const removers = signals.map((signal) => {
      const onAbort = () => {
        if (!this.prompts.has(promptId)) return;
        this.close(promptId, signal.reason);
        send("prompt_closed", { promptId });
      };
      signal.addEventListener("abort", onAbort, { once: true });
      return () => signal.removeEventListener("abort", onAbort);
    });
    const detach = () => {
      for (const remove of removers) remove();
    };
    this.prompts.set(promptId, { loginId, resolve, reject, detach });

    send("prompt", {
      promptId,
      kind: prompt.type,
      message: prompt.message,
      ...("placeholder" in prompt && prompt.placeholder !== undefined ? { placeholder: prompt.placeholder } : {}),
      ...(prompt.type === "select" ? { options: prompt.options.map((option) => ({ ...option })) } : {}),
    });
    return promise;
  }

  private close(promptId: string, reason: unknown): void {
    const pending = this.prompts.get(promptId);
    if (!pending) return;
    this.prompts.delete(promptId);
    pending.detach();
    pending.reject(reason);
  }
}

function eventData(event: AuthEvent): Record<string, unknown> {
  switch (event.type) {
    case "auth_url":
      return { url: event.url, ...(event.instructions ? { instructions: event.instructions } : {}) };
    case "device_code":
      return { userCode: event.userCode, verificationUri: event.verificationUri };
    case "progress":
      return { message: event.message };
    case "info":
      return { message: event.message, ...(event.links?.length ? { links: event.links.map((link) => ({ ...link })) } : {}) };
  }
}

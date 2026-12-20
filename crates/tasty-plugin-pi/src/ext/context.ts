import type { ExtensionAPI, ExtensionContext, SessionStartEvent } from "@earendil-works/pi-coding-agent";

export const CONTEXT_WINDOW_FLAG = "tasty-context-window";

export async function applyContextWindow(
  pi: ExtensionAPI,
  event: SessionStartEvent,
  ctx: ExtensionContext,
  value: string | boolean,
): Promise<boolean> {
  try {
    const match = typeof value === "string" ? /^([a-f0-9-]+):([1-9][0-9]*)$/.exec(value) : null;
    const window = Number(match?.[2]);
    if (!match || !Number.isSafeInteger(window)) {
      throw new Error("Expected a session ID and a positive safe integer.");
    }
    // Pi keeps CLI flags when replacing a session in the same process.
    if (match[1] !== ctx.sessionManager.getSessionId()) {
      if (event.reason !== "startup") return true;
      throw new Error("The requested context window belongs to a different session.");
    }
    const model = ctx.model;
    if (!model || model.api === "pi-virtual" || !Number.isSafeInteger(model.contextWindow) || model.contextWindow <= 0) {
      throw new Error("Select a physical model with a known context window.");
    }
    if (window > model.contextWindow) {
      throw new Error(`The requested window of ${window} tokens exceeds the model limit of ${model.contextWindow}.`);
    }
    if (window === model.contextWindow) return true;
    const thinking = pi.getThinkingLevel();
    if (!await pi.setModel({ ...model, contextWindow: window })) {
      throw new Error("Pi refused to apply the requested context window.");
    }
    pi.setThinkingLevel(thinking);
    if (ctx.model?.contextWindow !== window) {
      throw new Error("Pi did not retain the requested context window.");
    }
    return true;
  } catch (error) {
    // The interactive startup prompt can arrive while Pi is shutting down.
    pi.on("input", () => ({ action: "handled" }));
    console.error(`Tasty could not apply Pi context_window. ${error instanceof Error ? error.message : error}`);
    ctx.shutdown();
    return false;
  }
}

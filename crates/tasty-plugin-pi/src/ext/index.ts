// pi extension: reports pi state to the Tasty surface it runs in through `tasty pi hook`,
// and passes the notifications of the surface's children to pi as follow-up messages.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { CONTEXT_WINDOW_FLAG, applyContextWindow } from "./context.ts";
import type { Instance } from "./report.ts";
import { HOOK_EVENTS, STDIN_KEYS, send, shutdown, slotOf } from "./report.ts";
import { startWatch, stopWatch, watchSlotOf } from "./watch.ts";

// Keep only the host's trailing attempt marker. An empty string denotes a seen
// prompt without a marker. The Rust reporter validates the marker again.
function taskPrompt(prompt: string): string {
  const prefix = "[tasty-task-attempt:";
  const start = prompt.lastIndexOf(prefix);
  if (start < 0) return "";
  return /^\[tasty-task-attempt:[a-zA-Z0-9]+\]/.exec(prompt.slice(start))?.[0] ?? "";
}

export default function tastyReport(pi: ExtensionAPI): void {
  pi.registerFlag(CONTEXT_WINDOW_FLAG, { type: "string" });
  const slot = slotOf();
  const watch = watchSlotOf();
  const self: Instance = { closed: false, epoch: slot.releases };
  const watcher: Instance = { closed: false, epoch: watch.releases };

  // The report takes its order number before the watcher reads anything.
  pi.on("session_start", async (event, ctx) => {
    const contextWindow = pi.getFlag(CONTEXT_WINDOW_FLAG);
    if (contextWindow !== undefined && !await applyContextWindow(pi, event, ctx, contextWindow)) return;
    send(slot, self, HOOK_EVENTS.session_start, () => ({
      [STDIN_KEYS.session]: ctx.sessionManager.getSessionId(),
      [STDIN_KEYS.reason]: event.reason,
    }));
    startWatch(watch, watcher, (message, options) => pi.sendMessage(message, options), () => ctx.mode);
  });
  if (!slot.on && !watch.on) return;
  if (slot.on) {
    let pendingPrompt: string | undefined;
    let taskTurnStarted = false;
    let finalAnswer: string | undefined;
    let turnError: string | undefined;

    pi.on("before_agent_start", (event) => {
      pendingPrompt = event.messageType === "user" ? taskPrompt(event.prompt) : "";
    });
    pi.on("agent_start", () => {
      const prompt = pendingPrompt;
      pendingPrompt = undefined;
      if (prompt !== undefined) taskTurnStarted = true;
      finalAnswer = undefined;
      turnError = undefined;
      send(slot, self, HOOK_EVENTS.agent_start, () => ({ [STDIN_KEYS.taskPrompt]: prompt }));
    });
    pi.on("agent_end", (event) => {
      if (!taskTurnStarted) return;
      const last = event.messages.findLast((message) => message.role === "assistant");
      const reason = last?.role === "assistant" ? last.stopReason : undefined;
      if (last?.role === "assistant" && reason === "stop") {
        finalAnswer = last.content.flatMap((block) => block.type === "text" ? [block.text] : []).join("");
      } else if (reason === "toolUse") {
        // A tool can terminate the run after the assistant's tool request.
        finalAnswer = "";
      } else {
        // Provider error messages can include request data or credentials.
        turnError = reason === "length" ? "Pi reached its output limit"
          : reason === "aborted" ? "Pi turn was aborted"
          : "Pi turn failed to produce a final response";
      }
    });
    pi.on("ui_prompt_start", () => {
      send(slot, self, HOOK_EVENTS.ui_prompt_start, () => ({}));
    });
    pi.on("ui_prompt_end", (_event, ctx) => {
      send(slot, self, HOOK_EVENTS.ui_prompt_end, () => ({ [STDIN_KEYS.running]: !ctx.isIdle() }));
    });
    pi.on("agent_settled", (event) => {
      const report = {
        [STDIN_KEYS.aborted]: event.aborted,
        [STDIN_KEYS.finalAnswer]: finalAnswer,
        [STDIN_KEYS.turnError]: taskTurnStarted && finalAnswer === undefined
          ? turnError ?? "Pi turn ended without an agent_end result"
          : undefined,
      };
      pendingPrompt = undefined;
      taskTurnStarted = false;
      finalAnswer = undefined;
      turnError = undefined;
      send(slot, self, HOOK_EVENTS.agent_settled, () => report);
    });
  }
  // The watcher stops before the report's quit wait starts.
  pi.on("session_shutdown", (event) => {
    stopWatch(watch, watcher);
    return shutdown(slot, self, event.reason);
  });
}

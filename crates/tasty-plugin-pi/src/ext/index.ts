// pi extension: reports pi state to the Tasty surface it runs in through `tasty pi hook`,
// and passes the notifications of the surface's children to pi as follow-up messages.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { Instance } from "./report.ts";
import { HOOK_EVENTS, STDIN_KEYS, send, shutdown, slotOf } from "./report.ts";
import { startWatch, stopWatch, watchSlotOf } from "./watch.ts";

export default function tastyReport(pi: ExtensionAPI): void {
  const slot = slotOf();
  const watch = watchSlotOf();
  if (!slot.on && !watch.on) return;
  const self: Instance = { closed: false, epoch: slot.releases };
  const watcher: Instance = { closed: false, epoch: watch.releases };

  // The report takes its order number before the watcher reads anything.
  pi.on("session_start", (event, ctx) => {
    send(slot, self, HOOK_EVENTS.session_start, () => ({
      [STDIN_KEYS.session]: ctx.sessionManager.getSessionId(),
      [STDIN_KEYS.reason]: event.reason,
    }));
    startWatch(watch, watcher, (message, options) => pi.sendMessage(message, options), () => ctx.mode);
  });
  if (slot.on) {
    pi.on("agent_start", () => {
      send(slot, self, HOOK_EVENTS.agent_start, () => ({}));
    });
    pi.on("ui_prompt_start", () => {
      send(slot, self, HOOK_EVENTS.ui_prompt_start, () => ({}));
    });
    pi.on("ui_prompt_end", (_event, ctx) => {
      send(slot, self, HOOK_EVENTS.ui_prompt_end, () => ({ [STDIN_KEYS.running]: !ctx.isIdle() }));
    });
    pi.on("agent_settled", (event) => {
      send(slot, self, HOOK_EVENTS.agent_settled, () => ({ [STDIN_KEYS.aborted]: event.aborted }));
    });
  }
  // The watcher stops before the report's quit wait starts.
  pi.on("session_shutdown", (event) => {
    stopWatch(watch, watcher);
    return shutdown(slot, self, event.reason);
  });
}

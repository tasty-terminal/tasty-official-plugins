// Loaded only by Tasty's omp -e. Keep the launch context out of nested agents.
import { watchNotifications } from "./notify.mjs";
import { connect } from "./bridge.mjs";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

export default function tasty(omp: ExtensionAPI) {
  const { report, prompt, start } = connect("omp");
  let first = true;
  let stop = () => {};
  let bound: string | undefined;
  let sawUserInput = false;
  let turn: {
    sawAssistant: boolean;
    sawUser: boolean;
    mixed: boolean;
    result?: { final_answer: string } | { turn_error: string };
  } | undefined;

  function abandon() {
    if (turn?.sawUser) report("turn-failed", bound, { turn_error: "OMP session ended or changed during the turn" });
    turn = undefined;
  }
  omp.on("session_start", async (_, ctx) => {
    if (first) {
      stop = await watchNotifications((content: string, seq: number) => {
        omp.sendMessage(
          { customType: "tasty-notify", content, display: true, details: { seq } },
          { deliverAs: "followUp", triggerTurn: true },
        );
      });
    }
    const session = ctx.sessionManager.getSessionId();
    if (bound !== session) {
      abandon();
      bound = session;
    }
    report(first ? start : "session-start", bound);
    if (!first) return;
    first = false;
    // Let the extension startup callbacks return before beginning the turn.
    if (prompt) setTimeout(() => {
      if (bound !== session) return;
      void omp.sendUserMessage(prompt).catch(() => {
        if (bound === session && !sawUserInput && !turn) {
          report("turn-rejected", session, { prompt, turn_error: "OMP rejected the initial prompt" });
        }
        ctx.ui.notify("OMP rejected the initial prompt", "error");
      });
    }, 0);
  });
  omp.on("session_switch", (_, ctx) => {
    const session = ctx.sessionManager.getSessionId();
    if (bound !== session) {
      abandon();
      bound = session;
    }
    report("session-start", bound);
  });
  omp.on("agent_start", (_, ctx) => {
    if (ctx.sessionManager.getSessionId() !== bound) return;
    turn ??= { sawAssistant: false, sawUser: false, mixed: false };
    // An automatically resumed loop must produce a fresh assistant result.
    turn.result = undefined;
    report("turn-start");
  });
  omp.on("message_start", ({ message }, ctx) => {
    if (!turn || ctx.sessionManager.getSessionId() !== bound) return;
    if (message.role === "assistant") turn.sawAssistant = true;
    if (message.role !== "user") return;
    sawUserInput = true;
    if (turn.sawUser) {
      turn.mixed = true;
    } else if (!turn.sawAssistant) {
      turn.sawUser = true;
      const prompt = typeof message.content === "string" ? message.content : message.content
        .flatMap(part => part.type === "text" ? [part.text] : []).join("\n");
      report("turn-prompt", bound, { prompt });
    }
  });
  omp.on("message_end", ({ message }, ctx) => {
    if (!turn || message.role !== "assistant" || ctx.sessionManager.getSessionId() !== bound) return;
    const reason = "stopReason" in message ? message.stopReason : undefined;
    if (reason !== "stop") {
      turn.result = { turn_error: reason === "aborted" ? "OMP turn aborted" : "OMP turn did not complete" };
    } else {
      turn.result = { final_answer: message.content.flatMap(part => part.type === "text" ? [part.text] : []).join("\n") };
    }
  });
  omp.on("tool_execution_start", event => {
    if (event.toolName === "ask") report("input-wait");
  });
  omp.on("tool_execution_end", event => {
    if (event.toolName === "ask") report("input-done");
  });
  omp.on("agent_end", (event, ctx) => {
    if (ctx.sessionManager.getSessionId() !== bound) return;
    if (event.willContinue) {
      report("settled");
      return;
    }
    const finished = turn;
    turn = undefined;
    if (!finished?.sawUser) report("settled");
    else if (finished.mixed) {
      report("settled", bound, { turn_error: "Another user message entered the OMP turn" });
    } else {
      report("settled", bound, finished.result ?? { turn_error: "OMP produced no final assistant message" });
    }
  });
  omp.on("session_shutdown", () => {
    stop();
    try {
      abandon();
    } finally {
      report("session-end");
    }
  });
}

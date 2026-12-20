// One loopback server per terminal. Keep credentials out of command lines,
// restore metadata and the environment of the reporting CLI.
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { watchNotifications } from "./notify.mjs";
import { connect } from "./bridge.mjs";
import { createInterface } from "node:readline";
import { Readable } from "node:stream";
import { once } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const { report, prompt, start, options } = connect("opencode");
const { model, effort } = options;
const separator = model?.indexOf("/");
const selection = {
  model: model && { providerID: model.slice(0, separator), modelID: model.slice(separator + 1) },
  variant: effort,
};
let registered = false;
const password = randomUUID();
const env = { ...process.env, OPENCODE_SERVER_USERNAME: "opencode", OPENCODE_SERVER_PASSWORD: password };
const serverEnv = { ...env };
let selectionDir;
let selectionFile;
if (model || effort) {
  // Load the server hook only in this terminal's loopback server. OpenCode's
  // attach command doesn't accept model or variant overrides.
  let config;
  const invalidConfig = "OpenCode spawn options require OPENCODE_CONFIG_CONTENT to be a JSON object";
  try {
    config = JSON.parse(env.OPENCODE_CONFIG_CONTENT || "{}");
  } catch {
    throw new Error(invalidConfig);
  }
  if (!config || typeof config !== "object" || Array.isArray(config)) {
    throw new Error(invalidConfig);
  }
  if (config.plugin !== undefined && !Array.isArray(config.plugin)) {
    throw new Error("OpenCode OPENCODE_CONFIG_CONTENT plugin must be an array");
  }
  if (options.context_window !== undefined) {
    const { providerID, modelID } = selection.model;
    const provider = config.provider?.[providerID];
    const entry = provider?.models?.[modelID];
    const limit = { context: options.context_window, output: options.max_output_tokens };
    config.provider = {
      ...config.provider,
      [providerID]: {
        ...provider,
        models: { ...provider?.models, [modelID]: { ...entry, limit } },
      },
    };
  }
  const plugin = new URL("./opencode-options.mjs", import.meta.url).href;
  serverEnv.OPENCODE_CONFIG_CONTENT = JSON.stringify({ ...config, plugin: [...(config.plugin ?? []), plugin] });
  selectionDir = mkdtempSync(join(tmpdir(), "tasty-opencode-options-"));
  selectionFile = join(selectionDir, "session.json");
  serverEnv.TASTY_OPENCODE_SELECTION_FILE = selectionFile;
}
const server = spawn("opencode", ["serve", "--hostname", "127.0.0.1", "--port", "0"],
  { env: serverEnv, stdio: ["ignore", "pipe", "inherit"] });
let tui;
const stop = new AbortController();
for (const signal of ["SIGTERM", "SIGHUP"]) {
  process.once(signal, () => stop.abort());
}
const ended = new Promise((resolve, reject) => {
  server.once("error", reject);
  server.once("exit", () => reject(new Error("OpenCode server stopped")));
  stop.signal.addEventListener("abort", resolve, { once: true });
});

async function listen() {
  for await (const line of createInterface({ input: server.stdout })) {
    const url = line.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
    if (url) return url;
  }
  throw new Error("OpenCode did not publish a loopback URL");
}

let stopNotifications = () => {};
let busy = false;
let pending = Boolean(prompt);
let sessionID;
const questions = new Set();

async function watch(stream, id, request) {
  let nextUser;
  let turn;
  // Fetch only messages named by events in this server and session. Reading
  // the latest transcript entry could pick up history or the next prompt.
  async function message(messageID, role) {
    const response = await request(`/session/${id}/message/${encodeURIComponent(messageID)}`,
      undefined, AbortSignal.any([stop.signal, AbortSignal.timeout(5000)]));
    const { info, parts } = await response.json();
    if (info?.id !== messageID || info.sessionID !== id || info.role !== role || !Array.isArray(parts)) {
      throw new Error("OpenCode returned an unexpected message");
    }
    return { info, parts };
  }

  for await (const line of createInterface({ input: Readable.fromWeb(stream) })) {
    if (!line.startsWith("data:")) continue;
    const { type, properties: p } = JSON.parse(line.slice(5));
    if ((p?.sessionID ?? (type === "message.updated" ? p?.info?.sessionID : undefined)) !== id) continue;
    if (type === "message.updated" && p.info?.sessionID === id) {
      const info = p.info;
      if (info.role === "user" && !busy) nextUser = info.id;
      if (info.role === "assistant" && busy && !info.summary) {
        if (info.parentID === turn.user) {
          // OpenCode's ascending message IDs identify the newest assistant
          // step even if an older step is updated again.
          if (!turn.assistant || info.id > turn.assistant) turn.assistant = info.id;
        } else if (turn.user) {
          turn.mixed = true;
        }
      }
    } else if (type === "session.status" && p.status.type === "busy" && !busy) {
      pending = false;
      busy = true;
      turn = { user: nextUser };
      nextUser = undefined;
      let submitted = "";
      if (turn.user) {
        try {
          const { parts } = await message(turn.user, "user");
          submitted = parts.filter(part => part.type === "text" && !part.synthetic && !part.ignored)
            .map(part => part.text).join("\n");
        } catch {
          // Without the exact prompt, leave any Workflow attempt unclaimed.
          turn.user = undefined;
        }
      }
      report("turn-start", id, { prompt: submitted });
    } else if (type === "session.error" && busy) {
      if (p.error?.name === "ContextOverflowError") turn.overflowAt = turn.assistant;
      else turn.failed = true;
    } else if (type === "question.asked" || type === "permission.asked") {
      questions.add(p.id);
      report("input-wait");
    } else if (["permission.replied", "question.replied", "question.rejected"].includes(type)) {
      if (questions.delete(p.requestID) && !questions.size) report("input-done");
    } else if (busy && (type === "session.idle" || (type === "session.status" && p.status.type === "idle"))) {
      let result = { turn_error: "OpenCode turn did not complete" };
      if (!turn.failed && !turn.mixed && turn.assistant && turn.assistant !== turn.overflowAt) {
        try {
          const { info, parts } = await message(turn.assistant, "assistant");
          if (!info.error && info.parentID === turn.user && info.time?.completed && info.finish === "stop") {
            result = { final_answer: parts.filter(part => part.type === "text" && !part.synthetic && !part.ignored)
              .map(part => part.text).join("\n") };
          }
        } catch {
          result = { turn_error: "Could not read the OpenCode turn's final message" };
        }
      }
      busy = false;
      turn = undefined;
      questions.clear();
      report("settled", id, result);
    }
  }
  throw new Error("OpenCode event stream closed");
}

async function main() {
  const url = await listen();
  async function request(path, body, signal = stop.signal) {
    const response = await fetch(url + path, {
      method: body ? "POST" : "GET",
      headers: { Authorization: "Basic " + Buffer.from("opencode:" + password).toString("base64"),
        "Content-Type": "application/json" },
      body: JSON.stringify(body), signal, redirect: "error"
    });
    if (!response.ok) throw new Error(path + ": HTTP " + response.status);
    return response;
  }
  const resume = process.argv[2];
  const session = resume === "new" ? await request("/session", {}) : await request("/session/" + resume);
  const { id } = await session.json();
  if (!/^ses_[A-Za-z0-9]{1,128}$/.test(id) || (resume !== "new" && resume !== id)) {
    throw new Error("Invalid OpenCode session");
  }
  if (selectionFile) writeFileSync(selectionFile, JSON.stringify({ id, ...selection }), { mode: 0o600 });
  const stream = await request("/event");
  async function submit(text) {
    await request("/session/" + id + "/prompt_async", { ...selection, parts: [{ type: "text", text }] });
  }
  // Sending a second prompt during a running turn can interrupt it. Wait for
  // idle, and reserve the gap between HTTP acceptance and the first busy event.
  stopNotifications = await watchNotifications(async text => {
    if (stop.signal.aborted || busy || pending || questions.size) return false;
    pending = true;
    try {
      await submit(text);
    } catch (err) {
      pending = false;
      throw err;
    }
  });
  if (stop.signal.aborted) return stopNotifications();
  report(start, id);
  registered = true;
  sessionID = id;
  tui = spawn("opencode", ["attach", url, "--session", id], { env, stdio: "inherit" });
  async function interact() {
    const exited = once(tui, "exit");
    if (prompt) {
      try {
        await submit(prompt);
      } catch {
        if (pending && !busy && !stop.signal.aborted) {
          report("turn-rejected", id, { prompt, turn_error: "OpenCode rejected the initial prompt" });
        }
        throw new Error("OpenCode could not submit the initial prompt");
      }
    }
    const [code] = await exited;
    process.exitCode = code ?? 1;
  }
  await Promise.race([watch(stream.body, id, request), interact()]);
}

try {
  await Promise.race([main(), ended]);
} finally {
  stopNotifications();
  stop.abort();
  for (const child of [tui, server]) {
    if (!child?.pid || child.exitCode !== null || child.signalCode !== null) continue;
    child.kill();
    const timer = setTimeout(() => child.kill("SIGKILL"), 2500);
    child.once("exit", () => clearTimeout(timer));
  }
  if (selectionDir) rmSync(selectionDir, { recursive: true, force: true });
  if (registered) {
    try {
      if (busy) report("turn-failed", sessionID, { turn_error: "OpenCode session ended during the turn" });
    } finally {
      report("session-end");
    }
  }
}

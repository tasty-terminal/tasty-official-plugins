// One loopback server per terminal. Keep credentials out of command lines,
// restore metadata and the environment of the reporting CLI.
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { connect } from "./bridge.mjs";
import { createInterface } from "node:readline";
import { Readable } from "node:stream";
import { once } from "node:events";

const { report, prompt, start } = connect("opencode");
let registered = false;
const password = randomUUID();
const env = { ...process.env, OPENCODE_SERVER_USERNAME: "opencode", OPENCODE_SERVER_PASSWORD: password };
const server = spawn("opencode", ["serve", "--hostname", "127.0.0.1", "--port", "0"],
  { env, stdio: ["ignore", "pipe", "inherit"] });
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

async function watch(stream, id) {
  let busy = false;
  const questions = new Set();
  for await (const line of createInterface({ input: Readable.fromWeb(stream) })) {
    if (!line.startsWith("data:")) continue;
    const { type, properties: p } = JSON.parse(line.slice(5));
    if (p?.sessionID !== id) continue;
    if (type === "session.status" && p.status.type === "busy" && !busy) {
      busy = true;
      report("turn-start");
    } else if (type === "question.asked" || type === "permission.asked") {
      questions.add(p.id);
      report("input-wait");
    } else if (["permission.replied", "question.replied", "question.rejected"].includes(type)) {
      if (questions.delete(p.requestID) && !questions.size) report("input-done");
    } else if (busy && (type === "session.idle" || (type === "session.status" && p.status.type === "idle"))) {
      busy = false;
      questions.clear();
      report("settled");
    }
  }
  throw new Error("OpenCode event stream closed");
}

async function main() {
  const url = await listen();
  async function request(path, body) {
    const response = await fetch(url + path, {
      method: body ? "POST" : "GET",
      headers: { Authorization: "Basic " + Buffer.from("opencode:" + password).toString("base64"),
        "Content-Type": "application/json" },
      body: JSON.stringify(body), signal: stop.signal, redirect: "error"
    });
    if (!response.ok) throw new Error(path + ": HTTP " + response.status);
    return response;
  }
  const resume = process.argv[2];
  const session = resume === "new" ? await request("/session", {}) : await request("/session/" + resume);
  const { id } = await session.json();
  if (!/^ses_[A-Za-z0-9]+$/.test(id)) throw new Error("Invalid OpenCode session");
  const stream = await request("/event");
  report(start, id);
  registered = true;
  tui = spawn("opencode", ["attach", url, "--session", id], { env, stdio: "inherit" });
  async function interact() {
    const exited = once(tui, "exit");
    if (prompt) await request("/session/" + id + "/prompt_async",
      { parts: [{ type: "text", text: prompt }] });
    const [code] = await exited;
    process.exitCode = code ?? 1;
  }
  await Promise.race([watch(stream.body, id), interact()]);
}

try {
  await Promise.race([main(), ended]);
} finally {
  stop.abort();
  for (const child of [tui, server]) {
    if (!child?.pid || child.exitCode !== null || child.signalCode !== null) continue;
    child.kill();
    const timer = setTimeout(() => child.kill("SIGKILL"), 2500);
    child.once("exit", () => clearTimeout(timer));
  }
  if (registered) report("session-end");
}

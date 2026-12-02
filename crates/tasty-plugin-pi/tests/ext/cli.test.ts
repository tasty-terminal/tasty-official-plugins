// The extension against real processes: a fake tasty CLI, alone on PATH, records what it gets.
// Every test works in its own temp folder and removes only that folder.
import assert from "node:assert/strict";
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { afterEach, test } from "node:test";
import { fileURLToPath } from "node:url";
import type { Slot } from "../../src/ext/report.ts";
import { FakePi, GEN, SURFACE, args, drain, fakeCtx, outcomes, storedSlot, useEnv } from "./support.ts";

type Factory = (pi: FakePi) => void;

const FAKE = fileURLToPath(new URL("./fake-tasty.mjs", import.meta.url));
const cleanups: (() => Promise<void> | void)[] = [];

afterEach(async () => {
  while (cleanups.length > 0) await cleanups.pop()?.();
});

let copies = 0;
async function load(): Promise<Factory> {
  copies += 1;
  const module = await import(`../../src/ext/index.ts?cli=${copies}`);
  return module.default as Factory;
}

function quote(text: string): string {
  return `'${text.replaceAll("'", `'\\''`)}'`;
}

interface Rig {
  dir: string;
  bin: string;
  log: string;
  pi: FakePi;
  slot: Slot;
}

async function rig(plan: Record<string, string> = {}, vars: Record<string, string | undefined> = {}): Promise<Rig> {
  const base = tmpdir();
  assert.ok(isAbsolute(base), `the temp dir must be an absolute path: ${base}`);
  const dir = await mkdtemp(join(base, "tasty-pi-ext-"));
  cleanups.push(() => rm(dir, { recursive: true, force: true }));
  const bin = join(dir, "bin");
  await mkdir(bin);
  const wrapper = join(bin, "tasty");
  await writeFile(wrapper, `#!/bin/sh\nexec ${quote(process.execPath)} ${quote(FAKE)} "$@"\n`);
  await chmod(wrapper, 0o755);
  const log = join(dir, "calls.log");
  cleanups.push(
    useEnv({
      TASTY_PI_GEN: GEN,
      TASTY_SURFACE_ID: SURFACE,
      TASTY_PARENT_HOME: "/parent",
      TASTY_HOME: "/own-home",
      PATH: bin,
      FAKE_TASTY_LOG: log,
      FAKE_TASTY_PLAN: JSON.stringify(plan),
      ...vars,
    }),
  );
  const pi = new FakePi();
  (await load())(pi);
  const slot = storedSlot();
  assert.ok(slot);
  return { dir, bin, log, pi, slot };
}

interface RecordLine {
  phase: string;
  args: string[];
  home: string | null;
  stdin?: string;
  alive?: number[];
}

async function records(log: string): Promise<RecordLine[]> {
  let text: string;
  try {
    text = await readFile(log, "utf8");
  } catch {
    return [];
  }
  return text
    .split("\n")
    .filter((line) => line !== "")
    .map((line) => JSON.parse(line) as RecordLine);
}

// Start and end lines reduced to the fields a test compares; pids are dropped, and the
// list of earlier runs still alive must be empty on every start.
function reduced(lines: RecordLine[]): unknown[] {
  return lines.map((r) => {
    if (r.phase === "start") {
      assert.deepEqual(r.alive, [], `an earlier run is alive when ${r.args.join(" ")} starts`);
      return { phase: "start", args: r.args, home: r.home };
    }
    return { phase: "end", args: r.args, stdin: r.stdin, home: r.home };
  });
}

function run(event: string, ord: number, stdin: string, home = "/parent"): unknown[] {
  const argv = args(event, ord);
  return [
    { phase: "start", args: argv, home },
    { phase: "end", args: argv, stdin, home },
  ];
}

test("the six events reach a real process with the exact argv, standard input and TASTY_HOME", async () => {
  const { log, pi, slot } = await rig();
  const id = `$(echo x) "two words" 'q' ; é`;
  pi.fire("session_start", { reason: "startup" }, fakeCtx({ sessionId: id }));
  pi.fire("agent_start");
  pi.fire("ui_prompt_start", { reason: "ui_prompt", kind: "input" });
  pi.fire("ui_prompt_end", { reason: "ui_prompt", kind: "input" }, fakeCtx({ idle: false }));
  pi.fire("agent_settled", { aborted: true });
  const [wait] = pi.fire("session_shutdown", { reason: "quit" });
  await wait;
  await drain(slot);
  assert.deepEqual(reduced(await records(log)), [
    ...run("session-start", 1, JSON.stringify({ session_id: id, reason: "startup" })),
    ...run("turn-start", 2, "{}"),
    ...run("input-wait", 3, "{}"),
    ...run("input-done", 4, '{"running":true}'),
    ...run("settled", 5, '{"aborted":true}'),
    ...run("session-end", 6, '{"reason":"quit"}'),
  ]);
  assert.equal(slot.counts.exitOk, 6);
  assert.equal(outcomes(slot), 6);
});

test("without TASTY_PARENT_HOME the CLI gets an empty TASTY_HOME", async () => {
  const { log, pi, slot } = await rig({}, { TASTY_PARENT_HOME: undefined });
  assert.equal(process.env.TASTY_HOME, "/own-home");
  pi.fire("agent_start");
  await drain(slot);
  assert.deepEqual(reduced(await records(log)), run("turn-start", 1, "{}", ""));
});

test("quit resolves after a slow earlier report and the quit report have both ended", async () => {
  const { log, pi, slot } = await rig({ 1: "slow:300" });
  pi.fire("agent_start");
  const [wait] = pi.fire("session_shutdown", { reason: "quit" });
  assert.ok(wait instanceof Promise);
  await wait;
  assert.deepEqual(reduced(await records(log)), [...run("turn-start", 1, "{}"), ...run("session-end", 2, '{"reason":"quit"}')]);
  assert.equal(slot.counts.exitOk, 2);
});

test("with no tasty on PATH the report counts as a spawn error and the next one goes", async () => {
  const { dir, bin, log, pi, slot } = await rig();
  const empty = join(dir, "empty");
  await mkdir(empty);
  process.env.PATH = empty;
  pi.fire("agent_start");
  await drain(slot);
  assert.equal(slot.counts.spawnErrors, 1);
  assert.deepEqual(await records(log), []);
  process.env.PATH = bin;
  pi.fire("agent_settled", { aborted: false });
  await drain(slot);
  assert.deepEqual(reduced(await records(log)), run("settled", 2, '{"aborted":false}'));
  assert.equal(slot.counts.exitOk, 1);
  assert.equal(outcomes(slot), 2);
});

test("exit codes 1 and 2 count as failures and the next report goes", async () => {
  const { log, pi, slot } = await rig({ 1: "exit1", 2: "exit2" });
  pi.fire("agent_start");
  pi.fire("ui_prompt_start");
  pi.fire("agent_settled", { aborted: false });
  await drain(slot);
  assert.deepEqual(reduced(await records(log)), [
    ...run("turn-start", 1, "{}"),
    ...run("input-wait", 2, "{}"),
    ...run("settled", 3, '{"aborted":false}'),
  ]);
  assert.equal(slot.counts.exitFailures, 2);
  assert.equal(slot.counts.exitOk, 1);
  assert.equal(outcomes(slot), 3);
});

test("a CLI that exits without reading standard input leaves a mark and one outcome", async () => {
  const { log, pi, slot } = await rig({ 1: "nostdin-0", 2: "nostdin-1" });
  const big = "x".repeat(1 << 20);
  pi.fire("session_start", { reason: "startup" }, fakeCtx({ sessionId: big }));
  pi.fire("session_start", { reason: "startup" }, fakeCtx({ sessionId: big }));
  pi.fire("agent_start");
  await drain(slot);
  assert.deepEqual(reduced(await records(log)), [
    { phase: "start", args: args("session-start", 1), home: "/parent" },
    { phase: "start", args: args("session-start", 2), home: "/parent" },
    ...run("turn-start", 3, "{}"),
  ]);
  assert.equal(slot.counts.stdinErrors, 2);
  assert.equal(slot.counts.exitOk, 2);
  assert.equal(slot.counts.exitFailures, 1);
  assert.equal(outcomes(slot), 3);
});

test("a CLI that never ends is killed at the timeout and the next starts after it has gone", async () => {
  const { log, pi, slot } = await rig({ 1: "hang" });
  slot.reportTimeoutMs = 1_500;
  pi.fire("agent_start");
  pi.fire("agent_settled", { aborted: false });
  await drain(slot);
  assert.deepEqual(reduced(await records(log)), [
    { phase: "start", args: args("turn-start", 1), home: "/parent" },
    ...run("settled", 2, '{"aborted":false}'),
  ]);
  assert.equal(slot.counts.timeouts, 1);
  assert.equal(slot.counts.exitOk, 1);
  assert.equal(outcomes(slot), 2);
});

test("an ignored report or host call failures in the reply still count only as exit 0", async () => {
  const { log, pi, slot } = await rig({ 1: "reply-ignored", 2: "reply-failures" });
  pi.fire("agent_start");
  pi.fire("agent_settled", { aborted: false });
  await drain(slot);
  assert.deepEqual(reduced(await records(log)), [...run("turn-start", 1, "{}"), ...run("settled", 2, '{"aborted":false}')]);
  assert.deepEqual(slot.counts, {
    exitOk: 2,
    exitFailures: 0,
    spawnErrors: 0,
    timeouts: 0,
    discarded: 0,
    dropped: 0,
    stdinErrors: 0,
  });
});

// The report queue and slot of the pi extension, driven through an injected spawner.
import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { claim, isGeneration, isSurface, send, shutdown, slotOf } from "../../src/ext/report.ts";
import type { Instance, Slot } from "../../src/ext/report.ts";
import { FakeSpawner, GEN, SURFACE, args, drain, dropSlot, outcomes, pause, storedSlot, waitFor } from "./support.ts";

afterEach(() => dropSlot());

function onSlot(spawner: FakeSpawner, extra: Record<string, string> = {}): Slot {
  dropSlot();
  const slot = slotOf({ TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: SURFACE, TASTY_PARENT_HOME: "/parent", ...extra });
  assert.equal(slot.on, true);
  slot.spawner = spawner.spawner;
  return slot;
}

function self(): Instance {
  return { closed: false, epoch: 0 };
}

function turn(slot: Slot, owner: Instance): void {
  send(slot, owner, "turn-start", () => ({}));
}

test("a well-formed surface and generation turn reporting on and remove the generation variable", () => {
  const env: Record<string, string | undefined> = {
    TASTY_PI_GEN: GEN,
    TASTY_SURFACE_ID: SURFACE,
    TASTY_PARENT_HOME: "/parent",
  };
  const slot = slotOf(env);
  assert.equal(slot.on, true);
  assert.equal(slot.surface, SURFACE);
  assert.equal(slot.gen, GEN);
  assert.equal(slot.parentHome, "/parent");
  assert.equal("TASTY_PI_GEN" in env, false);
  assert.equal(env.TASTY_SURFACE_ID, SURFACE);
  assert.equal(env.TASTY_PARENT_HOME, "/parent");
  assert.equal(storedSlot(), slot);
});

test("surface and generation bounds", () => {
  for (const ok of ["0", "1", "42", "4294967295"]) assert.equal(isSurface(ok), true, ok);
  for (const bad of [undefined, "", "-1", "01", "4294967296", "1.5", " 1", "1 ", "1\n", "+1", "1e3", "99999999999"]) {
    assert.equal(isSurface(bad), false, String(bad));
  }
  assert.equal(isGeneration(GEN), true);
  for (const bad of [undefined, "", GEN.toUpperCase(), GEN.slice(1), `${GEN}0`, "0123456789abcdeg", `${GEN}\n`]) {
    assert.equal(isGeneration(bad), false, String(bad));
  }
});

test("a missing or malformed value turns reporting off and still removes the generation variable", () => {
  const cases: Record<string, string | undefined>[] = [
    { TASTY_SURFACE_ID: SURFACE },
    { TASTY_PI_GEN: "", TASTY_SURFACE_ID: SURFACE },
    { TASTY_PI_GEN: GEN.toUpperCase(), TASTY_SURFACE_ID: SURFACE },
    { TASTY_PI_GEN: GEN.slice(1), TASTY_SURFACE_ID: SURFACE },
    { TASTY_PI_GEN: `${GEN}0`, TASTY_SURFACE_ID: SURFACE },
    { TASTY_PI_GEN: "0123456789abcdeg", TASTY_SURFACE_ID: SURFACE },
    { TASTY_PI_GEN: GEN },
    { TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: "" },
    { TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: "-1" },
    { TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: "01" },
    { TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: "4294967296" },
    { TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: "1.5" },
    { TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: " 1" },
  ];
  for (const env of cases) {
    dropSlot();
    const label = JSON.stringify(env);
    const spawner = new FakeSpawner();
    const slot = slotOf(env);
    slot.spawner = spawner.spawner;
    assert.equal(slot.on, false, label);
    assert.equal("TASTY_PI_GEN" in env, false, label);
    const owner = self();
    turn(slot, owner);
    assert.equal(shutdown(slot, owner, "quit"), undefined, label);
    assert.equal(spawner.calls.length, 0, label);
    assert.equal(slot.nextOrd, 1, label);
  }
});

test("a later call keeps the first slot and does not read or remove the variable again", () => {
  const first = slotOf({ TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: SURFACE });
  const again: Record<string, string | undefined> = { TASTY_PI_GEN: "fedcba9876543210", TASTY_SURFACE_ID: "7" };
  const second = slotOf(again);
  assert.equal(second, first);
  assert.equal(second.gen, GEN);
  assert.equal(second.surface, SURFACE);
  assert.equal(again.TASTY_PI_GEN, "fedcba9876543210");
});

test("report.ts loaded again as a new module finds the slot the first module made", async () => {
  const first = slotOf({ TASTY_PI_GEN: GEN, TASTY_SURFACE_ID: SURFACE });
  const again = await import("../../src/ext/report.ts?module=again");
  assert.notEqual(again.slotOf, slotOf);
  assert.equal(again.slotOf({}), first);
});

test("orders start at one and go up by one, assigned when the handler runs", async () => {
  const spawner = new FakeSpawner();
  const held: (() => void)[] = [];
  spawner.behave = (child) => held.push(() => child.close(0));
  const slot = onSlot(spawner);
  const owner = self();
  for (let i = 0; i < 4; i += 1) turn(slot, owner);
  assert.equal(slot.nextOrd, 5);
  await waitFor("first run", () => spawner.calls.length === 1);
  await pause(20);
  assert.equal(spawner.calls.length, 1);
  while (spawner.calls.length < 4 || held.length > 0) {
    await waitFor("a held run", () => held.length > 0);
    held.shift()?.();
    await pause(1);
  }
  await drain(slot);
  assert.deepEqual(
    spawner.sent().map((c) => c.args),
    [1, 2, 3, 4].map((n) => args("turn-start", n)),
  );
  assert.equal(slot.counts.exitOk, 4);
});

test("past the largest safe integer no order is assigned and the report is dropped", async () => {
  const spawner = new FakeSpawner();
  const slot = onSlot(spawner);
  const owner = self();
  slot.nextOrd = Number.MAX_SAFE_INTEGER;
  turn(slot, owner);
  turn(slot, owner);
  await drain(slot);
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("turn-start", Number.MAX_SAFE_INTEGER)]);
  assert.equal(spawner.calls[0].args[8], "9007199254740991");
  assert.equal(slot.counts.dropped, 1);
  assert.equal(slot.nextOrd, Number.MAX_SAFE_INTEGER + 1);
});

test("one CLI runs at a time", async () => {
  const spawner = new FakeSpawner();
  spawner.behave = (child) => setTimeout(() => child.close(0), 5);
  const slot = onSlot(spawner);
  const owner = self();
  for (let i = 0; i < 5; i += 1) turn(slot, owner);
  await drain(slot);
  assert.equal(spawner.calls.length, 5);
  assert.equal(spawner.maxRunning, 1);
  assert.deepEqual(spawner.log, [1, 2, 3, 4, 5].flatMap((n) => [`spawn:${n}`, `close:${n}`]));
});

test("a failure, a spawn error and a timeout do not stop the next report", async () => {
  const spawner = new FakeSpawner();
  spawner.behave = (child, call) => {
    const ord = call.args[8];
    if (ord === "1") setImmediate(() => child.close(1));
    else if (ord === "2") {
      child.pid = undefined;
      setImmediate(() => child.emit("error", new Error("spawn tasty ENOENT")));
    } else if (ord === "3") child.onKill = () => setImmediate(() => child.close(null));
    else setImmediate(() => child.close(0));
  };
  const slot = onSlot(spawner);
  slot.reportTimeoutMs = 20;
  const owner = self();
  for (let i = 0; i < 4; i += 1) turn(slot, owner);
  await drain(slot);
  assert.deepEqual(spawner.sent().map((c) => c.args), [1, 2, 3, 4].map((n) => args("turn-start", n)));
  assert.deepEqual(slot.counts, {
    exitOk: 1,
    exitFailures: 1,
    spawnErrors: 1,
    timeouts: 1,
    discarded: 0,
    dropped: 0,
    stdinErrors: 0,
  });
  assert.deepEqual(spawner.calls[2].child.kills, ["SIGKILL"]);
});

test("a spawner that throws counts as a spawn error and the queue goes on", async () => {
  const spawner = new FakeSpawner();
  const slot = onSlot(spawner);
  let first = true;
  slot.spawner = (program, argv, env) => {
    if (first) {
      first = false;
      throw new Error("spawn EINVAL");
    }
    return spawner.spawner(program, argv, env);
  };
  const owner = self();
  turn(slot, owner);
  turn(slot, owner);
  await drain(slot);
  assert.equal(slot.counts.spawnErrors, 1);
  assert.equal(slot.counts.exitOk, 1);
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("turn-start", 2)]);
});

test("after a timeout the next CLI starts only once the killed one has closed", async () => {
  const spawner = new FakeSpawner();
  spawner.behave = (child, call) => {
    if (call.args[8] !== "1") setImmediate(() => child.close(0));
  };
  const slot = onSlot(spawner);
  slot.reportTimeoutMs = 20;
  const owner = self();
  turn(slot, owner);
  turn(slot, owner);
  await waitFor("first run", () => spawner.calls.length === 1);
  await waitFor("kill", () => spawner.calls[0].child.kills.length === 1);
  await pause(60);
  assert.equal(spawner.calls.length, 1);
  assert.equal(slot.counts.timeouts, 1);
  spawner.calls[0].child.close(null);
  await drain(slot);
  assert.deepEqual(spawner.log, ["spawn:1", "kill:1", "close:1", "spawn:2", "close:2"]);
  assert.equal(slot.counts.timeouts, 1);
  assert.equal(slot.counts.exitFailures, 0);
  assert.equal(slot.counts.exitOk, 1);
});

test("each report gets one outcome when close, error and the timer meet", async () => {
  const spawner = new FakeSpawner();
  spawner.behave = (child, call) => {
    const ord = call.args[8];
    if (ord === "1") child.onKill = () => child.close(0);
    else if (ord === "2") setImmediate(() => child.close(0));
    else if (ord === "3") {
      child.pid = undefined;
      setImmediate(() => {
        child.emit("error", new Error("spawn tasty ENOENT"));
        child.close(-2);
      });
    }
  };
  const slot = onSlot(spawner);
  slot.reportTimeoutMs = 20;
  const owner = self();
  turn(slot, owner);
  turn(slot, owner);
  turn(slot, owner);
  await drain(slot);
  await pause(60);
  assert.equal(spawner.calls.length, 3);
  assert.equal(outcomes(slot), 3);
  assert.equal(slot.counts.timeouts, 1);
  assert.equal(slot.counts.exitOk, 1);
  assert.equal(slot.counts.spawnErrors, 1);
  assert.deepEqual(spawner.calls[1].child.kills, []);
});

test("quit waits for every earlier report and its own, then resolves", async () => {
  const spawner = new FakeSpawner();
  spawner.behave = (child, call) => {
    setTimeout(() => child.close(0), call.args[8] === "1" ? 80 : 5);
  };
  const slot = onSlot(spawner);
  slot.quitDeadlineMs = 5_000;
  const owner = self();
  turn(slot, owner);
  const started = Date.now();
  const wait = shutdown(slot, owner, "quit");
  assert.ok(wait instanceof Promise);
  let closedAtResolve = -1;
  await wait.then(() => {
    closedAtResolve = spawner.calls.filter((c) => c.child.closed).length;
  });
  assert.ok(Date.now() - started < 5_000);
  assert.equal(closedAtResolve, 2);
  assert.deepEqual(spawner.sent().map((c) => c.args), [args("turn-start", 1), args("session-end", 2)]);
  assert.deepEqual(spawner.calls[1].child.stdin.written, ['{"reason":"quit"}']);
  assert.equal(slot.counts.discarded, 0);
  assert.equal(slot.open, true);
});

test("a shutdown for any other reason returns at once and still sends session-end", async () => {
  for (const reason of ["reload", "new", "resume", "fork"]) {
    const spawner = new FakeSpawner();
    spawner.behave = () => {};
    const slot = onSlot(spawner);
    const owner = self();
    assert.equal(claim(slot, owner), true, reason);
    assert.equal(shutdown(slot, owner, reason), undefined, reason);
    assert.equal(owner.closed, true, reason);
    assert.equal(slot.owner, undefined, reason);
    await waitFor("session-end run", () => spawner.calls.length === 1);
    assert.deepEqual(spawner.sent(), [
      { program: "tasty", args: args("session-end", 1), stdin: [`{"reason":"${reason}"}`], home: "/parent" },
    ]);
    spawner.calls[0].child.close(0);
    await drain(slot);
  }
});

// The quit deadline in the two tests below is 60 ms. The promise must resolve at it: a busy
// machine may be late by a few hundred milliseconds, a deadline that runs late by a second is a bug.
const DEADLINE_SLACK_MS = 500;

test("the quit deadline resolves without waiting for a running CLI and starts nothing after it", async () => {
  const spawner = new FakeSpawner();
  spawner.behave = () => {};
  const slot = onSlot(spawner);
  slot.reportTimeoutMs = 60_000;
  slot.quitDeadlineMs = 60;
  const owner = self();
  turn(slot, owner);
  turn(slot, owner);
  await waitFor("first run", () => spawner.calls.length === 1);
  const started = Date.now();
  await shutdown(slot, owner, "quit");
  const waited = Date.now() - started;
  assert.ok(waited >= 50 && waited < DEADLINE_SLACK_MS, `resolved after ${waited} ms`);
  assert.equal(spawner.calls[0].child.closed, false);
  assert.deepEqual(spawner.calls[0].child.kills, ["SIGKILL"]);
  assert.equal(slot.open, false);
  assert.equal(slot.counts.timeouts, 1);
  assert.equal(slot.counts.discarded, 2);
  spawner.calls[0].child.close(null);
  await drain(slot);
  const later: Instance = { closed: false, epoch: slot.releases };
  turn(slot, later);
  await drain(slot);
  await pause(20);
  assert.equal(spawner.calls.length, 1);
  assert.deepEqual(spawner.log, ["spawn:1", "kill:1", "close:1"]);
  assert.equal(slot.counts.discarded, 3);
  assert.equal(slot.counts.timeouts, 1);
  assert.equal(outcomes(slot), 4);
});

test("the quit deadline does not count again a CLI whose own timer already settled it", async () => {
  const spawner = new FakeSpawner();
  spawner.behave = () => {};
  const slot = onSlot(spawner);
  slot.reportTimeoutMs = 20;
  slot.quitDeadlineMs = 60;
  const owner = self();
  turn(slot, owner);
  await waitFor("kill", () => spawner.calls[0]?.child.kills.length === 1);
  assert.equal(slot.counts.timeouts, 1);
  const started = Date.now();
  await shutdown(slot, owner, "quit");
  const waited = Date.now() - started;
  assert.ok(waited >= 50 && waited < DEADLINE_SLACK_MS, `resolved after ${waited} ms`);
  assert.equal(spawner.calls[0].child.closed, false);
  assert.deepEqual(spawner.calls[0].child.kills, ["SIGKILL"]);
  assert.equal(slot.counts.timeouts, 1);
  assert.equal(slot.counts.discarded, 1);
  spawner.calls[0].child.close(null);
  await drain(slot);
  await pause(20);
  assert.equal(spawner.calls.length, 1);
  assert.equal(outcomes(slot), 2);
});

test("a standard input error is a mark beside the outcome, not an outcome", async () => {
  for (const [end, want] of [
    ["exit0", "exitOk"],
    ["exit1", "exitFailures"],
    ["hang", "timeouts"],
  ] as const) {
    const spawner = new FakeSpawner();
    spawner.behave = (child) => {
      setImmediate(() => {
        child.stdin.emit("error", Object.assign(new Error("write EPIPE"), { code: "EPIPE" }));
        child.stdin.emit("error", Object.assign(new Error("write EPIPE"), { code: "EPIPE" }));
        if (end === "exit0") child.close(0);
        else if (end === "exit1") child.close(1);
        else child.onKill = () => setImmediate(() => child.close(null));
      });
    };
    const slot = onSlot(spawner);
    slot.reportTimeoutMs = 20;
    turn(slot, self());
    await drain(slot);
    assert.equal(slot.counts.stdinErrors, 1, end);
    assert.equal(slot.counts[want], 1, end);
    assert.equal(outcomes(slot), 1, end);
    assert.deepEqual(spawner.calls[0].child.stdin.written, ["{}"], end);
    assert.equal(spawner.calls[0].child.stdin.ended, 1, end);
  }
});

// The parent watcher against a real notify log in a test folder. Reads wait at a gate the
// test opens one at a time.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  appendFileSync,
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  readlinkSync,
  realpathSync,
  rmSync,
  statSync,
  symlinkSync,
  truncateSync,
  writeFileSync,
} from "node:fs";
import { open } from "node:fs/promises";
import { join } from "node:path";
import { afterEach, test } from "node:test";
import { queueHeading } from "../../src/ext/messages.ts";
import { MAX_READ } from "../../src/ext/reader.ts";
import type { Instance } from "../../src/ext/report.ts";
import type { WatchSlot } from "../../src/ext/watch.ts";
import { MARKER_ENV, META_MAX, POLL_MS, logPath, snapshot, snapshotWith, startWatch, stopWatch, watchSlotOf } from "../../src/ext/watch.ts";
import { FakePi, Gate, SURFACE, notice, pause, storedWatchSlot, testDir, useEnv, waitFor } from "./support.ts";

const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => {
  while (cleanups.length > 0) await cleanups.pop()?.();
});

interface Rig {
  dir: string;
  home: string;
  log: string;
  meta: string;
  slot: WatchSlot;
  gate: Gate;
}

async function rig(vars: Record<string, string | undefined> = {}, home?: string): Promise<Rig> {
  const { dir, remove } = await testDir("tasty-pi-watch-");
  cleanups.push(remove);
  const root = home ?? join(dir, "home");
  if (home === undefined) mkdirSync(join(root, "notify"), { recursive: true });
  cleanups.push(
    useEnv({
      TASTY_PI_GEN: undefined,
      TASTY_SURFACE_ID: SURFACE,
      TASTY_PARENT_HOME: root,
      TASTY_LOCALE: undefined,
      TASTY_PI_NOTIFY_MOD: undefined,
      ...vars,
    }),
  );
  const slot = watchSlotOf();
  slot.pollMs = 1;
  const log = slot.path !== "" ? slot.path : join(root, "notify", `${SURFACE}.log`);
  return { dir, home: root, log, meta: `${log}.meta`, slot, gate: new Gate(slot) };
}

function instance(slot: WatchSlot): Instance {
  return { closed: false, epoch: slot.releases };
}

function begin(r: Rig, mode: unknown = "tui"): { pi: FakePi; self: Instance } {
  const pi = new FakePi();
  const self = instance(r.slot);
  startWatch(r.slot, self, (message, options) => pi.sendMessage(message, options), () => mode);
  return { pi, self };
}

function note(r: Rig, seq: number, end: number, body: string, head?: string): unknown {
  return notice(r.slot.path, seq, end, body, head);
}

function size(text: string): number {
  return Buffer.byteLength(text);
}

function writeMeta(r: Rig, total: number): void {
  writeFileSync(r.meta, `retention_start=${String(total).padEnd(20)}\n`);
}

function openFds(): number {
  return readdirSync("/proc/self/fd").length;
}

type HandleRead = (this: { fd: number }, ...args: unknown[]) => Promise<unknown>;

// Runs `hook` before every read on a handle opened on `path`, after the handle's size check.
// Returns how many reads the hook saw.
async function onRead(path: string, hook: (count: number) => void): Promise<() => number> {
  const probe = await open(path, "r");
  const proto = Object.getPrototypeOf(probe) as { read: HandleRead };
  await probe.close();
  const real = proto.read;
  const target = realpathSync(path);
  let count = 0;
  proto.read = async function (this: { fd: number }, ...args: unknown[]) {
    if (readlinkSync(`/proc/self/fd/${this.fd}`) === target) {
      count += 1;
      hook(count);
    }
    return real.apply(this, args);
  };
  cleanups.push(() => {
    proto.read = real;
  });
  return () => count;
}

// --- arming ---

test("an interactive or RPC parent arms without a generation and marks its log", async () => {
  for (const mode of ["tui", "rpc"]) {
    const r = await rig();
    writeFileSync(r.log, "[info] old\n");
    const { pi } = begin(r, mode);
    await r.gate.step();
    assert.equal(r.slot.armed, true, mode);
    assert.equal(process.env[MARKER_ENV], r.log, mode);
    appendFileSync(r.log, "[info] new\n");
    await r.gate.step();
    assert.deepEqual(pi.sent, [note(r, 1, 22, "[info] new\n")], mode);
    while (cleanups.length > 0) await cleanups.pop()?.();
  }
});

test("a bad surface or parent home leaves the watcher off without a marker", async () => {
  const bad: Record<string, string | undefined>[] = [
    { TASTY_SURFACE_ID: undefined },
    { TASTY_SURFACE_ID: "" },
    { TASTY_SURFACE_ID: "01" },
    { TASTY_SURFACE_ID: "4294967296" },
    { TASTY_SURFACE_ID: "-1" },
    { TASTY_PARENT_HOME: undefined },
    { TASTY_PARENT_HOME: "" },
    { TASTY_PARENT_HOME: "   " },
    { TASTY_PARENT_HOME: "relative/home" },
  ];
  for (const vars of bad) {
    const r = await rig(vars);
    assert.equal(r.slot.on, false, JSON.stringify(vars));
    const { pi } = begin(r);
    await pause(20);
    assert.equal(r.gate.started, 0, JSON.stringify(vars));
    assert.equal(r.slot.owner, undefined);
    assert.equal(MARKER_ENV in process.env, false);
    assert.equal(pi.attempts, 0);
    while (cleanups.length > 0) await cleanups.pop()?.();
  }
});

test("print, json and an unreadable mode leave the watcher off and the slot free", async () => {
  const modes: unknown[] = ["print", "json", undefined, "interactive"];
  for (const mode of modes) {
    const r = await rig();
    writeFileSync(r.log, "x\n");
    startWatch(r.slot, instance(r.slot), () => {}, () => mode);
    await pause(20);
    assert.equal(r.gate.started, 0, String(mode));
    assert.equal(r.slot.owner, undefined, String(mode));
    assert.equal(MARKER_ENV in process.env, false);
    while (cleanups.length > 0) await cleanups.pop()?.();
  }
  const r = await rig();
  const self = instance(r.slot);
  startWatch(r.slot, self, () => {}, () => {
    throw new Error("stale ctx");
  });
  await pause(20);
  assert.equal(r.gate.started, 0);
  assert.equal(r.slot.owner, undefined);
});

test("an inherited marker of the same log turns the watcher off; another one is replaced and put back", async () => {
  const { dir, remove } = await testDir("tasty-pi-marker-");
  cleanups.push(remove);
  const home = join(dir, "h");
  mkdirSync(join(home, "notify"), { recursive: true });
  const log = join(home, "notify", `${SURFACE}.log`);
  for (const inherited of [log, `${home}//notify/./${SURFACE}.log`]) {
    const r = await rig({ TASTY_PI_NOTIFY_MOD: inherited }, home);
    assert.equal(r.slot.on, false, inherited);
    begin(r);
    await pause(20);
    assert.equal(r.gate.started, 0);
    assert.equal(process.env[MARKER_ENV], inherited);
    await cleanups.pop()?.();
  }
  const r = await rig({ TASTY_PI_NOTIFY_MOD: "/other/tasty/notify/42.log" }, home);
  assert.equal(r.slot.on, true);
  const { self } = begin(r);
  await r.gate.step();
  assert.equal(process.env[MARKER_ENV], log);
  stopWatch(r.slot, self);
  assert.equal(process.env[MARKER_ENV], "/other/tasty/notify/42.log");
  begin(r);
  assert.equal(process.env[MARKER_ENV], log);
});

test("the environment is read once, when the slot is made", async () => {
  const r = await rig({ TASTY_LOCALE: "ko" });
  process.env.TASTY_PARENT_HOME = "/elsewhere";
  process.env.TASTY_SURFACE_ID = "9";
  process.env.TASTY_LOCALE = "ja";
  process.env.TASTY_PI_NOTIFY_MOD = r.log;
  const again = watchSlotOf();
  assert.equal(again, r.slot);
  assert.equal(again.path, r.log);
  assert.equal(again.locale, "ko");
  assert.equal(again.on, true);
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[queue] surface 7: 1 queued message\n");
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 36, "[queue] surface 7: 1 queued message\n", queueHeading("ko"))]);
});

test("spaces, dot components and repeated separators name the writer's log", async () => {
  const { dir, remove } = await testDir("tasty-pi-path-");
  cleanups.push(remove);
  mkdirSync(join(dir, "h", "notify"), { recursive: true });
  const r = await rig({ TASTY_PARENT_HOME: `  ${dir}/./h//  ` }, join(dir, "h"));
  assert.equal(r.slot.path, `${dir}/h/notify/${SURFACE}.log`);
  assert.equal(logPath(`${dir}/./h//`, SURFACE), r.slot.path);
  writeFileSync(r.slot.path, "");
  const { pi } = begin(r);
  await r.gate.step();
  assert.equal(process.env[MARKER_ENV], r.slot.path);
  appendFileSync(`${dir}/./h//notify/${SURFACE}.log`, "[info] a\n");
  await r.gate.step();
  assert.equal(pi.sent.length, 1);
});

test("a parent home with .. after a link reads the file the writer opens", async () => {
  const { dir, remove } = await testDir("tasty-pi-dotdot-");
  cleanups.push(remove);
  mkdirSync(join(dir, "real", "sub"), { recursive: true });
  mkdirSync(join(dir, "real", "x", "notify"), { recursive: true });
  symlinkSync(join(dir, "real", "sub"), join(dir, "link"));
  const home = `${dir}/link/../x`;
  const r = await rig({ TASTY_PARENT_HOME: home }, home);
  assert.equal(r.slot.path, `${dir}/link/../x/notify/${SURFACE}.log`);
  const writerLog = `${home}/notify/${SURFACE}.log`;
  writeFileSync(writerLog, "[info] old\n");
  assert.equal(readFileSync(join(dir, "real", "x", "notify", `${SURFACE}.log`), "utf8"), "[info] old\n");
  assert.equal(existsSync(join(dir, "x")), false);
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(writerLog, "[info] new\n");
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 22, "[info] new\n")]);
});

test("a failed first read leaves no marker and the next start tries again", async () => {
  const r = await rig();
  mkdirSync(r.log);
  const first = begin(r);
  await r.gate.step();
  assert.equal(r.slot.armed, false);
  assert.equal(r.slot.cursor, undefined);
  assert.equal(MARKER_ENV in process.env, false);
  stopWatch(r.slot, first.self);
  rmSync(r.log, { recursive: true });
  writeFileSync(r.log, "[info] a\n");
  begin(r);
  await r.gate.step();
  assert.equal(r.slot.armed, true);
  assert.equal(process.env[MARKER_ENV], r.log);
  assert.deepEqual(r.slot.cursor, { namespace: r.log, next: 9, retention: 0, missing: false });
});

// --- reading the log ---

test("lines written before arming are not sent; a complete line after it is one message", async () => {
  const r = await rig();
  writeFileSync(r.log, "[info] before\n");
  const { pi } = begin(r);
  await r.gate.step();
  assert.deepEqual(r.slot.cursor, { namespace: r.log, next: 14, retention: 0, missing: false });
  await r.gate.step();
  assert.deepEqual(pi.sent, []);
  appendFileSync(r.log, "[info] surface 9: done\n");
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 37, "[info] surface 9: done\n")]);
  await r.gate.step();
  assert.equal(pi.sent.length, 1);
});

test("a missing log is read from its first byte once it appears", async () => {
  const r = await rig();
  const { pi } = begin(r);
  await r.gate.step();
  assert.deepEqual(r.slot.cursor, { namespace: r.log, next: 0, retention: 0, missing: true });
  assert.equal(r.slot.consumed, undefined);
  writeFileSync(r.log, "[warning] surface 3: waits\n");
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 27, "[warning] surface 3: waits\n")]);
});

test("an incomplete line waits for its newline; a first end of file inside a line sends the rest", async () => {
  const r = await rig();
  writeFileSync(r.log, "[info] ha");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "lf\n[info] par");
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 12, "lf\n")]);
  await r.gate.step();
  assert.equal(pi.sent.length, 1);
  appendFileSync(r.log, "tial\n");
  await r.gate.step();
  assert.deepEqual(pi.sent[1], note(r, 2, 27, "[info] partial\n"));
});

test("more than 16 KiB of lines goes out as several messages in order", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  const line = `[info] ${"z".repeat(92)}\n`;
  appendFileSync(r.log, line.repeat(300));
  await r.gate.step();
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 16_300, line.repeat(163)), note(r, 2, 30_000, line.repeat(137))]);
});

test("a truncation the writer counted continues with the new lines", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] a\n");
  await r.gate.step();
  const observed = statSync(r.log).size;
  truncateSync(r.log, 0);
  writeMeta(r, observed);
  appendFileSync(r.log, "[info] b\n");
  assert.equal(statSync(r.log).size, 9);
  assert.match(readFileSync(r.meta, "utf8"), /^retention_start=9 +\n$/);
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 9, "[info] a\n"), note(r, 2, 18, "[info] b\n")]);
});

test("a shrink without the total starts over and sends a line it already sent", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] one\n[info] two\n");
  await r.gate.step();
  writeFileSync(r.log, "[info] one\n");
  assert.equal(statSync(r.log).size, 11);
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 22, "[info] one\n[info] two\n"), note(r, 2, 11, "[info] one\n")]);
});

test("a log removed and made again starts over when the removal or the change shows", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] aaaa\n");
  await r.gate.step();
  rmSync(r.log);
  await r.gate.step();
  assert.deepEqual(r.slot.cursor, { namespace: r.log, next: 0, retention: 0, missing: true });
  assert.equal(r.slot.consumed, undefined);
  writeFileSync(r.log, "[info] seen gone\n");
  await r.gate.step();
  // Unseen: shorter than the cursor.
  rmSync(r.log);
  writeFileSync(r.log, "[info] b\n");
  await r.gate.step();
  // Unseen, same length, other bytes: the kept snapshot tells.
  rmSync(r.log);
  writeFileSync(r.log, "[info] c\n");
  await r.gate.step();
  // Unseen, longer than the cursor and no total: the start of the new file is lost.
  rmSync(r.log);
  writeFileSync(r.log, "[info] d\n[info] e\n");
  await r.gate.step();
  assert.deepEqual(pi.sent, [
    note(r, 1, 12, "[info] aaaa\n"),
    note(r, 2, 17, "[info] seen gone\n"),
    note(r, 3, 9, "[info] b\n"),
    note(r, 4, 9, "[info] c\n"),
    note(r, 5, 18, "[info] e\n"),
  ]);
});

test("a log emptied without the total between two reads and grown back to the cursor or past it is not noticed", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] aaaa\n[info] p");
  await r.gate.step();
  assert.equal(r.slot.consumed, undefined);
  truncateSync(r.log, 0);
  appendFileSync(r.log, "[info] zzzz\n");
  await r.gate.step();
  assert.equal(pi.sent.length, 1);
  truncateSync(r.log, 0);
  appendFileSync(r.log, "[info] bbbb\n[info] c\n");
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 12, "[info] aaaa\n"), note(r, 2, 21, "[info] c\n")]);
});

test("a same-length replacement is caught from the first snapshot and across runtimes, not after a partial read", async () => {
  const r = await rig();
  writeFileSync(r.log, "[info] old\n");
  const a = begin(r);
  await r.gate.step();
  writeFileSync(r.log, "[info] new\n");
  await r.gate.step();
  assert.deepEqual(a.pi.sent, [note(r, 1, 11, "[info] new\n")]);
  stopWatch(r.slot, a.self);
  await r.gate.step();
  const b = begin(r);
  writeFileSync(r.log, "[info] NEW\n");
  await r.gate.step();
  assert.deepEqual(b.pi.sent, [note(r, 2, 11, "[info] NEW\n")]);
  appendFileSync(r.log, "[info] x\n[info] par");
  await r.gate.step();
  assert.equal(r.slot.consumed, undefined);
  writeFileSync(r.log, "[info] NEW\n[info] y\n[info] par");
  assert.equal(statSync(r.log).size, 30);
  await r.gate.step();
  appendFileSync(r.log, "\n");
  await r.gate.step();
  assert.deepEqual(b.pi.sent, [note(r, 2, 11, "[info] NEW\n"), note(r, 3, 20, "[info] x\n"), note(r, 4, 31, "[info] par\n")]);
});

test("a log or meta that is a link, a FIFO, a folder, too large or unreadable sends nothing until fixed", async () => {
  assert.notEqual(process.getuid?.(), 0, "the unreadable meta case needs a user other than root");
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  const target = join(r.dir, "target");
  const cases: [string, () => void, () => void][] = [
    ["log link", () => {
      writeFileSync(target, readFileSync(r.log));
      rmSync(r.log);
      symlinkSync(target, r.log);
    }, () => {
      rmSync(r.log);
      writeFileSync(r.log, readFileSync(target));
    }],
    ["meta link", () => {
      writeFileSync(target, "retention_start=0\n");
      symlinkSync(target, r.meta);
    }, () => rmSync(r.meta)],
    ["log FIFO", () => {
      writeFileSync(target, readFileSync(r.log));
      rmSync(r.log);
      execFileSync("mkfifo", [r.log]);
    }, () => {
      rmSync(r.log);
      writeFileSync(r.log, readFileSync(target));
    }],
    ["meta FIFO", () => execFileSync("mkfifo", [r.meta]), () => rmSync(r.meta)],
    ["meta folder", () => mkdirSync(r.meta), () => rmSync(r.meta, { recursive: true })],
    ["meta too large", () => writeFileSync(r.meta, `retention_start=0${" ".repeat(META_MAX)}\n`), () => rmSync(r.meta)],
    ["meta unreadable", () => {
      writeMeta(r, 0);
      chmodSync(r.meta, 0o000);
    }, () => rmSync(r.meta)],
  ];
  let seq = 0;
  let text = "";
  for (const [name, breakIt, fixIt] of cases) {
    const line = `[info] ${name}\n`;
    text += line;
    appendFileSync(r.log, line);
    const fds = openFds();
    breakIt();
    const before = structuredClone(r.slot.cursor);
    const reads = r.gate.finished;
    await r.gate.step();
    assert.equal(r.gate.finished, reads + 1, name);
    assert.equal(pi.sent.length, seq, name);
    assert.deepEqual(r.slot.cursor, before, name);
    fixIt();
    assert.equal(openFds(), fds, `${name}: a handle stayed open`);
    await r.gate.step();
    seq += 1;
    assert.deepEqual(pi.sent[seq - 1], note(r, seq, size(text), line), name);
  }
  // Over the read limit.
  const before = structuredClone(r.slot.cursor);
  const kept = readFileSync(r.log);
  appendFileSync(r.log, "x".repeat(MAX_READ));
  await r.gate.step();
  assert.equal(pi.sent.length, seq);
  assert.deepEqual(r.slot.cursor, before);
  writeFileSync(r.log, Buffer.concat([kept, Buffer.from("[info] after\n")]));
  await r.gate.step();
  assert.deepEqual(pi.sent[seq], note(r, seq + 1, kept.length + 13, "[info] after\n"));
});

test("without a no-follow flag a log or meta that is a link is refused by its path", async () => {
  const read = snapshotWith({ noFollow: undefined });
  const r = await rig();
  const gate = new Gate(r.slot, read);
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await gate.step();
  const target = join(r.dir, "target");
  const cases: [string, () => void, () => void][] = [
    ["log link", () => {
      writeFileSync(target, readFileSync(r.log));
      rmSync(r.log);
      symlinkSync(target, r.log);
    }, () => {
      rmSync(r.log);
      writeFileSync(r.log, readFileSync(target));
    }],
    ["meta link", () => {
      writeFileSync(target, "retention_start=0\n");
      symlinkSync(target, r.meta);
    }, () => rmSync(r.meta)],
  ];
  let text = "";
  for (const [i, [name, breakIt, fixIt]] of cases.entries()) {
    const line = `[info] ${name}\n`;
    text += line;
    appendFileSync(r.log, line);
    breakIt();
    // With the flag the open itself refuses the link; without it the path check does.
    await assert.rejects(snapshot(r.log), (error: { code?: string }) => error.code === "ELOOP", name);
    await assert.rejects(read(r.log), /notify file bounds/, name);
    const before = structuredClone(r.slot.cursor);
    await gate.step();
    assert.equal(pi.sent.length, i, name);
    assert.deepEqual(r.slot.cursor, before, name);
    fixIt();
    await gate.step();
    assert.deepEqual(pi.sent[i], note(r, i + 1, size(text), line), name);
  }
  mkdirSync(r.meta);
  await assert.rejects(read(r.log), /notify file bounds/);
  rmSync(r.meta, { recursive: true });
  rmSync(r.log);
  assert.equal(await read(r.log), undefined);
});

test("no meta file or a meta without a number token reads as total zero", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  const metas = [undefined, "retention_start=\n", "retention_start=abc\n", "garbage\n", ""];
  let text = "";
  for (const [i, meta] of metas.entries()) {
    if (meta === undefined) rmSync(r.meta, { force: true });
    else writeFileSync(r.meta, meta);
    const line = `[info] ${i}\n`;
    text += line;
    appendFileSync(r.log, line);
    await r.gate.step();
    assert.deepEqual(pi.sent[i], note(r, i + 1, size(text), line), String(meta));
  }
});

test("a meta number past the safe integers refuses the read until fixed", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  writeFileSync(r.meta, "retention_start=9007199254740992\n");
  appendFileSync(r.log, "[info] a\n");
  const before = structuredClone(r.slot.cursor);
  await r.gate.step();
  assert.deepEqual(pi.sent, []);
  assert.deepEqual(r.slot.cursor, before);
  writeMeta(r, 0);
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 9, "[info] a\n")]);
});

test("a log that grows past the limit between its size check and the read is refused", async () => {
  const r = await rig();
  writeFileSync(r.log, `${"y".repeat(MAX_READ - 1)}\n`);
  const probe = await open(r.log, "r");
  const proto = Object.getPrototypeOf(probe) as { stat: (...args: unknown[]) => Promise<{ size: number }> };
  await probe.close();
  const real = proto.stat;
  let shown = 0;
  proto.stat = async function (this: unknown, ...args: unknown[]) {
    const stat = await real.apply(this, args);
    if (stat.size > MAX_READ) {
      shown += 1;
      return Object.assign(Object.create(Object.getPrototypeOf(stat)), stat, { size: MAX_READ });
    }
    return stat;
  };
  cleanups.push(() => {
    proto.stat = real;
  });
  appendFileSync(r.log, "y\n");
  assert.equal(statSync(r.log).size, MAX_READ + 2);
  await assert.rejects(snapshot(r.log), /notify file bounds/);
  assert.equal(shown, 1);
  proto.stat = real;
  truncateSync(r.log, MAX_READ);
  const whole = await snapshot(r.log);
  assert.equal(whole?.bytes.length, MAX_READ);
});

test("a log that grows within the limit after its size check is read to its end into a fitted buffer", async () => {
  const r = await rig();
  writeFileSync(r.log, "x\n");
  const reads = await onRead(r.log, (count) => {
    if (count === 1) appendFileSync(r.log, `${"y".repeat(9999)}\n`);
  });
  const grown = await snapshot(r.log);
  assert.ok(reads() >= 2);
  assert.equal(grown?.bytes.length, 10002);
  assert.equal(Buffer.from(grown?.bytes ?? []).toString(), `x\n${"y".repeat(9999)}\n`);
  assert.equal(grown?.bytes.buffer.byteLength, 10002);
  const plain = await snapshot(r.log);
  assert.ok((plain?.bytes.buffer.byteLength ?? 0) <= 10003);
});

test("a log that grows past the limit after its real size check is refused and the cursor stays", async () => {
  const r = await rig();
  writeFileSync(r.log, `${"y".repeat(MAX_READ - 101)}\n`);
  const { pi } = begin(r);
  await r.gate.step();
  const before = structuredClone(r.slot.cursor);
  let grown = 0;
  // A complete line that fits under the limit comes first, so a read cut at the limit
  // would have a line to send.
  await onRead(r.log, (count) => {
    if (count === 1) {
      appendFileSync(r.log, `[info] z\n${"z".repeat(199)}\n`);
      grown += 1;
    }
  });
  await r.gate.step();
  assert.equal(grown, 1);
  assert.equal(statSync(r.log).size, MAX_READ + 109);
  assert.deepEqual(pi.sent, []);
  assert.deepEqual(r.slot.cursor, before);
});

test("a log emptied with the total between the two meta reads is read again on the next poll", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] a\n");
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 9, "[info] a\n")]);
  const before = structuredClone(r.slot.cursor);
  let changed = 0;
  await onRead(r.log, (count) => {
    if (count === 1) {
      truncateSync(r.log, 0);
      appendFileSync(r.log, "[info] b\n");
      writeMeta(r, 9);
      changed += 1;
    }
  });
  await r.gate.step();
  assert.equal(changed, 1);
  assert.equal(pi.sent.length, 1);
  assert.deepEqual(r.slot.cursor, before);
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 9, "[info] a\n"), note(r, 2, 18, "[info] b\n")]);
});

test("a meta update the writer could not finish is read as it is left", async () => {
  // b: the meta stays as it was; c1: another number; c2: no number; c3: past the safe integers.
  const outcomes: [string, string | undefined, string | undefined][] = [
    ["b", undefined, "[info] b\n"],
    ["c1", "retention_start=5\n", "b\n"],
    ["c2", "retention_start=\n", "[info] b\n"],
    ["c3", "retention_start=99999999999999999999\n", undefined],
  ];
  for (const [name, meta, body] of outcomes) {
    const r = await rig();
    writeFileSync(r.log, "");
    const { pi } = begin(r);
    await r.gate.step();
    appendFileSync(r.log, "[info] aaaa\n");
    await r.gate.step();
    truncateSync(r.log, 0);
    appendFileSync(r.log, "[info] b\n");
    if (meta !== undefined) writeFileSync(r.meta, meta);
    const before = structuredClone(r.slot.cursor);
    await r.gate.step();
    if (body === undefined) {
      assert.equal(pi.sent.length, 1, name);
      assert.deepEqual(r.slot.cursor, before, name);
    } else {
      const base = meta === "retention_start=5\n" ? 5 : 0;
      assert.deepEqual(pi.sent[1], note(r, 2, base + 9, body), name);
    }
    while (cleanups.length > 0) await cleanups.pop()?.();
  }
});

test("a read between the truncation and the total update sends the new line twice", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] aaaa\n");
  await r.gate.step();
  truncateSync(r.log, 0);
  appendFileSync(r.log, "[info] b\n");
  assert.equal(existsSync(r.meta), false);
  await r.gate.step();
  writeMeta(r, 12);
  await r.gate.step();
  assert.deepEqual(pi.sent, [note(r, 1, 12, "[info] aaaa\n"), note(r, 2, 9, "[info] b\n"), note(r, 3, 21, "[info] b\n")]);
});

test("every refused read closes its handle", async () => {
  const r = await rig();
  const fds = openFds();
  mkdirSync(r.log);
  await assert.rejects(snapshot(r.log), /notify file bounds/);
  rmSync(r.log, { recursive: true });
  execFileSync("mkfifo", [r.log]);
  await assert.rejects(snapshot(r.log), /notify file bounds/);
  rmSync(r.log);
  symlinkSync(join(r.dir, "nowhere"), r.log);
  await assert.rejects(snapshot(r.log));
  rmSync(r.log);
  writeFileSync(r.log, "x".repeat(MAX_READ + 1));
  await assert.rejects(snapshot(r.log), /notify file bounds/);
  rmSync(r.log);
  assert.equal(await snapshot(r.log), undefined);
  assert.equal(openFds(), fds);
});

// --- sending ---

test("a refused send keeps the cursor and the number and sends the same text once later", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi } = begin(r);
  await r.gate.step();
  pi.refuse = new Error("Extension runtime not initialized");
  appendFileSync(r.log, "[info] a\n");
  const before = structuredClone(r.slot.cursor);
  await r.gate.step();
  await r.gate.step();
  assert.equal(pi.attempts, 2);
  assert.deepEqual(pi.sent, []);
  assert.deepEqual(r.slot.cursor, before);
  assert.equal(r.slot.seq, 0);
  pi.refuse = undefined;
  await r.gate.step();
  await r.gate.step();
  assert.equal(pi.attempts, 3);
  assert.deepEqual(pi.sent, [note(r, 1, 9, "[info] a\n")]);
});

test("after the owner stops there are no reads", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi, self } = begin(r);
  await r.gate.step();
  await r.gate.step();
  stopWatch(r.slot, self);
  assert.equal(r.slot.timer, undefined);
  assert.equal(r.slot.sender, undefined);
  const started = r.gate.started;
  appendFileSync(r.log, "[info] late\n");
  await pause(30);
  assert.equal(r.gate.started, started);
  assert.equal(r.gate.waiting.length, 1);
  await r.gate.step();
  assert.equal(pi.attempts, 0);
  assert.equal(r.gate.started, started);
});

test("a shutdown during a read keeps that read from sending", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const { pi, self } = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] a\n");
  await waitFor("the next read", () => r.gate.waiting.length === 1);
  stopWatch(r.slot, self);
  const finished = r.gate.finished;
  await r.gate.step();
  assert.equal(r.gate.finished, finished + 1);
  assert.equal(pi.attempts, 0);
  assert.equal(r.slot.timer, undefined);
  assert.deepEqual(r.slot.cursor, { namespace: r.log, next: 0, retention: 0, missing: false });
});

test("a late read of a stopped owner changes neither the cursor nor the timer of the next one", async () => {
  for (const change of ["missing", "partial"]) {
    const r = await rig();
    writeFileSync(r.log, "");
    const a = begin(r);
    await r.gate.step();
    appendFileSync(r.log, "[info] a\n");
    await r.gate.step();
    await waitFor("a's next read", () => r.gate.waiting.length === 1);
    if (change === "missing") rmSync(r.log);
    else appendFileSync(r.log, "[info] par");
    stopWatch(r.slot, a.self);
    const b = begin(r);
    await waitFor("b's first read", () => r.gate.waiting.length === 2);
    const cursor = structuredClone(r.slot.cursor);
    const consumed = r.slot.consumed;
    await r.gate.step(0);
    assert.deepEqual(r.slot.cursor, cursor, change);
    assert.equal(r.slot.consumed, consumed, change);
    await pause(20);
    assert.equal(r.gate.waiting.length, 1, change);
    assert.equal(b.pi.attempts, 0);
    while (cleanups.length > 0) await cleanups.pop()?.();
  }
});

// --- runtimes and copies ---

test("a shutdown during the first read leaves nothing armed", async () => {
  const r = await rig();
  writeFileSync(r.log, "[info] a\n");
  const { self } = begin(r);
  await waitFor("the first read", () => r.gate.waiting.length === 1);
  stopWatch(r.slot, self);
  await r.gate.step();
  assert.equal(r.slot.armed, false);
  assert.equal(r.slot.cursor, undefined);
  assert.equal(r.slot.timer, undefined);
  assert.equal(MARKER_ENV in process.env, false);
  assert.equal(r.slot.owner, undefined);
  assert.equal(r.slot.releases, 1);
});

test("a late first read of a stopped owner does not overwrite the next owner's cursor", async () => {
  const r = await rig();
  writeFileSync(r.log, "[info] one\n");
  const a = begin(r);
  await waitFor("a's first read", () => r.gate.waiting.length === 1);
  stopWatch(r.slot, a.self);
  appendFileSync(r.log, "[info] two\n");
  const b = begin(r);
  await waitFor("b's first read", () => r.gate.waiting.length === 2);
  await r.gate.step(1);
  assert.deepEqual(r.slot.cursor, { namespace: r.log, next: 22, retention: 0, missing: false });
  appendFileSync(r.log, "[info] three\n");
  await r.gate.step(0);
  assert.deepEqual(r.slot.cursor, { namespace: r.log, next: 22, retention: 0, missing: false });
  await r.gate.step();
  assert.deepEqual(b.pi.sent, [note(r, 1, 35, "[info] three\n")]);
  assert.equal(a.pi.attempts, 0);
});

test("a copy closes at shutdown even without the slot and never arms afterwards", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const a = begin(r);
  const bPi = new FakePi();
  const b = instance(r.slot);
  await r.gate.step();
  stopWatch(r.slot, b);
  assert.equal(b.closed, true);
  assert.equal(r.slot.owner, a.self);
  stopWatch(r.slot, a.self);
  startWatch(r.slot, b, (m, o) => bPi.sendMessage(m, o), () => "tui");
  await pause(20);
  assert.equal(r.slot.owner, undefined);
  assert.equal(r.slot.armed, false);
  assert.equal(r.gate.waiting.length, 1);
});

test("two copies of one runtime arm once and send each line once", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const a = begin(r);
  const b = begin(r);
  await r.gate.step();
  appendFileSync(r.log, "[info] a\n");
  await r.gate.step();
  await pause(20);
  assert.equal(r.gate.waiting.length, 1);
  assert.deepEqual(a.pi.sent, [note(r, 1, 9, "[info] a\n")]);
  assert.equal(b.pi.attempts, 0);
  assert.equal(r.slot.owner, a.self);
});

test("after the owner gives the slot back, older copies never take it", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  const a = begin(r);
  const bPi = new FakePi();
  const b = instance(r.slot);
  await r.gate.step();
  stopWatch(r.slot, a.self);
  startWatch(r.slot, b, (m, o) => bPi.sendMessage(m, o), () => "tui");
  await pause(20);
  assert.equal(r.slot.owner, undefined);
  assert.equal(r.slot.armed, false);
  const c = begin(r);
  assert.equal(r.slot.owner, c.self);
  appendFileSync(r.log, "[info] c\n");
  await r.gate.step(1);
  assert.deepEqual(c.pi.sent, [note(r, 1, 9, "[info] c\n")]);
  assert.equal(bPi.attempts, 0);
});

test("lines written between runtimes go to the next runtime once, with one timer", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  let current = begin(r);
  await r.gate.step();
  const all: unknown[] = [];
  let text = "";
  for (let i = 0; i < 4; i += 1) {
    const attempts = current.pi.attempts;
    stopWatch(r.slot, current.self);
    const line = `[info] between ${i}\n`;
    text += line;
    appendFileSync(r.log, line);
    const old = current;
    current = begin(r);
    await waitFor("the new run's read", () => r.gate.waiting.length === 2);
    await r.gate.step(1);
    await pause(20);
    assert.equal(r.gate.waiting.length, 2, `the stopped run's read and the new run's next one (${i})`);
    r.gate.waiting.shift()?.();
    await pause(10);
    assert.equal(old.pi.attempts, attempts);
    assert.deepEqual(current.pi.sent, [note(r, i + 1, size(text), line)]);
    all.push(...current.pi.sent);
  }
  assert.equal(all.length, 4);
});

// --- timing ---

test("deliveries come one poll interval apart and the timer does not hold the process", async () => {
  const r = await rig();
  writeFileSync(r.log, "");
  let armedAt = 0;
  r.slot.pollMs = POLL_MS;
  r.slot.snapshotter = async (path) => {
    const result = await snapshot(path);
    if (armedAt === 0) armedAt = performance.now();
    return result;
  };
  const times: number[] = [];
  const self = instance(r.slot);
  startWatch(r.slot, self, () => {
    times.push(performance.now());
  }, () => "tui");
  await waitFor("arming", () => r.slot.armed);
  assert.equal(r.slot.timer?.hasRef(), false);
  for (let i = 1; i <= 3; i += 1) {
    appendFileSync(r.log, `[info] ${i}\n`);
    await waitFor(`delivery ${i}`, () => times.length === i, 5_000);
    assert.equal(r.slot.timer?.hasRef(), false);
  }
  const gaps = [times[0] - armedAt, times[1] - times[0], times[2] - times[1]];
  for (const gap of gaps) {
    assert.ok(gap >= POLL_MS - 2, `too early: ${gaps.join(", ")}`);
    assert.ok(gap <= POLL_MS + 300, `too late: ${gaps.join(", ")}`);
  }
  stopWatch(r.slot, self);
});

// --- cleanup ---

test("a relative temp dir fails before any folder is made and an absolute one leaves none behind", async () => {
  const saved = process.env.TMPDIR;
  const put = () => {
    if (saved === undefined) delete process.env.TMPDIR;
    else process.env.TMPDIR = saved;
  };
  cleanups.push(put);
  const relative = `tasty-pi-relative-${process.pid}`;
  assert.equal(existsSync(relative), false);
  process.env.TMPDIR = relative;
  await assert.rejects(testDir("tasty-pi-clean-"), /absolute path/);
  assert.equal(existsSync(relative), false);
  put();
  // Only a folder this test made is listed.
  const base = await testDir("tasty-pi-clean-base-");
  cleanups.push(base.remove);
  process.env.TMPDIR = base.dir;
  const left = () => readdirSync(base.dir);
  assert.deepEqual(left(), []);
  const { dir, remove } = await testDir("tasty-pi-clean-");
  assert.equal(join(dir, ".."), base.dir);
  assert.equal(existsSync(dir), true);
  await remove();
  assert.deepEqual(left(), []);
  put();
});

test("after a test the marker, the slot and the timer are as before", async () => {
  const outer = process.env[MARKER_ENV];
  const r = await rig();
  writeFileSync(r.log, "");
  begin(r);
  await r.gate.step();
  assert.equal(process.env[MARKER_ENV], r.log);
  assert.notEqual(r.slot.timer, undefined);
  while (cleanups.length > 0) await cleanups.pop()?.();
  assert.equal(process.env[MARKER_ENV], outer);
  assert.equal(storedWatchSlot(), undefined);
  assert.equal(r.slot.timer, undefined);
  assert.equal(existsSync(r.dir), false);
});

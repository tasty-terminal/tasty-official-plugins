import assert from "node:assert/strict";
import { appendFile, mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { watchNotifications } from "../src/notify.mjs";

async function fixture(t) {
  const root = await mkdtemp(join(tmpdir(), "tasty-parent-"));
  const env = { TASTY_SURFACE_ID: "7", TASTY_PARENT_HOME: root, TASTY_LOCALE: "ko" };
  const path = join(root, "notify", "7.log");
  await mkdir(join(root, "notify"));
  const stops = [];
  t.after(async () => {
    for (const stop of stops) stop();
    await rm(root, { recursive: true, force: true });
  });
  async function watch(send) {
    const stop = await watchNotifications(send, { env, interval: 5 });
    stops.push(stop);
    return stop;
  }
  return { path, env, watch };
}

async function until(check) {
  for (let i = 0; i < 300; i++) {
    if (check()) return;
    await sleep(10);
  }
  assert.fail("notification timed out");
}

test("startup skips history; deliver only complete lines and preserve split UTF-8", async t => {
  const { path, watch } = await fixture(t);
  await writeFile(path, "old\n");
  const messages = [];
  await watch((body, seq) => messages.push({ body, seq }));
  const text = Buffer.from("[info] 한글\n");
  await appendFile(path, Buffer.concat([Buffer.from("[warning] 1\n"), text.subarray(0, 8)]));
  await until(() => messages.length === 1);
  assert.match(messages[0].body, /^Tasty 자식 상태 알림.*\n\[warning\] 1\n$/);
  await appendFile(path, text.subarray(8));
  await until(() => messages.length === 2);
  assert.ok(messages[1].body.endsWith(text.toString()));
  assert.deepEqual(messages.map(m => m.seq), [1, 2]);
});

test("deferral and rejection retry the same batch without overlapping sends", async t => {
  const { path, watch } = await fixture(t);
  let running = 0, peak = 0;
  const attempts = [];
  await watch(async (body, seq) => {
    peak = Math.max(peak, ++running);
    await sleep(20);
    running--;
    attempts.push([body, seq]);
    if (attempts.length === 1) return false;
    if (attempts.length === 2) throw new Error("submission failed");
  });
  await appendFile(path, "[info] 9\n");
  await until(() => attempts.length >= 3);
  await sleep(50);
  assert.equal(peak, 1);
  assert.deepEqual(attempts, Array(3).fill([attempts[0][0], 1]));
});

test("rotation, same-size replacement and shorter logs each deliver once", async t => {
  const { path, watch } = await fixture(t);
  const messages = [];
  await watch(body => messages.push(body.split("\n").at(-2)));
  await writeFile(path, "first\n");
  await until(() => messages.length === 1);
  await writeFile(path, "other\n");
  await until(() => messages.length === 2);
  await writeFile(path, "x\n");
  await until(() => messages.length === 3);
  await writeFile(path, "");
  await writeFile(path + ".meta", "retention_start=9                  \n");
  await writeFile(path, "rotated\n");
  await until(() => messages.length === 4);
  assert.deepEqual(messages, ["first", "other", "x", "rotated"]);
});

test("nested readers stay off; stop and restart do not replay old notifications", async t => {
  const { path, env, watch } = await fixture(t);
  const messages = [];
  const stop = await watch(body => messages.push(body));
  await watch(() => messages.push("duplicate"));
  await writeFile(path, "[queue] pending\n[error] child exited\n");
  await until(() => messages.length > 0);
  await sleep(40);
  stop();
  assert.equal(env.TASTY_TERMINAL_NOTIFY, undefined);
  assert.equal(messages.length, 1);
  assert.match(messages[0], /자식 상태 알림.*\nTasty 메시지 큐 알림/);
  await appendFile(path, "offline\n");
  await watch(body => messages.push(body));
  await appendFile(path, "new\n");
  await until(() => messages.length === 2);
  assert.match(messages[1], /\nnew\n$/);
  assert.doesNotMatch(messages[1], /offline/);
});

test("unsafe paths and symlinks do not feed text to the agent", { skip: process.platform === "win32" }, async t => {
  const { path, watch } = await fixture(t);
  const messages = [];
  await watch(body => messages.push(body));
  await writeFile(path + ".private", "secret\n");
  await symlink(path + ".private", path);
  await sleep(50);
  await rm(path);
  await writeFile(path, "real\n");
  await until(() => messages.length > 0);
  assert.equal(messages.length, 1);
  assert.match(messages[0], /\nreal\n$/);
});

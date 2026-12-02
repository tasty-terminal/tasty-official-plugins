// The log reader on fixed inputs: the meta total, line-bounded batches and the start
// position.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { NotifyCursor } from "../../src/ext/reader.ts";
import { MAX_BATCH, MAX_READ, batch, position, retention } from "../../src/ext/reader.ts";

const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);
const cursor = (next: number, total: number, missing = false): NotifyCursor => ({
  namespace: "/p/notify/7.log",
  next,
  retention: total,
  missing,
});

test("the Claude mod's reader vectors give the same values", () => {
  assert.equal(retention("unknown=9\nretention_start=123   \n"), 123);
  assert.equal(retention(""), 0);
  assert.throws(() => retention("retention_start=999999999999999999999"), /invalid retention/);
  assert.equal(batch(bytes("한\nrest"), 0).end, 4);
  assert.equal(batch(bytes("partial"), 0).end, 0);
  assert.equal(position(cursor(40, 20), 0, 100), 0);
});

test("the limits are 1 MiB per read and 16 KiB per batch", () => {
  assert.equal(MAX_READ, 1_048_576);
  assert.equal(MAX_BATCH, 16_384);
});

test("the meta total reads the number token and nothing else", () => {
  assert.equal(retention("retention_start=0                   \n"), 0);
  assert.equal(retention("retention_start=512                 \n"), 512);
  assert.equal(retention("other=1\nretention_start=77\nmore=2\n"), 77);
  assert.equal(retention("retention_start=\n"), 0);
  assert.equal(retention("retention_start=abc\n"), 0);
  assert.equal(retention("retention_start=-5\n"), 0);
  assert.equal(retention("unknown=9\n"), 0);
  assert.equal(retention("retention_start=9007199254740991\n"), 9_007_199_254_740_991);
  assert.throws(() => retention("retention_start=9007199254740992\n"), /invalid retention/);
  assert.throws(() => retention("retention_start=18446744073709551615\n"), /invalid retention/);
});

test("a batch ends at the last newline within 16 KiB and counts bytes", () => {
  const two = batch(bytes("é\nab\n"), 0);
  assert.deepEqual(two, { text: "é\nab\n", end: 6 });
  assert.deepEqual(batch(bytes("é\nab\n"), 3), { text: "ab\n", end: 6 });
  assert.deepEqual(batch(bytes("done\nhalf"), 0), { text: "done\n", end: 5 });
  assert.deepEqual(batch(bytes("x\r\ny\r\n"), 0), { text: "x\r\ny\r\n", end: 6 });
  const line = `${"a".repeat(99)}\n`;
  const many = bytes(line.repeat(300));
  const first = batch(many, 0);
  assert.equal(first.end, 16_300);
  assert.equal(first.text, line.repeat(163));
  const second = batch(many, first.end);
  assert.equal(second.end, 30_000);
  assert.equal(second.text, line.repeat(137));
  const exact = bytes(`${"b".repeat(MAX_BATCH - 1)}\nnext\n`);
  assert.equal(batch(exact, 0).end, MAX_BATCH);
});

test("one line longer than 16 KiB is delivered whole", () => {
  const long = `${"c".repeat(20_000)}\n`;
  assert.deepEqual(batch(bytes(`${long}tail\n`), 0), { text: long, end: 20_001 });
  assert.deepEqual(batch(bytes("c".repeat(20_000)), 0), { text: "", end: 0 });
});

test("an incomplete multi-byte tail stays unread until its line ends", () => {
  const whole = bytes("ok\n한");
  assert.deepEqual(batch(whole.slice(0, 4), 0), { text: "ok\n", end: 3 });
  assert.deepEqual(batch(whole.slice(0, 4), 3), { text: "", end: 3 });
});

test("the start position resets on a missing log, a lower total, a negative or a too long offset", () => {
  assert.equal(position(cursor(5, 0), 0, 10), 5);
  assert.equal(position(cursor(105, 100), 100, 10), 5);
  assert.equal(position(cursor(5, 0, true), 0, 10), 0);
  assert.equal(position(cursor(105, 100), 50, 100), 0);
  assert.equal(position(cursor(5, 0), 10, 10), 0);
  assert.equal(position(cursor(11, 0), 0, 10), 0);
  assert.equal(position(cursor(10, 0), 0, 10), 10);
  assert.equal(position(cursor(30, 0), 20, 20), 10);
});

test("offsets stay exact up to the largest safe integer", () => {
  const top = Number.MAX_SAFE_INTEGER;
  assert.equal(retention(`retention_start=${top - 10}\n`), top - 10);
  assert.equal(position(cursor(top, top - 10), top - 10, 10), 10);
  assert.equal(position(cursor(top - 4, top - 10), top - 10, 10), 6);
});

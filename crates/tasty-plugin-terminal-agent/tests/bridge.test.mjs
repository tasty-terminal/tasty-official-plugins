import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

test("turn reports keep prompt and answer in stdin and suppress subprocess diagnostics",
  { skip: process.platform === "win32" }, t => {
    const dir = mkdtempSync(join(tmpdir(), "terminal-agent-bridge-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const cli = join(dir, "tasty");
    const capture = join(dir, "captured");
    writeFileSync(cli, `#!${process.execPath}
const fs = require("node:fs");
const input = fs.readFileSync(0, "utf8");
fs.appendFileSync(process.env.BRIDGE_TEST_CAPTURE, JSON.stringify({
  args: process.argv.slice(2), input: JSON.parse(input),
}) + "\\n");
if (process.argv[4] === "turn-failed") {
  console.error(input);
  process.exitCode = 1;
}
`, { mode: 0o700 });

    const bridge = new URL("../src/bridge.mjs", import.meta.url).href;
    const result = spawnSync(process.execPath, ["--input-type=module", "-e", `
      import { connect } from ${JSON.stringify(bridge)};
      const { report } = connect("omp");
      report("turn-prompt", "session", { prompt: "private prompt\\n[tasty-task-attempt:abc]" });
      report("settled", "session", { final_answer: "private answer" });
      try {
        report("turn-failed", "session", { turn_error: "private failure" });
        process.exitCode = 2;
      } catch (err) {
        console.log(err.message);
      }
    `], {
      env: {
        TASTY_SURFACE_ID: "7",
        TASTY_BRIDGE_GEN: "generation",
        TASTY_BRIDGE_CLI: cli,
        BRIDGE_TEST_CAPTURE: capture,
      },
      encoding: "utf8",
    });
    assert.equal(result.status, 0);
    assert.equal(result.stdout.trim(), "tasty omp hook turn-failed failed");
    assert.equal(result.stderr, "");
    const records = readFileSync(capture, "utf8").trim().split("\n").map(line => JSON.parse(line));
    assert.deepEqual(records.map(({ input }) => input), [
      { session: "session", prompt: "private prompt\n[tasty-task-attempt:abc]" },
      { session: "session", final_answer: "private answer" },
      { session: "session", turn_error: "private failure" },
    ]);
    assert.deepEqual(records.map(({ args }) => args), [
      ["omp", "hook", "turn-prompt", "--surface", "7", "--gen", "generation", "--ord", "1"],
      ["omp", "hook", "settled", "--surface", "7", "--gen", "generation", "--ord", "2"],
      ["omp", "hook", "turn-failed", "--surface", "7", "--gen", "generation", "--ord", "3"],
    ]);
  });

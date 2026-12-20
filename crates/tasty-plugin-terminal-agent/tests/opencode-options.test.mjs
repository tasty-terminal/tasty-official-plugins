import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import tastySpawnOptions from "../src/opencode-options.mjs";

test("OpenCode applies supplied selections only to the bridged session", async t => {
  const dir = await mkdtemp(join(tmpdir(), "tasty-opencode-test-"));
  t.after(() => rm(dir, { recursive: true }));
  const file = join(dir, "session.json");
  const previous = process.env.TASTY_OPENCODE_SELECTION_FILE;
  process.env.TASTY_OPENCODE_SELECTION_FILE = file;
  const hook = (await tastySpawnOptions())["chat.message"];
  if (previous === undefined) delete process.env.TASTY_OPENCODE_SELECTION_FILE;
  else process.env.TASTY_OPENCODE_SELECTION_FILE = previous;

  const defaultModel = { providerID: "provider", modelID: "default" };
  const selectedModel = { providerID: "custom", modelID: "org/model" };
  await writeFile(file, JSON.stringify({ id: "ses_child", model: selectedModel, variant: "high" }));
  const bridged = { message: { model: { ...defaultModel } } };
  const other = { message: { model: { ...defaultModel } } };
  await hook({ sessionID: "ses_other" }, other);
  await hook({ sessionID: "ses_child" }, bridged);
  assert.deepEqual(other.message.model, defaultModel);
  assert.deepEqual(bridged.message.model, { ...selectedModel, variant: "high" });

  await writeFile(file, JSON.stringify({ id: "ses_child", variant: "low" }));
  await hook({ sessionID: "ses_child" }, other);
  assert.deepEqual(other.message.model, { ...defaultModel, variant: "low" });
});

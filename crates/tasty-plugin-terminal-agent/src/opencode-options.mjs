import { readFile } from "node:fs/promises";

export default async function tastySpawnOptions() {
  const file = process.env.TASTY_OPENCODE_SELECTION_FILE;
  return {
    async "chat.message"({ sessionID }, { message }) {
      if (!file) return;
      const raw = await readFile(file, "utf8");
      const { id, model, variant } = JSON.parse(raw);
      if (id !== sessionID) return;
      if (model) Object.assign(message.model, model);
      if (variant) message.model.variant = variant;
    },
  };
}

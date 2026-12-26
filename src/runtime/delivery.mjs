import assert from "node:assert/strict";
import { readdirSync } from "node:fs";

const [extension, inbox] = process.argv.slice(1);
const handlers = {};
const attempts = [];
(await import(extension)).default({
  on: (event, handler) => (handlers[event] = handler),
  registerMarkdownTransformer() {},
  sendMessage(message, options) {
    attempts.push({ message, options, files: readdirSync(inbox) });
    if (attempts.length === 1) throw new Error("busy");
  },
});
const ctx = {
  mode: "tui",
  agent: { kind: "main" },
  sessionManager: { getSessionId: () => "s", getSessionFile: () => undefined },
};
for (const file of ["d.json", "d.accepted", "d.accepted"]) {
  await handlers.session_start({}, ctx);
  handlers.session_shutdown({ reason: "quit" }, ctx);
  assert.deepEqual(readdirSync(inbox), [file]);
}
const expected = {
  message: { customType: "rexume", content: "[rexume d] go", display: true },
  options: { triggerTurn: true, deliverAs: "followUp" },
  files: ["d.accepted"],
};
assert.deepEqual(attempts, [expected, expected]);

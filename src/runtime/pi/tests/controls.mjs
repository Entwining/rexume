// A Pi TUI whose branch and idleness the test sets.
import assert from "node:assert/strict";
import { existsSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setImmediate } from "node:timers/promises";
const [extension, module, home, staged, dir] = process.argv.slice(1);
const { owner, until } = await import(module);
const handlers = {};
const sent = [];
(await import(extension)).default({
  on(event, handler) {
    handlers[event] = handler;
    return () => delete handlers[event];
  },
  registerMarkdownTransformer: () => {},
  sendMessage: (message, { triggerTurn }) => sent.push({ ...message, triggerTurn }),
  appendEntry: (customType) => branch.push({ id: `c${branch.length}`, type: "custom", customType }),
});
let branch = [];
let idle = false;
let aborted = 0;
const ctx = {
  mode: "tui",
  hasUI: false,
  isIdle: () => idle,
  abort: () => aborted++,
  sessionManager: { getSessionId: () => "s", getSessionFile: () => undefined, getBranch: () => branch },
};
const message = (id, role, stopReason) => ({ id, type: "message", message: { role, stopReason } });
const end = (stopReason) => handlers.agent_end({ messages: [{ role: "assistant", stopReason }] }, ctx);
const { ask, published } = owner(staged, dir);

branch = [message("u1", "user")];
await handlers.session_start({}, ctx);
const restored = sent.shift();
assert.equal(restored.content, "[rexume f0] failed");
assert.equal(restored.details, "steer");
assert.equal(restored.triggerTurn, false);
await published("cancel-old", "done");

branch.push(message("a1", "assistant", "stop"));
await ask("cancel-u1");
branch.push({ id: "n1", type: "custom_message", customType: "rexume" }, message("a2", "assistant", "toolUse"));
idle = true;
await ask("cancel-a1");
idle = false;
await ask("cancel-n1", "claim");
await until("the abort", () => aborted === 1);
end("aborted");
await published("cancel-n1", "done");

branch.push(message("a3", "assistant", "aborted"), message("u2", "user"));
await ask("cancel-u2", "claim");
end("stop");
await published("cancel-u2", "done");

branch.push(message("a4", "assistant", "stop"), message("u3", "user"));
await ask("cancel-u3", "claim");
end("error");
await published("cancel-u3", "done");

// The record leaves a turn open that no longer runs.
branch.push(message("a5", "assistant", "stop"), message("u4", "user"));
idle = true;
await ask("cancel-u4");
idle = false;

// A message of Rexume's that Pi holds queued refuses a cancel until it starts or Pi settled.
const inbox = join(home, ".local/state/rexume/inbox/s");
const queue = async (name) => {
  const count = sent.length + 1;
  writeFileSync(join(inbox, `${name}.json`), JSON.stringify({ text: `[rexume ${name}] go` }));
  await until("the message to reach Pi", () => sent.length === count);
};
const stopped = async (id) => {
  const file = join(inbox, `${id}.json`);
  renameSync(join(home, "inbox/s", `${id}.json`), file);
  await until("Pi to wait for the tool results", () => handlers.turn_end);
  assert.ok(existsSync(file));
};
const open = async (id) => {
  branch.push(message(`a-${id}`, "assistant", "stop"), message(id, "user"));
};
await queue("m1");
await open("u5");
await ask("cancel-u5");
handlers.message_start({ message: { role: "custom", ...sent[0] } }, ctx);
await open("u6");
await stopped("f1");
const { entries } = handlers.turn_end({ entries: [], toolResults: [{}] }, ctx);
assert.equal(entries[0].content, "[rexume f1] failed");
branch.push(message("tool", "assistant", "toolUse"), { id: "f1", ...entries[0] });
await ask("cancel-u6", "claim");
end("aborted");
await queue("m2");
handlers.agent_settled({}, ctx);
await open("u7");
await stopped("f2");
await ask("cancel-u7", "claim");
handlers.turn_end({ entries: [], toolResults: [{}] }, { ...ctx, signal: AbortSignal.abort() });
end("aborted");
idle = true;
handlers.agent_settled({ aborted: true }, ctx);
await setImmediate();
assert.equal(sent.at(-1).content, "[rexume f2] failed");
assert.equal(sent.at(-1).triggerTurn, true);
handlers.message_start({ message: { role: "custom", ...sent.at(-1) } }, ctx);
idle = false;

// An error Pi retries leaves the turn running, and its abort then ends no run.
const fail = async (id) => {
  await handlers.message_end({ message: { role: "assistant", stopReason: "error" } }, ctx);
  branch.push(message(id, "assistant", "error"), { id: `${id}-edit`, type: "context_edit" });
};
branch.push(message("u8", "user"));
await fail("e1");
await ask("cancel-u8", "claim");
handlers.agent_settled({ aborted: true }, ctx);
await published("cancel-u8", "done");

branch.push(message("u9", "user"));
await fail("e2");
handlers.agent_settled({ aborted: false }, ctx);
await ask("cancel-u9");

await stopped("f3");
handlers.session_compact({ reason: "manual" }, ctx);
idle = true;
await setImmediate();
assert.equal(sent.at(-1).content, "[rexume f3] failed");

idle = false;
await stopped("f4");
idle = true;
handlers.agent_settled({ aborted: true }, ctx);
handlers.session_shutdown({ reason: "quit" }, ctx);
await setImmediate();
assert.ok(existsSync(join(inbox, "f4.json")));
console.log(JSON.stringify({ aborted }));

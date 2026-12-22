// A Pi TUI whose branch and idleness the test sets.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
const [extension, module, home, staged, dir] = process.argv.slice(1);
const { owner, until } = await import(module);
const handlers = {};
const sent = [];
(await import(extension)).default({
  on: (event, handler) => (handlers[event] = handler),
  registerMarkdownTransformer: () => {},
  sendMessage: (message) => sent.push(message.content),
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
handlers.session_start({}, ctx);
await published("cancel-old", "done");

// The turn answered, and the next opened with a message of Rexume's.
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
const open = async (id) => {
  branch.push(message(`a-${id}`, "assistant", "stop"), message(id, "user"));
};
await queue("m1");
await open("u5");
await ask("cancel-u5");
handlers.message_start({ message: { role: "custom", customType: "rexume", content: sent[0] } }, ctx);
await open("u6");
await ask("cancel-u6", "claim");
end("aborted");
await queue("m2");
handlers.agent_settled({}, ctx);
await open("u7");
await ask("cancel-u7", "claim");
end("aborted");
handlers.session_shutdown({ reason: "quit" }, ctx);
console.log(JSON.stringify({ aborted }));

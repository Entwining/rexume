// A TUI showing one session, which has a subagent, and whose permissions, status, and interrupt a test drives. Its script follows.
import { mkdirSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { join } from "node:path";
import { setTimeout } from "node:timers/promises";
const [plugin, module, home, staged, dir] = process.argv.slice(1);
const { owner, until } = await import(module);
const solid = "export const createRoot = (f) => f(() => {}); export const createEffect = (f) => f();";
registerHooks({
  resolve: (specifier, context, next) => specifier === "solid-js"
    ? { url: `data:text/javascript,${encodeURIComponent(solid)}`, shortCircuit: true }
    : next(specifier, context),
});
let minted = 0;
globalThis.Bun = { randomUUIDv7: () => `id${++minted}` };
const { default: definition } = await import(plugin);

let clock = Date.now() + 1000;
const messages = [];
const push = (id, type, fields = {}) => messages.push({ id, type, text: "", time: { created: ++clock }, ...fields });
const calls = { replies: [], prompted: [], interrupts: 0 };
let listed = [];
// How the next replies fail, if they do.
let failure;
const interrupted = Promise.withResolvers();
let interrupt = async () => ({ interrupted: false });
let status = "running";
const handlers = {};
const ctx = {
  client: {
    permission: {
      list: async ({ sessionID }) => listed.filter((request) => request.sessionID === sessionID),
      reply: async ({ requestID, decision }) => {
        calls.replies.push([requestID, decision]);
        if (failure) throw { _tag: failure };
      },
    },
    message: { list: async ({ cursor }) => ({ data: cursor ? [] : messages.toReversed(), cursor: {} }) },
    session: {
      get: async () => ({ time: { created: 0 } }),
      // The queue still holds `z`; the user removed `y` while no TUI was open.
      inbox: { list: async () => [{ id: "msg_z" }] },
      message: { get: async () => ({}) },
      prompt: async ({ id }) => calls.prompted.push(id),
      interrupt: async () => {
        calls.interrupts++;
        return interrupt();
      },
    },
  },
  data: {
    on: (type, handler) => ((handlers[type] = handler), () => {}),
    session: {
      root: (id) => (id === "child" ? "s" : id),
      family: (id) => [id, "child"],
      status: () => status,
      message: { get: () => ({ type: "assistant", content: [{ type: "tool", id: "c1", state: { input: { command: "make" } } }] }) },
    },
  },
  ui: { router: { current: () => ({ type: "session", sessionID: "s" }) }, toast: { show: () => {} } },
};
const emit = (type, data = {}) => handlers[type]({ type, data: { sessionID: "s", ...data } });
const asked = (id, fields = {}) =>
  emit("permission.asked", { id, action: "shell", resources: ["make"], source: { messageID: "m", id: "c1" }, ...fields });
const replied = (requestID, reply) => emit("permission.replied", { requestID, reply });
const { ask, published } = owner(staged, dir);
const inbox = join(home, ".local/state/rexume/opencode/inbox/s");
const send = (name) => writeFileSync(join(inbox, `${name}.json`), JSON.stringify({ text: "go" }));


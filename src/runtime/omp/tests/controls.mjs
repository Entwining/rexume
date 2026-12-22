// An omp session whose approvals the test settles as omp's dialog or its broker would.
import { existsSync, mkdirSync, renameSync, rmdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
const [extension, module, home, staged, dir] = process.argv.slice(1);
const { owner, until } = await import(module);
let minted = 0;
globalThis.Bun = { randomUUIDv7: () => `id${++minted}` };
const handlers = {};
const sent = [];
(await import(extension)).default({
  on: (event, handler) => (handlers[event] = handler),
  sendMessage: (message) => sent.push(message.content),
});
const calls = { resolved: [], aborted: 0 };
let held = false;
let pending = [];
const ctx = {
  mode: "tui",
  hasUI: false,
  agent: { kind: "main" },
  sessionManager: { getSessionId: () => "s", getSessionFile: () => undefined },
  abort: () => calls.aborted++,
  hasPendingMessages: () => held,
  getPendingToolApprovals: () => pending.filter((event) => event.answerable),
  resolveToolApproval: (id, answer) => calls.resolved.push([id, answer]) > 0,
};
const emit = (event, fields = {}) => handlers[event]({ type: event, ...fields }, ctx);
const request = (approvalId, prompt = {}, fields = {}) => {
  const event = { approvalId, toolCallId: "c1", answerable: true, prompt: { compact: "Allow tool: bash\nmore", ...prompt }, ...fields };
  pending.push(event);
  emit("tool_approval_requested", event);
  return event;
};
const settle = (event, approved, by) => {
  pending = pending.filter((other) => other !== event);
  emit("tool_approval_resolved", { approvalId: event.approvalId, approved, by });
};
const { ask, published } = owner(staged, dir);

emit("session_start");
await published("cancel-old", "done");
emit("agent_start");
emit("message_end", {
  message: { role: "assistant", content: [{ type: "toolCall", id: "c1", arguments: { command: "x".repeat(5000) } }] },
});

const first = request("a1", { session: "Approve bash for this session" });
await ask("answer-id2", "claim");
await until("the answer to reach omp", () => calls.resolved.length === 1);
settle(first, true, "extension");
await published("answer-id2", "done");

settle(request("a2"), true, "local");
await ask("answer-id3", "claim");

const hidden = request("a3", {}, { answerable: false });
// omp does not list an approval no extension may answer, so the intent stays.
await ask("answer-id4", "intent");
settle(hidden, false, "local");

// The pane's choice settles the approval first, though omp took the extension's answer.
const raced = request("a4", { grants: [{ scope: "folder", label: "Allow folder", alwaysLabel: "Always allow folder" }] });
await ask("answer-id5", "claim");
await until("the grant to reach omp", () => calls.resolved.length === 2);
settle(raced, true, "local");
await published("answer-id5", "done");

await ask("answer-id9");
await ask("cancel-nosuch");

const aborting = new AbortController();
const last = request("a5", {}, { signal: aborting.signal });
await ask("cancel-id1", "claim");
aborting.abort();
settle(last, false, "local");
emit("agent_end", { messages: [{ role: "assistant", stopReason: "aborted", content: [] }] });
await published("cancel-id1", "done");

// The cancel stops the retry of an error, which omp ends the turn with.
emit("agent_start");
await ask("cancel-id8", "claim");
emit("agent_end", { messages: [{ role: "assistant", stopReason: "error", content: [] }] });
await published("cancel-id8", "done");

// omp goes on with the turn after an end, under the same ID, and the cancel is judged at the last.
emit("agent_start");
emit("agent_end", { willContinue: true, messages: [] });
emit("agent_start");
await ask("cancel-id10", "claim");
emit("agent_end", { willContinue: true, messages: [{ role: "assistant", stopReason: "error", content: [] }] });
const settledEarly = existsSync(join(dir, "cancel-id10.done"));
emit("agent_end", { messages: [{ role: "assistant", stopReason: "stop", content: [] }] });
await published("cancel-id10", "done");

// A message of Rexume's that omp holds queued refuses a cancel until it starts.
emit("agent_start");
const inbox = join(home, ".local/state/rexume/omp/inbox/s");
const queue = async (name) => {
  const count = sent.length + 1;
  writeFileSync(join(inbox, `${name}.json`), JSON.stringify({ text: `[rexume ${name}] go` }));
  await until("the message to reach omp", () => sent.length === count);
  held = true;
};
await queue("m");
await ask("cancel-id14");
// omp runs it inside the running turn.
emit("message_end", { message: { role: "custom", customType: "rexume", content: sent[0] } });
emit("agent_end", { messages: [] });
emit("agent_start");
// What omp still holds now is a person's.
await ask("cancel-id16", "claim");
emit("agent_end", { messages: [] });
emit("agent_start");
// omp dropped this one, as on `/rewind`, and says nothing.
await queue("n");
held = false;
await ask("cancel-id18", "claim");

// A request whose write failed is shown again, not left as the one the owner was told of.
const record = join(home, ".local/state/rexume/omp/s.jsonl");
renameSync(record, `${record}.kept`);
mkdirSync(record);
const lost = request("a6");
rmdirSync(record);
renameSync(`${record}.kept`, record);
const next = request("a7");
settle(lost, true, "local");
settle(next, true, "local");
calls.settledEarly = settledEarly;
emit("session_shutdown");
console.log(JSON.stringify(calls));

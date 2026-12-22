import { readFileSync } from "node:fs";
const lines = () => readFileSync(join(home, ".local/state/rexume/opencode/s.jsonl"), "utf8").trim().split("\n");
const recorded = (what, n, id) =>
  until(what, () => lines().filter((line) => line.includes(`"id":"${id}"`)).length === n);
const waiting = { id: "p1", sessionID: "child", action: "shell", resources: ["make"] };
const cleanup = definition.setup(ctx);
await recorded("the end of the request left", 2, "left");

push("u1", "user");
emit("permission.asked", waiting);
listed = [waiting];
push("a1", "assistant", { finish: "stop", content: [], time: { created: ++clock, completed: ++clock } });
// Taken in with no `idle` between, so it ends the turn before it.
push("u2", "user");
emit("session.execution.succeeded");
await recorded("the prompt", 1, "u2");

interrupt = async () => ({ interrupted: true });
await ask("cancel-u2", "claim");
await until("the interrupt", () => calls.interrupts === 1);
push("i2", "idle", { outcome: "interrupted" });
emit("session.execution.interrupted", { reason: "user" });
emit("session.execution.succeeded");
await published("cancel-u2", "done");

await ask("answer-id1", "claim");
replied("p1", "once");
await published("answer-id1", "done");
listed = [];

// The session's own request ends with its turn.
push("u3", "user");
emit("session.execution.succeeded");
await recorded("the next prompt", 1, "u3");
asked("p2");
push("i3", "idle", { outcome: "interrupted" });
emit("session.execution.succeeded");
await recorded("the end of the turn", 1, "i3");
emit("session.execution.interrupted", { reason: "user" });
await recorded("the end of the request", 2, "id2");
cleanup();
console.log(JSON.stringify(calls.replies));

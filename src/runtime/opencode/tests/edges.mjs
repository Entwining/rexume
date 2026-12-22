import { renameSync, rmdirSync } from "node:fs";
const record = join(home, ".local/state/rexume/opencode/s.jsonl");
const settled = () => setTimeout(50);
push("u1", "user");
const cleanup = definition.setup(ctx);
await published("cancel-old", "done");

// The record still shows the turn, which no longer runs.
status = "idle";
await ask("cancel-u1");
status = "running";

// A write that fails loses a line, and reaches neither OpenCode nor the next request.
renameSync(record, `${record}.kept`);
mkdirSync(record);
asked("p1");
rmdirSync(record);
renameSync(`${record}.kept`, record);
asked("p2", { save: ["make *"] });
await ask("answer-id2", "claim");
replied("p1", "once");
await published("answer-id2", "done");

// `always` settles the other that waits, and so does `reject`.
asked("p3");
await ask("answer-id3", "claim");
replied("p2", "always");
await published("answer-id3", "done");
await settled();
// It was dropped with no line, and a listing taken before its end cannot bring it back.
asked("p3");
asked("p4");
asked("p5");
await ask("answer-id4", "claim");
replied("p4", "reject");
await published("answer-id4", "done");
await settled();

// One OpenCode still waits on is shown once it said so.
asked("p6");
asked("p7");
listed = [{ id: "p7", sessionID: "s", action: "shell", resources: ["make"] }];
await ask("answer-id5", "claim");
replied("p6", "reject");
await published("answer-id5", "done");
await settled();
listed = [];

// The pane answers after a cancel claimed the request.
push("a1", "assistant", { finish: "stop", content: [], time: { created: ++clock, completed: ++clock } });
push("i1", "idle", { outcome: "succeeded" });
push("u2", "user");
emit("session.execution.succeeded");
await settled();
const stopping = Promise.withResolvers();
interrupt = () => stopping.promise;
await ask("cancel-u2", "claim");
await until("the interrupt", () => calls.interrupts === 1);
replied("p7", "once");
stopping.resolve({ interrupted: true });

// The reply call fails otherwise than by the permission being gone, and then the pane answers.
failure = "Transport";
asked("p8");
asked("p9");
await ask("answer-id7", "claim");
replied("p8", "once");
await ask("answer-id8", "claim");
replied("p9", "reject");
await settled();
cleanup();
console.log(JSON.stringify(calls.replies));

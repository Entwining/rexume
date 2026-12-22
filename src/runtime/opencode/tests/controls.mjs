// A prompt an earlier TUI submitted still waits in the queue.
mkdirSync(inbox, { recursive: true });
writeFileSync(join(inbox, "z.accepted"), "{}");
writeFileSync(join(inbox, "y.accepted"), "{}");
push("u1", "user");
const cleanup = definition.setup(ctx);
await published("cancel-old", "done");
const answered = (n) => {
  push(`a${n}`, "assistant", { finish: "stop", content: [], time: { created: ++clock, completed: ++clock } });
  push(`i${n}`, "idle", { outcome: "succeeded" });
  push(`u${n + 1}`, "user");
};
await ask("cancel-u1");
push("msg_z", "user");

asked("p1", { save: ["make *"] });
await ask("answer-id1", "claim");
replied("p1", "once");
await published("answer-id1", "done");

asked("p2");
replied("p2", "reject");
await ask("answer-id2", "claim");

asked("p3");
failure = "PermissionNotFoundError";
await ask("answer-id3");
failure = undefined;
// The reply that was first arrives.
replied("p3", "reject");

// The pane replied first, though OpenCode took the owner's reply too.
asked("p4");
await ask("answer-id4", "claim");
replied("p4", "reject");
await published("answer-id4", "done");

answered(1);
send("q");
await until("the queued prompt", () => calls.prompted.includes("msg_q"));
await ask("cancel-u2");
push("msg_q", "user");
await ask("cancel-nosuch");
// OpenCode had nothing to interrupt.
answered(2);
await ask("cancel-u3");
answered(3);

// The user removes a queued prompt.
send("r");
await until("the prompt to remove", () => calls.prompted.includes("msg_r"));
handlers["session.inbox.cancelled"]({ data: { sessionID: "s", inboxID: "msg_r" } });
// No message goes out until the interrupt returned.
asked("p5");
interrupt = () => interrupted.promise;
await ask("cancel-u4", "claim");
await until("the interrupt", () => calls.interrupts === 2);
send("h");
await setTimeout(200);
const held = !calls.prompted.includes("msg_h");
interrupted.resolve({ interrupted: true });
await until("the held prompt", () => calls.prompted.includes("msg_h"));
emit("session.execution.interrupted", { reason: "other" });
push("i4", "idle", { outcome: "interrupted" });
emit("session.execution.succeeded");
await published("cancel-u4", "done");

// The held prompt's turn fails instead of being interrupted.
push("msg_h", "user");
interrupt = async () => ({ interrupted: true });
await ask("cancel-msg_h", "claim");
await until("the interrupt", () => calls.interrupts === 3);
push("i5", "idle", { outcome: "failed" });
emit("session.execution.succeeded");
await published("cancel-msg_h", "done");
cleanup();
console.log(JSON.stringify({ ...calls, held }));

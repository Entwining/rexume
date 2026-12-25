// Runs the plugin on a stand-in for Claude Code and prints what each case did.
const hooks = {};
const load = async (file) =>
  (await import(file)).register((event, ...rest) => (hooks[event] = rest.at(-1)));
await load(process.argv[1]);

let base = "2.1.333";
let canceller, env, state, prompt, running, starting, children, aborted, reported, opened;
const $ = {
  env: { get: async (name) => env[name] },
  session: { id: async () => "s", info: async () => ({ promptId: prompt, state }),
    version: async () => ({ base }) },
  turn: {
    abort: async ({ turnId }) => {
      if (turnId !== running) throw new Error("not the running turn");
      aborted.push(turnId);
      if (starting === turnId) starting = "aborted";
    },
  },
  process: {
    open: async ({ argv }) => {
      await opened;
      const child = { argv, sent: [], pieces: [], wake: () => {} };
      children.push(child);
      return { token: child };
    },
    send: async ({ token, text }) => void token.sent.push(text),
    read: async ({ token: child }) => {
      while (child.pieces.length === 0) await new Promise((wake) => (child.wake = wake));
      return child.pieces.shift();
    },
    close: async ({ token }) => {
      token.isClosed = true;
      push(token, exit);
    },
    run: async (argv, { stdin }) => {
      // The abort of a turn ends the calls its own hooks still make.
      if (starting === "aborted") throw new Error("aborted");
      reported.push([...argv, JSON.parse(stdin)]);
    },
  },
};
const fire = (event, e, next = async () => ({})) => hooks[event]($, e, next);
const exit = { exit: { code: 0 } };
const settled = () => new Promise((resolve) => setTimeout(resolve));
const push = (child, ...pieces) => {
  child.pieces.push(...pieces);
  child.wake();
};
// What `rexume claude-cancel` writes; `canceller` is the one the session's start opened.
const cancel = async (promptId) => {
  push(canceller, { stream: "stdout", text: `${promptId}\n` });
  await settled();
};
// Claude Code names the session's prompt and is busy from here on, while the prompt's hooks run.
const submit = (promptId) => ([prompt, state] = [promptId, { status: "busy" }]);
const start = async (turnId, promptId, text = "") => {
  submit(promptId);
  running = starting = turnId;
  await fire("turn.start", { turnId, text });
  starting = undefined;
};
const idle = () => (state = { status: "idle" });
const complete = async (reason = "answer") => {
  running = undefined;
  await fire("turn.complete", { reason });
};
const decide = (id, decision, source, more = {}) =>
  fire("telemetry.log", {
    event: "tool_decision",
    attributes: { tool_use_id: id, decision, source, ...more },
  });
const draw = (tool, input, id) =>
  fire("ui.render", { component: "Ask", props: { tool, input, tool_use_id: id } });
const judge = (id, verdict) => fire("tool.judge", { tool_use_id: id }, async () => verdict);
const ask = async (command, more = {}, next = undefined) => {
  const e = { tool_name: "Bash", tool_input: { command }, ...more };
  const request = { result: "waits" };
  fire("classic.PermissionRequest", e, next).then((result) => (request.result = result));
  await settled();
  return request;
};
const reset = () => {
  env = { REX_BLOCK: "block:b" };
  [children, aborted, reported, opened] = [[], [], [], undefined];
};
const sent = () => children.map((child) => child.sent.map((text) => text.trimEnd()));
const cancels = () => {
  const ends = reported.map(([, , , { prompt_id }]) => prompt_id);
  const seen = { aborted, ends };
  [aborted, reported] = [[], []];
  return seen;
};
const out = {};

reset();
await fire("classic.SessionStart", { session_id: "s", source: "startup" }, async (e) => {
  out.controls = e.controls;
  out.steers = e.steers;
  return {};
});
await fire("session.start", { isInteractive: true });
await settled();
[canceller] = children.splice(0);
out.canceller = canceller.argv;

// The turn the record still shows open is one the last process left, and nothing continues it.
idle();
await cancel("p0");
out.reported = reported[0];
out.left = cancels();

// The server's end cut `p1` off, and the prompt that continues it has yet to come.
state = { status: "busy" };
await cancel("p1");
out.continuing = cancels();
await start("t2", "p2", "[rexume i/b] The Rex terminal server stopped");
await complete();
out.continued = cancels();

submit("p3");
await cancel("p3");
out.submitted = cancels();
await start("t3", "p3");
out.started = cancels();
await complete();
out.completed = cancels();

// Escape stops `p4` while its hooks run, after the cancel came and before.
submit("p4");
await cancel("p4");
idle();
await start("t5", "p5");
await complete();
submit("p6");
idle();
await cancel("p6");
await start("t7", "p7");
out.escaped = cancels();

await cancel("p6");
await cancel("p7");
out.running = cancels();
await complete();
await start("t8", "p8");
running = "t9";
await cancel("p8");
out.refused = cancels();
await complete();
// A background agent keeps Claude Code busy.
await cancel("p8");
out.interrupted = cancels();

const enter = (isInteractive) => fire("session.start", { isInteractive });
const skipped = async (more) => {
  const request = await ask("a", more);
  const { length } = children;
  await complete();
  return [request.result, length];
};
await enter(true);
out.skipped = { decisions: await skipped() };
await decide("other", "accept", "config");
await enter(false);
out.skipped.dialogs = await skipped();
await enter(true);
out.skipped.subagent = await skipped({ agent_id: "a" });
out.skipped.question = await skipped({ tool_name: "AskUserQuestion" });
env = {};
await enter(true);
out.skipped.outside = await skipped();

const allow = { decision: { behavior: "allow" } };
const answer = { stream: "stdout", text: `${JSON.stringify(allow)}\n` };

// Dialogs of one turn: the first is drawn once its hook runs, each later one before it settles.
reset();
await enter(true);
const a = await ask("a");
out.argv = children[0].argv;
await draw("Read", { command: "a" }, "u0");
await draw("Bash", { command: "a" }, "u1");
await decide("u1", "accept", "user_temporary");
push(children[0], exit);
let open;
opened = new Promise((resolve) => (open = resolve));
const b = ask("b");
await draw("Bash", { command: "b" }, "u2");
await decide("u2", "reject", "user_reject");
open();
await b;
push(children[1], exit);
await draw("Bash", { command: "c" }, "u3");
const c = await ask("c");
push(children[2], { stream: "stdout", text: '{"decision":{"beha' });
push(children[2], { stream: "stdout", text: 'vior":"allow"}}\n' });
await settled();
out.waiting = c.result;
await decide("u3", "accept", "hook");
// A resize draws the dialog once more, which is not the one of the same call made again.
await draw("Bash", { command: "c" }, "u3");
await ask("c");
await complete();
out.turn = { results: [a.result, (await b).result], sent: sent() };

// A subagent's dialog is not taken for the main conversation's with the same input.
reset();
await ask("a", { agent_id: "a" });
await draw("Bash", { command: "a" }, "u1");
await ask("a");
out.apart = sent();
await complete();

// Auto mode refuses the first two calls, and Claude Code asks about each call all the same.
reset();
out.judged = await judge("u1", { decision: "deny", reason: "[Rule]\n\u0085It says why." });
await judge("u2", { decision: "deny" });
await judge("u3", { decision: "ask", reason: "no check" });
await ask("u1");
for (const id of ["u1", "u2", "u3"]) await draw("Bash", { command: id }, id);
await ask("u2");
await ask("u3");
out.flagged = sent();
await complete();

// Auto mode's check gives no verdict, and only one of the turns ends with that.
reset();
const uncheck = (more = {}) =>
  decide("u1", "reject", "config", { classifier_verdict: "unavailable", ...more });
const ends = async (id, reason, then = () => {}) => {
  await start(id, id);
  await uncheck();
  await then();
  await complete(reason);
};
await ends("answered", "answer", async () => {
  await fire("classic.Stop", {});
  await uncheck({ agent_id: "a" });
});
await ends("refused", "answer", () => decide("u2", "reject", "user_reject"));
await ends("interrupted", "aborted");
await ends("unchecked", "answer", () => decide("u2", "accept", "config", { agent_id: "a" }));
await start("next", "next");
await complete();
out.unchecked = reported;

// Another hook decides before the dialog is drawn, and not for the same call the next time.
reset();
await ask("a", { agent_id: "a" }, async () => allow);
const other = await ask("a", {}, async () => allow);
await decide("u1", "accept", "hook");
await ask("a");
await draw("Bash", { command: "a" }, "u2");
out.other = { result: other.result, sent: sent() };
await complete();

reset();
await start("t10", "p10");
const late = await ask("a");
await cancel("p10");
push(children[0], answer, exit);
await settled();
let decideOther;
const others = new Promise((resolve) => (decideOther = resolve));
const used = await ask("b", {}, () => others);
await draw("Bash", { command: "b" }, "u2");
push(children[1], answer);
await settled();
decideOther({ decision: { behavior: "deny" } });
await cancel("p10");
out.used = [late.result, used.result];
await complete();
out.ended = sent();

// One process per conversation: a compaction keeps it, `/clear` replaces it, and a plugin Claude Code
// reloaded, which hears no `SessionStart`, has its own.
const begin = async (session_id, source) => {
  reset();
  await fire("classic.SessionStart", { session_id, source }, async () => {
    await settled();
    out.early = children.length;
    return {};
  });
  await settled();
  return [children.map((child) => child.argv.at(-1)), canceller.isClosed === true];
};
out.versions = {};
for (base of ["2.1.332", "2.1.358-dev", "2.2.0", "3.0.0", undefined])
  await fire("classic.SessionStart", { session_id: "s", source: "compact" }, async (e) => {
    out.versions[base] = e.steers;
    return {};
  });
out.compacted = await begin("s", "compact");
out.cleared = await begin("s2", "clear");
reset();
await load(`${process.argv[1]}?reloaded`);
await enter(true);
await settled();
out.reloaded = children.map((child) => child.argv.at(-1));
await load(`${process.argv[1]}?print`);
reset();
await fire("classic.SessionStart", { session_id: "s", source: "startup" });
await enter(false);
await settled();
out.printed = children.length;
await load(`${process.argv[1]}?outside`);
reset();
env = {};
await enter(true);
await settled();
out.outside = children.length;
console.log(JSON.stringify(out));

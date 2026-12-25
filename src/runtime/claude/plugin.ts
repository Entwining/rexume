// Written by `rexume install` and kept current by the Rexume daemon; `rexume uninstall` removes it.
import type { EngineInterface, Register } from "claude-code";

// Claude Code frames a line on the messaging socket for the model as a message from another
// session, and a session that bypasses permission prompts holds it for the user's approval;
// submitted again as the user's own prompt, it is read as written. Its leading token is what
// Rexume's `UserPromptSubmit` hook records as the receipt.
const TOKEN = /^\[rexume [^\s\]]+\]/;
// Marks a line for the running turn, which it enters after the tool calls under way. The token still
// leads, for a line that reaches the model without this hook, and the mark repeats its ID, which no
// request's own text can know.
const STEER = /^(\[rexume ([^\s\]]+)\]) \[steer \2\]/;
// The prompt a restore starts Claude Code with, which carries on the turn the server's end cut off.
const CONTINUATION = /^\[rexume [^\s\]]+\/[^\s\]]+\]/;

// Allowing one of these takes the user's choice as well.
const CHOICES = new Set(["AskUserQuestion", "ExitPlanMode"]);

type Request = {
  /** Claude Code has the owner's answer, and alone can tell whether it is the one used. */
  answered: boolean;
  show: (id: string) => void;
  end: (how: string) => void;
};

// Stands in where only the user is asked.
const UNSHOWN: Request = { answered: false, show: () => {}, end: () => {} };

/** A tool call of the turn that asks the user, first heard of from either side. */
type Call = {
  text: string;
  /** Known once Claude Code draws the dialog. */
  id?: string;
  /** Known once the `PermissionRequest` hook runs, which is not told the ID. */
  request?: Request;
};

type Turn = {
  id: string;
  prompt: Promise<string | undefined>;
  runs: boolean;
  /** Stopped as it started, which its `turn.complete` has yet to report. */
  isStopped?: boolean;
};

let session: string | undefined;
// The main conversation's last turn, with the prompt ID Rexume's record names it by. Unset while a
// turn may run that this module did not see start, as after a reload.
let turn: Turn | undefined;
// The turn the owner cancelled before it started.
let cancelled: string | undefined;
let calls: Call[] = [];
// Why auto mode's safety check refused a call of the turn, by the call's ID. Claude Code asks the
// user about a refused call after several in a row, and neither `Ask` nor `PermissionRequest` says
// why.
const refusals = new Map<string, string>();
// Auto mode's check gave the main loop's last call no verdict, and no `Stop` hook has run since.
let isUnchecked = false;
let hearsDecisions = false;
let hasDialogs = false;
let inRex = false;
// Whether the session is interactive, once `session.start` said so: before or after `SessionStart`.
let sayInteractive = (_: boolean) => {};
const isInteractive = new Promise<boolean>((resolve) => (sayInteractive = resolve));
// Takes up the cancels asked for in one conversation.
let canceller: { session: string; close: () => void } | undefined;

const describe = (tool: string, input: unknown) => `${tool} ${JSON.stringify(input)}`;

// Claude Code refuses the ID of a turn that has ended; how it ended is then in the record.
async function abort($: EngineInterface, turnId: string) {
  return $.turn.abort({ turnId }).then(
    () => true,
    () => false,
  );
}

async function reportEnd(
  $: EngineInterface,
  prompt: string | undefined,
  end: object = { hook_event_name: "Interrupt" },
) {
  const ended = { ...end, session_id: session, prompt_id: prompt };
  await $.process.run(["rexume", "report", "claude"], { stdin: JSON.stringify(ended) });
}

async function cancel($: EngineInterface, prompt: string) {
  cancelled = prompt;
  const status = (await $.session.info()).state?.status;
  const last = turn;
  const isLast = (await last?.prompt) === prompt;
  // A turn that started meanwhile took the cancel.
  if (last === undefined || cancelled !== prompt) return;
  if (last.runs) {
    cancelled = undefined;
    if (!isLast) return;
    for (const { request } of calls) if (request?.answered === false) request.end("cancel");
    if (await abort($, last.id)) await reportEnd($, prompt);
  } else if (isLast || status === "idle") {
    // The record still shows it running: the user or the last process's end stopped it. A prompt
    // whose hooks still run has yet to start its turn, and Claude Code is not idle.
    cancelled = undefined;
    await reportEnd($, prompt);
  }
}

// Claude Code can watch files for a hook, but forgets them at every `cd`, so a process watches the
// conversation's control directory.
async function takeCancels($: EngineInterface, session: string) {
  const isInRex = (await $.env.get("REX_BLOCK")) !== undefined;
  // A held process would keep `claude -p` from exiting at once.
  if (!isInRex || !(await isInteractive) || canceller?.session === session) return;
  canceller?.close();
  // Claude Code 2.1.331 has no `open`, which throws here before there is a promise.
  const start = async () => $.process.open({ argv: ["rexume", "claude-cancel", session] });
  const child = start();
  const close = () => void child.then(({ token }) => $.process.close({ token })).catch(() => {});
  canceller = { session, close };
  const { token } = await child;
  for (let out = ""; ; ) {
    const piece = await $.process.read({ token });
    if ("exit" in piece) return;
    if (piece.stream !== "stdout" || !("text" in piece)) continue;
    const lines = (out + piece.text).split("\n");
    out = lines.pop() ?? "";
    for (const prompt of lines) await cancel($, prompt).catch(() => {});
  }
}

// Before 2.1.333 Claude Code ignores `wait: false` and holds the prompt until the turn ends, where
// Rexume can no longer drop it.
async function steers($: EngineInterface) {
  try {
    const { base = "" } = await $.session.version();
    const [major, minor, patch] = base.split(".").map((part) => parseInt(part));
    return major > 2 || (major === 2 && (minor > 1 || (minor === 1 && patch >= 333)));
  } catch {
    return false;
  }
}

export const register: Register = (on) => {
  // Without a dialog, as under `claude -p`, Claude Code would wait for its hooks and nothing else.
  on("session.start", async ($, e, next) => {
    hasDialogs = e.isInteractive;
    sayInteractive(e.isInteractive);
    inRex = (await $.env.get("REX_BLOCK")) !== undefined;
    const result = await next(e);
    // `SessionStart` has begun by now, unless Claude Code reloaded the plugin and raises none.
    const id = await $.session.id();
    if (session === undefined) takeCancels($, (session = id)).catch(() => {});
    return result;
  });

  on("classic.SessionStart", async ($, e, next) => {
    if (e.agent_id === undefined) {
      session = e.session_id;
      if (e.source === "startup" || e.source === "resume")
        turn ??= { id: "", prompt: Promise.resolve(undefined), runs: false };
    }
    const controls = ["cancel", "answer"];
    const result = await next({ ...e, controls, steers: await steers($) } as typeof e);
    // Rexume's own hook has closed what was asked for in a process that is gone.
    if (e.agent_id === undefined) takeCancels($, e.session_id).catch(() => {});
    return result;
  });

  on("turn.start", async ($, e, next) => {
    if (e.agentId === undefined) {
      const info = async () => (await $.session.info()).promptId;
      const started: Turn = { id: e.turnId, prompt: info().catch(() => undefined), runs: true };
      turn = started;
      const prompt = await started.prompt;
      const isCancelled =
        cancelled !== undefined && (cancelled === prompt || CONTINUATION.test(e.text));
      cancelled = undefined;
      // The abort ends this hook's own calls as well, so the turn's end is reported by the next one.
      if (isCancelled) started.isStopped = await abort($, e.turnId);
    }
    return next(e);
  });

  on("turn.complete", async ($, e, next) => {
    if (e.agentId === undefined) {
      const ended = turn;
      if (ended !== undefined) ended.runs = false;
      for (const { request } of calls) request?.end("over");
      calls = [];
      refusals.clear();
      // After several such refusals Claude Code stops the turn and runs neither `Stop`, which
      // otherwise ends before this, nor `StopFailure`. A turn the user stops in a dialog is an
      // `answer` too.
      const isGivenUp = isUnchecked && e.reason === "answer";
      isUnchecked = false;
      if (ended?.isStopped) await reportEnd($, await ended.prompt);
      else if (isGivenUp)
        await reportEnd($, await ended?.prompt, {
          hook_event_name: "GiveUp",
          last_assistant_message: "Claude Code stopped: auto mode's safety check gave no verdict",
        });
    }
    return next(e);
  });

  on("session.receive", async ($, e, next) => {
    // A raw line on the socket arrives as `peer` without the fields another plugin or an agent
    // team adds (observed on Claude Code 2.1.316); a delivery for one of the session's own agents
    // names it.
    const isLine =
      e.agentId === undefined &&
      e.origin.kind === "peer" &&
      !("teammate" in e.origin) &&
      e.origin.plugin === undefined;
    if (!isLine || !TOKEN.test(e.text)) return next(e);
    const text = e.text.replace(STEER, "$1");
    // `drop` means the prompt did not enter, as after the user stopped a turn and typed nothing
    // since; a submit that throws fails this hook, which Claude Code skips.
    const { drop } = await $.prompt.submit({ text, asUser: true, wait: text === e.text });
    return drop === undefined ? { consumed: "submitted as the user's prompt" } : next({ ...e, text });
  });

  // Claude Code tells a `PermissionRequest` hook nothing when the user allows the request in the
  // dialog; its own record of the decision names the call and who decided.
  on("telemetry.log", { to: "collector" }, ($, e, next) => {
    hearsDecisions = true;
    if (e.event === "tool_decision") {
      const { tool_use_id: id, agent_id: agent, decision, source } = e.attributes;
      if (agent === undefined) isUnchecked = e.attributes.classifier_verdict === "unavailable";
      calls.find((call) => call.id === id)?.request?.end(`${decision} ${source}`);
    }
    return next(e);
  });

  on("classic.Stop", ($, e, next) => {
    isUnchecked = false;
    return next(e);
  });

  on("tool.judge", async ($, e, next) => {
    const verdict = await next(e);
    if (verdict.decision === "deny") {
      const reason = verdict.reason || "no reason given";
      refusals.set(e.tool_use_id, reason.replace(/[\s\p{Cc}]+/gu, " "));
    }
    return verdict;
  });

  // Drawn for one request at a time, sometimes in the moment its hook starts, and again on a resize.
  on("ui.render", { component: "Ask" }, ($, e, next) => {
    const { tool, input, tool_use_id: id } = e.props;
    if (!calls.some((call) => call.id === id)) {
      const text = describe(tool, input);
      let call = calls.find((call) => call.id === undefined && call.text === text);
      if (call === undefined) calls.push((call = { text }));
      call.id = id;
      call.request?.show(id);
    }
    return next(e);
  });

  on("classic.PermissionRequest", async ($, e, next) => {
    const text = describe(e.tool_name, e.tool_input);
    const drawn = calls.find((call) => call.request === undefined && call.text === text);
    const call: Call = drawn ?? { text };
    if (drawn === undefined) calls.push(call);
    call.request = UNSHOWN;
    const others = next(e).then((result) => {
      // Its dialog may never be drawn, and a later call with the same input has its own.
      if (result.decision !== undefined && call.id === undefined)
        calls = calls.filter((other) => other !== call);
      return result;
    });
    // While a hook waits, Claude Code shows no dialog for a subagent that runs in the background.
    const canWait =
      inRex &&
      hasDialogs &&
      hearsDecisions &&
      e.agent_id === undefined &&
      !CHOICES.has(e.tool_name);
    if (!canWait) return others;
    // Claude Code 2.1.331 has no `open`, which throws here before there is a promise.
    const start = async () => $.process.open({ argv: ["rexume", "claude-permission"] });
    const child = start();
    const tell = (line: string) => {
      child.then(({ token }) => $.process.send({ token, text: `${line}\n` })).catch(() => {});
    };
    let isOver = false;
    const request: Request = {
      answered: false,
      show: (id) => {
        const refusal = refusals.get(id);
        if (!isOver) tell(refusal === undefined ? "shown" : `shown ${refusal}`);
      },
      end: (how) => {
        if (!isOver) tell(how);
        isOver = true;
      },
    };
    tell(JSON.stringify(e));
    call.request = request;
    if (call.id !== undefined) request.show(call.id);
    const answer = new Promise<Awaited<typeof others> | undefined>((resolve) => {
      const read = async () => {
        const { token } = await child;
        for (let out = ""; ; ) {
          const piece = await $.process.read({ token });
          if ("exit" in piece) return;
          if (piece.stream === "stdout" && "text" in piece) out += piece.text;
          if (!out.endsWith("\n") || isOver) continue;
          const result = JSON.parse(out);
          request.answered = true;
          resolve(result);
        }
      };
      // The user's refusal stops the reads, before Claude Code records the decision.
      read()
        .catch(() => {})
        .then(() => resolve(undefined));
    });
    const other = others.then((result) => {
      if (result.decision === undefined || request.answered) return answer;
      request.end("other");
      return result;
    });
    return (await Promise.race([other, answer])) ?? others;
  });
};

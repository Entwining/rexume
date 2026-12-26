// Written by `rexume install` and kept current by the rexume daemon; `rexume uninstall` removes it.
import { execFile } from "node:child_process";
import { appendFileSync, type FSWatcher, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionContext, TurnEndEvent } from "@earendil-works/pi-coding-agent";

const state = join(homedir(), ".local/state/rexume");

// Where rexume (`pi::inbox`) leaves each conversation's messages.
const inboxRoot = join(state, "inbox");

// Where the task's owner asks to cancel a turn (`Runtime::control_dir`).
const controlRoot = join(state, "pi", "control");

// Pi retries a failed request, or compacts and goes on, after it recorded the error, and only
// `agent_settled` says that nothing follows. These entries tell `pi::Parser` which errors to wait on.
const unsettled = "rexume-unsettled";
const settled = "rexume-settled";

const since = (version: string) => import("@earendil-works/pi-coding-agent").then(
  ({ VERSION }) => VERSION.localeCompare(version, undefined, { numeric: true }) >= 0,
  () => false,
);
// Without `agent_settled` a marked error would never end its turn.
const canSettle = since("0.80.4");
const canSteer = since("0.87.0");

// Like `pi::Parser`, skip notices appended between tool calls when finding the turn to cancel.
function openTurn({ sessionManager }: ExtensionContext): string | undefined {
  const branch = sessionManager.getBranch();
  let ended = false;
  for (const [i, entry] of [...branch.entries()].reverse()) {
    if (entry.type === "custom" && entry.customType === settled) ended = true;
    if (entry.type === "custom_message" && entry.customType === "rexume" && entry.details !== "steer") return entry.id;
    if (entry.type !== "message") continue;
    if (entry.message.role === "user") return entry.id;
    if (entry.message.role !== "assistant") continue;
    if (["stop", "aborted"].includes(entry.message.stopReason)) return undefined;
    const before = branch[i - 1];
    if (entry.message.stopReason === "error" && (ended || before?.type !== "custom" || before.customType !== unsettled)) return undefined;
  }
}

// `pi::killed_at` reads the signals' ends here. An entry in Pi's session file would become the
// branch Pi opens the session on next, even from a process that only had it open, and would move the
// file's modification time, by which `pi --continue` picks a session. The markers above risk
// neither: only the process running a turn writes them, inside that turn, beside the entries Pi
// itself appends. Pi takes the ID of a session file it opens from the file, so it may hold a `/`.
const exitsOf = (id: string) => join(state, "pi", `${id.replaceAll("/", "_")}.jsonl`);

function recordLength(file: string | undefined): number | undefined {
  if (file === undefined) return 0;
  try {
    return statSync(file, { throwIfNoEntry: false })?.size ?? 0;
  } catch {
    return undefined;
  }
}

// Pi ends on SIGTERM and SIGHUP as on `/quit` and tells extensions of a quit either way, so the
// extension notes the signal and records it: a shutdown or logout ends Pi before the Rex server stops.
const signals = ["SIGTERM", "SIGHUP"] as const;

// Pi heads a custom message with its type, `[rexume]`, so the chat leaves out the token that opens
// each message; the session file and the model keep it.
const leadingToken = /^\[rexume [^\]\s]+\] /;

export default function (pi: ExtensionAPI) {
  pi.registerMarkdownTransformer((markdown) => markdown.replace(leadingToken, ""), { messageTypes: ["custom"] });
  // Outside a Rex pane nothing reports the session, so no task or restore would read what follows.
  if (!process.env.REX_BLOCK) return;
  let watcher: FSWatcher | undefined;
  let signalled: NodeJS.Signals | undefined;
  let unwatchControls: (() => void) | undefined;
  let cancelling: Done | undefined;
  // Rexume's messages that Pi has yet to start. A person's are not counted.
  const queued = new Set<string>();
  let pending: { drain: DrainInbox; off: () => void } | undefined;
  // This process marked an error of the running turn and has yet to say that it settled.
  let marked = false;
  // The pane's terminal went away, which Pi may notice before the hangup that comes with it, and
  // then ends as on `/quit` with no signal to note.
  let terminalLost = false;
  const noteLost = () => {
    terminalLost = true;
  };

  // Esc clears Pi's queue. Claim a notice only when Pi can append it with the tool results,
  // or once the run settles. Pi builds a context preview for every turn with a turn_end handler.
  const takeNotices: DrainInbox = (append) => {
    const next = pending;
    pending = undefined;
    next?.off();
    if (!signalled && !terminalLost) next?.drain(append);
  };

  // Pi settles a run before shutting down or switching sessions. Manual compaction
  // has no run to settle. Let Pi finish the transition before the inbox checks isIdle.
  const whenIdle = () => {
    if (pending) setImmediate(() => takeNotices());
  };
  pi.on("session_compact", whenIdle);
  pi.on("session_compact_failed", whenIdle);

  const notice = (content: string) => ({ customType: "rexume", content, display: true, details: "steer" });
  const afterTools = ({ entries, toolResults }: TurnEndEvent, ctx: ExtensionContext) => {
    if (!toolResults.length || ctx.signal?.aborted) return;
    const next = [...entries];
    takeNotices((text) => next.push({ type: "custom_message", ...notice(text) }));
    return { entries: next };
  };

  const watchControl = (ctx: ExtensionContext) => {
    unwatchControls?.();
    unwatchControls = undefined;
    cancelling = undefined;
    if (ctx.mode !== "tui") return;
    const dir = join(controlRoot, ctx.sessionManager.getSessionId().replaceAll("/", "_"));
    unwatchControls = watchControls(
      dir,
      (intent, atStart) => {
        // Pi takes only cancels: it shows dialogs of other extensions, none of which reports them.
        if (intent.kind !== "cancel") return;
        if (ctx.isIdle() || openTurn(ctx) !== intent.ref) {
          return refuseControl(dir, intent, atStart ? "turn_cut_off" : "not_running");
        }
        // Pi's abort drops the messages it holds queued.
        if (queued.size > 0) return refuseControl(dir, intent, "queued_prompt");
        cancelling = claimControl(dir, intent.op, "owner");
        if (cancelling) ctx.abort();
      },
      (message) => ctx.hasUI && ctx.ui.notify(`rexume ${message}`, "warning"),
    );
  };

  pi.on("agent_end", ({ messages }) => {
    const answer = messages.findLast((m) => m.role === "assistant");
    const done = cancelling;
    cancelling = undefined;
    done?.(!answer || ["aborted", "error"].includes(answer.stopReason) ? "cancelled" : "completed");
  });
  pi.on("message_start", ({ message }) => {
    if (message.role === "custom" && message.customType === "rexume") queued.delete(String(message.content));
  });
  // Pi tells extensions of a message before it records it, so the marker lands before the error.
  pi.on("message_end", async ({ message }, ctx) => {
    if (message.role !== "assistant") return;
    if (message.stopReason !== "error") marked = false;
    // Only a pane's TUI has turns Rexume reads from the session file.
    else if (ctx.mode === "tui" && (await canSettle)) {
      pi.appendEntry(unsettled);
      marked = true;
    }
  });
  pi.on("agent_settled", ({ aborted }) => {
    // Nothing Pi still holds runs after it settled.
    queued.clear();
    // An abort by the pane's end leaves the turn open, so that a restore goes on with it.
    if (marked && !signalled && !terminalLost) pi.appendEntry(settled, { aborted });
    marked = false;
    // A cancel that stopped the backoff before a retry is followed by no `agent_end`.
    const done = cancelling;
    cancelling = undefined;
    done?.("cancelled");
    whenIdle();
  });
  // Pi's own handlers, registered before any session starts, end Pi; this one only notes the signal.
  const note = (signal: NodeJS.Signals) => {
    signalled = signal;
  };

  pi.on("session_start", async (_event, ctx) => {
    const id = ctx.sessionManager.getSessionId();
    const steers = ctx.mode === "tui" && (await canSteer);
    // `rexume report` records the session only when the program above it is the pane's foreground
    // program, so it runs as Pi's child.
    const report = execFile("rexume", ["report", "pi"], { timeout: 5000 }, (error) => {
      if (error && ctx.hasUI) ctx.ui.notify(`rexume could not record this session: ${error.message}`, "warning");
    });
    // An unhandled stream error, as when the report ends without reading its input, would end Pi;
    // the exit status above is the outcome.
    report.stdin?.on("error", () => {});
    const file = ctx.sessionManager.getSessionFile();
    report.stdin?.end(
      JSON.stringify({
        session_id: id,
        session_file: file,
        // Measured before Pi sends a prompt, since the report runs while the session goes on;
        // `undefined` leaves the measurement, and its error, to the report.
        session_file_size: recordLength(file),
        mode: ctx.mode,
        // Pi replaces its process title, which on macOS leaves the kernel none of these.
        argv: process.argv.slice(2),
        provider: ctx.model?.provider,
        model: ctx.model?.id,
        thinking: ctx.thinkingLevel,
        controls: ctx.mode === "tui" ? ["cancel"] : undefined,
        steers,
      }),
    );

    watcher?.close();
    watcher = undefined;
    watchControl(ctx);
    for (const signal of signals) process.off(signal, note);
    for (const stream of [process.stdin, process.stdout]) stream.off("error", noteLost);
    if (ctx.mode === "tui") {
      for (const signal of signals) process.on(signal, note);
      // Ahead of Pi's own listener, which can end the session within the event. Its handling stays.
      for (const stream of [process.stdin, process.stdout]) stream.prependListener("error", noteLost);
    }
    if (ctx.mode !== "tui") return;
    const inbox = join(inboxRoot, id.replaceAll("/", "_"));
    watcher = deliverInbox(
      inbox,
      queued,
      (text) => pi.sendMessage({ customType: "rexume", content: text, display: true }, { triggerTurn: true, deliverAs: "followUp" }),
      (message) => ctx.hasUI && ctx.ui.notify(`rexume ${message}`, "warning"),
      {
        defer(drain) {
          if (!steers || ctx.isIdle()) return false;
          pending ??= { drain, off: pi.on("turn_end", afterTools) };
          return true;
        },
        // A new turn here would displace the continuation of the interrupted one.
        resume: (text) => pi.sendMessage(notice(text), { triggerTurn: false }),
      },
    );
  });

  pi.on("session_shutdown", (event, ctx) => {
    pending?.off();
    pending = undefined;
    watcher?.close();
    watcher = undefined;
    unwatchControls?.();
    unwatchControls = undefined;
    for (const signal of signals) process.off(signal, note);
    // One write per line to a file opened for appending, so rexume reads each line whole or not yet.
    // Another Pi may have the same session open, so the line names this process.
    // A terminal gone before its hangup arrived is that hangup.
    const signal = signalled ?? (terminalLost ? "SIGHUP" : undefined);
    if (event.reason === "quit" && signal) {
      const line = { pid: process.pid, signal, at: Date.now() };
      appendFileSync(exitsOf(ctx.sessionManager.getSessionId()), `${JSON.stringify(line)}\n`);
    }
  });
}

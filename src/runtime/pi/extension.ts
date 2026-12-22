// Written by `rexume install` and kept current by the rexume daemon; `rexume uninstall` removes it.
import { execFile } from "node:child_process";
import { appendFileSync, type FSWatcher, mkdirSync, readdirSync, readFileSync, renameSync, statSync, watch } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

const state = join(homedir(), ".local/state/rexume");

// rexume (`pi::inbox`) writes each message to a conversation's inbox as `<id>.json`, and reads
// `<id>.accepted` as the receipt that Pi holds it.
const inboxRoot = join(state, "inbox");

// Where the task's owner asks to cancel a turn (`Runtime::control_dir`).
const controlRoot = join(state, "pi", "control");

// Pi retries a failed request, or compacts and goes on, after it recorded the error, and only
// `agent_settled` says that nothing follows. These entries tell `pi::Parser` which errors to wait on.
const unsettled = "rexume-unsettled";
const settled = "rexume-settled";

// Pi has had `agent_settled` since 0.80.4; on an older one a marked error would never end its turn.
const canSettle = import("@earendil-works/pi-coding-agent").then(
  ({ VERSION }) => VERSION.localeCompare("0.80.4", undefined, { numeric: true }) >= 0,
  () => false,
);

// The entry that opened the turn the session is in, by which `pi::Parser` names it: the last user or
// Rexume message, unless an answer after it ended the turn.
function openTurn({ sessionManager }: ExtensionContext): string | undefined {
  const branch = sessionManager.getBranch();
  let ended = false;
  for (const [i, entry] of [...branch.entries()].reverse()) {
    if (entry.type === "custom" && entry.customType === settled) ended = true;
    if (entry.type === "custom_message" && entry.customType === "rexume") return entry.id;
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
  let watcher: FSWatcher | undefined;
  let signalled: NodeJS.Signals | undefined;
  let unwatchControls: (() => void) | undefined;
  let cancelling: Done | undefined;
  // Rexume's messages that Pi has yet to start. A person's are not counted.
  const queued = new Set<string>();
  // This process marked an error of the running turn and has yet to say that it settled.
  let marked = false;
  // The pane's terminal went away, which Pi may notice before the hangup that comes with it, and
  // then ends as on `/quit` with no signal to note.
  let terminalLost = false;
  const noteLost = () => {
    terminalLost = true;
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
    else if (ctx.mode === "tui" && process.env.REX_BLOCK && (await canSettle)) {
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
  });
  // Pi's own handlers, registered before any session starts, end Pi; this one only notes the signal.
  const note = (signal: NodeJS.Signals) => {
    signalled = signal;
  };

  pi.on("session_start", (_event, ctx) => {
    const id = ctx.sessionManager.getSessionId();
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
      }),
    );

    watcher?.close();
    watcher = undefined;
    watchControl(ctx);
    for (const signal of signals) process.off(signal, note);
    for (const stream of [process.stdin, process.stdout]) stream.off("error", noteLost);
    // Outside a Rex pane nothing reports the session, so no restore would read its end.
    if (ctx.mode === "tui" && process.env.REX_BLOCK) {
      for (const signal of signals) process.on(signal, note);
      // Ahead of Pi's own listener, which can end the session within the event. Its handling stays.
      for (const stream of [process.stdin, process.stdout]) stream.prependListener("error", noteLost);
    }
    if (ctx.mode !== "tui") return;
    const inbox = join(inboxRoot, id.replaceAll("/", "_"));
    const drain = () => {
      let names: string[];
      try {
        names = readdirSync(inbox);
      } catch {
        return;
      }
      for (const name of names.filter((n) => n.endsWith(".json"))) {
        const pending = join(inbox, name);
        const accepted = pending.replace(/\.json$/, ".accepted");
        try {
          const { text } = JSON.parse(readFileSync(pending, "utf8"));
          // Claiming the file before sending keeps a message from reaching Pi twice; a message Pi
          // refused goes back for the next change.
          renameSync(pending, accepted);
          queued.add(text);
          try {
            pi.sendMessage({ customType: "rexume", content: text, display: true }, { triggerTurn: true, deliverAs: "followUp" });
          } catch (error) {
            queued.delete(text);
            renameSync(accepted, pending);
            throw error;
          }
        } catch (error) {
          if (ctx.hasUI) ctx.ui.notify(`rexume could not deliver message ${name}: ${error}`, "warning");
        }
      }
    };
    try {
      mkdirSync(inbox, { recursive: true, mode: 0o700 });
      // An `error` event nothing handles would end the process.
      watcher = watch(inbox, drain).on("error", (error) => {
        if (ctx.hasUI) ctx.ui.notify(`rexume stopped watching its inbox for messages: ${error}`, "warning");
      });
    } catch (error) {
      if (ctx.hasUI) ctx.ui.notify(`rexume cannot watch its inbox for messages: ${error}`, "warning");
      return;
    }
    drain();
  });

  pi.on("session_shutdown", (event, ctx) => {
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

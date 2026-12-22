// Written by `rexume install` and kept current by the rexume daemon; `rexume uninstall` removes it.
import { execFile } from "node:child_process";
import { appendFileSync, type FSWatcher, mkdirSync, readdirSync, readFileSync, renameSync, statSync, watch } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type {
  ExtensionAPI,
  ExtensionContext,
  MessageEndEvent,
  ToolApprovalRequestedEvent,
  ToolApprovalResolvedEvent,
} from "@oh-my-pi/pi-coding-agent";

type Message = MessageEndEvent["message"];

const state = join(homedir(), ".local/state/rexume");

// rexume follows this record by byte offset, so it is only ever appended to. omp's session IDs are
// UUIDs, which name a file as they are.
const recordOf = (id: string) => join(state, "omp", `${id}.jsonl`);

// rexume (`omp::inbox`) writes each message to a conversation's inbox as `<id>.json`, and reads
// `<id>.accepted` as the receipt that omp holds it.
const inboxOf = (id: string) => join(state, "omp", "inbox", id.replaceAll("/", "_"));

// Where the task's owner asks to cancel a turn or answer an approval (`Runtime::control_dir`).
const controlOf = (id: string) => join(state, "omp", "control", id.replaceAll("/", "_"));

// An option's ID is the answer it stands for, a grant's as `grant:SCOPE` or `grant-always:SCOPE`.
function options({ session, grants = [] }: ToolApprovalRequestedEvent["prompt"]) {
  return [
    ...grants.flatMap((grant) => [
      { id: `grant:${grant.scope}`, name: grant.label, kind: "allow_always" },
      { id: `grant-always:${grant.scope}`, name: grant.alwaysLabel, kind: "allow_always" },
    ]),
    { id: "once", name: "Approve", kind: "allow_once" },
    ...(session ? [{ id: "session", name: session, kind: "allow_always" }] : []),
    { id: "deny", name: "Deny", kind: "reject_once" },
  ];
}

function answerOf(option: string) {
  const [, grant, always, scope] = option.match(/^(grant(-always)?):(folder|target)$/) ?? [];
  return grant ? { grant: scope as "folder" | "target", always: !!always } : (option as "once" | "session" | "deny");
}

const leadingToken = (text: string) => text.match(/^\[rexume [^\]\s]+\]/)?.[0];

function recordLength(file: string): number | undefined {
  try {
    return statSync(file, { throwIfNoEntry: false })?.size ?? 0;
  } catch {
    return undefined;
  }
}

export default function (omp: ExtensionAPI) {
  if (!process.env.REX_BLOCK) return;
  let watcher: FSWatcher | undefined;
  let unwatchControls: (() => void) | undefined;
  // The turn that runs, under an ID of the extension's own: omp's retries, compactions, and
  // recoveries start further runs of the same turn.
  let turn: string | undefined;
  let cancelling: Done | undefined;
  // Rexume's messages that omp has yet to start. A person's are not counted.
  const queued = new Set<string>();
  // The arguments of the running turn's tool calls, by call ID.
  const calls = new Map<string, unknown>();
  // The approvals omp waits on, oldest first. The owner is shown the oldest, under an ID of
  // Rexume's own, and `answer` once the owner's answer is claimed.
  let approvals: ToolApprovalRequestedEvent[] = [];
  let shown: { approvalId: string; id: string; cancelled?: boolean; answer?: { option: string; done: Done } } | undefined;
  // omp also binds this extension to each subagent session it runs in its process.
  const own = (ctx: ExtensionContext) => ctx.agent?.kind === "main";

  // One write per line to a file opened for appending, so rexume reads each line whole or not yet.
  const append = (ctx: ExtensionContext, line: object) => {
    try {
      appendFileSync(recordOf(ctx.sessionManager.getSessionId()), `${JSON.stringify(line)}\n`);
      return true;
    } catch (error) {
      if (ctx.hasUI) ctx.ui.notify(`rexume could not record this turn: ${error}`, "warning");
      return false;
    }
  };

  let reported: { id: string; file: string | undefined } | undefined;

  const present = (ctx: ExtensionContext) => {
    const [request] = approvals;
    if (shown || !request) return;
    const id = Bun.randomUUIDv7();
    const { prompt, toolCallId } = request;
    const args = calls.get(toolCallId);
    const recorded = append(ctx, {
      event: "permission",
      ...permissionRequest({
        id,
        title: prompt.compact.split("\n")[0],
        preview: prompt.shellCommand ?? (args === undefined ? prompt.compact : JSON.stringify(args)),
        answerable: request.answerable,
        options: options(prompt),
      }),
    });
    // Only a request the record holds can be answered or end there.
    if (recorded) shown = { approvalId: request.approvalId, id };
  };

  // Records how the shown approval ended. omp's own dialog asks no extension first, so a person's
  // choice is learned here, and claimed for the pane unless the owner's answer or a cancel was
  // claimed before it.
  const resolved = (ctx: ExtensionContext, request: ToolApprovalRequestedEvent, { approved, by }: ToolApprovalResolvedEvent) => {
    if (!shown) return;
    const { id, answer, cancelled } = shown;
    const end = (fields: object) => append(ctx, { event: "permission_end", id, ...fields });
    if (answer && by === "extension" && approved === (answer.option !== "deny")) {
      end({ outcome: "selected", option: answer.option, by: "owner" });
      answer.done("selected");
      return;
    }
    const aborted = request.signal?.aborted === true;
    const source = cancelled ? "cancel" : by === "extension" ? "agent" : "pane";
    // omp says only whether a choice approved, not which of the approving choices it was.
    const once = request.prompt.session || request.prompt.grants ? undefined : "once";
    const option = aborted ? undefined : approved ? once : "deny";
    if (!answer && !cancelled) claimControl(controlOf(ctx.sessionManager.getSessionId()), `answer-${id}`, source, option);
    end({ outcome: aborted ? "cancelled" : "selected", option, by: source });
    // omp discards an answer given while the call's turn is aborted, though it took it.
    answer?.done("closed", "not_pending");
  };

  const control = (ctx: ExtensionContext, dir: string, intent: Intent, atStart: boolean) => {
    if (intent.kind === "cancel") {
      if (intent.ref !== turn) return refuseControl(dir, intent, atStart ? "turn_cut_off" : "not_running");
      // omp holds a queued message back through an abort, and runs it inside a later message's turn.
      // It reports nothing for a queued message it drops, as on `/rewind`.
      if (queued.size > 0 && ctx.hasPendingMessages()) return refuseControl(dir, intent, "queued_prompt");
      cancelling = claimControl(dir, intent.op, "owner");
      if (!cancelling) return;
      try {
        if (shown && !shown.answer && claimControl(dir, `answer-${shown.id}`, "cancel")) shown.cancelled = true;
      } finally {
        ctx.abort();
      }
      return;
    }
    if (shown?.id !== intent.ref) return refuseControl(dir, intent, "not_pending");
    const request = ctx.getPendingToolApprovals().find((pending) => pending.approvalId === shown?.approvalId);
    // A choice in the pane closed it, and its resolution, still on the way, claims for the pane.
    if (!request) return;
    const done = claimControl(dir, intent.op, "owner", intent.option);
    if (!done) return;
    shown.answer = { option: intent.option ?? "", done };
    if (!ctx.resolveToolApproval(request.approvalId, answerOf(shown.answer.option))) done("closed", "not_pending");
  };

  const watchControl = (ctx: ExtensionContext) => {
    unwatchControls?.();
    unwatchControls = undefined;
    if (ctx.mode !== "tui") return;
    const dir = controlOf(ctx.sessionManager.getSessionId());
    unwatchControls = watchControls(
      dir,
      (intent, atStart) => control(ctx, dir, intent, atStart),
      (message) => ctx.hasUI && ctx.ui.notify(`rexume ${message}`, "warning"),
    );
  };

  // `rexume report` records the session only when the program above it is the pane's foreground
  // program, so it runs as omp's child.
  const report = (ctx: ExtensionContext) => {
    const id = ctx.sessionManager.getSessionId();
    reported = { id, file: ctx.sessionManager.getSessionFile() };
    const child = execFile("rexume", ["report", "omp"], { timeout: 5000 }, (error) => {
      if (error && ctx.hasUI) ctx.ui.notify(`rexume could not record this session: ${error.message}`, "warning");
    });
    // An unhandled stream error, as when the report ends without reading its input, would end omp;
    // the exit status above is the outcome.
    child.stdin?.on("error", () => {});
    child.stdin?.end(
      JSON.stringify({
        session_id: id,
        session_file: reported.file,
        // Measured before the extension's next line, since the report runs while the session goes
        // on; `undefined` leaves the measurement, and its error, to the report.
        record_length: recordLength(recordOf(id)),
        mode: ctx.mode,
        controls: ctx.mode === "tui" ? ["cancel", "answer"] : undefined,
      }),
    );
  };

  const watchInbox = (ctx: ExtensionContext) => {
    watcher?.close();
    watcher = undefined;
    if (ctx.mode !== "tui") return;
    const inbox = inboxOf(ctx.sessionManager.getSessionId());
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
          // Claiming the file before sending keeps a message from reaching omp twice; a message
          // omp refused goes back for the next change.
          renameSync(pending, accepted);
          queued.add(text);
          try {
            omp.sendMessage({ customType: "rexume", content: text, display: true }, { triggerTurn: true, deliverAs: "followUp" });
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
  };

  const started = (_event: unknown, ctx: ExtensionContext) => {
    if (!own(ctx)) return;
    turn = cancelling = shown = undefined;
    approvals = [];
    queued.clear();
    try {
      mkdirSync(join(state, "omp"), { recursive: true, mode: 0o700 });
    } catch {}
    report(ctx);
    append(ctx, { event: "session" });
    watchInbox(ctx);
    watchControl(ctx);
  };

  // omp moves a session to another file on `/move`, and to another ID and file when another
  // process holds its file or the file changed under it, and tells extensions neither.
  const follow = (ctx: ExtensionContext) => {
    if (ctx.sessionManager.getSessionId() !== reported?.id) {
      report(ctx);
      watchInbox(ctx);
      watchControl(ctx);
    } else if (ctx.sessionManager.getSessionFile() !== reported?.file) {
      report(ctx);
    }
  };

  // omp starts a session once per process; `/new`, `/resume`, and forks switch to another, and a
  // branch moves to a new session file.
  omp.on("session_start", started);
  omp.on("session_switch", started);
  omp.on("session_branch", started);

  omp.on("session_shutdown", () => {
    watcher?.close();
    watcher = undefined;
    unwatchControls?.();
    unwatchControls = undefined;
  });

  omp.on("tool_approval_requested", (event, ctx) => {
    if (!own(ctx)) return;
    follow(ctx);
    approvals.push(event);
    present(ctx);
  });

  omp.on("tool_approval_resolved", (event, ctx) => {
    if (!own(ctx)) return;
    const at = approvals.findIndex((pending) => pending.approvalId === event.approvalId);
    if (at < 0) return;
    const [request] = approvals.splice(at, 1);
    if (shown?.approvalId !== request.approvalId) return;
    try {
      resolved(ctx, request, event);
    } finally {
      shown = undefined;
      present(ctx);
    }
  });

  omp.on("agent_start", (_event, ctx) => {
    if (!own(ctx)) return;
    follow(ctx);
    turn ??= Bun.randomUUIDv7();
    append(ctx, { event: "start", turn });
  });

  omp.on("message_end", ({ message }, ctx) => {
    if (!own(ctx)) return;
    follow(ctx);
    if (message.role === "assistant") {
      for (const part of message.content) if (part.type === "toolCall") calls.set(part.id, part.arguments);
    }
    // omp marks the user messages it adds itself as `synthetic`.
    if (message.role === "user" && !message.synthetic) {
      const text = typeof message.content === "string" ? message.content : message.content[0]?.type === "text" ? message.content[0].text : "";
      append(ctx, { event: "prompt", token: leadingToken(text) });
    }
    if (message.role === "custom" && message.customType === "rexume" && typeof message.content === "string") {
      queued.delete(message.content);
      append(ctx, { event: "received", token: leadingToken(message.content) });
    }
  });

  omp.on("agent_end", (event, ctx) => {
    if (!own(ctx)) return;
    follow(ctx);
    const answer = event.messages.findLast((m): m is Extract<Message, { role: "assistant" }> => m.role === "assistant");
    append(ctx, {
      event: "end",
      will_continue: event.willContinue === true,
      awaiting_async_work: event.awaitingAsyncWork === true,
      id: Bun.randomUUIDv7(),
      stop_reason: answer?.stopReason,
      answer: answer?.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n"),
      error: answer?.errorMessage,
    });
    if (event.willContinue === true && event.awaitingAsyncWork !== true) return;
    const done = cancelling;
    turn = cancelling = undefined;
    calls.clear();
    // An error here ends a turn whose retry the cancel stopped.
    done?.(!answer || ["aborted", "error"].includes(answer.stopReason) ? "cancelled" : "completed");
  });
}

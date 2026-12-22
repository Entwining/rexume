// Written by `rexume install` and kept current by the rexume daemon; `rexume uninstall` removes it.
import { execFile } from "node:child_process";
import { appendFileSync, type FSWatcher, mkdirSync, readdirSync, readFileSync, renameSync, statSync, watch } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { PermissionReply, PermissionRequest, SessionMessageInfo } from "@opencode/client";
import type { Plugin } from "@opencode/plugin/tui";
import { createEffect, createRoot } from "solid-js";

const state = join(homedir(), ".local/state/rexume/opencode");

// rexume follows this record by byte offset, so it is only ever appended to.
const recordOf = (id: string) => join(state, `${id}.jsonl`);

// rexume (`opencode::inbox`) writes each message to a conversation's inbox as `<id>.json`, and reads
// `<id>.accepted` as the receipt that OpenCode holds it.
const inboxOf = (id: string) => join(state, "inbox", id);

// Where the task's owner asks to cancel a turn or answer a permission (`Runtime::control_dir`).
const controlOf = (id: string) => join(state, "control", id);

// The most messages OpenCode lists at once.
const PAGE = 200;

// Each writes a message into a session or ends one; the stream drops events while disconnected, so
// every sync reads the session's messages instead.
const settling = [
  "session.inbox.delivered",
  "session.synthetic",
  "session.step.ended",
  "session.step.failed",
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
] as const;

// OpenCode ends on SIGTERM, and on SIGHUP, which it raises again as SIGTERM, when the terminal closes:
// a shutdown or logout ends the TUI before the Rex server stops.
const signals = ["SIGTERM", "SIGHUP"] as const;

const leadingToken = (text: string) => text.match(/^\[rexume [^\]\s]+\]/)?.[0];

function recordLength(file: string): number | undefined {
  try {
    return statSync(file, { throwIfNoEntry: false })?.size ?? 0;
  } catch {
    return undefined;
  }
}

// The turn the record's lines leave open, named as `opencode::Parser` names it: by the message that
// opened it.
function turnFold() {
  let open: { ref?: string } | undefined;
  let answered = false;
  return {
    feed(line: { type?: string; id?: string; finish?: string }) {
      if (line.type === "user" || line.type === "synthetic") {
        if (answered) open = undefined;
        answered = false;
        open ??= { ref: line.id };
      } else if (line.type === "assistant") {
        answered = !!line.finish && !["tool-calls", "length", "error"].includes(line.finish);
        open ??= {};
      } else if (line.type === "idle") {
        open = undefined;
        answered = false;
      }
    },
    ref: () => open?.ref,
  };
}

const decisions = [
  { id: "once", name: "Allow once", kind: "allow_once" },
  { id: "always", name: "Always allow", kind: "allow_always" },
  { id: "reject", name: "Reject", kind: "reject_once" },
];

// A session's permissions, those of its subagents included: the owner is shown the oldest, under an
// ID of Rexume's own, and the rest wait their turn. OpenCode's dialog asks no plugin first, so a
// person's choice is learned from its reply. `refresh` reads which permissions still wait.
function permissionsOf(
  ctx: Plugin.Context,
  id: string,
  append: (line: object) => void,
  refresh: () => Promise<void>,
  warn: (message: string) => void,
) {
  // `sent` is how OpenCode took the owner's reply, unset while unknown, and `reply` the first reply it
  // reported: it takes a second one that arrives while the first is still settling, which then does
  // not count.
  type Answer = { option: PermissionReply; done: Done; sent?: boolean; failed?: boolean };
  type Shown = { id: string; request: PermissionRequest; line: object; cancelled?: boolean; answer?: Answer; reply?: PermissionReply };
  const waiting: PermissionRequest[] = [];
  // The permissions that ended, which a listing taken before their end still holds.
  const ended = new Set<string>();
  let shown: Shown | undefined;
  // An ended permission may have settled others, which a listing has yet to show.
  let listing = false;

  // Bookkeeping that fails is lost, and what follows it still happens.
  const attempt = (write: () => void) => {
    try {
      write();
    } catch (error) {
      warn(`could not record a permission: ${error}`);
    }
  };

  const present = () => {
    const [request] = waiting;
    if (shown || listing || !request) return;
    const requestID = Bun.randomUUIDv7();
    const { source } = request;
    const message = source && ctx.data.session.message.get(request.sessionID, source.messageID);
    const call = message?.type === "assistant" ? message.content.find((part) => part.type === "tool" && part.id === source?.id) : undefined;
    const input = call?.type === "tool" && typeof call.state.input === "object" ? call.state.input : undefined;
    const line = permissionRequest({
      id: requestID,
      title: request.action,
      preview:
        typeof input?.command === "string" ? input.command : input ? JSON.stringify(input) : request.resources.join("\n"),
      options: decisions.filter((option) => option.id !== "always" || request.save?.length),
    });
    append(line);
    // Only a request the record holds can be answered or end there.
    shown = { id: requestID, request, line };
  };

  const end = (fields: { outcome?: string; option?: PermissionReply; by?: string }) => {
    const ended = shown?.id;
    waiting.shift();
    shown = undefined;
    // `always` and `reject` make OpenCode settle others that wait.
    listing = fields.option === "always" || fields.option === "reject";
    attempt(() => append({ type: "permission_end", id: ended, ...fields }));
    if (!listing) return present();
    refresh().finally(() => {
      listing = false;
      attempt(present);
    });
  };

  const settle = () => {
    const { answer, reply } = shown ?? {};
    if (!answer || !reply) return;
    // Whether the failed call reached OpenCode is unknown, so the owner's operation stays claimed,
    // and only a reply with another option is surely the pane's.
    if (answer.failed) return end({ outcome: "selected", option: reply, by: reply === answer.option ? undefined : "pane" });
    if (answer.sent === undefined) return;
    const counted = answer.sent && reply === answer.option;
    attempt(() => (counted ? answer.done("selected") : answer.done("closed", "not_pending")));
    end({ outcome: "selected", option: reply, by: counted ? "owner" : "pane" });
  };

  // A subagent runs beside the session's turns, whose end or interrupt leaves its permission waiting.
  const ofSubagent = () => shown && shown.request.sessionID !== id;

  return {
    // Written after each message, since rexume ends the request it read before a turn's start or end.
    repeated: (): object[] => (shown && ofSubagent() ? [shown.line] : []),
    asked(request: PermissionRequest) {
      if (ended.has(request.id) || waiting.some((other) => other.id === request.id)) return;
      waiting.push(request);
      present();
    },
    replied(requestID: string, reply: PermissionReply) {
      ended.add(requestID);
      if (shown?.request.id !== requestID) {
        const at = waiting.findIndex((request) => request.id === requestID);
        if (at >= 0) waiting.splice(at, 1);
        return;
      }
      if (shown.answer) {
        shown.reply ??= reply;
        settle();
        return;
      }
      const { id: request } = shown;
      attempt(() => claimControl(controlOf(id), `answer-${request}`, "pane", reply));
      end({ outcome: "selected", option: reply, by: "pane" });
    },
    ids: () => waiting.map((request) => request.id),
    // Drops what OpenCode no longer waits on of `known`, the permissions that waited when the
    // listing was asked for. An interruption removes a permission without a reply; one gone
    // otherwise, as while the event stream was disconnected, ended in a way not known here.
    keep(known: string[], pending: PermissionRequest[], interrupted?: "user" | "other") {
      for (const requestID of known) {
        if (!pending.some((request) => request.id === requestID)) ended.add(requestID);
      }
      for (let at = waiting.length - 1; at >= 0; at--) {
        if (ended.has(waiting[at].id) && waiting[at] !== shown?.request) waiting.splice(at, 1);
      }
      if (!shown || !ended.has(shown.request.id)) return;
      const source = shown.cancelled ? "cancel" : interrupted === "user" ? "pane" : interrupted && "agent";
      if (!source || shown.answer) return end({});
      const { id: request, cancelled } = shown;
      if (!cancelled) attempt(() => claimControl(controlOf(id), `answer-${request}`, source));
      end({ outcome: "cancelled", by: source });
    },
    cancel() {
      attempt(() => {
        if (shown && !ofSubagent() && !shown.answer && claimControl(controlOf(id), `answer-${shown.id}`, "cancel")) shown.cancelled = true;
      });
    },
    answer(intent: Intent) {
      if (shown?.id !== intent.ref) return refuseControl(controlOf(id), intent, "not_pending");
      if (shown.answer) return;
      const done = claimControl(controlOf(id), intent.op, "owner", intent.option);
      if (!done) return;
      const answer: Answer = { option: intent.option as PermissionReply, done };
      shown.answer = answer;
      const { sessionID, id: requestID } = shown.request;
      ctx.client.permission
        .reply({ sessionID, requestID, decision: answer.option })
        .then(
          () => {
            answer.sent = true;
            settle();
          },
          (error) => {
            // Any other failure leaves unknown whether OpenCode took the reply.
            if ((error as { _tag?: string })._tag !== "PermissionNotFoundError") {
              answer.failed = true;
              warn(`could not answer a permission: ${error}`);
            } else {
              answer.sent = false;
              attempt(() => answer.done("closed", "not_pending"));
            }
            settle();
          },
        )
        .catch((error) => warn(`could not record a permission: ${error}`));
    },
  };
}

// What `opencode::Parser` reads of a message; a type it does not read is left out.
function reduce(message: SessionMessageInfo): object | undefined {
  switch (message.type) {
    case "user":
      return { id: message.id, type: "user", received: leadingToken(message.text) };
    case "synthetic":
      return { id: message.id, type: "synthetic" };
    case "assistant":
      return {
        id: message.id,
        type: "assistant",
        finish: message.finish,
        error: message.error?.message,
        text: message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n"),
      };
    case "idle":
      return { id: message.id, type: "idle", outcome: message.outcome, error: message.error?.message };
  }
}

export default {
  id: "rexume",
  setup(ctx: Plugin.Context) {
    // Outside a Rex pane nothing reports the session, so nothing reads what the plugin would record.
    if (!process.env.REX_BLOCK) return;
    const warn = (message: string) => ctx.ui.toast.show({ variant: "warning", message: `rexume ${message}` });
    let disposed = false;

    // One write to a file opened for appending, so rexume reads the lines whole or not yet.
    const append = (id: string, ...lines: object[]) =>
      appendFileSync(recordOf(id), lines.map((line) => `${JSON.stringify(line)}\n`).join(""));

    // OpenCode's service runs a session's turns whether or not a TUI shows it, so the record copies
    // the session's messages from the service: on start, after a reconnect, and on each change.
    const mirror = (id: string) => {
      // `anchor` is the newest message copied, with the cursor that lists the messages after it;
      // `since` holds the messages copied after its line, which an interrupted copy wrote.
      let anchor: { id: string; at: number; cursor: string | null } | undefined;
      const since = new Set<string>();
      const turn = turnFold();
      // The request an earlier TUI left in the record, until the first listing.
      let left: string | undefined;
      // Rexume's messages that reached the record, and those this TUI submitted that have not, which
      // may still wait in OpenCode's queue behind the running turn.
      const started = new Set<string>();
      const submitted = new Set<string>();
      // The claim of a cancel whose interrupt was sent, until the turn's `idle` shows how it ended.
      let interrupting: Done | undefined;
      let text = "";
      try {
        text = readFileSync(recordOf(id), "utf8");
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
      }
      for (const raw of text.split("\n")) {
        let line;
        try {
          line = JSON.parse(raw);
        } catch {
          continue;
        }
        turn.feed(line);
        if (line.type === "user") started.add(line.id);
        if (line.type === "permission") left = line.id;
        else if (line.type === "permission_end" && line.id === left) left = undefined;
        if ("cursor" in line) {
          anchor = { id: line.anchor, at: line.at, cursor: line.cursor };
          since.clear();
        } else if (line.id) {
          since.add(line.id);
        }
      }
      // When this TUI started, or the session, if later; set by the session's first copy.
      let first: number | undefined;

      // Copies `messages`, newest first, and anchors the record at the newest one copied.
      const copy = (messages: SessionMessageInfo[], cursor: string | null) => {
        // An answer is copied once it completed or a later message the parser reads follows it, as
        // after a step a crash cut off, which is never completed; a shell command the user runs
        // meanwhile does not end it. Until then the record is anchored at the message before it.
        const [newest] = messages;
        const at = messages.findIndex((message) => reduce(message));
        const answer = messages[at];
        const ready = answer?.type === "assistant" && !answer.time.completed ? messages.slice(at + 1) : messages;
        for (const message of ready.toReversed()) {
          if (since.has(message.id)) continue;
          const line = reduce(message);
          if (line) {
            append(id, line, ...permissions.repeated());
            since.add(message.id);
            turn.feed(line);
            if (message.type === "user") {
              started.add(message.id);
              submitted.delete(message.id);
            } else if (message.type === "idle") {
              interrupting?.(message.outcome === "succeeded" ? "completed" : "cancelled");
              interrupting = undefined;
            }
          }
        }
        const [last] = ready;
        if (!last) return;
        anchor = { id: last.id, at: last.time.created, cursor: last === newest ? cursor : null };
        append(id, { cursor: anchor.cursor, anchor: last.id, at: last.time.created });
        since.clear();
      };

      const gone = async (message: string) => {
        try {
          await ctx.client.session.message.get({ sessionID: id, messageID: message });
          return false;
        } catch (error) {
          if ((error as { _tag?: string })._tag !== "MessageNotFoundError") throw error;
          return true;
        }
      };

      const pass = async () => {
        // Whether the anchor is still there: a committed revert deletes messages from its boundary
        // on, the anchor with them, after which its cursor lists nothing.
        let kept = false;
        if (anchor?.cursor) {
          const page = await ctx.client.message.list({ sessionID: id, cursor: anchor.cursor, limit: PAGE });
          if (disposed) return;
          // A full page may not reach the newest message, which the listing below starts from.
          if (page.data.length > 0 && page.data.length < PAGE) return copy(page.data, page.cursor.previous ?? null);
          kept = page.data.length > 0;
          if (!kept && !(await gone(anchor.id))) return;
        } else if (anchor) {
          kept = !(await gone(anchor.id));
        }
        if (disposed) return;
        // The listing below goes back from the newest message to the anchor while it is there, since
        // an answer's creation time is when its step started, before the messages added while it
        // waited for the model, such as a shell command. Otherwise it goes back to the messages
        // created before the deleted anchor, which came before the revert, or, on a session's first
        // copy, before this TUI started: the report measured the record before this copy, as the
        // record of a resumed conversation already holds it, and the history a fork copied from its
        // parent keeps its times.
        const bound = kept
          ? -Infinity
          : (anchor?.at ??
            (first ??= Math.max(performance.timeOrigin, (await ctx.client.session.get({ sessionID: id })).time.created)));
        let page = await ctx.client.message.list({ sessionID: id, order: "desc", limit: PAGE });
        const cursor = page.cursor.previous ?? null;
        const messages: SessionMessageInfo[] = [];
        for (;;) {
          if (disposed) return;
          const end = page.data.findIndex((message) => message.id === anchor?.id || message.time.created < bound);
          messages.push(...(end < 0 ? page.data : page.data.slice(0, end)));
          if (end >= 0 || page.data.length < PAGE || !page.cursor.next) break;
          page = await ctx.client.message.list({ sessionID: id, cursor: page.cursor.next, limit: PAGE });
        }
        copy(messages, cursor);
      };

      let running: Promise<void> | undefined;
      let again = false;
      // Resolves once a copy that started after this call is done.
      const sync = () => {
        if (running) {
          again = true;
          return running;
        }
        running = (async () => {
          do {
            again = false;
            await pass();
          } while (again && !disposed);
        })()
          .catch((error) => warn(`could not record session ${id}: ${error}`))
          .finally(() => {
            running = undefined;
          });
        return running;
      };

      const inbox = inboxOf(id);
      const sending = new Set<string>();
      // The cancels being carried out, while which no message is sent.
      const cancels = new Set<string>();
      try {
        for (const name of readdirSync(inbox)) {
          const message = `msg_${name.replace(/\.accepted$/, "")}`;
          if (name.endsWith(".accepted") && !started.has(message)) submitted.add(message);
        }
      } catch {}
      // Of those an earlier TUI left, only what OpenCode's queue still holds can start: the user may
      // have removed the rest. A queue that cannot be read leaves them all.
      const dropRemoved = async () => {
        const earlier = [...submitted];
        if (earlier.length === 0) return;
        const queued = new Set((await ctx.client.session.inbox.list({ sessionID: id })).map((item) => item.id));
        for (const message of earlier) if (!queued.has(message)) submitted.delete(message);
      };
      const rebuilt = dropRemoved().catch((error) => warn(`could not read the queue of session ${id}: ${error}`));
      // rexume sends to a pane's conversation, which stays the session the TUI showed last while it
      // shows its home screen, so a message waits until a TUI shows its session.
      const drain = () => {
        if (shown !== id || cancels.size > 0) return;
        let names: string[];
        try {
          names = readdirSync(inbox);
        } catch {
          return;
        }
        for (const name of names.filter((n) => n.endsWith(".json") && !sending.has(n))) {
          const pending = join(inbox, name);
          const message = name.replace(/\.json$/, "");
          sending.add(name);
          submitted.add(`msg_${message}`);
          (async () => {
            const { text } = JSON.parse(readFileSync(pending, "utf8"));
            // OpenCode admits a message ID once, so a message sent again after a failed rename, a
            // crash, or by another TUI is not taken twice. A queued message waits for the turn's end.
            await ctx.client.session.prompt({
              sessionID: id,
              id: `msg_${message}`,
              text,
              delivery: "queue",
            });
            renameSync(pending, join(inbox, `${message}.accepted`));
          })()
            .catch((error) => {
              submitted.delete(`msg_${message}`);
              warn(`could not deliver message ${name}: ${error}`);
            })
            .finally(() => sending.delete(name));
        }
      };
      let watcher: FSWatcher | undefined;
      try {
        mkdirSync(inbox, { recursive: true, mode: 0o700 });
        // An `error` event nothing handles would end the process.
        watcher = watch(inbox, drain).on("error", (error) => {
          warn(`stopped watching its inbox for messages: ${error}`);
        });
      } catch (error) {
        warn(`cannot watch its inbox for messages: ${error}`);
      }
      const control = controlOf(id);
      const permissions = permissionsOf(ctx, id, (line) => append(id, line), () => check(), warn);
      const reconcile = async (interrupted?: "user" | "other") => {
        const known = permissions.ids();
        const pending = [];
        for (const sessionID of ctx.data.session.family(id)) pending.push(...(await ctx.client.permission.list({ sessionID })));
        if (disposed) return;
        permissions.keep(known, pending, interrupted);
        for (const request of pending) permissions.asked(request);
        // A permission that waits was written under a new ID, in place of the one left.
        if (left && permissions.ids().length === 0) append(id, { type: "permission_end", id: left });
        left = undefined;
      };
      const check = (interrupted?: "user" | "other") =>
        reconcile(interrupted).catch((error) => warn(`could not read the permissions of session ${id}: ${error}`));

      // `session.interrupt` stops whatever turn runs, so a cancel is sent only while the named turn
      // runs with no message of Rexume's that could start the next one.
      const cancel = async (intent: Intent, atStart: boolean) => {
        if (cancels.has(intent.op)) return;
        cancels.add(intent.op);
        try {
          await sync();
          if (disposed) return;
          if (turn.ref() !== intent.ref || ctx.data.session.status(id) !== "running") {
            return refuseControl(control, intent, atStart ? "turn_cut_off" : "not_running");
          }
          if (submitted.size > 0) return refuseControl(control, intent, "queued_prompt");
          const done = claimControl(control, intent.op, "owner");
          if (!done) return;
          permissions.cancel();
          interrupting = done;
          const { interrupted } = await ctx.client.session.interrupt({ sessionID: id });
          if (!interrupted) {
            interrupting = undefined;
            done("closed", "not_running");
          }
        } finally {
          cancels.delete(intent.op);
          drain();
        }
      };

      let unwatch = () => {};
      const resume = () => {
        sync();
        drain();
      };
      resume();
      // The permissions that wait and the queue are read first, so that a control asked for before
      // finds them.
      Promise.all([check(), rebuilt]).then(() => {
        if (disposed) return;
        unwatch = watchControls(
          control,
          (intent, atStart) => {
            if (intent.kind === "answer") return permissions.answer(intent);
            cancel(intent, atStart).catch((error) => warn(`could not cancel the turn of session ${id}: ${error}`));
          },
          warn,
        );
      });
      return {
        sync,
        drain,
        resume,
        permissions,
        // A prompt the user removed from the queue never starts.
        removed: (message: string) => void submitted.delete(message),
        check,
        close: () => {
          watcher?.close();
          unwatch();
        },
      };
    };

    const mirrors = new Map<string, ReturnType<typeof mirror>>();
    let reported: string | undefined;
    let shown: string | undefined;

    // `rexume report` records the session only when the program above it is the pane's foreground
    // program, so it runs as the TUI's child. Reports run one at a time, so that the session shown
    // last is the one recorded last.
    let reporting = Promise.resolve();
    const report = (id: string) => {
      // Measured before the plugin's next line, since the report runs while the session goes on;
      // `undefined` leaves the measurement, and its error, to the report.
      const input = JSON.stringify({ session_id: id, record_length: recordLength(recordOf(id)), controls: ["cancel", "answer"] });
      reporting = reporting.then(() => new Promise<void>((done) => send(input, done)));
    };
    const send = (input: string, done: () => void) => {
      const child = execFile("rexume", ["report", "opencode"], { timeout: 5000 }, (error) => {
        if (error) warn(`could not record this session: ${error.message}`);
        done();
      });
      // An unhandled stream error, as when the report ends without reading its input, would end the
      // TUI; the exit status above is the outcome.
      child.stdin?.on("error", () => {});
      child.stdin?.end(input);
    };

    try {
      mkdirSync(state, { recursive: true, mode: 0o700 });
    } catch {}

    // The pane's conversation is the session the TUI shows; a subagent's session, which opens in the
    // same view, belongs to its parent's. A session shown earlier keeps its record, since OpenCode
    // runs it on.
    const disposeRoot = createRoot((dispose) => {
      createEffect(() => {
        const route = ctx.ui.router.current();
        const id = route.type === "session" ? ctx.data.session.root(route.sessionID) : undefined;
        shown = id;
        if (!id) return;
        if (id !== reported) {
          reported = id;
          report(id);
        }
        const shownBefore = mirrors.get(id);
        if (shownBefore) shownBefore.drain();
        else mirrors.set(id, mirror(id));
      });
      return dispose;
    });

    // OpenCode calls these listeners in the update that draws its own dialog, so an exception leaving
    // one would hide the dialog.
    const on: typeof ctx.data.on = (type, handler) =>
      ctx.data.on(type, (event) => {
        try {
          handler(event);
        } catch (error) {
          warn(`could not handle ${type}: ${error}`);
        }
      });
    const offs = settling.map((type) => on(type, (event) => mirrors.get(event.data.sessionID)?.sync()));
    offs.push(
      on("server.connected", () =>
        mirrors.forEach((m) => {
          m.resume();
          m.check();
        }),
      ),
      on("session.inbox.cancelled", ({ data }) => mirrors.get(data.sessionID)?.removed(data.inboxID)),
      on("permission.asked", ({ data }) => mirrors.get(ctx.data.session.root(data.sessionID))?.permissions.asked(data)),
      on("permission.replied", ({ data }) =>
        mirrors.get(ctx.data.session.root(data.sessionID))?.permissions.replied(data.requestID, data.reply),
      ),
      on("session.execution.interrupted", ({ data }) =>
        mirrors.get(ctx.data.session.root(data.sessionID))?.check(data.reason === "user" ? "user" : "other"),
      ),
    );

    // Another TUI may have the same session open, so the line names this process.
    let signalled = false;
    const note = (signal: NodeJS.Signals) => {
      if (signalled || !reported) return;
      signalled = true;
      append(reported, { pid: process.pid, signal, at: Date.now() });
    };
    for (const signal of signals) process.on(signal, note);

    return () => {
      disposed = true;
      disposeRoot();
      for (const off of offs) off();
      for (const signal of signals) process.off(signal, note);
      mirrors.forEach((m) => m.close());
    };
  },
};


// What follows is `src/runtime/control.ts`, which every extension and plugin that takes controls ends
// with: the integration's side of a conversation's control directory (`src/runtime/control.rs`).
import * as controlFs from "node:fs";
import * as controlPath from "node:path";

/** An operation the task's owner asked for that nothing has claimed. */
type Intent = { op: string; kind: "answer" | "cancel"; ref: string; option?: string };

/** Writes how the claimed operation ended. */
type Done = (outcome: "selected" | "cancelled" | "completed" | "closed", reason?: string) => void;

// Gives the name to a whole, synced file, or returns false when another writer has it.
function publishControl(dir: string, name: string, content: object): boolean {
  const synced = (path: string, flags: string, data?: string) => {
    const file = controlFs.openSync(path, flags, 0o600);
    try {
      if (data !== undefined) controlFs.writeFileSync(file, data);
      controlFs.fsyncSync(file);
    } finally {
      controlFs.closeSync(file);
    }
  };
  controlFs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const temporary = controlPath.join(dir, `.${process.pid}.${name}`);
  synced(temporary, "w", JSON.stringify(content));
  try {
    controlFs.linkSync(temporary, controlPath.join(dir, name));
    return true;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
    return false;
  } finally {
    controlFs.unlinkSync(temporary);
    synced(dir, "r");
  }
}

// Undefined when another claim was first: the caller then sends nothing and writes nothing. `option`
// is the one the intent names for the owner, and the one the person chose for the pane.
function claimControl(dir: string, op: string, source: "owner" | "pane" | "cancel" | "agent", option?: string): Done | undefined {
  if (!publishControl(dir, `${op}.claim`, { source, option, pid: process.pid, at: Date.now() })) return undefined;
  return (outcome, reason) => {
    publishControl(dir, `${op}.done`, { outcome, reason });
  };
}

// Settles an operation there is nothing to do about.
function refuseControl(dir: string, intent: Intent, reason: string): void {
  claimControl(dir, intent.op, "owner", intent.option)?.("closed", reason);
}

// Calls `handle` for each unclaimed intent, now and on each change to the directory, until the
// returned function is called. `handle` claims the intent or leaves it for a later change. `atStart`
// marks the intents that were there before this watch.
function watchControls(dir: string, handle: (intent: Intent, atStart: boolean) => void, warn: (message: string) => void): () => void {
  const scan = (atStart: boolean) => {
    try {
      const names = controlFs.readdirSync(dir);
      for (const name of names) {
        const [, op, kind, ref] = name.match(/^((answer|cancel)-([^.].*))\.intent$/) ?? [];
        if (!op || names.includes(`${op}.claim`)) continue;
        const { option } = JSON.parse(controlFs.readFileSync(controlPath.join(dir, name), "utf8"));
        handle({ op, kind: kind as Intent["kind"], ref, option }, atStart);
      }
    } catch (error) {
      warn(`could not act on a control: ${error}`);
    }
  };
  try {
    controlFs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    // An `error` event nothing handles would end the process.
    const watcher = controlFs
      .watch(dir, () => scan(false))
      .on("error", (error) => warn(`stopped watching its control directory: ${error}`));
    scan(true);
    return () => watcher.close();
  } catch (error) {
    warn(`cannot watch its control directory: ${error}`);
    return () => {};
  }
}

// At most `bytes` bytes of `text`, cut at a character boundary.
function bounded(text: string, bytes: number): string {
  const encoded = new TextEncoder().encode(text);
  if (encoded.length <= bytes) return text;
  return new TextDecoder().decode(encoded.subarray(0, bytes), { stream: true });
}

// The record line's keys for a permission request, within the bounds `src/store/schema.sql` gives at
// `blocked_episode.input_request`. Option IDs are the integration's own and short.
function permissionRequest(request: {
  id: string;
  title: string;
  preview: string;
  answerable?: boolean;
  options: { id: string; name: string; kind: string }[];
}): object {
  const preview = bounded(request.preview, 4096);
  return {
    type: "permission",
    id: request.id,
    title: bounded(request.title, 256),
    input_preview: preview,
    truncated: preview === request.preview ? undefined : true,
    answerable: request.answerable === false ? false : undefined,
    options: request.options.map((option) => ({ ...option, name: bounded(option.name, 128) })),
  };
}

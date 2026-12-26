// What follows is `src/runtime/inbox.ts`, which the Pi and omp extensions end with. rexume writes
// each message to a conversation's inbox as `<id>.json`, and reads `<id>.accepted` as the receipt
// that the agent holds it.
import * as inboxFs from "node:fs";
import * as inboxPath from "node:path";

// Hands the inbox's messages to `send`, now and at each change, each in `queued` from before that
// until the caller takes it out. Undefined when the inbox cannot be watched, after `warn` said so.
function deliverInbox(inbox: string, queued: Set<string>, send: (text: string, steer: boolean) => void, warn: (problem: string) => void): inboxFs.FSWatcher | undefined {
  const drain = () => {
    let names: string[];
    try {
      names = inboxFs.readdirSync(inbox);
    } catch {
      return;
    }
    for (const name of names.filter((n) => n.endsWith(".json"))) {
      const pending = inboxPath.join(inbox, name);
      const accepted = pending.replace(/\.json$/, ".accepted");
      try {
        const { text, steer = false } = JSON.parse(inboxFs.readFileSync(pending, "utf8"));
        // Claiming the file before sending keeps a message from reaching the agent twice; a
        // message it refused goes back for the next change.
        inboxFs.renameSync(pending, accepted);
        queued.add(text);
        try {
          send(text, steer);
        } catch (error) {
          queued.delete(text);
          inboxFs.renameSync(accepted, pending);
          throw error;
        }
      } catch (error) {
        warn(`could not deliver message ${name}: ${error}`);
      }
    }
  };
  let watcher: inboxFs.FSWatcher;
  try {
    inboxFs.mkdirSync(inbox, { recursive: true, mode: 0o700 });
    // An `error` event nothing handles would end the process.
    watcher = inboxFs.watch(inbox, drain).on("error", (error) => warn(`stopped watching its inbox for messages: ${error}`));
  } catch (error) {
    warn(`cannot watch its inbox for messages: ${error}`);
    return undefined;
  }
  drain();
  return watcher;
}

// The owner's side of a harness: the test stages each intent with `rexume`'s own writer, and the
// harness moves it into the control directory when the integration is ready for it.
import { existsSync, renameSync } from "node:fs";
import { join } from "node:path";
import { setTimeout } from "node:timers/promises";

// An integration that left a watch open would keep the harness running.
globalThis.setTimeout(() => {
  console.error("the harness did not end");
  process.exit(3);
}, 20000).unref();

export async function until(what, done) {
  for (let tries = 0; !done(); tries++) {
    if (tries > 2000) throw new Error(`never saw ${what}`);
    await setTimeout(5);
  }
}

export function owner(staged, dir) {
  const published = (op, file) => until(`${op}.${file}`, () => existsSync(join(dir, `${op}.${file}`)));
  // On macOS a file that arrives just after `fs.watch` returns is never reported.
  let watching;
  const ask = async (op, file = "done") => {
    await (watching ??= setTimeout(100));
    renameSync(join(staged, `${op}.intent`), join(dir, `${op}.intent`));
    await published(op, file);
  };
  return { ask, published };
}

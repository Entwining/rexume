use anyhow::Result;
use serde_json::{Value, json};

use super::super::super::tests::node;
use super::*;

/// Ends requests and runs as Pi does, and prints the entries the extension appended.
const RETRIES: &str = r#"
    import { existsSync, mkdirSync, readFileSync } from "node:fs";
    mkdirSync(`${process.env.HOME}/.local/state/rexume/pi`, { recursive: true });
    const [extension, mode, signal, ...events] = process.argv.slice(1);
    const handlers = {};
    const appended = [];
    (await import(extension)).default({
      on: (event, handler) => (handlers[event] = handler),
      registerMarkdownTransformer: () => {},
      appendEntry: (type, data) => appended.push(data ? [type, data.aborted] : [type]),
    });
    const ctx = {
      mode,
      hasUI: false,
      sessionManager: { getSessionId: () => "s", getSessionFile: () => undefined },
    };
    await handlers.session_start?.({}, ctx);
    for (const event of events) {
      if (event === "settled") {
        if (signal === "EIO") process.stdout.emit("error", new Error("write EIO"));
        else if (signal) process.emit(signal, signal);
        handlers.agent_settled?.({ aborted: false }, ctx);
      } else {
        await handlers.message_end?.({ message: { role: "assistant", stopReason: event } }, ctx);
      }
    }
    handlers.session_shutdown?.({ reason: "quit" }, ctx);
    const exits = `${process.env.HOME}/.local/state/rexume/pi/s.jsonl`;
    const ended = existsSync(exits) ? JSON.parse(readFileSync(exits, "utf8")).signal : null;
    console.log(JSON.stringify({ appended, ended }));
"#;

#[test]
fn the_extension_marks_errors_until_pi_settles() -> Result<()> {
    let node = node()?;
    let marker = json!(["rexume-unsettled"]);
    let settled = json!(["rexume-settled", false]);
    let gave_up: &[&str] = &["error", "error", "settled"];
    let failed = json!([marker, marker, settled]);
    for (version, mode, signal, in_rex, events, appended) in [
        ("1.11.0", "tui", "", true, gave_up, failed.clone()),
        (
            "0.80.4",
            "tui",
            "",
            true,
            &["error", "stop", "settled"][..],
            json!([marker]),
        ),
        (
            "1.11.0",
            "tui",
            "SIGHUP",
            true,
            gave_up,
            json!([marker, marker]),
        ),
        (
            "1.11.0",
            "tui",
            "EIO",
            true,
            gave_up,
            json!([marker, marker]),
        ),
        ("0.80.3", "tui", "", true, gave_up, json!([])),
        ("1.11.0", "print", "", true, gave_up, json!([])),
        ("1.11.0", "tui", "", false, gave_up, json!([])),
    ] {
        let home = tempfile::tempdir()?;
        pi_package(home.path(), version)?;
        let extension = home.path().join("rexume.ts");
        std::fs::write(&extension, EXTENSION)?;
        let mut command = std::process::Command::new(&node);
        command
            .args(["--input-type=module", "-e", RETRIES])
            .arg(&extension)
            .args([mode, signal])
            .args(events)
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env_remove("REX_BLOCK");
        if in_rex {
            command.env("REX_BLOCK", "block:b");
        }
        let out = command.output()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::ensure!(out.status.success(), "Pi ended: {stderr}");
        let printed: Value = serde_json::from_slice(&out.stdout)?;
        // Without a signal or a lost terminal the quit is the user's, which leaves no line.
        let ended = (mode == "tui" && in_rex && !signal.is_empty()).then_some("SIGHUP");
        assert_eq!(
            printed,
            json!({ "appended": appended, "ended": ended }),
            "{version} {mode} {signal} in Rex: {in_rex}"
        );
    }
    Ok(())
}

/// The package the extension reads Pi's version from, resolved beside `dir`'s copy of it.
pub(super) fn pi_package(dir: &std::path::Path, version: &str) -> Result<()> {
    let package = dir.join("node_modules/@earendil-works/pi-coding-agent");
    std::fs::create_dir_all(&package)?;
    let manifest = r#"{"type":"module","exports":"./index.js"}"#;
    std::fs::write(package.join("package.json"), manifest)?;
    let index = format!("export const VERSION = \"{version}\";\n");
    Ok(std::fs::write(package.join("index.js"), index)?)
}

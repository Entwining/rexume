use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};

use super::super::super::exit_of;
use super::super::super::tests::node;
use super::*;

/// The fake `getSessionFile`, which the extension calls between starting the report and writing
/// its input, waits for `ready`, so a report that closes its input before creating `ready`
/// makes the write fail every time.
const HARNESS: &str = r#"
    import { existsSync } from "node:fs";
    const [extension, ready, session] = process.argv.slice(1);
    const handlers = {};
    (await import(extension)).default({
      on: (event, handler) => (handlers[event] = handler),
      registerMarkdownTransformer: () => {},
    });
    const warnings = [];
    process.on("exit", () => console.log(JSON.stringify(warnings)));
    handlers.session_start({}, {
      mode: "print",
      hasUI: true,
      ui: { notify: (text) => warnings.push(text) },
      sessionManager: {
        getSessionId: () => "s",
        getSessionFile: () => {
          const deadline = performance.now() + 5000;
          const word = new Int32Array(new SharedArrayBuffer(4));
          while (!existsSync(ready)) {
            if (performance.now() >= deadline) throw new Error("report never signalled ready");
            Atomics.wait(word, 0, 0, 5);
          }
          return session;
        },
      },
    });
"#;

/// Starts a session in the given mode, passes the given signal, if any, to the process's
/// listeners as Node does, and ends the session as Pi does on either a signal or `/quit`; prints
/// the process's ID. The extension gets no way to write to the session. Pi calls only the handlers
/// an extension registered, which outside a Rex pane is none.
const SHUTDOWN: &str = r#"
    const [extension, mode, signal, id] = process.argv.slice(1);
    const handlers = {};
    (await import(extension)).default({
      on: (event, handler) => (handlers[event] = handler),
      registerMarkdownTransformer: () => {},
    });
    const ctx = {
      mode,
      hasUI: false,
      sessionManager: { getSessionId: () => id, getSessionFile: () => undefined },
    };
    await handlers.session_start?.({}, ctx);
    if (signal) process.emit(signal, signal);
    handlers.session_shutdown?.({ reason: "quit" }, ctx);
    console.log(process.pid);
"#;

#[test]
fn the_extension_records_a_signals_end_of_an_interactive_session_in_a_rex_pane() -> Result<()> {
    let node = node()?;
    for (mode, signal, in_rex, id, recorded) in [
        ("tui", "SIGTERM", true, "s", true),
        ("tui", "SIGHUP", true, "s", true),
        // Pi takes an opened file's session ID from the file.
        ("tui", "SIGTERM", true, "../s", true),
        ("tui", "", true, "s", false),
        ("print", "SIGTERM", true, "s", false),
        ("tui", "SIGTERM", false, "s", false),
    ] {
        let home = tempfile::tempdir()?;
        let state_dir = home.path().join(".local/state/rexume");
        std::fs::create_dir_all(records(&state_dir))?;
        let extension = home.path().join("rexume.ts");
        std::fs::write(&extension, EXTENSION)?;
        let mut command = std::process::Command::new(&node);
        command
            .args(["--input-type=module", "-e", SHUTDOWN])
            .args([
                extension.as_os_str(),
                mode.as_ref(),
                signal.as_ref(),
                id.as_ref(),
            ])
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env_remove("REX_BLOCK");
        if in_rex {
            command.env("REX_BLOCK", "block:b");
        }
        let before = crate::store::now_ms();
        let out = command.output()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::ensure!(out.status.success(), "Pi ended: {stderr}");
        let pid: i64 = String::from_utf8(out.stdout)?.trim().parse()?;
        let exits = exits(&state_dir, id);
        assert_eq!(exits.parent(), Some(records(&state_dir).as_path()));
        let at = exit_of(&exits, Some(pid))?;
        assert_eq!(
            at.is_some_and(|at| (before..=crate::store::now_ms()).contains(&at)),
            recorded,
            "{mode} {signal} in Rex: {in_rex}: {at:?}"
        );
    }
    Ok(())
}

#[test]
fn the_extension_survives_any_report_outcome() -> Result<()> {
    let node = node()?;
    let dir = tempfile::tempdir()?;
    let extension = dir.path().join("rexume.ts");
    std::fs::write(&extension, EXTENSION)?;
    let ready = dir.path().join("ready");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin)?;
    let run = |report: Option<i32>| -> Result<Vec<String>> {
        let _ = std::fs::remove_file(&ready);
        let fake = bin.join("rexume");
        match report {
            Some(status) => {
                let script = format!(
                    "#!/bin/sh\nexec 0<&-\n: > '{}'\nexit {status}\n",
                    ready.display()
                );
                std::fs::write(&fake, script)?;
                std::fs::set_permissions(&fake, PermissionsExt::from_mode(0o755))?;
            }
            None => {
                let _ = std::fs::remove_file(&fake);
                std::fs::write(&ready, "")?;
            }
        }
        let out = std::process::Command::new(&node)
            .args(["--input-type=module", "-e", HARNESS])
            .arg(&extension)
            .arg(&ready)
            .env("PATH", &bin)
            .env("REX_BLOCK", "block:b")
            .output()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::ensure!(out.status.success(), "Pi ended: {stderr}");
        Ok(serde_json::from_slice(&out.stdout)?)
    };
    assert_eq!(run(Some(0))?, Vec::<String>::new());
    for report in [Some(1), None] {
        let warnings = run(report)?;
        assert!(
            matches!(&warnings[..], [w] if w.starts_with("rexume could not record this session")),
            "{report:?}: {warnings:?}"
        );
    }
    Ok(())
}

#[test]
fn the_extension_sends_the_session_files_length_when_it_can_measure_it() -> Result<()> {
    let node = node()?;
    let dir = tempfile::tempdir()?;
    let extension = dir.path().join("rexume.ts");
    std::fs::write(&extension, EXTENSION)?;
    let (ready, input, bin) = (
        dir.path().join("ready"),
        dir.path().join("input"),
        dir.path().join("bin"),
    );
    std::fs::write(&ready, "")?;
    std::fs::create_dir(&bin)?;
    let fake = bin.join("rexume");
    std::fs::write(
        &fake,
        format!("#!/bin/sh\n/bin/cat > '{}'\n", input.display()),
    )?;
    std::fs::set_permissions(&fake, PermissionsExt::from_mode(0o755))?;
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked)?;
    std::fs::write(locked.join("session.jsonl"), "x".repeat(42))?;
    for (mode, length) in [(0o755, Some(42)), (0o000, None)] {
        std::fs::set_permissions(&locked, PermissionsExt::from_mode(mode))?;
        let out = std::process::Command::new(&node)
            .args(["--input-type=module", "-e", HARNESS])
            .arg(&extension)
            .arg(&ready)
            .arg(locked.join("session.jsonl"))
            .env("PATH", &bin)
            .env("REX_BLOCK", "block:b")
            .output();
        std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o755))?;
        let out = out?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::ensure!(out.status.success(), "Pi ended: {stderr}");
        let sent: Value = serde_json::from_slice(&std::fs::read(&input)?)?;
        assert_eq!(sent["session_file_size"].as_u64(), length, "{mode:o}");
        assert_eq!(sent["argv"].as_array().map(Vec::len), Some(2), "{mode:o}");
    }
    Ok(())
}

const TRANSFORM: &str = r#"
    const [extension, ...texts] = process.argv.slice(1);
    let registered;
    (await import(extension)).default({
      on: () => {},
      registerMarkdownTransformer: (transformer, options) => (registered = { transformer, options }),
    });
    const shown = texts.map((text) => registered.transformer(text));
    console.log(JSON.stringify({ options: registered.options, shown }));
"#;

#[test]
fn the_chat_shows_a_message_without_its_leading_token() -> Result<()> {
    let node = node()?;
    let dir = tempfile::tempdir()?;
    let extension = dir.path().join("rexume.ts");
    std::fs::write(&extension, EXTENSION)?;
    let out = std::process::Command::new(&node)
        .args(["--input-type=module", "-e", TRANSFORM])
        .arg(&extension)
        .args([
            "[rexume n1] Worker task \"a\" finished round 1.",
            "[rexume i/block:b] The Rex server stopped.",
            "See [rexume n1] above.",
        ])
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    anyhow::ensure!(out.status.success(), "Pi ended: {stderr}");
    let printed: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(
        printed,
        json!({
            "options": { "messageTypes": ["custom"] },
            "shown": [
                "Worker task \"a\" finished round 1.",
                "The Rex server stopped.",
                "See [rexume n1] above.",
            ],
        })
    );
    Ok(())
}

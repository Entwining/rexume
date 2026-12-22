use std::io::BufReader;
use std::process::{Child, Command, Stdio};

use super::*;

fn canceller(state: &Path, block: &str) -> Child {
    Command::new(REXUME)
        .args(["claude-cancel", "worker", "--state-dir"])
        .arg(state)
        .env("REX_BLOCK", block)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

/// What an owner in a sandbox can do: it reaches no socket of the worker's.
#[test]
#[ignore = "needs a Rex server"]
fn a_claude_code_workers_turn_is_cancelled_through_files_alone() {
    let world = Orchestration::start();
    let Orchestration {
        server,
        state,
        owner,
        worker,
        id,
        worker_listener,
        ..
    } = &world;
    let controls = "json_set(transport, '$.controls', json_array('cancel'))";
    db(state)
        .execute(
            &format!("UPDATE occupant SET transport = {controls} WHERE native_id = 'worker'"),
            [],
        )
        .unwrap();
    claude::turn(state, "worker", "p1", "Review the diff", None);

    // The plugin's side: it is told the turn once the cancel is claimed, and reports the end.
    let mut canceller = canceller(state, worker);
    let cancel = |timeout| {
        let args = ["cancel", id, "--turn", "p1", "--timeout", timeout];
        task(server, state, owner, &args)
    };
    cancel("0");
    let mut told = BufReader::new(canceller.stdout.take().unwrap()).lines();
    assert_eq!(told.next().unwrap().unwrap(), "p1");
    let ended = json!({ "hook_event_name": "Interrupt", "prompt_id": "p1" });
    claude::hook(state, "worker", ended);
    let cancelled = cancel("20");
    assert_eq!(
        (cancelled["state"].as_str(), cancelled["outcome"].as_str()),
        (Some("confirmed"), Some("cancelled"))
    );
    assert!(worker_listener.accept().is_err(), "the socket was used");
    let waited = task(server, state, owner, &["wait", id, "--timeout", "20"]);
    assert_eq!(waited["state"], "cancelled");

    drop(canceller.stdin.take());
    assert!(canceller.wait().unwrap().success());
}

/// As Claude Code does when it reloads the plugin at the end of the cancelled turn.
#[test]
fn a_claimed_cancel_is_finished_after_claude_code_lets_the_process_go() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    claude::turn(state, "worker", "p1", "Review the diff", None);
    let control = state.join("claude/control/worker");
    std::fs::create_dir_all(&control).unwrap();
    std::fs::write(control.join("cancel-p1.intent"), r#"{"at":1}"#).unwrap();
    let mut canceller = canceller(state, "block:w");
    let mut told = BufReader::new(canceller.stdout.take().unwrap()).lines();
    assert_eq!(told.next().unwrap().unwrap(), "p1");

    drop(canceller.stdin.take());
    let pid = canceller.id().to_string();
    let killed = Command::new("/bin/kill").args(["-TERM", &pid]).status();
    assert!(killed.unwrap().success());
    let ended = json!({ "hook_event_name": "Interrupt", "prompt_id": "p1" });
    claude::hook(state, "worker", ended);
    assert!(canceller.wait().unwrap().success());
    let done = std::fs::read(control.join("cancel-p1.done")).unwrap();
    let done: Value = serde_json::from_slice(&done).unwrap();
    assert_eq!(done, json!({ "outcome": "cancelled" }));
}

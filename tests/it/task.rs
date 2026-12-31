use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{REXUME, Server, claude, db, query, rex_bin, wait_until};

mod abandon;
mod acp;
mod blocked;
mod cancel;
mod codex;
mod detached;
mod lifecycle;
mod orchestration;
mod question;
mod queue;
mod release;
mod remote;
mod run;
mod scope;
mod snapshot;
mod start;

use orchestration::Orchestration;

const WAIT: Duration = Duration::from_secs(20);

fn task_command(server: &Server, state: &Path, block: &str, args: &[&str]) -> Command {
    let rex_dir = rex_bin().parent().unwrap().to_owned();
    let mut command = Command::new(REXUME);
    command
        .arg("task")
        .arg("--state-dir")
        .arg(state)
        .args(args)
        .env_clear()
        .env("REX_BLOCK", block)
        .env("REX_SERVER", server.endpoint())
        .env("PATH", format!("{}:/usr/bin:/bin", rex_dir.display()));
    command
}

fn run_task(server: &Server, state: &Path, block: &str, args: &[&str]) -> Output {
    task_command(server, state, block, args).output().unwrap()
}

fn task(server: &Server, state: &Path, block: &str, args: &[&str]) -> Value {
    task_result(run_task(server, state, block, args), args)
}

fn task_result(output: Output, args: &[&str]) -> Value {
    assert!(
        output.status.success(),
        "task {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn failure(output: &Output) -> (Option<i32>, String) {
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn message(listener: &UnixListener, what: &str) -> String {
    let stream = wait_until(what, WAIT, || {
        listener.accept().ok().map(|(stream, _)| stream)
    });
    stream.set_nonblocking(true).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    wait_until(what, WAIT, || match reader.read_until(b'\n', &mut line) {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
        result => Some(result.unwrap()),
    });
    assert!(line.ends_with(b"\n"));
    let message: Value = serde_json::from_slice(&line).unwrap();
    message["message"]["content"].as_str().unwrap().to_owned()
}

fn next_request_round(
    server: &Server,
    state: &Path,
    owner: &str,
    id: &str,
    worker_listener: &UnixListener,
) {
    let sent = task(
        server,
        state,
        owner,
        &["send", id, "--message", "Fix the nit"],
    );
    assert_eq!(sent["round"], 2);
    let request = sent["request"]["id"].as_str().unwrap();
    let text = message(worker_listener, "the request");
    assert_eq!(text, format!("[rexume {request}] Fix the nit"));
    claude::turn(state, "worker", "p2", &text, Some("Fixed."));
    let waited = task(server, state, owner, &["wait", id, "--timeout", "20"]);
    assert_eq!(
        (
            waited["result"].as_str(),
            waited["request"]["state"].as_str(),
            waited["unread"].as_u64()
        ),
        (Some("Fixed."), Some("delivered"), Some(0))
    );
}

#[test]
#[ignore = "needs a Rex server"]
fn a_worker_answers_each_round_tells_its_owner_once_and_closes_after_release() {
    let world = Orchestration::start();
    let Orchestration {
        server,
        state,
        owner,
        worker,
        id,
        listener,
        worker_listener,
        ..
    } = &world;

    let waited = run_task(server, state, owner, &["wait", id, "--timeout", "1"]);
    assert_eq!(failure(&waited), (Some(124), String::new()));
    let waited: Value = serde_json::from_slice(&waited.stdout).unwrap();
    assert_eq!(
        (waited["timed_out"].as_bool(), waited["state"].as_str()),
        (Some(true), Some("running"))
    );
    for (block, args) in [
        (owner, ["ack", id.as_str()]),
        (worker, ["show", id.as_str()]),
    ] {
        let (code, stderr) = failure(&run_task(server, state, block, &args));
        assert_eq!(code, Some(1), "{args:?}");
        assert!(
            stderr.starts_with("rexume: ") && stderr.contains(id.as_str()),
            "{stderr}"
        );
    }
    for args in [
        &["cancel", id.as_str()][..],
        &["answer", id.as_str(), "r1", "allow"],
    ] {
        let refused = format!("rexume: task {id} belongs to another conversation\n");
        assert_eq!(
            failure(&run_task(server, state, worker, args)),
            (Some(1), refused),
            "{args:?}"
        );
    }

    claude::turn(
        state,
        "worker",
        "p1",
        "Review the diff",
        Some("Looks good."),
    );

    let notice = message(listener, "the notice");
    let text = notice.as_str();
    assert!(text.contains(id.as_str()), "{text}");
    let shown = task(server, state, owner, &["show", id]);
    assert_eq!(
        (shown["state"].as_str(), shown["result"].as_str()),
        (Some("completed"), Some("Looks good."))
    );

    claude::turn(state, "owner", "o1", text, Some("Noted."));
    wait_until("the owner's receipt to settle the notice", WAIT, || {
        query::<String>(state, "SELECT state FROM notice").filter(|s| s == "delivered")
    });
    assert!(listener.accept().is_err(), "the notice was sent twice");

    let acked = task(server, state, owner, &["ack", id]);
    assert!(acked["acked_at"].is_i64());
    next_request_round(server, state, owner, id, worker_listener);
    claude::turn(state, "worker", "p3", "And the docs?", Some("Docs too."));
    let (code, stderr) = failure(&run_task(server, state, owner, &["release", id]));
    assert_eq!(code, Some(1));
    assert!(stderr.contains("unread turns (1)"), "{stderr}");
    assert_eq!(task(server, state, owner, &["next", id])["round"], 3);
    let waited = task(server, state, owner, &["wait", id, "--timeout", "20"]);
    assert_eq!(waited["result"].as_str(), Some("Docs too."));
    let released = task(server, state, owner, &["release", id]);
    assert!(released["released_at"].is_i64());
    wait_until("the daemon to close the worker's pane", WAIT, || {
        query::<String>(
            state,
            &format!("SELECT pane_state FROM task WHERE id = '{id}'"),
        )
        .filter(|s| s == "closed")
    });
    assert_closed(server, worker);
}

fn assert_closed(server: &Server, worker: &str) {
    let reply = server.call(
        "target.resolve",
        &json!({"kinds":["block"],"queries":[worker]}),
    );
    assert_eq!(reply["results"][0]["status"], "not_found", "{reply}");
}

#[test]
#[ignore = "needs a Rex server"]
fn a_released_worker_whose_process_changed_directory_closes() {
    let world = Orchestration::start();
    let Orchestration {
        server,
        state,
        session,
        owner,
        worker,
        id,
        ..
    } = &world;
    claude::turn(
        state,
        "worker",
        "p1",
        "Review the diff",
        Some("Looks good."),
    );
    let waited = task(server, state, owner, &["wait", id, "--timeout", "20"]);
    assert_eq!(waited["result"].as_str(), Some("Looks good."));
    // NULL while the daemon has the shell only from its own read of the pane: no report of the
    // shell's start need have reached it by now.
    let generation = || {
        query::<Option<i64>>(
            state,
            &format!(
                "SELECT b.fg_generation FROM task t JOIN block b ON b.lineage = t.worker_lineage
                 WHERE t.id = '{id}'"
            ),
        )
        .flatten()
    };
    let cd = |to: &str, after: Option<i64>| {
        server.call(
            "block.event",
            &json!({ "session_id": session, "block_id": worker,
                     "event": { "type": "paste", "payload": { "text": format!("cd {to}") } } }),
        );
        assert!(
            server
                .cli()
                .args(["send-key", "-s", session, "-b", worker, "enter"])
                .status()
                .unwrap()
                .success()
        );
        wait_until(
            &format!("Rex to report the worker's move to {to}"),
            WAIT,
            || generation().filter(|now| Some(*now) > after),
        )
    };
    // The first move only sets the baseline, since a late report of the start can end its wait. Rex
    // sends a terminal's reports in order, so the one after the baseline is about a move.
    let at_result = generation();
    let baseline = cd("..", at_result);
    cd("/", Some(baseline));
    let released = task(server, state, owner, &["release", id]);
    assert!(released["released_at"].is_i64());
    let pane = wait_until("the daemon to settle the worker's pane", WAIT, || {
        query::<String>(
            state,
            &format!(
                "SELECT pane_state || ': ' || COALESCE(pane_note, '') FROM task
                 WHERE id = '{id}' AND pane_state IN ('closed', 'kept')"
            ),
        )
    });
    assert_eq!(pane, "closed: ");
    assert_closed(server, worker);
}

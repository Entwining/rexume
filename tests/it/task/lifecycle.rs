use std::process::Stdio;

use serde_json::{Value, json};

use super::{Orchestration, WAIT, message, task};
use crate::common::{Daemon, Running, claude, query, wait_until};

mod restart;

#[derive(Clone, Copy)]
enum Close {
    Pane,
    Window,
    Session,
    Nested,
}

fn window(world: &Orchestration) -> String {
    let list = world
        .server
        .call("session.list_blocks", &json!({"session_id":world.session}));
    list["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["block_id"] == world.worker)
        .unwrap()["window_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn worker(world: &Orchestration, condition: &str) -> Option<i64> {
    query(
        &world.state,
        &format!(
            "SELECT fg_pid FROM block JOIN task ON worker_lineage = lineage
             WHERE fg_pid IS NOT NULL AND {condition}"
        ),
    )
}

fn round(world: &Orchestration) -> String {
    query(&world.state, "SELECT state FROM task_round WHERE round = 1").unwrap()
}

// Keep the same attached client alive until the daemon has observed the absence,
// including across a daemon restart. A new API connection cannot undo its close.
fn close(world: &Orchestration, unit: Close, seconds: u32) -> Running {
    let mut params = json!({"session_id": world.session, "undoable_for_secs":seconds});
    let method = match unit {
        Close::Pane | Close::Nested => {
            params["block_id"] = json!(world.worker);
            "block.close"
        }
        Close::Window => {
            params["window_id"] = json!(window(world));
            "session.close_window"
        }
        Close::Session => "session.destroy",
    };
    let args = json!({"method":method, "params":params, "go":world.server.dir.join("go"),
                      "nested":matches!(unit, Close::Nested)});
    let script = r#"
        assert(rex.call("session.attach", {session_id=rex.args.params.session_id}))
        assert(rex.call(rex.args.method, rex.args.params))
        if rex.args.nested then
          assert(rex.call("session.destroy", {session_id=rex.args.params.session_id, undoable_for_secs=60}))
        end
        if rex.args.params.undoable_for_secs == 0 then return end
        for i=1,1200 do
          local file = io.open(rex.args.go, "r")
          if file then
            local action = file:read("*l")
            file:close()
            if action == "undo" then
              assert(rex.call("client.undo_close", {}))
              if rex.args.nested then assert(rex.call("client.undo_close", {})) end
            end
            return
          end
          rex.sleep(0.05)
        end
        error("the test never released the closing client")
    "#;
    Running(
        world
            .server
            .cli()
            .args(["do", "--all", "--args", &args.to_string(), "-e", script])
            .env_clear()
            .env("HOME", world.server.dir.join("home"))
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

fn start(unit: Close) -> (Orchestration, i64) {
    let world = Orchestration::start();
    if matches!(unit, Close::Session) {
        world.server.call(
            "session.detach_block",
            &json!({
                "session_id":world.session, "block_id":world.worker,
            }),
        );
    }
    let placement = if matches!(unit, Close::Session) {
        "IS NULL"
    } else {
        "IS NOT NULL"
    };
    let pid = wait_until("the local child and placement", WAIT, || {
        worker(
            &world,
            &format!("session_id IS NOT NULL AND child_pid IS NOT NULL AND window_id {placement}"),
        )
    });
    (world, pid)
}

fn release_client(world: &Orchestration, mut client: Running, action: &str) {
    let ready = world.server.dir.join("ready");
    std::fs::write(&ready, action).unwrap();
    std::fs::rename(ready, world.server.dir.join("go")).unwrap();
    assert!(wait_until("the client to exit", WAIT, || client.0.try_wait().unwrap()).success());
}

const UNITS: [Close; 3] = [Close::Pane, Close::Window, Close::Session];

#[test]
#[ignore = "needs a Rex server"]
fn hard_close_and_expiry_finish_the_unanswered_round() {
    for seconds in [0, 2] {
        for unit in UNITS {
            let (world, _) = start(unit);
            let mut client = close(&world, unit, seconds);
            if seconds != 0 {
                wait_until("the hold", WAIT, || {
                    worker(&world, "missing_since IS NOT NULL")
                });
                assert_eq!(round(&world), "running");
            }
            wait_until("the daemon to confirm closure", WAIT, || {
                (round(&world) == "worker_closed").then_some(())
            });
            assert_eq!(
                query::<String>(&world.state, "SELECT pane_state FROM task").as_deref(),
                Some("closed")
            );
            if seconds != 0 {
                assert!(client.0.try_wait().unwrap().is_none());
            }
            release_client(&world, client, "done");
        }
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn undo_preserves_the_same_worker_with_or_without_a_reconnect() {
    for reconnect in [false, true] {
        for unit in UNITS.into_iter().chain([Close::Nested]) {
            let (mut world, pid) = start(unit);
            let client = close(&world, unit, 60);
            wait_until("the hold", WAIT, || {
                worker(&world, "missing_since IS NOT NULL")
            });
            if matches!(unit, Close::Nested) {
                wait_until("both hidden panes", WAIT, || {
                    query::<i64>(
                        &world.state,
                        "SELECT count(*) FROM block WHERE missing_since IS NOT NULL",
                    )
                    .filter(|n| *n == 2)
                });
            }
            if reconnect {
                world._daemon.stop();
                world._daemon = Daemon::start(&world.server, &world.state);
                // A new epoch starts before its baseline. A result committed by
                // its task pass establishes that observation actually resumed.
                wait_until("the new epoch", WAIT, || {
                    query::<i64>(&world.state, "SELECT count(*) FROM epoch").filter(|n| *n == 2)
                });
            }
            assert_eq!(round(&world), "running");
            claude::turn(&world.state, "worker", "p1", "Review", Some("Saved."));
            wait_until("the result during Undo", WAIT, || {
                query::<String>(
                    &world.state,
                    "SELECT result FROM task_round WHERE state = 'completed'",
                )
                .filter(|result| result == "Saved.")
            });
            assert_eq!(worker(&world, "missing_since IS NOT NULL"), Some(pid));
            release_client(&world, client, "undo");
            wait_until("the same execution to return", WAIT, || {
                worker(&world, "missing_since IS NULL").filter(|p| *p == pid)
            });
            let shown = task(
                &world.server,
                &world.state,
                &world.owner,
                &["show", &world.id],
            );
            assert_eq!(shown["result"], "Saved.");
            assert_eq!(shown["worker"], world.worker);
            assert_eq!(
                query::<i64>(&world.state, "SELECT count(*) FROM restore"),
                Some(0)
            );
        }
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn requests_wait_until_undo() {
    let (world, _) = start(Close::Pane);
    let client = close(&world, Close::Pane, 60);
    wait_until("the hold", WAIT, || {
        worker(&world, "missing_since IS NOT NULL")
    });
    claude::turn(&world.state, "worker", "p1", "Review", Some("Saved."));
    task(
        &world.server,
        &world.state,
        &world.owner,
        &["wait", &world.id, "--timeout", "20"],
    );
    let sent = task(
        &world.server,
        &world.state,
        &world.owner,
        &["send", &world.id, "--message", "More"],
    );
    wait_until("the pending request to be checked", WAIT, || {
        query::<String>(
            &world.state,
            "SELECT state FROM request WHERE note IS NOT NULL",
        )
        .filter(|s| s == "pending")
    });
    assert!(world.worker_listener.accept().is_err());
    release_client(&world, client, "undo");
    let id = sent["request"]["id"].as_str().unwrap();
    assert_eq!(
        message(&world.worker_listener, "the held request"),
        format!("[rexume {id}] More")
    );
}

#[test]
#[ignore = "needs a Rex server"]
fn a_transferred_worker_finishes_in_the_other_session_and_stays_there() {
    let (world, pid) = start(Close::Window);
    let destination = world
        .server
        .call("session.create", &json!({"label":"destination"}))["session_id"]
        .clone();
    let session = destination.as_str().unwrap();
    world.server.call(
        "session.transfer_window",
        &json!({
            "session_id":world.session,"window_id":window(&world),"to_session_id":session
        }),
    );
    world
        .server
        .call("session.destroy", &json!({"session_id":world.session}));
    wait_until("the move", WAIT, || {
        worker(&world, &format!("session_id = '{session}'")).filter(|p| *p == pid)
    });
    assert_eq!(round(&world), "running");
    claude::turn(&world.state, "worker", "p1", "Review", Some("Saved."));
    let waited = task(
        &world.server,
        &world.state,
        &world.owner,
        &["wait", &world.id, "--timeout", "20"],
    );
    assert_eq!(waited["result"], "Saved.");
    task(
        &world.server,
        &world.state,
        &world.owner,
        &["release", &world.id],
    );
    assert_eq!(
        query::<String>(&world.state, "SELECT pane_state FROM task").as_deref(),
        Some("kept")
    );
    let process: Value = world.server.call(
        "block.method",
        &json!({
            "session_id":session,"block_id":world.worker,"method":"process"
        }),
    );
    assert_eq!(process["foreground"]["pid"], pid);
}

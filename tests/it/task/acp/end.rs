use serde_json::{Value, json};

use super::{Worker, completed};
use crate::acp::quit::WAITING;
use crate::acp::{agent, script};
use crate::common::{alive, query, wait_until};
use crate::task::{Orchestration, WAIT};

#[test]
#[ignore = "needs a Rex server"]
fn an_agents_exit_fails_the_round() {
    let world = Orchestration::start();
    let worker = Worker::start(world, &script(&json!([["say", "Half"], ["exit", 3]])));
    let round = worker.task(&["wait", &worker.id, "--timeout", "20"]);
    assert_eq!(
        (&round["state"], &round["result"]),
        (&json!("failed"), &Value::Null)
    );
    assert_eq!(round["note"], "the agent exited (exit status: 3)");
    worker.wait_status("error");
}

#[test]
#[ignore = "needs a Rex server"]
fn a_worker_whose_agent_is_not_installed_fails_its_round_in_its_open_pane() {
    let world = Orchestration::start();
    let log = world.server.dir.join("agent.log");
    let worker = Worker::run(world, log, "Go.", &["/nowhere/agent".to_owned()]);
    let round = worker.task(&["wait", &worker.id, "--timeout", "20"]);
    assert_eq!(round["state"], "failed");
    let note = round["note"].as_str().unwrap();
    assert!(
        note.starts_with("failed to start `/nowhere/agent`"),
        "{note}"
    );
    let task = worker.task(&["show", &worker.id]);
    assert_eq!(task["pane"]["state"], "open", "{task}");
}

#[test]
#[ignore = "needs a Rex server"]
fn a_pane_closed_while_its_agent_starts_ends_the_round() {
    let world = Orchestration::start();
    let log = world.server.dir.join("agent.log");
    let mut agent = Vec::from(agent(&log));
    agent.push(json!({ "initialize": [["wait", world.server.dir.join("never")]] }).to_string());
    let worker = Worker::run(world, log, "Go.", &agent);
    wait_until("the host's report", WAIT, || {
        let bound = "SELECT 1 FROM task WHERE title = 'scripted' AND worker_runtime = 'acp'";
        query::<i64>(&worker.world.state, bound)
    });
    worker.world.server.call(
        "block.close",
        &json!({ "session_id": worker.world.session, "block_id": worker.block }),
    );
    assert_eq!(worker.wait(), ("worker_closed".into(), None, None));
}

#[test]
#[ignore = "needs a Rex server"]
fn a_message_sent_while_a_closed_host_waits_for_its_agent_waits_for_the_next_host() {
    let world = Orchestration::start();
    let never = world.server.dir.join("never");
    let worker = Worker::start(world, &script(&json!([["wait", never]])));
    worker.wait_prompts(1);
    let (host, _) = worker.processes();
    worker.type_in("\x04");
    assert_eq!(worker.wait().0, "failed");
    worker.task(&["send", &worker.id, "--message", "Go on."]);
    let note = || {
        query::<String>(
            &worker.world.state,
            "SELECT note FROM request WHERE state = 'pending' AND note NOT NULL",
        )
    };
    let waits = "waiting for the worker's conversation to run in its pane";
    assert_eq!(wait_until("the request to wait", WAIT, note), waits);
    worker.wait_shown(WAITING);
    worker.type_in("\x03");
    wait_until("the host to exit", WAIT, || (!alive(host)).then_some(()));
    assert_eq!(note().as_deref(), Some(waits));
}

#[test]
#[ignore = "needs a Rex server"]
fn a_closed_pane_and_a_stopped_server_leave_neither_host_nor_agent() {
    for stops_server in [false, true] {
        let mut worker = Worker::start(Orchestration::start(), "Hello.");
        assert_eq!(worker.wait(), completed("Hello.", None));
        let (host, agent) = worker.processes();
        assert!(alive(host) && alive(agent));
        if stops_server {
            worker.world.server.stop();
        } else {
            worker.world.server.call(
                "block.close",
                &json!({ "session_id": worker.world.session, "block_id": worker.block }),
            );
        }
        wait_until("the host and the agent to exit", WAIT, || {
            (!alive(host) && !alive(agent)).then_some(())
        });
    }
}

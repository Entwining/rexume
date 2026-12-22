use serde_json::{Value, json};

use super::{Worker, completed};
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
fn a_closed_pane_and_a_stopped_server_leave_neither_host_nor_agent() {
    for stops_server in [false, true] {
        let mut worker = Worker::start(Orchestration::start(), "Hello.");
        assert_eq!(worker.wait(), completed("Hello.", None));
        let state = &worker.world.state;
        let pid = format!(
            "SELECT pid FROM occupant WHERE block_lineage = '{}'",
            worker.block
        );
        let host = u32::try_from(query::<i64>(state, &pid).unwrap()).unwrap();
        let native_id = "SELECT worker_native_id FROM task WHERE title = 'scripted'";
        let native_id = query::<String>(state, native_id).unwrap();
        let record = std::fs::read_to_string(state.join(format!("acp/{native_id}.jsonl"))).unwrap();
        let session: Value = serde_json::from_str(record.lines().next().unwrap()).unwrap();
        let agent = u32::try_from(session["pid"].as_u64().unwrap()).unwrap();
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

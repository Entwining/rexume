mod control;
mod end;
mod restore;

use std::path::PathBuf;

use serde_json::{Value, json};

use super::{Orchestration, WAIT, run_task, task};
use crate::acp::{agent, prompts, script};
use crate::common::{REXUME, query, rex_bin, wait_until};
use crate::restore::screen;

/// A worker that runs the scripted agent under `rexume acp`, started by the world's owner.
struct Worker {
    world: Orchestration,
    id: String,
    block: String,
    log: PathBuf,
}

impl Worker {
    fn start(world: Orchestration, prompt: &str) -> Self {
        let log = world.server.dir.join("agent.log");
        let agent = agent(&log);
        Self::run(world, log, prompt, &agent)
    }

    fn run(world: Orchestration, log: PathBuf, prompt: &str, agent: &[String]) -> Self {
        let (id, block) = start(&world, "scripted", prompt, agent);
        Self {
            world,
            id,
            block,
            log,
        }
    }

    fn task(&self, args: &[&str]) -> Value {
        let world = &self.world;
        task(&world.server, &world.state, &world.owner, args)
    }

    /// The exit code of a command and the JSON it printed all the same.
    fn exit(&self, args: &[&str]) -> (Option<i32>, Value) {
        let world = &self.world;
        let output = run_task(&world.server, &world.state, &world.owner, args);
        let printed = serde_json::from_slice(&output.stdout);
        (
            output.status.code(),
            printed.unwrap_or_else(|_| panic!("task {args:?}: {output:?}")),
        )
    }

    /// The state, the result, and the request's state of the round a wait returns.
    fn wait(&self) -> (String, Option<String>, Option<String>) {
        let round = self.task(&["wait", &self.id, "--timeout", "20"]);
        (
            round["state"].as_str().unwrap().to_owned(),
            round["result"].as_str().map(str::to_owned),
            round["request"]["state"].as_str().map(str::to_owned),
        )
    }

    fn record(&self) -> String {
        let state = &self.world.state;
        let native_id = "SELECT worker_native_id FROM task WHERE title = 'scripted'";
        let native_id = query::<String>(state, native_id).unwrap();
        std::fs::read_to_string(state.join(format!("acp/{native_id}.jsonl"))).unwrap()
    }

    /// The process IDs of the host and the agent.
    fn processes(&self) -> (u32, u32) {
        let host = format!(
            "SELECT pid FROM occupant WHERE block_lineage = '{}'",
            self.block
        );
        let host = query::<i64>(&self.world.state, &host).unwrap();
        let session: Value = serde_json::from_str(self.record().lines().next().unwrap()).unwrap();
        let agent = session["pid"].as_u64().unwrap();
        (host.try_into().unwrap(), agent.try_into().unwrap())
    }

    fn wait_prompts(&self, count: usize) -> Vec<String> {
        wait_until("the agent to read its prompts", WAIT, || {
            Some(prompts(&self.log)).filter(|prompts| prompts.len() >= count)
        })
    }

    fn wait_request(&self, state: &str) {
        wait_until(state, WAIT, || {
            query::<String>(&self.world.state, "SELECT state FROM request").filter(|s| s == state)
        });
    }

    fn wait_shown(&self, text: &str) {
        let world = &self.world;
        wait_until(text, WAIT, || {
            screen(&world.server, &world.session, &self.block)
                .contains(text)
                .then_some(())
        });
    }

    fn type_in(&self, keys: &str) {
        self.world.server.call(
            "block.method",
            &json!({ "session_id": self.world.session, "block_id": self.block,
                     "method": "write", "args": { "data": keys } }),
        );
    }

    fn wait_status(&self, status: &str) {
        let read = format!(
            "SELECT status FROM block WHERE lineage = '{}' AND status NOT NULL",
            self.block
        );
        wait_until(status, WAIT, || {
            query::<String>(&self.world.state, &read).filter(|s| s == status)
        });
    }
}

/// Starts a worker of `agent`; returns its task and its pane.
fn start(world: &Orchestration, title: &str, prompt: &str, agent: &[String]) -> (String, String) {
    let path = format!(
        "PATH={}:/usr/bin:/bin",
        rex_bin().parent().unwrap().display()
    );
    let state = world.state.to_str().unwrap();
    let mut args = vec!["start", "--key", title, "--title", title, "--interactive"];
    args.extend(["--", "env", &path, REXUME, "acp"]);
    args.extend(["--state-dir", state, prompt, "--"]);
    args.extend(agent.iter().map(String::as_str));
    let started = task(&world.server, &world.state, &world.owner, &args);
    let field = |name: &str| started[name].as_str().unwrap().to_owned();
    (field("id"), field("worker"))
}

fn completed(result: &str, request: Option<&str>) -> (String, Option<String>, Option<String>) {
    (
        "completed".into(),
        Some(result.into()),
        request.map(str::to_owned),
    )
}

#[test]
#[ignore = "needs a Rex server"]
fn a_message_sent_during_a_turn_follows_it_and_each_result_is_the_agents_exact_text() {
    let world = Orchestration::start();
    let go = world.server.dir.join("go");
    let worker = Worker::start(
        world,
        &script(&json!([
            ["say", "Let me look."],
            ["tool", "Read"],
            ["wait", go],
            ["say", "Two  words\n\n"],
            ["say", "  and a \"line\"\n"]
        ])),
    );
    worker.wait_prompts(1);
    worker.wait_status("working");
    let empty = script(&json!([["say", "Let me look."], ["tool", "Read"]]));
    let sent = worker.task(&["send", &worker.id, "--message", &empty]);
    assert_eq!(sent["state"], "queued");
    let request = sent["request"]["id"].as_str().unwrap();
    std::fs::write(go, "").unwrap();
    let read = worker.wait_prompts(2);
    assert_eq!(read[1], format!("[rexume {request}] {empty}"));
    assert_eq!(worker.wait(), completed("", Some("delivered")));
    let first = worker.task(&["show", &worker.id, "--round", "1"]);
    assert_eq!(first["result"], "Two  words\n\n  and a \"line\"\n");
    assert_eq!(first["worker_conversation"]["runtime"], "acp");
    assert_eq!(first["result_ref"], "1");
    worker.wait_status("done");
    worker.task(&["release", &worker.id]);
    wait_until("the daemon to close the worker's pane", WAIT, || {
        query::<String>(
            &worker.world.state,
            "SELECT pane_state FROM task WHERE title = 'scripted'",
        )
        .filter(|state| state == "closed")
    });
}

#[test]
#[ignore = "needs a Rex server"]
fn an_update_after_a_turns_answer_does_not_show_the_next_request_delivered() {
    let world = Orchestration::start();
    let (late, read) = (world.server.dir.join("late"), world.server.dir.join("read"));
    let worker = Worker::start(
        world,
        &script(&json!([
            ["say", "First."],
            ["answer", "end_turn"],
            ["wait", late],
            ["tool", "A late update"],
            ["wait", read]
        ])),
    );
    assert_eq!(worker.wait(), completed("First.", None));
    worker.task(&["send", &worker.id, "--message", "Second."]);
    worker.wait_request("accepted");
    std::fs::write(late, "").unwrap();
    worker.wait_shown("* A late update");
    assert_eq!(
        query::<String>(&worker.world.state, "SELECT state FROM request").as_deref(),
        Some("accepted")
    );
    let running = worker.task(&["show", &worker.id]);
    assert_eq!(running["state"], "running");
    std::fs::write(read, "").unwrap();
    let request = running["request"]["id"].as_str().unwrap();
    assert_eq!(
        worker.wait(),
        completed(&format!("[rexume {request}] Second."), Some("delivered"))
    );
}

/// An adapter such as `claude-code-acp` runs its agent with the user's hooks, whose report must not
/// take the pane from the conversation that Rexume runs in it.
#[test]
#[ignore = "needs a Rex server"]
fn an_acp_conversation_owns_tasks_and_an_agent_under_it_cannot_take_its_pane() {
    let world = Orchestration::start();
    let dir = world.server.dir.clone();
    let (refused, started, result) = (dir.join("refused"), dir.join("started"), dir.join("result"));
    let hook = json!({ "session_id": "native", "hook_event_name": "SessionStart",
                       "source": "startup", "transcript_path": "/none" });
    let report = format!(
        "echo '{hook}' | {} report claude --state-dir {} > {} 2>&1; echo $? >> {}",
        REXUME,
        world.state.display(),
        refused.display(),
        refused.display()
    );
    let start = format!(
        "{REXUME} task --state-dir {} start --key nested --title nested --result-file {} \
         -- sh -c 'echo found > {}' > {} 2>&1",
        world.state.display(),
        result.display(),
        result.display(),
        started.display()
    );
    let worker = Worker::start(
        world,
        &script(&json!([
            ["run", report],
            ["run", start],
            ["say", "Started."]
        ])),
    );
    assert_eq!(worker.wait(), completed("Started.", None));
    let refused = std::fs::read_to_string(refused).unwrap();
    assert!(
        refused.contains("not the pane's foreground program"),
        "{refused}"
    );
    let state = &worker.world.state;
    let occupant = format!(
        "SELECT runtime FROM occupant WHERE block_lineage = '{}'",
        worker.block
    );
    assert_eq!(query::<String>(state, &occupant).as_deref(), Some("acp"));

    let started: Value = serde_json::from_slice(&std::fs::read(started).unwrap()).unwrap();
    let nested = started["id"].as_str().unwrap();
    let notice = worker.wait_prompts(2).remove(1);
    assert!(
        notice.starts_with("[rexume ") && notice.contains(nested) && notice.contains("finished"),
        "{notice}"
    );
    wait_until("the notice's receipt", WAIT, || {
        query::<String>(
            state,
            &format!("SELECT state FROM notice WHERE task_id = '{nested}'"),
        )
        .filter(|state| state == "delivered")
    });
}

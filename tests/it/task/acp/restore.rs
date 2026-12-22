use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use super::start;
use crate::acp::control::permission;
use crate::acp::{agent, lines, prompts, publish_intent, replies};
use crate::common::{REXUME, Server, query, rex_bin, wait_until};
use crate::restore::{end, restart};
use crate::task::{Orchestration, WAIT};

mod opening;

/// The programs a restored pane's shell finds. The restored command names no state directory, since
/// it uses the default one.
fn bin(world: &Orchestration) -> PathBuf {
    let bin = world.server.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    symlink(rex_bin(), bin.join("rex")).unwrap();
    let state = world.state.display();
    let rexume = bin.join("rexume");
    std::fs::write(
        &rexume,
        format!("#!/bin/sh\nexec '{REXUME}' \"$@\" --state-dir '{state}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&rexume, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

struct Pane {
    id: String,
    block: String,
    log: PathBuf,
    record: PathBuf,
}

impl Pane {
    /// A worker whose agent answers with the steps that `instead` holds for a method.
    fn start(world: &Orchestration, title: &str, instead: &Value) -> Self {
        let log = world.server.dir.join(format!("{title}.log"));
        let mut agent = Vec::from(agent(&log));
        agent.push(instead.to_string());
        let (id, block) = start(world, title, "Go.", &agent);
        let bound = format!(
            "SELECT worker_native_id FROM task WHERE id = '{id}' AND worker_native_id NOT NULL"
        );
        let native_id = wait_until("the worker's conversation", WAIT, || {
            query::<String>(&world.state, &bound)
        });
        let pane = Self {
            id,
            block,
            log,
            record: world.state.join(format!("acp/{native_id}.jsonl")),
        };
        pane.wait_prompts(1);
        pane
    }

    fn wait_prompts(&self, count: usize) -> Vec<String> {
        wait_until("the agent to read its prompts", WAIT, || {
            Some(prompts(&self.log)).filter(|prompts| prompts.len() >= count)
        })
    }

    fn wait_status(&self, state: &Path, status: &str) {
        let read = format!(
            "SELECT status FROM block WHERE lineage = '{}' AND status NOT NULL",
            self.block
        );
        wait_until(status, WAIT, || {
            query::<String>(state, &read).filter(|s| s == status)
        });
    }

    /// The agents that opened the conversation's session, in order, once there are `count`.
    fn wait_agents(&self, count: usize) -> Vec<u32> {
        wait_until("the agent to open the session", WAIT, || {
            let agents: Vec<u32> = lines(&self.record)
                .iter()
                .filter(|line| line["type"] == "session")
                .map(|line| u32::try_from(line["pid"].as_u64().unwrap()).unwrap())
                .collect();
            Some(agents).filter(|agents| agents.len() >= count)
        })
    }

    /// Checks that of `agents` only the last runs. One that exited is a zombie for as long as its
    /// host, which does not reap it, takes to exit.
    fn assert_last_runs(&self, agents: &[u32], restarts: i64) {
        let output = Command::new("ps")
            .args(["-axww", "-o", "pid=,ppid=,stat=,args="])
            .output()
            .unwrap();
        assert!(output.status.success(), "ps: {}", output.status);
        let listing = String::from_utf8_lossy(&output.stdout);
        let find = |pid: &str| {
            let mut lines = listing.lines();
            lines.find(|line| line.split_whitespace().next() == Some(pid))
        };
        let (mut running, mut shown) = (Vec::new(), String::new());
        for pid in agents {
            let agent = find(&pid.to_string()).unwrap_or("gone");
            let fields: Vec<&str> = agent.split_whitespace().collect();
            if fields.get(2).is_some_and(|stat| !stat.starts_with('Z')) {
                running.push(*pid);
            }
            let parent = fields.get(1).and_then(|pid| find(pid)).unwrap_or("gone");
            shown += &format!("\nagent {pid}: {agent}\n  parent: {parent}");
        }
        let (log, block) = (self.log.display(), &self.block);
        assert_eq!(
            running,
            agents[agents.len() - 1..],
            "{log} in {block} after restart {restarts}, as pid, ppid, stat, args:{shown}"
        );
    }

    fn control(&self, state: &Path, file: &str) -> PathBuf {
        let name = self.record.file_stem().unwrap();
        state.join("acp/control").join(name).join(file)
    }

    fn append(&self, line: &Value) {
        let mut record = std::fs::File::options()
            .append(true)
            .open(&self.record)
            .unwrap();
        record.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    /// The state of the task's round, and why it ended.
    fn round(&self, state: &Path) -> (String, Option<String>) {
        let read = |column: &str| {
            let read = format!(
                "SELECT {column} FROM task_round WHERE task_id = '{}'",
                self.id
            );
            query::<Option<String>>(state, &read).unwrap()
        };
        (read("state").unwrap(), read("note"))
    }

    fn stop_reasons(&self) -> Vec<String> {
        lines(&self.record)
            .iter()
            .filter(|line| line["type"] == "end")
            .map(|line| line["stop_reason"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// Long enough for a second host or continuation to show.
const SETTLED: Duration = Duration::from_secs(2);

fn a_cut_turn_goes_on_once_after_each_end_of_the_server(crash: bool) {
    let mut world = Orchestration::start();
    let bin = bin(&world);
    let finish = world.server.dir.join("finish");
    let worker = Pane::start(
        &world,
        "cut",
        &json!({ "session/prompt": [
            ["say", "Half"],
            ["hold", finish],
            ["tool", "Read"],
            ["say", "Whole."],
            ["answer", "end_turn"]
        ] }),
    );
    worker.wait_status(&world.state, "working");
    restart(&mut world.server, &world.state, &bin, 1, crash);
    let read = worker.wait_prompts(2);
    assert!(
        read[1].starts_with("[rexume ") && read[1].contains("was cut off"),
        "{}",
        read[1]
    );
    let agents = worker.wait_agents(2);
    worker.assert_last_runs(&agents, 1);
    worker.wait_status(&world.state, "working");
    assert_eq!(worker.round(&world.state).0, "running");

    std::fs::write(&finish, "").unwrap();
    restart(&mut world.server, &world.state, &bin, 2, crash);
    let done = format!(
        "SELECT result FROM task_round WHERE task_id = '{}' AND state = 'completed'",
        worker.id
    );
    let result = wait_until("the round to end", WAIT, || {
        query::<String>(&world.state, &done)
    });
    assert_eq!(result, "Whole.");
    std::thread::sleep(SETTLED);
    assert_eq!(worker.wait_prompts(3).len(), 3);
    let agents = worker.wait_agents(3);
    assert_eq!(agents.len(), 3);
    worker.assert_last_runs(&agents, 2);
    assert_eq!(worker.stop_reasons(), ["end_turn"]);
}

#[test]
#[ignore = "needs a Rex server"]
fn a_turn_a_crash_cut_goes_on_once_each_time() {
    a_cut_turn_goes_on_once_after_each_end_of_the_server(true);
}

#[test]
#[ignore = "needs a Rex server"]
fn a_turn_a_stop_cut_goes_on_once_each_time() {
    a_cut_turn_goes_on_once_after_each_end_of_the_server(false);
}

fn no_other_turn_goes_on(crash: bool) {
    let mut world = Orchestration::start();
    let bin = bin(&world);
    let state = world.state.clone();
    let hold = json!({ "session/prompt": [["say", "Half"], ["hold"]] });
    let ends = |reason: &str| json!({ "session/prompt": [["say", "Said."], ["answer", reason]] });
    let finished = Pane::start(&world, "finished", &ends("end_turn"));
    let cancelled = Pane::start(&world, "cancelled", &ends("cancelled"));
    let [asked, unread] = ["asked", "unread"].map(|title| Pane::start(&world, title, &hold));
    let request = json!(["request", "a", permission("t1", Some("Run"))]);
    let blocked = Pane::start(
        &world,
        "blocked",
        &json!({ "session/prompt": [request, ["hold"]] }),
    );
    // It reads the cancel and goes on.
    let claimed = Pane::start(
        &world,
        "claimed",
        &json!({ "session/prompt": [["receive"], ["hold"]] }),
    );
    let bare = json!([["result", { "protocolVersion": 1 }]]);
    let gone = Pane::start(
        &world,
        "gone",
        &json!({ "initialize": bare, "session/prompt": hold["session/prompt"] }),
    );
    finished.wait_status(&state, "done");
    cancelled.wait_status(&state, "idle");
    for pane in [&asked, &unread, &claimed, &gone] {
        pane.wait_status(&state, "working");
    }
    blocked.wait_status(&state, "blocked");
    // The server ended before the host's status reached it.
    asked.append(&json!({ "type": "permission", "turn": 1, "id": "r", "title": "Run" }));
    publish_intent(&claimed.control(&state, "cancel-1.intent"), None);
    wait_until("the agent to read the cancel", WAIT, || {
        let cancels = |message: &Value| message["method"] == "session/cancel";
        lines(&claimed.log).iter().any(cancels).then_some(())
    });
    let request = lines(&blocked.record)
        .into_iter()
        .find(|line| line["type"] == "permission");
    let answer = format!("answer-{}", request.unwrap()["id"].as_str().unwrap());

    let panes = [&finished, &cancelled, &blocked, &asked, &unread, &claimed];
    for restarts in 1..=2 {
        end(&mut world.server, &state, restarts, crash);
        if restarts == 1 {
            // Asked for when the last host can no longer take it up.
            for (pane, file) in [(&unread, "cancel-1"), (&blocked, &answer)] {
                wait_until("the host to stop", WAIT, || {
                    let stopped = |line: &Value| line["type"] == "exit";
                    lines(&pane.record).iter().any(stopped).then_some(())
                });
                publish_intent(
                    &pane.control(&state, &format!("{file}.intent")),
                    Some("yes"),
                );
            }
        }
        let dir = world.server.dir.clone();
        world.server = Server::start(&dir, Some(&bin));
        let count = 1 + usize::try_from(restarts).unwrap();
        for pane in panes {
            pane.wait_agents(count);
        }
        std::thread::sleep(SETTLED);
        for pane in panes {
            let agents = pane.wait_agents(count);
            assert_eq!(agents.len(), count);
            pane.assert_last_runs(&agents, restarts);
            assert_eq!(prompts(&pane.log), ["Go."], "{}", pane.block);
        }
    }
    for (pane, reason, round) in [
        (&finished, "end_turn", "completed"),
        (&cancelled, "cancelled", "cancelled"),
        (&blocked, "interrupted", "failed"),
        (&asked, "interrupted", "failed"),
        (&unread, "cancelled", "cancelled"),
        (&claimed, "cancelled", "cancelled"),
    ] {
        assert_eq!(pane.stop_reasons(), [reason]);
        let (ended, note) = pane.round(&state);
        assert_eq!(ended, round, "{note:?}");
    }
    // An agent that cannot open its session again leaves the pane its shell.
    assert_eq!(gone.round(&state).0, "terminated");
    assert_eq!(gone.wait_agents(1).len(), 1);
    assert!(replies(&blocked.log, "a").is_empty());
    for (pane, file, reason) in [
        (&unread, "cancel-1", Some("turn_cut_off")),
        (&blocked, &answer, Some("not_pending")),
        (&claimed, "cancel-1", None),
    ] {
        let done = std::fs::read(pane.control(&state, &format!("{file}.done"))).ok();
        let done = done.map(|text| serde_json::from_slice::<Value>(&text).unwrap());
        let closed = reason.map(|reason| json!({ "outcome": "closed", "reason": reason }));
        assert_eq!(done, closed, "{file}");
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn a_crash_continues_no_turn_that_ended_waited_or_was_to_be_cancelled() {
    no_other_turn_goes_on(true);
}

#[test]
#[ignore = "needs a Rex server"]
fn a_stop_continues_no_turn_that_ended_waited_or_was_to_be_cancelled() {
    no_other_turn_goes_on(false);
}

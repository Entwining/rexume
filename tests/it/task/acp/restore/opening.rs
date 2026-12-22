//! A server that ends again while the agent still opens the session.

use std::path::PathBuf;

use serde_json::json;

use super::{Pane, SETTLED, bin};
use crate::acp::{lines, prompts, publish_intent};
use crate::common::{query, wait_until};
use crate::restore::restart;
use crate::task::{Orchestration, WAIT};

/// A worker whose turn was cut off, once the agent of its restored pane opens the session.
struct Opening {
    world: Orchestration,
    bin: PathBuf,
    worker: Pane,
    crash: bool,
}

impl Opening {
    /// The agent opens the session with the step `until`, which the file `open` ends.
    fn start(crash: bool, until: &str) -> Self {
        let world = Orchestration::start();
        let bin = bin(&world);
        let [open, finish] = ["open", "finish"].map(|file| world.server.dir.join(file));
        let worker = Pane::start(
            &world,
            "opening",
            &json!({
                "session/load": [[until, open], ["replay"]],
                "session/prompt": [
                    ["say", "Half"],
                    ["hold", finish],
                    ["tool", "Read"],
                    ["say", "Whole."],
                    ["answer", "end_turn"]
                ]
            }),
        );
        worker.wait_status(&world.state, "working");
        let mut opening = Self {
            world,
            bin,
            worker,
            crash,
        };
        opening.restart(1);
        opening.wait_loads(1);
        opening.wait_status("working");
        opening
    }

    fn restart(&mut self, ended: i64) {
        let world = &mut self.world;
        restart(
            &mut world.server,
            &world.state,
            &self.bin,
            ended,
            self.crash,
        );
    }

    fn write(&self, file: &str) {
        std::fs::write(self.world.server.dir.join(file), "").unwrap();
    }

    fn wait_loads(&self, count: usize) {
        wait_until("the agent to open the session", WAIT, || {
            let loads = lines(&self.worker.log)
                .iter()
                .filter(|message| message["method"] == "session/load")
                .count();
            (loads >= count).then_some(())
        });
    }

    /// Waits for the status on the server that runs now, which the row's earlier one may equal.
    fn wait_status(&self, status: &str) {
        let read = format!(
            "SELECT 1 FROM block WHERE lineage = '{}' AND instance_id = '{}' AND status = '{status}'",
            self.worker.block,
            self.world.server.instance()
        );
        wait_until(status, WAIT, || query::<i64>(&self.world.state, &read));
    }
}

fn the_turn_still_goes_on_once(crash: bool) {
    let mut opening = Opening::start(crash, "hold");
    opening.write("open");
    opening.write("finish");
    opening.restart(2);
    let worker = &opening.worker;
    let state = &opening.world.state;
    let done = format!(
        "SELECT result FROM task_round WHERE task_id = '{}' AND state = 'completed'",
        worker.id
    );
    let result = wait_until("the round to end", WAIT, || query::<String>(state, &done));
    assert_eq!(result, "Whole.");
    std::thread::sleep(SETTLED);
    let read = prompts(&worker.log);
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(read[1].contains("was cut off"), "{}", read[1]);
    assert_eq!(worker.stop_reasons(), ["end_turn"]);
}

#[test]
#[ignore = "needs a Rex server"]
fn a_crash_while_the_session_opens_leaves_the_turn_to_the_next_restore() {
    the_turn_still_goes_on_once(true);
}

#[test]
#[ignore = "needs a Rex server"]
fn a_stop_while_the_session_opens_leaves_the_turn_to_the_next_restore() {
    the_turn_still_goes_on_once(false);
}

#[test]
#[ignore = "needs a Rex server"]
fn a_turn_whose_continuation_was_dropped_goes_on_after_no_later_end() {
    let mut opening = Opening::start(true, "wait");
    let worker = &opening.worker;
    let control = worker.control(&opening.world.state, "cancel-1.intent");
    publish_intent(&control, None);
    opening.write("open");
    opening.write("finish");
    worker.wait_agents(2);
    opening.wait_status("idle");
    opening.restart(2);
    let worker = &opening.worker;
    worker.wait_agents(3);
    std::thread::sleep(SETTLED);
    assert_eq!(prompts(&worker.log), ["Go."]);
    assert_eq!(worker.stop_reasons(), ["cancelled"]);
    assert_eq!(worker.round(&opening.world.state).0, "cancelled");
}

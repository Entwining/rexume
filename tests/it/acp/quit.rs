//! What becomes of the agent when the person closes it.

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::json;

use super::{Host, WAIT, script};
use crate::common::{alive, wait_until};

pub const WAITING: &str = "Waiting for the agent to exit. Ctrl-C kills it.";
const KILLED: &str = "Rexume kills it";

/// Runs `steps` in a turn once the agent has a child, and returns both processes.
fn turn(host: &Host, then: [&str; 2]) -> [u32; 2] {
    let file = host.file("child");
    host.send("1", &script(&json!([["child", file], then])));
    let child = wait_until("the agent's child", WAIT, || {
        let text = std::fs::read_to_string(&file).ok()?;
        text.strip_suffix('\n')?.parse().ok()
    });
    [host.agent_pid(), child]
}

/// Closes an agent that takes no notice of its input's end, and returns it and its child once the
/// host says that it waits.
fn close_stuck(host: &mut Host) -> [u32; 2] {
    let never = host.file("never");
    let processes = turn(host, ["wait", never.to_str().unwrap()]);
    host.type_in("\x03");
    host.wait_shown("Ctrl-C on an empty line now closes the agent");
    host.type_in("\x03");
    host.wait_shown(WAITING);
    processes
}

fn assert_closed(host: &mut Host, processes: [u32; 2]) {
    assert_eq!(host.exit_code(), Some(0));
    assert!(host.shown().contains(KILLED), "{}", host.shown());
    wait_until("the agent and its child to be gone", WAIT, || {
        (!processes.into_iter().any(alive)).then_some(())
    });
    let types = ["session", "prompt", "end", "exit"];
    let record = host.record();
    assert!(record.iter().map(|line| &line["type"]).eq(types.iter()));
    assert_eq!(record[2]["stop_reason"], "interrupted");
    assert_eq!(record[3]["reason"], "quit");
}

#[test]
fn an_agent_that_goes_on_after_a_quit_is_killed_with_its_child() {
    let mut host = Host::start(None);
    let processes = close_stuck(&mut host);
    // All of it already, since the host may be killed while it waits.
    assert_eq!(host.record().pop().unwrap()["reason"], "quit");
    let done = host.wait_control("cancel-1.done");
    assert_eq!(done, json!({ "outcome": "cancelled" }));
    assert!(host.reads_lines());
    assert!(processes.into_iter().all(alive));
    assert_closed(&mut host, processes);
}

#[test]
fn ctrl_c_or_a_closed_pane_ends_the_wait_for_a_stuck_agent() {
    for ctrl_c in [true, false] {
        let mut host = Host::start_with_controlling_terminal();
        let processes = close_stuck(&mut host);
        let hurried = Instant::now();
        if ctrl_c {
            host.type_in("\x03");
        } else {
            host.signal("HUP");
        }
        assert_closed(&mut host, processes);
        assert!(hurried.elapsed() < Duration::from_secs(4));
    }
}

#[test]
fn an_agent_that_exits_at_its_inputs_end_is_waited_for_and_not_signalled() {
    let mut host = Host::start(None);
    let left = host.file("left");
    let leave = format!("cat >/dev/null; sleep 0.2; : > '{}'", left.display());
    let [_, child] = turn(&host, ["run", &leave]);
    host.type_in("\x04");
    assert_eq!(host.exit_code(), Some(0));
    assert!(left.exists());
    assert!(!host.shown().contains(KILLED));
    let killed = Command::new("kill").arg(child.to_string()).status();
    assert!(killed.unwrap().success(), "its child was signalled");
}

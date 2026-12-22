//! The last host and its agent, when they still run.

use std::os::unix::process::CommandExt as _;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use super::{CONTINUATION, cut, hold};
use crate::acp::{Host, script};
use crate::common::{Running, alive};

#[test]
fn a_conversation_reopens_once_its_last_host_is_gone_and_never_beside_it() {
    let mut first = Host::start(None);
    first.send("1", &script(&hold()));
    first.wait_prompts(1);
    first.save(&json!({}));
    let mut refused = first.reopen(&["--continue", CONTINUATION]);
    assert_eq!(refused.exit_code(), Some(1));
    refused.wait_shown("Waiting for the conversation's last process to stop.");
    refused.wait_shown("still open in another `rexume acp`");
    assert_eq!(first.types(), ["session", "prompt"]);

    let second = first.reopen(&["--continue", CONTINUATION]);
    second.wait_shown("Waiting for the conversation's last process to stop.");
    first.signal("HUP");
    first.exit_code();
    assert_eq!(second.wait_end(2)["answer"], CONTINUATION);
    assert_eq!(
        second.types(),
        ["session", "prompt", "exit", "session", "prompt", "end"]
    );
}

#[test]
fn an_agent_that_outlives_its_host_is_killed_before_the_next_one_starts() {
    let dir = tempfile::tempdir().unwrap();
    let never = dir.path().join("never");
    let host = cut(&json!([["wait", never]]));
    // The new agent's tools still end on Ctrl-C.
    let survived = dir.path().join("survived");
    let interrupt = format!("kill -INT $$; : > {}", survived.display());
    host.save(&json!({ "session/prompt": [["run", interrupt], ["answer", "end_turn"]] }));
    let last = host.agent_pid();
    assert!(alive(last));
    let host = host.reopen(&["--continue", CONTINUATION]);
    host.wait_shown(&format!("last agent (process {last}) to stop"));
    host.wait_end(2);
    assert!(!alive(last));
    host.wait_shown("Rexume kills it");
    assert!(!survived.exists());
}

#[test]
fn a_process_that_got_the_last_agents_id_is_left_alone() {
    let mut other = Command::new("/bin/sleep");
    let other = Running(other.arg("60").process_group(0).spawn().unwrap());
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let now = i64::try_from(now.as_millis()).unwrap();
    // It started after the agent did, or so long before that it cannot be the agent.
    for started in [now - 60_000, now + 60_000] {
        let host = cut(&hold());
        host.save(&json!({}));
        let mut record = host.record();
        record[0]["pid"] = other.0.id().into();
        record[0]["started"] = started.into();
        let record: String = record.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(host.record_path().unwrap(), record).unwrap();
        let host = host.reopen(&["--continue", CONTINUATION]);
        host.wait_end(2);
        host.wait_shown("state=done");
        assert!(!host.shown().contains("last agent"), "{started}");
        assert!(alive(other.0.id()));
    }
}

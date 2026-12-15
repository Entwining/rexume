use std::io::Write as _;
use std::process::Stdio;

use super::*;
use crate::common::Daemon;

#[test]
#[ignore = "needs a Rex server"]
fn a_wait_takes_over_after_a_crash_without_replaying_a_question() {
    let mut world = Orchestration::start();
    let Orchestration {
        server,
        state,
        _daemon: daemon,
        owner,
        id,
        ..
    } = &mut world;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let mut conn = db(state);
    let tx = conn.transaction().unwrap();
    tx.execute(
        "INSERT INTO conversation (runtime,native_id,transcript,resumable,reported_at)
         VALUES ('codex','w',?1,1,1)",
        [file.path().to_str().unwrap()],
    )
    .unwrap();
    tx.execute_batch(
        "UPDATE occupant SET instance_id=(SELECT instance_id FROM epoch);
         UPDATE occupant SET runtime='codex',native_id='w',start_position=0 WHERE native_id='worker';
         UPDATE task SET worker_runtime='codex',worker_native_id='w',position=0;
         UPDATE block SET status='working',status_pid=fg_pid;",
    ).unwrap();
    tx.commit().unwrap();
    let start = || {
        task_command(
            server,
            state,
            owner,
            &["wait", id, "--questions", "--timeout", "12"],
        )
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
    };
    let holds = |pid: u32| {
        wait_until("the new holder", WAIT, || {
            query::<u32>(
                state,
                "SELECT waiter_pid FROM task_round WHERE waiter_pid IS NOT NULL",
            )
            .filter(|p| *p == pid)
        })
    };
    let ask = |file: &mut tempfile::NamedTempFile, item: &str| {
        writeln!(
            file,
            "{}",
            json!({"type":"event_msg","payload":{"type":"item_completed",
            "thread_id":"w","turn_id":"t","item":{"type":"AgentMessage","delivery":"async",
            "id":item,"questions":[{"title":"Private choice"}]}}})
        )
        .unwrap();
    };
    ask(&mut file, "before");
    let mut first = start();
    holds(first.id());
    let second = start();
    first.kill().unwrap();
    first.wait().unwrap();
    holds(second.id());
    let third = start();
    // Start a competing wait and give the holder time to install its file watch.
    std::thread::sleep(Duration::from_millis(300));
    ask(&mut file, "during");
    let hint = second.wait_with_output().unwrap();
    assert_eq!(hint.status.code(), Some(4));
    let task: Value = serde_json::from_slice(&hint.stdout).unwrap();
    assert!(task["question_hint"].is_string());
    assert!(!task.to_string().contains("Private choice"));
    assert_eq!(task["state"], "running");
    assert!(task["blocked"].is_null());
    holds(third.id());
    daemon.stop();
    let _restarted = Daemon::start(server, state);
    wait_until("the next epoch", WAIT, || {
        query::<i64>(state, "SELECT id FROM epoch WHERE id>1")
    });
    writeln!(
        file,
        "{}",
        json!({"type":"event_msg","payload":{"type":"task_complete",
        "turn_id":"t","last_agent_message":"done"}})
    )
    .unwrap();
    let result = third.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(0));
    let task: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(task["result"], "done");
    assert!(task.get("question_hint").is_none());
}

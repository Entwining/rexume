use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::common::rexume;

fn owner(dir: &Path) -> std::path::PathBuf {
    let state = dir.join("state");
    let state_arg = state.to_string_lossy();
    // It creates the database before it finds that it runs outside a pane.
    rexume(&["task", "list", "--state-dir", &state_arg], &[], "");
    db(&state)
        .execute_batch(
            r#"INSERT INTO conversation (runtime, native_id, resumable, reported_at)
                 VALUES ('claude', 'owner', 1, 0), ('claude', 'worker', 1, 0);
               INSERT INTO live (instance_id, live_id, lineage) VALUES ('i1', 'block:o', 'o');
               INSERT INTO occupant (block_lineage, runtime, native_id, pid, reported_at)
                 VALUES ('o', 'claude', 'owner', 1, 0);"#,
        )
        .unwrap();
    let rex = dir.join("rex");
    std::fs::write(
        &rex,
        "#!/bin/sh\ncat >/dev/null\necho '{\"instance_id\":\"i1\"}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&rex, std::fs::Permissions::from_mode(0o755)).unwrap();
    state
}

fn release(dir: &Path, ids: &[&str]) -> Output {
    let state = dir.join("state");
    let mut args = vec!["task", "--state-dir", state.to_str().unwrap(), "release"];
    args.extend_from_slice(ids);
    rexume(
        &args,
        &[
            ("REX_BLOCK", "block:o"),
            ("REX_SERVER", "unix:///stand-in"),
            ("PATH", &format!("{}:/usr/bin:/bin", dir.display())),
        ],
        "",
    )
}

#[test]
fn a_batch_releases_only_when_every_worker_can_be_released() {
    let dir = tempfile::tempdir().unwrap();
    let state = owner(dir.path());
    let conn = db(&state);
    conn.execute_batch(
        "INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage, keep_pane, created_at)
         VALUES ('a', 'first', 'claude', 'owner', 'wa', 0, 0),
                ('b', 'second', 'claude', 'owner', 'wb', 1, 0);
         INSERT INTO task_round (task_id, round, state, created_at, finished_at, result_ref, result)
         VALUES ('a', 1, 'completed', 0, 1, 'ref', 'already read'),
                ('b', 1, 'running', 0, NULL, NULL, NULL);",
    )
    .unwrap();
    let both = || release(dir.path(), &["a", "b"]);
    let (code, message) = failure(&both());
    assert_eq!(code, Some(1));
    assert!(message.contains("task b is running"), "{message}");
    let changes = || {
        query::<i64>(
            &state,
            "SELECT count(t.released_at) + count(r.acked_at)
             FROM task t JOIN task_round r ON t.id = r.task_id",
        )
    };
    assert_eq!(changes(), Some(0));
    conn.execute(
        "UPDATE task_round SET state = 'failed', finished_at = 2 WHERE task_id = 'b'",
        [],
    )
    .unwrap();
    let held = std::fs::File::open(state.join("task-locks/b")).unwrap();
    held.lock_shared().unwrap();
    assert!(failure(&both()).1.contains("task b is busy"));
    drop(held);
    assert!(
        failure(&release(dir.path(), &["a", "a"]))
            .1
            .contains("given twice")
    );
    assert_eq!(changes(), Some(0));
    conn.execute_batch(
        "INSERT INTO notice (id, task_id, round, kind, state, created_at)
           VALUES ('n', 'b', 1, 'finished', 'pending', 2)",
    )
    .unwrap();
    let (_, message) = failure(&both());
    assert!(message.contains("task show b --round 1"), "{message}");
    assert!(message.contains("task ack b --round 1"), "{message}");
    assert_eq!(changes(), Some(0));
    conn.execute("UPDATE notice SET state = 'superseded' WHERE id = 'n'", [])
        .unwrap();
    let output = both();
    assert_eq!(failure(&output), (Some(0), String::new()));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"version":1, "released":["a", "b"]})
    );
    assert_eq!(changes(), Some(4));
    assert_eq!(both().stdout, output.stdout);
    let single = release(dir.path(), &["a"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&single.stdout).unwrap()["result"],
        "already read"
    );
}

/// No daemon runs, so only the command can save the answer.
#[test]
fn a_release_saves_the_answer_to_the_request_its_worker_waited_on() {
    let dir = tempfile::tempdir().unwrap();
    let state = owner(dir.path());
    db(&state)
        .execute_batch(
            r#"INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage,
                   worker_runtime, worker_native_id, keep_pane, created_at)
                 VALUES ('t', 'review', 'claude', 'owner', 'w', 'claude', 'worker', 0, 0);
               INSERT INTO task_round (task_id, round, state, created_at, finished_at)
                 VALUES ('t', 1, 'cancelled', 0, 1);
               INSERT INTO blocked_episode (id, task_id, started_at, input_request)
                 VALUES ('e', 't', 1, '{"type":"permission","id":"a","title":"Run a command"}');"#,
        )
        .unwrap();
    std::fs::create_dir_all(state.join("claude")).unwrap();
    std::fs::write(
        state.join("claude/worker.jsonl"),
        r#"{"event":"prompt","prompt_id":"p1","token":null}
{"event":"permission","id":"a","title":"Run a command"}
{"event":"permission_end","id":"a","outcome":"selected","option":"o1","by":"pane"}
"#,
    )
    .unwrap();
    let output = release(dir.path(), &["t"]);
    assert_eq!(failure(&output), (Some(0), String::new()));
    let saved: Option<String> = query(
        &state,
        "SELECT end_reason || ' ' || input_response FROM blocked_episode",
    );
    assert_eq!(
        saved.as_deref(),
        Some(r#"task_released {"outcome":"selected","option":"o1","by":"pane"}"#)
    );
}

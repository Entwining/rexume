use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::common::rexume;

/// No daemon runs, so only the command can save the answer.
#[test]
fn a_release_saves_the_answer_to_the_request_its_worker_waited_on() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let state_arg = state.to_string_lossy();
    // It creates the database before it finds that it runs outside a pane.
    rexume(&["task", "list", "--state-dir", &state_arg], &[], "");
    db(&state)
        .execute_batch(
            r#"INSERT INTO conversation (runtime, native_id, resumable, reported_at)
                 VALUES ('claude', 'owner', 1, 0), ('claude', 'worker', 1, 0);
               INSERT INTO live (instance_id, live_id, lineage) VALUES ('i1', 'block:o', 'o');
               INSERT INTO occupant (block_lineage, runtime, native_id, pid, reported_at)
                 VALUES ('o', 'claude', 'owner', 1, 0);
               INSERT INTO task (id, title, owner_runtime, owner_native_id, worker_lineage,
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
    let rex = dir.path().join("rex");
    std::fs::write(
        &rex,
        "#!/bin/sh\ncat >/dev/null\necho '{\"instance_id\":\"i1\"}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&rex, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output = rexume(
        &["task", "release", "t", "--state-dir", &state_arg],
        &[
            ("REX_BLOCK", "block:o"),
            ("REX_SERVER", "unix:///stand-in"),
            ("PATH", &format!("{}:/usr/bin:/bin", dir.path().display())),
        ],
        "",
    );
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

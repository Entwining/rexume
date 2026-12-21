use super::{Orchestration, failure, run_task, task, task_command};

#[test]
#[ignore = "needs a Rex server"]
fn a_socket_path_too_long_to_bind_leaves_the_key_free() {
    let w = Orchestration::start();
    let tmp = w.server.dir.join("x".repeat(110));
    std::fs::create_dir(&tmp).unwrap();
    let mut start = task_command(
        &w.server,
        &w.state,
        &w.owner,
        &[
            "start",
            "--key",
            "once",
            "--title",
            "test",
            "--interactive",
            "--",
            "true",
        ],
    );
    let output = start.env("TMPDIR", &tmp).output().unwrap();
    let (code, error) = failure(&output);
    assert_eq!(code, Some(1));
    assert!(error.contains("failed to bind worker socket"), "{error}");
    assert!(error.contains(tmp.to_str().unwrap()), "{error}");
    assert!(std::fs::read_dir(&tmp).unwrap().next().is_none());

    let short = w.server.dir.join("tmp");
    std::fs::create_dir(&short).unwrap();
    let retry = start.env("TMPDIR", &short).output().unwrap();
    assert!(retry.status.success(), "{:?}", failure(&retry));
    assert!(std::fs::read_dir(short).unwrap().next().is_none());
}

fn assert_reserved(w: &Orchestration, key: &str, id: &str) {
    let blocks = || {
        let list = w.server.call(
            "session.list_blocks",
            &serde_json::json!({"session_id":w.session}),
        );
        list["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["block_id"].as_str().unwrap().to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = blocks();
    let marker = w.state.join("retried");
    let retry = run_task(
        &w.server,
        &w.state,
        &w.owner,
        &[
            "start",
            "--key",
            key,
            "--title",
            "again",
            "--interactive",
            "--",
            "touch",
            marker.to_str().unwrap(),
        ],
    );
    let (code, error) = failure(&retry);
    assert_eq!(code, Some(1));
    assert!(error.contains(id), "{error}");
    assert_eq!(blocks(), before);
    assert!(!marker.try_exists().unwrap());
}

#[test]
#[ignore = "needs a Rex server"]
fn fast_workers_register_before_exec_and_a_retry_cannot_start_another() {
    let w = Orchestration::start();
    let call = |args: &[&str]| task(&w.server, &w.state, &w.owner, args);
    let mut ids = Vec::new();
    for (key, placement) in [("a", "detached"), ("b", "placed")] {
        let output = w.state.join(key);
        let path = output.to_str().unwrap();
        let mut args = vec![
            "start",
            "--key",
            key,
            "--title",
            "worker",
            "--result-file",
            path,
        ];
        if placement == "placed" {
            args.extend(["--tab", "Review"]);
        }
        args.extend([
            "--",
            "sh",
            "-c",
            r#"printf '%s|%s|%s' "$2" "$3" "$4" > "$1""#,
            "sh",
            path,
            "--state-dir",
            "",
            "two words 中文",
        ]);
        let started = call(&args);
        let id = started["id"].as_str().unwrap();
        let list = w.server.call(
            "session.list_blocks",
            &serde_json::json!({"session_id":w.session}),
        );
        assert!(
            list["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["block_id"] == started["worker"] && b["placement"] == placement)
        );
        assert_reserved(&w, key, id);
        ids.push(id.to_owned());
    }
    let first = call(&["wait", &w.id, &ids[0], "--any", "--timeout", "15"]);
    assert_eq!(first["reason"], "finished");
    assert_eq!(first["tasks"][0]["state"], "running");
    assert_eq!(first["tasks"][1]["state"], "completed");
    for args in [
        vec!["wait", &w.id, &w.id, "--any"],
        vec!["wait", &w.id, &ids[0]],
    ] {
        assert_eq!(
            failure(&run_task(&w.server, &w.state, &w.owner, &args)).0,
            Some(1)
        );
    }
    let summary = call(&["wait", &ids[0], &ids[1], "--all", "--timeout", "15"]);
    assert_eq!(summary["reason"], "finished");
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(summary["tasks"][index]["id"], *id);
        let shown = call(&["show", id]);
        assert_eq!(shown["result"], "--state-dir||two words 中文", "{shown}");
        call(&["release", id]);
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn an_exec_failure_ends_an_interactive_round() {
    let w = Orchestration::start();
    let output = run_task(
        &w.server,
        &w.state,
        &w.owner,
        &[
            "start",
            "--key",
            "missing",
            "--title",
            "missing",
            "--interactive",
            "--",
            "/no/such/program",
        ],
    );
    let (code, error) = failure(&output);
    assert_eq!(code, Some(1));
    assert!(error.contains("worker exec failed"), "{error}");
    let list = task(&w.server, &w.state, &w.owner, &["list"]);
    let failed = list["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "missing")
        .unwrap();
    assert_eq!(failed["state"], "failed");
    assert_reserved(&w, "missing", failed["id"].as_str().unwrap());
}

#[test]
#[ignore = "needs a Rex server"]
fn only_the_recipient_can_read_a_handed_off_task() {
    use crate::common::{db, shell_block, shell_pids};
    let w = Orchestration::start();
    let mut block = shell_block("next", &w.state)["block"].take();
    block["session_id"] = serde_json::json!(w.session);
    let created = w.server.call("session.new_block", &block);
    let to = created["block_id"].as_str().unwrap();
    let pid = shell_pids(&w.server, &w.state, &w.session, &[to])[0];
    let conn = db(&w.state);
    conn.execute(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
         VALUES ('codex', 'next', 1, 0)",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO occupant (block_lineage, instance_id, runtime, native_id, pid, reported_at)
         VALUES (?1, (SELECT instance_id FROM epoch ORDER BY id DESC LIMIT 1), 'codex', 'next', ?2, 0)",
         rusqlite::params![to, pid]).unwrap();
    let args = ["handoff", &w.id, "--to", to];
    let lock = std::fs::File::open(w.state.join("task-locks").join(&w.id)).unwrap();
    lock.lock_shared().unwrap();
    assert!(
        failure(&run_task(&w.server, &w.state, &w.owner, &args))
            .1
            .contains("busy")
    );
    drop(lock);
    conn.execute("UPDATE task_round SET round=2 WHERE task_id=?1", [&w.id])
        .unwrap();
    conn.execute(
        "INSERT INTO task_round (task_id,round,state,created_at,finished_at,waiter_pid)
         SELECT task_id,1,'failed',0,1,2147483647 FROM task_round WHERE task_id=?1 AND round=2",
        [&w.id],
    )
    .unwrap();
    let moved = task(&w.server, &w.state, &w.owner, &args);
    assert_eq!(moved["owner"]["native_id"], "next");
    let show = ["show", &w.id];
    assert!(
        failure(&run_task(&w.server, &w.state, &w.owner, &show))
            .1
            .contains("another conversation")
    );
    assert_eq!(task(&w.server, &w.state, to, &show)["worker"], w.worker);
}

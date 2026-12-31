use super::{Orchestration, codex, failure, run_task, task, task_result};

fn participant(w: &Orchestration, block: &str, args: &[&str]) -> std::process::Output {
    if block == w.owner || block == w.worker {
        run_task(&w.server, &w.state, block, args)
    } else {
        codex::run(w, block, "next", args)
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn the_owner_can_protect_a_released_pane_until_cleanup_claims_it() {
    let mut w = Orchestration::start();
    w._daemon.stop();
    let call = |command: &str| task(&w.server, &w.state, &w.owner, &[command, &w.id]);
    call("abandon");
    let released = call("release");
    assert_eq!(released["keep_pane"], false);
    let conn = crate::common::db(&w.state);
    conn.execute("UPDATE task SET pane_state='closing' WHERE id=?1", [&w.id])
        .unwrap();
    let keep = ["keep", w.id.as_str()];
    let (_, error) = failure(&run_task(&w.server, &w.state, &w.owner, &keep));
    assert!(error.contains("open"), "{error}");
    conn.execute(
        "UPDATE task SET pane_state='open', pane_note='put off' WHERE id=?1",
        [&w.id],
    )
    .unwrap();
    let kept = call("keep");
    assert_eq!(kept["keep_pane"], true);
    assert_eq!(kept["released_at"], released["released_at"]);
}

#[test]
#[ignore = "needs a Rex server"]
fn remote_control_cannot_be_abandoned_or_transferred_through_a_scope() {
    let mut w = Orchestration::start();
    let next = recipient(&w);
    w._daemon.stop();
    let call = |args: &[&str]| task(&w.server, &w.state, &w.owner, args);
    let fail = |caller: &str, args: &[&str]| {
        let (status, message) = failure(&participant(&w, caller, args));
        assert_eq!(status, Some(1), "{message}");
        message
    };
    let create = ["scope", "create", "--name", "First", "--goal", "review"];
    let created = call(&create);
    let id = created["id"].as_str().unwrap();
    call(&["scope", "include", id, &w.id]);
    let prepare = prepare_offer(id, &next);
    let conn = crate::common::db(&w.state);
    conn.execute(
        "INSERT INTO remote_execution(operation,task_id,lineage,binding)
                  VALUES ('other','other',?1,'{}')",
        [&next],
    )
    .unwrap();
    assert!(fail(&w.owner, &prepare).contains("worker"));
    let add = ["add", "--worker", &w.owner, "--title", "review"];
    let start = [
        "start",
        "--key",
        "child",
        "--title",
        "review",
        "--interactive",
        "--",
        "true",
    ];
    for args in [&add[..], &start[..], &create[..]] {
        let error = fail(&next, args);
        assert!(error.contains("remote worker cannot delegate"), "{error}");
    }
    conn.execute("UPDATE remote_execution SET ended_at=1", [])
        .unwrap();
    let offer = call(&prepare);
    let transfer = offer["id"].as_str().unwrap();
    let route = serde_json::json!({
        "host":"executor", "session":"session:channel",
        "binding":{"grant_id":"grant", "block":"block:backing", "pid":7, "start_key":123,
            "plan":{"task":w.id, "operation":w.id, "cwd":"/work", "revision":"1".repeat(40),
                    "source":{"host":"layout","instance":"i1"},
                    "target":{"host":"execution","instance":"i2"},
                    "program":"pi", "result_file":null}}
    });
    conn.execute(
        "UPDATE task SET keep_pane=1, worker_runtime=NULL, worker_native_id=NULL, worker_pid=NULL
                  WHERE id=?1",
        [&w.id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO remote_task(task_id,route) VALUES (?1,?2)",
        rusqlite::params![w.id, route],
    )
    .unwrap();
    assert!(fail(&next, &["scope", "accept", transfer]).contains("remote task"));
    call(&["scope", "abort", transfer]);
    assert!(fail(&w.owner, &prepare).contains("remote task"));
    assert!(fail(&w.owner, &["abandon", &w.id]).contains("remote task"));
    let shown = call(&["scope", "show", id]);
    assert_eq!(shown["tasks"][0]["host"], "execution");
    assert_eq!(shown["tasks"][0]["remote"]["block"], "block:backing");
    assert_eq!(shown["tasks"][0]["state"], "running");
    conn.execute(
        "UPDATE task_round SET state='completed', result='ready', result_ref='result', finished_at=1
         WHERE task_id=?1", [&w.id],
    ).unwrap();
    call(&["release", &w.id]);
    let history = call(&prepare);
    let accept = ["scope", "accept", history["id"].as_str().unwrap()];
    let accepted = task_result(participant(&w, &next, &accept), &accept);
    assert_eq!(accepted["state"], "accepted");
}

#[test]
#[ignore = "needs a Rex server"]
fn only_a_scope_requires_the_recipient_to_stay_visible() {
    let mut w = Orchestration::start();
    let to = recipient(&w);
    let to = to.as_str();
    let conn = crate::common::db(&w.state);
    let scope = task(
        &w.server,
        &w.state,
        &w.owner,
        &["scope", "create", "--name", "First", "--goal", "check"],
    );
    let prepare = prepare_offer(scope["id"].as_str().unwrap(), to);
    let offer = task(&w.server, &w.state, &w.owner, &prepare);
    let transfer = offer["id"].as_str().unwrap();
    w._daemon.stop();
    w.server.call(
        "session.detach_block",
        &serde_json::json!({"session_id":w.session, "block_id":to}),
    );
    let accept = ["scope", "accept", transfer];
    let (_, error) = failure(&participant(&w, to, &accept));
    assert!(error.contains("visible tab"), "{error}");
    task(&w.server, &w.state, &w.owner, &["scope", "abort", transfer]);
    let (_, error) = failure(&run_task(&w.server, &w.state, &w.owner, &prepare));
    assert!(error.contains("visible tab"), "{error}");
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
    assert_eq!(
        task_result(participant(&w, to, &show), &show)["worker"],
        w.worker
    );
}

fn prepare_offer<'a>(scope: &'a str, to: &'a str) -> [&'a str; 9] {
    [
        "scope",
        "prepare",
        scope,
        "--to",
        to,
        "--name",
        "Second",
        "--context",
        "read evidence",
    ]
}

fn recipient(w: &Orchestration) -> String {
    use crate::common::{db, shell_block, shell_pids};
    let layout = shell_block("next", &w.state);
    let args =
        serde_json::json!({"session_id":w.session, "layout":layout, "window_label":"Second"});
    let created = w.server.call("session.new_window", &args)["block_ids"][0].take();
    let to = created.as_str().unwrap();
    let pid = shell_pids(&w.server, &w.state, &w.session, &[to])[0];
    super::wait_until("the visible tab to be recorded", super::WAIT, || {
        crate::common::query::<String>(
            &w.state,
            &format!("SELECT window_id FROM block WHERE lineage='{to}' AND window_id IS NOT NULL"),
        )
    });
    let conn = db(&w.state);
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
         VALUES ('codex', 'next', 1, 0), ('codex', 'side', 1, 1);
         INSERT INTO codex_side VALUES ('side','next','host');",
    )
    .unwrap();
    conn.execute("INSERT INTO occupant (block_lineage, instance_id, runtime, native_id, pid, reported_at, binding_id)
         VALUES (?1, (SELECT instance_id FROM epoch ORDER BY id DESC LIMIT 1), 'codex', 'next', ?2, 0, 'host')",
         rusqlite::params![to, pid]).unwrap();
    to.to_owned()
}

#[test]
#[ignore = "needs a Rex server"]
fn the_designated_conversation_accepts_the_whole_scope_once() {
    let w = Orchestration::start();
    let to = recipient(&w);
    let run = |block: &str, args: &[&str]| participant(&w, block, args);
    let call = |block: &str, args: &[&str]| task_result(run(block, args), args);
    let refused = |block: &str, args: &[&str]| {
        assert_eq!(failure(&run(block, args)).0, Some(1));
    };
    let created = call(
        &w.owner,
        &["scope", "create", "--name", "First", "--goal", "check"],
    );
    let scope = created["id"].as_str().unwrap();
    for item in ["approval", "delivery"] {
        call(
            &w.owner,
            &["scope", "record", scope, item, "open", "investigate"],
        );
    }
    call(
        &w.owner,
        &[
            "scope",
            "record",
            scope,
            "delivery",
            "waiting",
            "user approval",
            "--evidence",
            "draft",
        ],
    );
    call(&w.owner, &["scope", "include", scope, &w.id]);
    let other = call(
        &w.owner,
        &[
            "start",
            "--scope",
            scope,
            "--key",
            "other",
            "--title",
            "second",
            "--interactive",
            "--",
            "sleep",
            "60",
        ],
    );
    let second = other["id"].as_str().unwrap();
    refused(&w.owner, &["handoff", &w.id, "--to", &to]);
    let offer = call(&w.owner, &prepare_offer(scope, &to));
    let transfer = offer["id"].as_str().unwrap();
    refused(&w.owner, &["scope", "accept", transfer]);
    refused(&w.owner, &["send", &w.id, "--message", "later"]);
    refused(&to, &["show", &w.id]);
    assert_eq!(call(&to, &["scope", "show", scope])["transfer"], transfer);
    let accept = ["scope", "accept", transfer];
    let (_, error) = failure(&codex::run(&w, &to, "side", &accept));
    assert!(error.contains("no transfer"), "{error}");
    let accepted = call(&to, &accept);
    assert_eq!(accepted["generation"], 2);
    assert_eq!(call(&to, &accept), accepted);
    assert_eq!(call(&w.owner, &["scope", "status", transfer]), accepted);
    refused(&w.owner, &["scope", "abort", transfer]);
    refused(&w.owner, &["scope", "show", scope]);
    for id in [&w.id[..], second] {
        refused(&w.owner, &["show", id]);
        let prior = call(&w.owner, &["list", id]);
        assert_eq!(prior["tasks"], serde_json::json!([]));
        assert_eq!(call(&to, &["show", id])["id"], id);
    }
    assert_eq!(
        call(&w.worker, &["scope", "list"])["assignments"][0]["coordinator"],
        "Second"
    );
    crate::common::claude::turn(&w.state, "worker", "p1", "check", Some("Ready."));
    let result = call(&to, &["wait", &w.id, "--timeout", "20"]);
    assert_eq!(result["result"], "Ready.");
    let pending = run(&to, &["scope", "finish", scope]);
    assert_eq!(pending.status.code(), Some(3));
    let view: serde_json::Value = serde_json::from_slice(&pending.stdout).unwrap();
    let outstanding = view["outstanding"].as_array().unwrap();
    assert_eq!(outstanding.len(), 5);
    assert!(outstanding.iter().any(|entry| entry["task"] == w.id));
    assert!(outstanding.iter().any(|entry| entry["task"] == second));
    assert_eq!(view["items"][1]["state"], "waiting");
    assert_eq!(view["items"][1]["evidence"], "draft");
}

use serde_json::Value;

use super::{Orchestration, failure, run_task, task, task_command};

#[test]
#[ignore = "needs a Rex server"]
fn a_disposable_run_closes_on_success_but_its_answer_stays_unacknowledged() {
    let w = Orchestration::start();
    let call = |args: &[&str]| task(&w.server, &w.state, &w.owner, args);
    let path = w.state.join("answer");
    let file = path.to_str().unwrap();
    let lookup = ["lookup", "--key", "build"];
    assert!(call(&lookup)["id"].is_null());
    let run = call(&[
        "start",
        "--key",
        "build",
        "--title",
        "build",
        "--result-file",
        file,
        "--once",
        "--",
        "sh",
        "-c",
        r#"printf done > "$1""#,
        "sh",
        file,
    ]);
    let id = run["id"].as_str().unwrap();
    assert_eq!(call(&lookup)["id"], id);
    let answer = super::wait_until("the disposable pane to close", super::WAIT, || {
        let value = call(&["show", id]);
        (value["pane"]["state"] == "closed").then_some(value)
    });
    assert!(answer["released_at"].is_number());
    assert!(answer["acked_at"].is_null());
    let listed = call(&["list", id]);
    assert_eq!(
        listed["tasks"][0]["unacknowledged_rounds"],
        serde_json::json!([{"round":1,"state":"completed"}])
    );
    assert_eq!(answer["result"], "done");
    assert!(call(&["ack", id])["acked_at"].is_number());

    let kept = call(&["keep", &w.id]);
    assert_eq!(kept["keep_pane"], true);
    assert!(kept["released_at"].is_null());
    assert_eq!(call(&["keep", &w.id])["state"], "running");
    call(&["abandon", &w.id]);
    let released = call(&["release", &w.id]);
    assert_eq!(released["keep_pane"], true);
    assert_eq!(released["worker"], w.worker);
}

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
    let summary = call(&[
        "wait",
        &ids[0],
        &ids[1],
        "--all",
        "--results",
        "--timeout",
        "15",
    ]);
    assert_eq!(summary["reason"], "finished");
    for (index, id) in ids.iter().enumerate() {
        let entry = &summary["tasks"][index];
        assert_eq!(entry["id"], *id);
        assert_eq!(
            entry["task"]["result"], "--state-dir||two words 中文",
            "{entry}"
        );
        assert_eq!(entry["task"], call(&["show", id, "--round", "1"]));
    }
    assert_eq!(
        call(&["release", &ids[0], &ids[1]])["released"],
        serde_json::json!(ids)
    );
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

/// An agent that asks whether to trust its folder runs no hook until it is answered, and one told
/// no exits without a conversation.
#[test]
#[ignore = "needs a Rex server"]
fn a_worker_stopped_before_its_conversation_starts_is_told_to_its_owner() {
    let w = Orchestration::start();
    let script = r"printf '\033]7501;state=blocked:kind=question\033\\'; read -r answer; exit 7";
    let started = task(
        &w.server,
        &w.state,
        &w.owner,
        &[
            "start",
            "--key",
            "trust",
            "--title",
            "trust",
            "--interactive",
            "--",
            "sh",
            "-c",
            script,
        ],
    );
    let id = started["id"].as_str().unwrap();
    let wait = |more: &[&str]| {
        let args = [&["wait", id, "--timeout", "20"], more].concat();
        let output = run_task(&w.server, &w.state, &w.owner, &args);
        let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code(), printed)
    };

    let (code, blocked) = wait(&[]);
    assert_eq!(code, Some(3), "{blocked}");
    assert_eq!(blocked["worker_blocked"]["kind"], "question");
    assert!(blocked["worker_conversation"].is_null());

    let answered = w
        .server
        .cli()
        .args(["send", "-s", &w.session, "-b"])
        .arg(started["worker"].as_str().unwrap())
        .arg("no\n")
        .status()
        .unwrap();
    assert!(answered.success());
    let seen = blocked["blocked_episode_id"].as_str().unwrap();
    let (_, ended) = wait(&["--seen", seen]);
    assert_eq!(ended["state"], "failed", "{ended}");
    assert_eq!(ended["note"], "exited 7 before it started a conversation");
}

use std::path::Path;

use serde_json::{Value, json};

use super::{Orchestration, WAIT, snapshot::git, task_command};
use crate::common::{Daemon, REXUME, Server, query, rex_bin, wait_until};

#[test]
#[ignore = "needs two isolated Rex servers with forwarding"]
fn a_remote_file_run_uses_the_executor_and_leaves_both_sessions_intact() {
    file_run(false);
}

#[test]
#[ignore = "needs two isolated Rex servers with forwarding"]
fn a_result_saved_during_a_disconnect_arrives_without_repeating_the_command() {
    file_run(true);
}

fn start_executor(target: &Server, state: &Path) -> Daemon {
    let previous = query::<i64>(state, "SELECT id FROM epoch ORDER BY id DESC LIMIT 1");
    let daemon = Daemon::start_with(target, state, &[("REXUME_REMOTE", "1")]);
    wait_until("executor listening", WAIT, || {
        state.join("remote.sock").exists().then_some(())?;
        query::<i64>(state, "SELECT id FROM epoch WHERE ended_at IS NULL")
            .filter(|id| Some(*id) != previous)
    });
    daemon
}

fn run_task(w: &Orchestration, args: &[&str]) -> Value {
    let output = task_command(&w.server, &w.state, &w.owner, args)
        .env("HOME", w.server.dir.join("home"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()
}

fn file_run(disconnect: bool) {
    let w = Orchestration::start();
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(REXUME, bin.join("rexume")).unwrap();
    std::os::unix::fs::symlink(rex_bin(), bin.join("rex")).unwrap();
    let target = Server::start(&root, Some(&bin));
    let state = root.join("home/.local/state/rexume");
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    let mut daemon = start_executor(&target, &state);
    let host = target.call("server.status", &json!({}))["host_id"].clone();
    let session = target.call("session.create", &json!({"label":"transport"}));
    let label = "Build host";
    w.server.call(
        "hosts.put",
        &json!({"host":{"id":format!("host:{}", uuid::Uuid::now_v7()),"endpoints":[target.endpoint()],"label":label}}),
    );
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
    let revision = git(&repo, &["rev-parse", "HEAD"]);
    let file = repo.join("answer");
    let call = |args: &[&str]| run_task(&w, args);
    let path = |p: &Path| p.to_str().unwrap().to_string();
    let run = call(&[
        "start",
        "--key",
        "run",
        "--title",
        "build",
        "--host",
        label,
        "--cwd",
        &path(&repo),
        "--revision",
        &revision,
        "--channel-session",
        session["session_id"].as_str().unwrap(),
        "--once",
        "--result-file",
        &path(&file),
        "--",
        "sh",
        "-c",
        r#"printf x >> starts
           while [ ! -f ready ]; do sleep 0.05; done
           printf '%s' "$REX_BLOCK" > answer"#,
    ]);
    let id = run["id"].as_str().unwrap();
    if disconnect {
        wait_until("receipt and running command", WAIT, || {
            (repo.join("starts").exists() && call(&["show", id])["remote"]["cursor"] == 1)
                .then_some(())
        });
        daemon.stop();
        wait_until("disconnected forward", WAIT, || {
            call(&["show", id])["remote"]["note"]
                .is_string()
                .then_some(())
        });
    }
    std::fs::write(repo.join("ready"), "").unwrap();
    let _restarted = disconnect.then(|| {
        wait_until("durable result without a receiver", WAIT, || {
            query::<i64>(
                &state,
                "SELECT ended_at FROM remote_execution WHERE ended_at IS NOT NULL",
            )
        });
        let daemon = start_executor(&target, &state);
        call(&["reconnect", id]);
        daemon
    });
    let result = call(&["wait", id, "--timeout", "15"]);
    assert_eq!(result["state"], "completed", "{result}");
    assert_eq!(std::fs::read(repo.join("starts")).unwrap(), b"x");
    assert_eq!(result["remote"]["host_id"], host);
    assert_eq!(result["result"], result["remote"]["block"]);
    assert_ne!(result["result"], run["worker"]);
    assert!(result["released_at"].is_i64());
    assert!(result["acked_at"].is_null());
    let sessions = |s: &Server| {
        s.call("session.list", &json!({}))["sessions"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(sessions(&w.server).len(), 1);
    wait_until("released proxy to close", WAIT, || {
        let state = call(&["show", id]);
        (state["pane"]["state"] == "closed").then_some(())
    });
    wait_until("remote pane removed", WAIT, || {
        let remaining = sessions(&target);
        (remaining.len() == 1 && remaining[0]["session_id"] == session["session_id"]).then_some(())
    });
}

use std::path::Path;

use serde_json::{Value, json};

use super::{Orchestration, WAIT, detached::placements, snapshot::git, task_command};
use crate::common::{Daemon, REXUME, Server, db, query, rex_bin, wait_until};

enum Scenario {
    Conflict,
    Disconnect,
    OwnerChange,
    RevisionChange,
}

#[test]
#[ignore = "needs two isolated Rex servers with forwarding"]
fn a_remote_result_path_conflict_leaves_both_sessions_intact_and_the_scope_finishable() {
    file_run(Scenario::Conflict);
}

#[test]
#[ignore = "needs two isolated Rex servers with forwarding"]
fn a_side_chat_collects_a_remote_result_after_disconnect_without_repeating_the_command() {
    file_run(Scenario::Disconnect);
}

#[test]
#[ignore = "needs two isolated Rex servers with forwarding"]
fn a_side_chat_that_lost_its_host_after_reservation_cannot_start_the_remote_worker() {
    file_run(Scenario::OwnerChange);
}

#[test]
#[ignore = "needs two isolated Rex servers with forwarding"]
fn a_changed_revision_fails_the_registered_round_without_starting_the_command() {
    file_run(Scenario::RevisionChange);
}

fn start_executor(target: &Server, state: &Path) -> Daemon {
    let previous = query::<i64>(state, "SELECT id FROM epoch ORDER BY id DESC LIMIT 1");
    let daemon = Daemon::start_with(target, state, &[]);
    wait_until("executor listening", WAIT, || {
        state.join("remote.sock").exists().then_some(())?;
        query::<i64>(state, "SELECT id FROM epoch WHERE ended_at IS NULL")
            .filter(|id| Some(*id) != previous)
    });
    daemon
}

fn invoke(w: &Orchestration, args: &[&str]) -> std::process::Output {
    task_command(&w.server, &w.state, &w.owner, args)
        .env("HOME", w.server.dir.join("home"))
        .env("CODEX_THREAD_ID", "side")
        .output()
        .unwrap()
}

fn run_task(w: &Orchestration, args: &[&str]) -> Value {
    let output = invoke(w, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()
}

fn start_args<'a>(spec: &[&'a str], key: &'a str, file: &'a Path) -> Vec<&'a str> {
    let path = file.to_str().unwrap();
    let mut args = vec!["start", "--key", key, "--result-file", path];
    args.extend_from_slice(spec);
    args
}

fn reject_path(
    w: &Orchestration,
    scope: &str,
    spec: &[&str],
    key: &str,
    file: &Path,
    reason: &str,
) {
    let before = placements(&w.server, &w.session);
    let output = invoke(w, &start_args(spec, key, file));
    let (status, error) = super::failure(&output);
    assert_eq!(status, Some(1), "{error}");
    assert_eq!(placements(&w.server, &w.session), before, "{error}");
    assert!(error.contains(reason), "{error}");
    assert!(error.contains("no worker was started"), "{error}");
    assert!(
        error.contains(&format!("scope dismiss {scope} ")),
        "{error}"
    );
    let lookup = run_task(w, &["lookup", "--key", key]);
    let id = lookup["id"].as_str().unwrap();
    run_task(w, &["scope", "dismiss", scope, id]);
}

fn reject_changed_owner(w: &Orchestration, args: &[&str], repo: &Path) {
    db(&w.state)
        .execute_batch(
            "CREATE TRIGGER replace_host AFTER INSERT ON task_start BEGIN
               UPDATE occupant SET binding_id='replacement' WHERE native_id='main';
             END;",
        )
        .unwrap();
    let (_, error) = super::failure(&invoke(w, args));
    assert!(error.contains("owner changed conversations"), "{error}");
    assert!(!repo.join("starts").exists());
    assert_eq!(
        query::<i64>(&w.state, "SELECT count(*) FROM remote_task"),
        Some(0)
    );
}

fn reject_changed_revision(w: &Orchestration, scope: &str, args: &[&str], repo: &Path) {
    assert!(!invoke(w, args).status.success());
    let lookup = run_task(w, &["lookup", "--key", "run"]);
    let id = lookup["id"].as_str().unwrap();
    let result = run_task(w, &["wait", id, "--timeout", "15"]);
    assert_eq!(result["state"], "failed", "{result}");
    assert!(
        result["note"]
            .as_str()
            .unwrap()
            .contains("wrong Git revision")
    );
    assert!(!repo.join("starts").exists());
    run_task(w, &["ack", id]);
    run_task(w, &["release", id]);
    assert!(run_task(w, &["scope", "finish", scope])["finished_at"].is_i64());
}

fn checkout(repo: &Path, bin: &Path, scenario: &Scenario) -> String {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir(repo).unwrap();
    git(repo, &["init", "-q"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    if matches!(scenario, Scenario::RevisionChange) {
        git(repo, &["tag", "base"]);
        git(repo, &["commit", "--allow-empty", "-qm", "launch"]);
        // The first verification reads the requested revision. Move HEAD
        // before returning that answer, so only the second check can fail.
        let wrapper = bin.join("git");
        std::fs::write(
            &wrapper,
            r#"#!/bin/sh
/usr/bin/git "$@" || exit 1
case "$*" in
    *'HEAD^{commit}') exec /usr/bin/git update-ref HEAD refs/tags/base ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(repo, &["rev-parse", "HEAD"])
}

fn disconnect_executor(w: &Orchestration, daemon: &mut Daemon, repo: &Path, id: &str) {
    let remote = || run_task(w, &["show", id]);
    wait_until("receipt and running command", WAIT, || {
        (repo.join("starts").exists() && remote()["remote"]["cursor"] == 1).then_some(())
    });
    daemon.stop();
    wait_until("disconnected forward", WAIT, || {
        remote()["remote"]["note"].is_string().then_some(())
    });
}

fn file_run(scenario: Scenario) {
    let w = Orchestration::start();
    if matches!(scenario, Scenario::Disconnect | Scenario::OwnerChange) {
        super::codex::share(&w, &w.owner);
    }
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
    let revision = checkout(&repo, &bin, &scenario);
    let file = repo.join("answer");
    let call = |args: &[&str]| run_task(&w, args);
    let created = call(&["scope", "create", "--name", "Build", "--goal", "test"]);
    let scope = created["id"].as_str().unwrap();
    let spec = [
        "--scope",
        scope,
        "--title",
        "build",
        "--host",
        label,
        "--cwd",
        repo.to_str().unwrap(),
        "--revision",
        &revision,
        "--channel-session",
        session["session_id"].as_str().unwrap(),
        "--once",
        "--",
        "sh",
        "-c",
        r#"printf x >> starts
           while [ ! -f ready ]; do sleep 0.05; done
           printf '%s' "$REX_BLOCK" > answer"#,
    ];
    if matches!(scenario, Scenario::Conflict) {
        let link = root.join("alias");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        reject_path(&w, scope, &spec, "alias", &link.join("answer"), "pwd -P");
    }
    let args = start_args(&spec, "run", &file);
    let disconnect = match scenario {
        Scenario::OwnerChange => return reject_changed_owner(&w, &args, &repo),
        Scenario::RevisionChange => return reject_changed_revision(&w, scope, &args, &repo),
        Scenario::Conflict => false,
        Scenario::Disconnect => true,
    };
    let run = call(&args);
    let id = run["id"].as_str().unwrap();
    if disconnect {
        let other = super::codex::run(&w, &w.owner, "main", &["show", id]);
        assert!(super::failure(&other).1.contains("another conversation"));
        disconnect_executor(&w, &mut daemon, &repo, id);
    } else {
        let conflict = "still uses this result file";
        reject_path(&w, scope, &spec, "duplicate", &file, conflict);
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
    call(&["ack", id]);
    assert!(call(&["scope", "finish", scope])["finished_at"].is_i64());
    check_sessions(&w, &target, &session, id);
}

fn check_sessions(w: &Orchestration, target: &Server, session: &Value, id: &str) {
    let sessions = |s: &Server| {
        s.call("session.list", &json!({}))["sessions"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(sessions(&w.server).len(), 1);
    wait_until("released proxy to close", WAIT, || {
        let state = run_task(w, &["show", id]);
        (state["pane"]["state"] == "closed").then_some(())
    });
    wait_until("remote pane removed", WAIT, || {
        let remaining = sessions(target);
        (remaining.len() == 1 && remaining[0]["session_id"] == session["session_id"]).then_some(())
    });
}

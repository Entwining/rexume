use super::{Orchestration, failure, run_task, task, task_command, task_result};
use crate::common::{claude, db};

pub(super) fn run(
    w: &Orchestration,
    block: &str,
    thread: &str,
    args: &[&str],
) -> std::process::Output {
    task_command(&w.server, &w.state, block, args)
        .env("CODEX_THREAD_ID", thread)
        .env("CODEX_SESSION_ID", thread)
        .output()
        .unwrap()
}

pub(super) fn share(w: &Orchestration, block: &str) {
    let conn = db(&w.state);
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('codex', 'main', 1, 1), ('codex', 'side', 1, 2);",
    )
    .unwrap();
    conn.execute(
        "UPDATE occupant SET runtime='codex', native_id='main', transport=NULL WHERE block_lineage=?1",
        [block],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO codex_side SELECT 'side', 'main', binding_id FROM occupant
           WHERE block_lineage=?1",
        [block],
    )
    .unwrap();
}

fn release_first(w: &Orchestration) {
    for command in ["keep", "abandon", "release"] {
        task(&w.server, &w.state, &w.owner, &[command, &w.id]);
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn commands_in_the_same_pane_own_separate_launches_and_scopes() {
    let w = Orchestration::start();
    share(&w, &w.owner);
    let run = |thread: &str, args: &[&str]| run(&w, &w.owner, thread, args);
    let call = |thread: &str, args: &[&str]| task_result(run(thread, args), args);
    let lookup = ["lookup", "--key", "build"];
    for output in [
        run_task(&w.server, &w.state, &w.owner, &lookup),
        run("unreported", &lookup),
        task_command(&w.server, &w.state, &w.owner, &lookup)
            .env("CODEX_THREAD_ID", "side")
            .env("CODEX_SESSION_ID", "main")
            .output()
            .unwrap(),
    ] {
        assert_eq!(failure(&output).0, Some(1));
    }
    for (thread, other) in [("main", "side"), ("side", "main")] {
        let scope = call(
            thread,
            &["scope", "create", "--name", thread, "--goal", "build"],
        );
        let scope = scope["id"].as_str().unwrap();
        assert_eq!(failure(&run(other, &["scope", "show", scope])).0, Some(1));
        assert!(call(thread, &lookup)["id"].is_null());
        let result = w.state.join(thread);
        let file = result.to_str().unwrap();
        let started = call(
            thread,
            &[
                "start",
                "--key",
                "build",
                "--title",
                thread,
                "--scope",
                scope,
                "--result-file",
                file,
                "--",
                "sh",
                "-c",
                r#"printf done > "$1""#,
                "sh",
                file,
            ],
        );
        let id = started["id"].as_str().unwrap();
        assert_eq!(call(thread, &lookup)["id"], id);
        assert_ne!(call(other, &lookup)["id"], id);
        let view = call(thread, &["scope", "show", scope]);
        assert_eq!(view["tasks"][0]["owner_native_id"], thread);
        for args in [
            &["show", id][..],
            &["wait", id, "--timeout", "1"],
            &["answer", id, "request", "no"],
            &["release", id],
        ] {
            let (status, error) = failure(&run(other, args));
            assert_eq!(status, Some(1));
            assert!(error.contains("belongs to another conversation"), "{error}");
        }
        assert_eq!(
            call(thread, &["wait", id, "--timeout", "20"])["result"],
            "done"
        );
        assert!(call(thread, &["release", id])["released_at"].is_number());
        assert!(call(thread, &["scope", "finish", scope])["finished_at"].is_number());
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn a_side_chat_registers_an_existing_worker_and_alone_collects_its_result() {
    let w = Orchestration::start();
    release_first(&w);
    share(&w, &w.owner);
    let call = |args: &[&str]| task_result(run(&w, &w.owner, "side", args), args);
    let added = call(&[
        "add",
        "--worker",
        &w.worker,
        "--title",
        "review",
        "--keep-pane",
    ]);
    let id = added["id"].as_str().unwrap();
    assert_eq!(call(&["list"])["tasks"][0]["id"], id);
    claude::turn(&w.state, "worker", "p1", "check", Some("Reviewed."));
    assert_eq!(
        call(&["wait", id, "--timeout", "20"])["result"],
        "Reviewed."
    );
    call(&["release", id]);
}

#[test]
#[ignore = "needs a Rex server"]
fn a_workers_side_chat_neither_inherits_its_scope_nor_bypasses_once() {
    let w = Orchestration::start();
    release_first(&w);
    share(&w, &w.worker);
    let owner = |args: &[&str]| task(&w.server, &w.state, &w.owner, args);
    let create = ["scope", "create", "--name", "First", "--goal", "review"];
    let scope = owner(&create);
    let scope = scope["id"].as_str().unwrap();
    let result = w.state.join("answer");
    let added = owner(&[
        "add",
        "--worker",
        &w.worker,
        "--title",
        "review",
        "--scope",
        scope,
        "--result-file",
        result.to_str().unwrap(),
    ]);
    let id = added["id"].as_str().unwrap();
    db(&w.state).execute(
        "INSERT INTO task_start (owner_runtime,owner_native_id,request_key,task_id,release_on_result)
           VALUES ('claude','owner','review',?1,1)", [id],
    ).unwrap();
    for thread in ["main", "side"] {
        let run = |args: &[&str]| run(&w, &w.worker, thread, args);
        let (_, error) = failure(&run(&create));
        assert!(error.contains("--once worker cannot delegate"), "{error}");
        let list = ["scope", "list"];
        let view = task_result(run(&list), &list);
        let assignments = view["assignments"].as_array().unwrap();
        assert_eq!(assignments.len(), usize::from(thread == "main"));
    }
}

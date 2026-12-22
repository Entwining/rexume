use serde_json::{Value, json};

use super::{WAIT, restart};
use crate::common::{Daemon, Server, db, query, rexume, shell_block, wait_until};

#[test]
#[ignore = "needs a Rex server"]
fn status_shows_the_error_that_ended_the_latest_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let mut server = Server::start(dir.path(), Some(&bin));
    let _daemon = Daemon::start(&server, &state);
    wait_until("the daemon's first epoch", WAIT, || {
        query::<i64>(&state, "SELECT id FROM epoch")
    });
    server.call(
        "session.create",
        &json!({ "label": "work", "initial_windows": [{ "layout": shell_block("main", dir.path()) }] }),
    );
    let recorded = |server: &Server| {
        let instance = server.instance();
        wait_until("the pane to be recorded", WAIT, || {
            query::<i64>(
                &state,
                &format!("SELECT 1 FROM block WHERE instance_id = '{instance}'"),
            )
        });
    };
    recorded(&server);
    // Refuses every new binding in `live`, which the restore after the restart needs.
    db(&state)
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON live BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    let epoch_error = || {
        let home = dir.path().join("home");
        let output = rexume(
            &["status", "--state-dir", state.to_str().unwrap()],
            &[("HOME", home.to_str().unwrap())],
            "",
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["epoch_error"].clone()
    };
    restart(&mut server, &state, &bin, 1, false);
    let shown = wait_until("the error to show", WAIT, || {
        Some(epoch_error()).filter(|e| !e.is_null())
    });
    assert!(
        shown["error"].as_str().unwrap().contains("refused"),
        "{shown}"
    );

    db(&state).execute_batch("DROP TRIGGER refuse").unwrap();
    recorded(&server);
    assert_eq!(epoch_error(), json!(null));
}

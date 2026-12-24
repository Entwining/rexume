use super::*;
use crate::common::{Server, db};

#[test]
#[ignore = "needs a Rex server"]
fn undo_after_the_first_listing_continues_an_interrupted_worker_once() {
    let (mut world, _) = start(Close::Pane);
    let (bin, runs) = claude::stand_in(&world.server.dir, "sleep 300;");
    claude::turn(&world.state, "worker", "p1", "Review", None);
    db(&world.state)
        .execute_batch(
            "UPDATE occupant SET pid_name='claude' WHERE native_id='worker';
             UPDATE block SET status='working', status_pid=fg_pid, status_name='claude'
               WHERE lineage=(SELECT worker_lineage FROM task);
             UPDATE conversation SET resumable=0 WHERE native_id='owner';",
        )
        .unwrap();
    crate::restore::end(&mut world.server, &world.state, 1, true);
    world._daemon.stop();
    world.server = Server::start(&world.server.dir, Some(&bin));
    let client = close(&world, Close::Pane, 60);
    wait_until("the restored pane to be hidden", WAIT, || {
        let list = world
            .server
            .call("session.list_blocks", &json!({"session_id":world.session}));
        (!list["blocks"]
            .as_array()?
            .iter()
            .any(|entry| entry["block_id"] == world.worker))
        .then_some(())
    });
    world._daemon = Daemon::start(&world.server, &world.state);
    wait_until("the worker held for Undo", WAIT, || {
        worker(&world, "missing_since IS NOT NULL")
    });
    assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 0);
    release_client(&world, client, "undo");
    let reopened = claude::runs(&runs, 1);
    assert_eq!(reopened.len(), 1);
    let args = &reopened[0].1;
    assert!(args.lines().any(|arg| arg == "worker"));
    assert!(args.lines().any(|arg| arg.starts_with("[rexume ")));
    assert_eq!(
        query::<String>(&world.state, "SELECT pane_state FROM task").as_deref(),
        Some("open")
    );
}

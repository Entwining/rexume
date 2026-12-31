use super::orchestration::Orchestration;
use super::{message, task};
use crate::common::claude;
use serde_json::json;

#[test]
#[ignore = "needs a Rex server"]
fn a_request_sent_during_a_round_reaches_the_worker_after_it_finishes() {
    let world = Orchestration::start();
    let Orchestration {
        server,
        state,
        owner,
        id,
        worker_listener,
        ..
    } = &world;

    let sent = task(
        server,
        state,
        owner,
        &["send", id, "--message", "Fix the nit"],
    );
    assert_eq!(
        (sent["round"].as_i64(), sent["state"].as_str()),
        (Some(2), Some("queued"))
    );
    let request = sent["request"]["id"].as_str().unwrap();

    claude::turn(
        state,
        "worker",
        "p1",
        "Review the diff",
        Some("Looks good."),
    );
    let text = message(worker_listener, "the queued request");
    assert_eq!(text, format!("[rexume {request}] Fix the nit"));
    let listed = task(server, state, owner, &["list"]);
    let current = &listed["tasks"][0];
    assert_eq!(current["round"], 2);
    assert_eq!(
        current["unacknowledged_rounds"],
        json!([{"round":1,"state":"completed"}])
    );
    assert!(current.get("result").is_none());
    claude::turn(state, "worker", "p2", &text, Some("Fixed."));
    let waited = task(server, state, owner, &["wait", id, "--timeout", "20"]);
    assert_eq!(
        (waited["round"].as_i64(), waited["result"].as_str()),
        (Some(2), Some("Fixed."))
    );
    let pending =
        || task(server, state, owner, &["list", id])["tasks"][0]["unacknowledged_rounds"].clone();
    assert_eq!(
        pending(),
        json!([{"round":1,"state":"completed"}, {"round":2,"state":"completed"}])
    );
    let first = task(server, state, owner, &["show", id, "--round", "1"]);
    assert_eq!(first["result"], "Looks good.");
    task(server, state, owner, &["ack", id, "--round", "1"]);
    assert_eq!(pending(), json!([{"round":2,"state":"completed"}]));
    task(server, state, owner, &["release", id]);
    assert_eq!(pending(), json!([]));
}

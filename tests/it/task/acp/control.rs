use std::process::Command;

use serde_json::{Value, json};

use super::Worker;
use crate::acp::control::permission;
use crate::acp::{replies, script};
use crate::common::{alive, query, wait_until};
use crate::task::{Orchestration, WAIT};

/// The request that a wait shows the owner of the blocked worker.
fn blocked(worker: &Worker) -> String {
    let (code, task) = worker.exit(&["wait", &worker.id, "--timeout", "20"]);
    assert_eq!(code, Some(3), "{task}");
    let request = &task["worker_blocked"]["input_request"];
    assert_eq!(request["title"], "make clean", "{task}");
    let options = json!([
        { "id": "yes", "name": "Allow", "kind": "allow_once" },
        { "id": "no", "name": "Reject", "kind": "reject_once" }
    ]);
    assert_eq!(request["options"], options);
    wait_foreground(worker);
    request["id"].as_str().unwrap().to_owned()
}

// The permission can arrive before Rex's first foreground report.
fn wait_foreground(worker: &Worker) {
    wait_until("Rex to report the ACP host in the foreground", WAIT, || {
        query::<i64>(
            &worker.world.state,
            "SELECT b.fg_pid FROM block b JOIN occupant o ON o.block_lineage = b.lineage
             WHERE o.runtime = 'acp' AND b.fg_pid = o.pid",
        )
    });
}

fn asking(then: &Value) -> String {
    let mut steps = vec![json!([
        "request",
        "a",
        permission("t1", Some("make clean"))
    ])];
    steps.extend_from_slice(then.as_array().unwrap());
    script(&steps.into())
}

#[test]
#[ignore = "needs a Rex server"]
fn the_owner_answers_and_cancels_as_for_any_worker() {
    let turn = asking(&json!([["receive"], ["say", "Done."]]));
    let worker = Worker::start(Orchestration::start(), &turn);
    let request = blocked(&worker);
    let answer = ["answer", &worker.id, &request, "no"];
    let answered = worker.task(&answer);
    assert_eq!(
        (&answered["state"], &answered["outcome"]),
        (&json!("confirmed"), &json!("selected"))
    );
    assert_eq!(worker.wait(), super::completed("Done.", None));
    assert_eq!(worker.task(&answer), answered);
    let sent = replies(&worker.log, "a");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["result"]["outcome"]["optionId"], "no");
    let response = query::<String>(
        &worker.world.state,
        "SELECT input_response FROM blocked_episode",
    );
    assert_eq!(
        serde_json::from_str::<Value>(&response.unwrap()).unwrap(),
        json!({ "outcome": "selected", "option": "no", "by": "owner" })
    );

    let turn = asking(&json!([["receive"], ["receive"], ["answer", "cancelled"]]));
    worker.task(&["send", &worker.id, "--message", &turn]);
    let request = blocked(&worker);
    let cancelled = worker.task(&["cancel", &worker.id]);
    assert_eq!(
        (&cancelled["state"], &cancelled["outcome"]),
        (&json!("confirmed"), &json!("cancelled"))
    );
    assert_eq!(worker.wait().0, "cancelled");
    let (code, late) = worker.exit(&["answer", &worker.id, &request, "yes"]);
    assert_eq!(code, Some(5));
    assert_eq!(
        (&late["reason"], &late["by"]),
        (&json!("answered_by"), &json!("cancel"))
    );
}

#[test]
#[ignore = "needs a Rex server"]
fn a_delayed_notice_finds_the_replacement_without_reusing_the_first_answer() {
    let turn = asking(&json!([
        ["receive"],
        ["request", "b", permission("t2", Some("make install"))],
        ["receive"],
        ["say", "Done."]
    ]));
    let worker = Worker::start(Orchestration::start(), &turn);
    let wake = crate::task::message(&worker.world.listener, "the first request");
    assert!(wake.contains(&format!("`rexume task list {}`", worker.id)));
    wait_foreground(&worker);
    let current = || worker.task(&["list", &worker.id])["tasks"][0]["worker_blocked"].take();
    let first = current();
    let a = first["input_request"]["id"].as_str().unwrap();
    worker.wait_shown("Tab, then an option's key");
    worker.type_in("\t1");
    let replacement = wait_until("the replacement request", WAIT, || {
        let block = current();
        (block["input_request"]["title"] == "make install").then_some(block)
    });
    let (code, late) = worker.exit(&["answer", &worker.id, a, "yes"]);
    assert_eq!(code, Some(5), "{late}");
    assert_eq!(late["by"], "pane");
    let b = replacement["input_request"]["id"].as_str().unwrap();
    assert_ne!(a, b);
    assert_ne!(first["id"], replacement["id"]);
    let (code, response) = worker.exit(&["answer", &worker.id, b, "no"]);
    assert_eq!(code, Some(0), "{response}");
    assert_eq!(response["state"], "confirmed");
    assert_eq!(worker.wait(), super::completed("Done.", None));
    for (id, option) in [("a", "yes"), ("b", "no")] {
        let sent = replies(&worker.log, id);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["result"]["outcome"]["optionId"], option);
    }
}

#[test]
#[ignore = "needs a Rex server"]
fn an_owner_who_answers_after_the_person_reads_who_did() {
    let turn = asking(&json!([["receive"], ["say", "Done."]]));
    let worker = Worker::start(Orchestration::start(), &turn);
    let request = blocked(&worker);
    worker.wait_shown("Tab, then an option's key");
    worker.type_in("\t1");
    // Until then a wait returns the request as unanswered.
    wait_until("the answer to end the block", WAIT, || {
        let ended = "SELECT 1 FROM blocked_episode WHERE ended_at NOT NULL";
        query::<i64>(&worker.world.state, ended)
    });
    assert_eq!(worker.wait(), super::completed("Done.", None));
    let (code, late) = worker.exit(&["answer", &worker.id, &request, "no"]);
    assert_eq!(code, Some(5));
    assert_eq!(late["state"], "closed");
    assert_eq!(
        (&late["reason"], &late["by"], &late["answered_option"]),
        (&json!("answered_by"), &json!("pane"), &json!("yes"))
    );
    assert_eq!(replies(&worker.log, "a").len(), 1);
}

/// The host is killed with the owner's answer claimed, before the agent has read the response and
/// after, when what the host still has to send keeps it from recording the answer as given.
#[test]
#[ignore = "needs a Rex server"]
fn an_answer_whose_host_was_killed_stays_unknown_and_is_not_sent_again() {
    for was_read in [false, true] {
        let world = Orchestration::start();
        let file = |name: &str| world.server.dir.join(name);
        let (fill, more, read, rest) = (file("fill"), file("more"), file("read"), file("rest"));
        let turn = asking(&json!([
            ["wait", fill],
            ["flood", 4000],
            ["tool", "before"],
            ["wait", more],
            ["flood", 4000],
            ["tool", "after"],
            ["wait", read],
            ["read_to", "a"],
            ["wait", rest],
            ["read_to", "the end"]
        ]));
        let worker = Worker::start(world, &turn);
        let request = blocked(&worker);
        std::fs::write(fill, "").unwrap();
        worker.wait_shown("* before");
        let answer = ["answer", &worker.id, &request, "yes", "--timeout", "0"];
        assert_eq!(worker.exit(&answer).0, Some(0));
        worker.wait_shown("The task's owner answered: Allow");
        std::fs::write(more, "").unwrap();
        worker.wait_shown("* after");
        if was_read {
            std::fs::write(&read, "").unwrap();
            wait_until("the agent to read the answer", WAIT, || {
                replies(&worker.log, "a").pop()
            });
        }
        assert!(!worker.record().contains("permission_end"));
        let (host, agent) = worker.processes();
        let kill = format!("kill -KILL {host}");
        assert!(
            Command::new("sh")
                .args(["-c", &kill])
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(&read, "").unwrap();
        std::fs::write(&rest, "").unwrap();
        wait_until("the host and the agent to exit", WAIT, || {
            (!alive(host) && !alive(agent)).then_some(())
        });
        for _ in 0..2 {
            let (code, lost) = worker.exit(&answer);
            assert_eq!((code, &lost["state"]), (Some(7), &json!("unknown")));
        }
        assert_eq!(replies(&worker.log, "a").len(), usize::from(was_read));
    }
}

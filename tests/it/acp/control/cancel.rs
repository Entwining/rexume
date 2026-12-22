use serde_json::{Value, json};

use super::{cancelled, id, permission, story};
use crate::acp::{Host, lines, script};

#[test]
fn a_cancel_answers_every_request_of_its_turn_and_ends_with_it() {
    let host = Host::start(None);
    let claims = host.file("claims");
    let list = format!(
        "ls {}/acp/control/* | grep -c 'claim$' > {}",
        host.state.display(),
        claims.display()
    );
    let turn = script(&json!([
        ["request", "a", permission("t1", Some("one"))],
        ["request", "b", permission("t2", Some("two"))],
        ["receive"],
        ["run", list],
        ["receive"],
        ["receive"],
        ["request", "c", permission("t3", Some("three"))],
        ["receive"],
        ["answer", "cancelled"]
    ]));
    host.send("1", &turn);
    let request = host.wait_request(1);
    host.wait_shown("Tab, then an option's key");
    host.intend("cancel-1", None);
    assert_eq!(host.wait_end(1)["stop_reason"], "cancelled");
    let read = lines(&host.log);
    let sent: Vec<&Value> = read
        .iter()
        .skip_while(|m| m["method"] != "session/prompt")
        .skip(1)
        .collect();
    assert_eq!(sent.len(), 4, "{sent:?}");
    for (at, wire) in [(1, "a"), (2, "b"), (3, "c")] {
        assert_eq!(
            (&sent[at]["id"], &sent[at]["result"]),
            (&json!(wire), &cancelled())
        );
    }
    assert_eq!(sent[0]["method"], "session/cancel");
    assert_eq!(sent[0]["params"], json!({ "sessionId": "s1" }));
    // The turn's and both requests', before the agent heard of the cancel.
    assert_eq!(std::fs::read_to_string(claims).unwrap().trim(), "3");
    let claim = host.wait_control(&format!("answer-{}.claim", id(&request)));
    assert_eq!(claim["source"], "cancel");
    assert_eq!(
        host.wait_control("cancel-1.done"),
        json!({ "outcome": "cancelled" })
    );
    let presented = story(&host)
        .iter()
        .filter(|l| l.starts_with("permission "))
        .count();
    assert_eq!(presented, 1);
}

#[test]
fn ctrl_c_cancels_the_turn_as_the_owner_does_and_quits_when_none_runs() {
    let mut host = Host::start(None);
    let turn = |reason: &str| script(&json!([["receive"], ["answer", reason]]));
    for (number, reason, outcome) in [
        (1, "cancelled", "cancelled"),
        (2, "end_turn", "completed"),
        (3, "refusal", "cancelled"),
    ] {
        host.send(&number.to_string(), &turn(reason));
        host.wait_prompts(number);
        // With text on the line, Ctrl-C clears that.
        host.type_in("text\x03\x03");
        let operation = format!("cancel-{number}");
        assert_eq!(
            host.wait_control(&format!("{operation}.done"))["outcome"],
            outcome
        );
        assert_eq!(
            host.wait_control(&format!("{operation}.claim"))["source"],
            "owner"
        );
        assert!(host.control(&format!("{operation}.intent")).exists());
        assert_eq!(host.wait_end(number as u64)["stop_reason"], reason);
    }
    let cancels = lines(&host.log)
        .iter()
        .filter(|m| m["method"] == "session/cancel")
        .count();
    assert_eq!(cancels, 3);
    host.type_in("\x03");
    assert_eq!(host.exit_code(), Some(0));
}

#[test]
fn a_cancelled_turn_that_ends_without_an_answer_did_not_complete() {
    let failure = json!({ "code": -32603, "message": "Aborted" });
    for (then, reason) in [
        // The person leaves an agent that does not answer the cancel.
        (json!(["receive"]), "interrupted"),
        (json!(["exit", 1]), "interrupted"),
        (json!(["fail", failure]), "error"),
    ] {
        let mut host = Host::start(None);
        host.send("1", &script(&json!([["receive"], then])));
        host.wait_prompts(1);
        host.intend("cancel-1", None);
        host.wait_shown("Ctrl-C on an empty line now closes the agent");
        if then[0] == "receive" {
            host.type_in("\x03");
        }
        assert_eq!(host.wait_end(1)["stop_reason"], reason);
        let done = host.wait_control("cancel-1.done");
        assert_eq!(done, json!({ "outcome": "cancelled" }), "{then}");
    }
}

#[test]
fn a_cancel_that_meets_the_hosts_end_is_told_the_turn_is_over() {
    let mut host = Host::start(None);
    host.send("1", &script(&json!([["receive"]])));
    host.wait_prompts(1);
    host.signal("STOP");
    host.type_in("\x04");
    host.intend("cancel-1", None);
    host.signal("CONT");
    assert_eq!(host.exit_code(), Some(0));
    let done = host.wait_control("cancel-1.done");
    // Which of the two the host saw first is the system's choice.
    assert!(
        done == json!({ "outcome": "cancelled" })
            || done == json!({ "outcome": "closed", "reason": "not_running" }),
        "{done}"
    );
}

use serde_json::json;

use super::{ASKED, CONTINUATION, cut, hold};
use crate::acp::control::permission;
use crate::acp::{Host, prompts, script};

#[test]
fn a_request_the_last_host_showed_cannot_be_answered_in_the_next() {
    let ask = json!([["request", "a", permission("t1", Some("one"))], ["hold"]]);
    let claim = json!({ "source": "owner", "option": "yes", "pid": 1, "at": 1 });
    for (asked, claimed) in [(false, false), (true, false), (true, true)] {
        let mut host = Host::start(None);
        host.send("1", &script(&ask));
        let operation = format!("answer-{}", host.wait_request(1)["id"].as_str().unwrap());
        host.signal("HUP");
        host.exit_code();
        host.save(&json!({}));
        if asked {
            host.intend(&operation, Some("yes"));
        }
        if claimed {
            let claim_file = host.control(&format!("{operation}.claim"));
            std::fs::write(claim_file, claim.to_string()).unwrap();
        }
        let mut host = host.reopen(&["--continue", CONTINUATION]);
        let end = host.wait_end(1);
        assert_eq!(
            (&end["stop_reason"], &end["error"]),
            (&json!("interrupted"), &json!(ASKED))
        );
        host.wait_shown("is ready");
        if !asked {
            host.intend(&operation, Some("yes"));
        }
        if claimed {
            assert!(!host.control(&format!("{operation}.done")).exists());
        } else {
            let closed = json!({ "outcome": "closed", "reason": "not_pending" });
            assert_eq!(host.wait_control(&format!("{operation}.done")), closed);
        }
        // Tab and an option's key are text of the line now.
        host.type_in("\t1\n");
        assert_eq!(host.wait_end(2)["answer"], "1");
        assert_eq!(prompts(&host.log).len(), 2);
        assert!(host.replies("a").is_empty());
    }
}

#[test]
fn a_continued_turn_asks_anew_and_its_cancel_ends_it() {
    let host = cut(&hold());
    host.save(&json!({ "session/prompt": [
        ["request", "a", permission("t1", Some("one"))],
        ["receive"],
        ["receive"],
        ["answer", "cancelled"]
    ] }));
    let host = host.reopen(&["--continue", CONTINUATION]);
    let request = host.wait_request(1);
    assert_eq!(request["turn"], 2);
    host.intend(
        &format!("answer-{}", request["id"].as_str().unwrap()),
        Some("yes"),
    );
    host.wait_reply("a");
    host.intend("cancel-2", None);
    assert_eq!(host.wait_end(2)["stop_reason"], "cancelled");
    assert_eq!(
        host.wait_control("cancel-2.done"),
        json!({ "outcome": "cancelled" })
    );
}

#[test]
fn ctrl_c_before_the_session_is_open_closes_the_host_and_ends_the_cut_turn() {
    // While the last host still has the conversation, nothing is this one's to end.
    let mut last = Host::start(None);
    last.send("1", &script(&hold()));
    last.wait_prompts(1);
    last.save(&json!({}));
    let mut waiting = last.reopen(&["--continue", CONTINUATION]);
    waiting.wait_shown("last process to stop");
    waiting.signal("INT");
    assert_eq!(waiting.exit_code(), None);
    assert_eq!(last.types(), ["session", "prompt"]);
    last.signal("HUP");
    last.exit_code();

    let dir = tempfile::tempdir().unwrap();
    let mut waiting = cut(&json!([["wait", dir.path().join("never")]]));
    waiting.save(&json!({}));
    waiting = waiting.reopen(&["--continue", CONTINUATION]);
    waiting.wait_shown("last agent (process");
    waiting.signal("INT");
    assert_eq!(waiting.exit_code(), Some(1));

    let mut opening = cut(&hold());
    opening.save(&json!({ "session/load": [["receive"]] }));
    opening = opening.reopen(&["--continue", CONTINUATION]);
    opening.wait_method("session/load");
    opening.type_in("\x03");
    assert_eq!(opening.exit_code(), Some(0));

    for host in [waiting, opening] {
        let end = host.wait_end(1);
        assert_eq!(end["stop_reason"], "interrupted");
        assert!(
            end["error"]
                .as_str()
                .unwrap()
                .contains("closed in its pane"),
            "{end}"
        );
        assert_eq!(host.types(), ["session", "prompt", "exit", "end", "exit"]);
        assert_eq!(prompts(&host.log).len(), 1);
    }
}

#[test]
fn what_the_owner_asked_about_an_earlier_turn_is_closed_beside_a_turn_that_goes_on() {
    let mut host = Host::start(None);
    host.send("1", "First.");
    host.wait_end(1);
    host.send("2", &script(&hold()));
    host.wait_prompts(2);
    host.signal("HUP");
    host.exit_code();
    host.save(&json!({}));
    host.intend("cancel-1", None);
    let host = host.reopen(&["--continue", CONTINUATION]);
    let closed = json!({ "outcome": "closed", "reason": "not_running" });
    assert_eq!(host.wait_control("cancel-1.done"), closed);
    assert_eq!(host.wait_end(3)["answer"], CONTINUATION);
}

#[test]
fn what_the_owner_asks_while_the_last_agent_stops_is_closed_before_the_session_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let stop = dir.path().join("stop");
    let host = cut(&json!([["wait", stop]]));
    host.save(&json!({ "session/load": [["hold"]] }));
    host.intend("answer-earlier", Some("yes"));
    let host = host.reopen(&["--continue", CONTINUATION]);
    host.wait_shown("last agent (process");
    assert!(host.control("answer-earlier.done").exists());
    host.intend("cancel-1", None);
    host.intend("answer-late", Some("yes"));
    std::fs::write(stop, "").unwrap();
    host.wait_method("session/load");
    for (file, reason) in [("cancel-1", "turn_cut_off"), ("answer-late", "not_pending")] {
        let closed = json!({ "outcome": "closed", "reason": reason });
        assert_eq!(host.wait_control(&format!("{file}.done")), closed);
    }
}

#[test]
fn a_request_does_not_show_a_tool_call_the_agent_replayed() {
    let host = cut(&hold());
    host.save(&json!({
        "session/load": [["tool", "make clean"], ["replay"]],
        "session/prompt": [
            ["request", "a", permission("t1", None)],
            ["tool", "make install"],
            ["request", "b", permission("t1", None)],
            ["hold"]
        ]
    }));
    let host = host.reopen(&["--continue", CONTINUATION]);
    host.wait_shown("* make clean");
    let request = host.wait_request(1);
    assert_eq!(request["title"], "a tool call");
    host.intend(
        &format!("answer-{}", request["id"].as_str().unwrap()),
        Some("no"),
    );
    // The turn's own call of the same ID does show.
    assert_eq!(host.wait_request(2)["title"], "make install");
}

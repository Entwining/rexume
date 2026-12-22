use std::process::Command;

use serde_json::{Value, json};

use super::{Host, WAIT, agent, lines, script};
use crate::common::{alive, wait_until};

fn last(host: &Host) -> Value {
    host.record().pop().unwrap()
}

#[test]
fn a_turn_ends_with_the_text_after_its_last_tool_call() {
    let mut host = Host::start(Some(&script(&json!([
        ["say", "Let me look."],
        ["tool", "Read \u{1b}[2Ja file"],
        ["say", "Two\nli"],
        ["say", "nes \u{1b}]0;title\u{7}."]
    ]))));
    assert_eq!(
        host.wait_end(1)["answer"],
        "Two\nlines \u{1b}]0;title\u{7}."
    );
    host.wait_shown("lines ]0;title.");
    host.wait_shown("* Read [2Ja file");
    host.type_in(&format!(
        "{}\n",
        script(&json!([["say", "Look."], ["tool", "Read"]]))
    ));
    let end = host.wait_end(2);
    assert_eq!(
        (&end["stop_reason"], &end["answer"]),
        (&json!("end_turn"), &json!(""))
    );
    host.type_in("\x03");
    assert_eq!(host.exit_code(), Some(0));
    assert!(host.reads_lines());
    let record = host.record();
    assert_eq!(
        record[0]["agent"],
        json!({ "name": "scripted", "version": "1" })
    );
    let types: Vec<&str> = record.iter().filter_map(|l| l["type"].as_str()).collect();
    assert_eq!(types, ["session", "prompt", "end", "prompt", "end", "exit"]);
    assert_eq!(last(&host)["reason"], "quit");
}

#[test]
fn messages_that_come_during_a_turn_wait_for_its_end_and_go_one_at_a_time() {
    let mut host = Host::start(None);
    let (go, late) = (host.file("go"), host.file("late"));
    let first = script(&json!([
        ["wait", go],
        ["say", "First."],
        ["answer", "end_turn"],
        ["say", "An update after the answer."],
        ["wait", late]
    ]));
    host.send("0", &first);
    host.wait_prompts(1);
    let sent = host.send("2", "[rexume 2] third");
    host.send("1", "[rexume 1] second");
    host.type_in("typed\n");
    host.wait_shown("This is sent when the agent is free.");
    assert!(!sent.exists());
    assert_eq!(host.wait_prompts(1).len(), 1);
    std::fs::write(go, "").unwrap();
    assert_eq!(host.wait_end(1)["answer"], "First.");
    wait_until("the next prompt's record", WAIT, || {
        (last(&host)["type"] == "prompt").then_some(())
    });
    host.wait_shown("> typed");
    assert_eq!(last(&host)["turn"], 2);
    std::fs::write(late, "").unwrap();
    assert_eq!(
        host.wait_prompts(4)[1..],
        ["typed", "[rexume 1] second", "[rexume 2] third"]
    );
    host.wait_end(4);
    let tokens: Vec<Value> = host
        .record()
        .iter_mut()
        .filter(|line| line["type"] == "prompt")
        .map(|line| line["tokens"].take())
        .collect();
    assert_eq!(
        json!(tokens),
        json!([[], [], ["[rexume 1]"], ["[rexume 2]"]])
    );
    assert!(sent.exists());
}

#[test]
fn a_permission_request_is_refused_and_a_method_rexume_lacks_fails() {
    let options = json!([
        { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
        { "optionId": "no", "name": "Reject", "kind": "reject_once" }
    ]);
    let host = Host::start(Some(&script(&json!([
        ["ask", "session/request_permission",
         { "sessionId": "s1", "toolCall": { "toolCallId": "t1", "title": "rm -r build" }, "options": options }],
        ["ask", "fs/read_text_file", { "sessionId": "s1", "path": "/etc/hosts" }],
        ["print", "not JSON"],
        ["say", "Refused."]
    ]))));
    assert_eq!(host.wait_end(1)["answer"], "Refused.");
    host.wait_shown("Refused, as Rexume cannot ask: rm -r build");
    let replies: Vec<Value> = lines(&host.log)
        .into_iter()
        .filter(|message| message["id"] == "ask")
        .collect();
    assert_eq!(
        replies[0]["result"],
        json!({ "outcome": { "outcome": "selected", "optionId": "no" } })
    );
    assert_eq!(replies[1]["error"]["code"], -32601);
}

#[test]
fn an_agent_that_exits_fails_its_turn_and_ends_the_host() {
    let mut host = Host::start(Some(&script(&json!([
        ["say", "Half an ans"],
        ["warn", "out of memory"],
        ["exit", 3]
    ]))));
    assert_eq!(host.exit_code(), Some(1));
    let end = host.wait_end(1);
    assert_eq!(end["stop_reason"], "interrupted");
    assert!(
        end["error"].as_str().unwrap().contains("exit status: 3"),
        "{end}"
    );
    assert_eq!(last(&host)["reason"], "agent_exited");
    host.wait_shown("out of memory");
    assert!(host.shown().contains("Half an ans"));
    assert!(host.reads_lines());
}

#[test]
fn a_start_that_fails_is_recorded_with_its_reason() {
    let sign_in = json!({ "code": -32000, "message": "Log in\u{1b}[2J first" });
    let refused = json!({ "code": -32603, "message": "Internal error", "data": "no model" });
    for (reason, instead) in [
        ("failed to start `/nowhere/agent`: No such file", None),
        (
            "the agent exited (exit status: 3)",
            Some(json!({ "start": [["exit", 3]] })),
        ),
        (
            "the agent exited (exit status: 4)",
            Some(json!({ "initialize": [["exit", 4]] })),
        ),
        (
            "the agent needs you to sign in",
            Some(json!({ "session/new": [["fail", sign_in]] })),
        ),
        (
            "Internal error: no model",
            Some(json!({ "session/new": [["fail", refused]] })),
        ),
    ] {
        let mut host = Host::run(Some("Never sent."), |log| match &instead {
            Some(instead) => [&agent(log)[..], &[instead.to_string()]].concat(),
            None => vec!["/nowhere/agent".to_owned()],
        });
        assert_eq!(host.exit_code(), Some(1), "{reason}");
        let record = host.record();
        assert_eq!(record.len(), 2, "{reason}: {record:?}");
        assert_eq!(
            (&record[0]["type"], &record[1]["type"]),
            (&json!("end"), &json!("exit"))
        );
        let error = record[0]["error"].as_str().unwrap();
        assert!(error.contains(reason), "{error}");
        host.wait_shown(reason);
        assert!(!host.shown().contains("\u{1b}[2J"));
        assert!(host.reads_lines());
    }
}

#[test]
fn an_agent_that_closes_a_pipe_and_goes_on_running_ends_its_turn_and_the_host() {
    let mut host = Host::start(None);
    let never = host.file("never");
    host.send(
        "1",
        &script(&json!([
            ["say", "Half"],
            ["close", "output"],
            ["wait", never]
        ])),
    );
    assert_eq!(host.exit_code(), Some(1));
    let end = host.wait_end(1);
    assert_eq!(end["stop_reason"], "interrupted");
    assert_eq!(
        end["error"],
        "the agent closed its input or output and went on running"
    );

    let mut host = Host::start(None);
    let never = host.file("never");
    host.send(
        "1",
        &script(&json!([
            ["close", "input"],
            ["answer", "end_turn"],
            ["wait", never]
        ])),
    );
    host.wait_end(1);
    host.send("2", "Never read.");
    assert_eq!(host.exit_code(), Some(1));
    assert_eq!(host.wait_end(2)["stop_reason"], "interrupted");
}

#[test]
fn a_tool_that_asks_on_the_terminal_fails_and_the_turn_goes_on() {
    let host = Host::start_with_controlling_terminal();
    let asked = host.file("asked");
    let ask = format!(
        "if (read x </dev/tty); then echo read; else echo refused; fi >'{}'",
        asked.display()
    );
    host.send("1", &script(&json!([["run", ask], ["say", "After."]])));
    assert_eq!(host.wait_end(1)["answer"], "After.");
    assert_eq!(std::fs::read_to_string(asked).unwrap(), "refused\n");
}

#[test]
fn an_update_of_another_session_is_not_the_answers() {
    let host = Host::start(Some(&script(&json!([
        ["say", "Mine"],
        ["foreign", " and theirs"],
        ["say", "."]
    ]))));
    assert_eq!(host.wait_end(1)["answer"], "Mine.");
}

#[test]
fn a_large_message_passes_whole_while_the_terminal_answers() {
    const SIZE: usize = 3 << 20;
    let mut host = Host::start(Some(&script(&json!([["big", SIZE]]))));
    assert_eq!(host.wait_end(1)["answer"].as_str().unwrap().len(), SIZE);
    let read = host.file("read");
    host.type_in(&format!(
        "{}\n",
        script(&json!([["answer", "end_turn"], ["wait", read]]))
    ));
    host.wait_end(2);
    // The agent does not read this one yet.
    let large = "y".repeat(SIZE);
    host.send("1", &large);
    wait_until("the prompt's record", WAIT, || {
        (last(&host)["turn"] == 3).then_some(())
    });
    host.type_in("still here");
    host.wait_shown("> still here");
    std::fs::write(read, "").unwrap();
    assert_eq!(host.wait_prompts(3)[2], large);
    assert_eq!(host.wait_end(3)["answer"], large);
}

#[test]
fn an_agent_that_stopped_reading_does_not_keep_the_host() {
    let mut host = Host::start(None);
    let never = host.file("never");
    let stuck = script(&json!([["answer", "end_turn"], ["wait", never]]));
    host.send("1", &stuck);
    host.wait_end(1);
    host.send("2", &"y".repeat(1 << 20));
    wait_until("the prompt's record", WAIT, || {
        (last(&host)["turn"] == 2).then_some(())
    });
    host.type_in("\x03");
    assert_eq!(host.exit_code(), Some(0));
    assert_eq!(host.wait_end(2)["stop_reason"], "interrupted");
}

#[test]
fn a_signal_leaves_the_turn_open_and_ends_the_agents_input() {
    for signal in ["HUP", "TERM"] {
        let mut host = Host::start(None);
        let go = host.file("go");
        host.send("1", &script(&json!([["wait", go]])));
        host.wait_prompts(1);
        let agent = u32::try_from(host.record()[0]["pid"].as_u64().unwrap()).unwrap();
        let pid = host.process.0.id().to_string();
        let sent = Command::new("kill").args(["-s", signal, &pid]).status();
        assert!(sent.unwrap().success());
        let number = if signal == "HUP" { 1 } else { 15 };
        assert_eq!(host.exit_code(), Some(128 + number));
        let mut record = host.record();
        let exit = record.pop().unwrap();
        assert_eq!(exit["reason"], "signal");
        assert_eq!(exit["signal"], format!("SIG{signal}"));
        assert_eq!(record.pop().unwrap()["type"], "prompt");
        assert!(host.reads_lines());
        std::fs::write(go, "").unwrap();
        wait_until("the agent to exit", WAIT, || (!alive(agent)).then_some(()));
    }
}

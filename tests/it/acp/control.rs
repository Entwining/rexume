use serde_json::{Value, json};

use super::{Host, lines, script};

mod cancel;

/// The parameters of a permission request, which offers `yes` and `no`.
pub fn permission(call: &str, title: Option<&str>) -> Value {
    let mut params = json!({
        "sessionId": "s1", "toolCall": { "toolCallId": call },
        "options": [
            { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
            { "optionId": "no", "name": "Reject", "kind": "reject_once" }
        ]
    });
    if let Some(title) = title {
        params["toolCall"]["title"] = title.into();
    }
    params
}

fn selected(option: &str) -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": option } })
}

fn cancelled() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

fn id(request: &Value) -> &str {
    request["id"].as_str().unwrap()
}

/// The types of the record's lines about the turns, and how each permission ended.
fn story(host: &Host) -> Vec<String> {
    host.record()
        .iter()
        .map(|line| {
            let text = |key: &str| line[key].as_str().unwrap_or("-").to_owned();
            match line["type"].as_str().unwrap() {
                "permission" => format!("permission {}", text("title")),
                "permission_end" => {
                    let ended = ["outcome", "option", "by"].map(text);
                    format!("permission_end {}", ended.join(" "))
                }
                "end" => format!("end {}", text("stop_reason")),
                other => other.to_owned(),
            }
        })
        .collect()
}

#[test]
fn the_owners_answer_reaches_the_agent_and_its_request_shows_the_earlier_command() {
    let host = Host::start(Some(&script(&json!([
        ["tool", "make clean"],
        ["request", "a", permission("t1", None)],
        ["receive"],
        ["say", "Cleaned."]
    ]))));
    let request = host.wait_request(1);
    assert_eq!(
        (&request["title"], &request["turn"]),
        (&json!("make clean"), &json!(1))
    );
    host.wait_shown("Permission: make clean");
    host.wait_shown("7501;state=blocked:kind=permission");
    let operation = format!("answer-{}", id(&request));
    host.intend(&operation, Some("no"));
    assert_eq!(host.wait_end(1)["answer"], "Cleaned.");
    assert_eq!(host.replies("a").len(), 1);
    assert_eq!(host.replies("a")[0]["result"], selected("no"));
    let claim = host.wait_control(&format!("{operation}.claim"));
    assert_eq!(
        (&claim["source"], &claim["option"]),
        (&json!("owner"), &json!("no"))
    );
    let done = host.wait_control(&format!("{operation}.done"));
    assert_eq!(done, json!({ "outcome": "selected" }));
    host.wait_shown("The task's owner answered: Reject");
    let expected = [
        "session",
        "prompt",
        "permission make clean",
        "permission_end selected no owner",
        "end end_turn",
    ];
    assert_eq!(story(&host), expected);
    host.wait_shown("state=done");
    let shown = host.shown();
    let blocked = shown.find("state=blocked").unwrap();
    assert!(shown[blocked..].contains("state=working"), "{shown}");
}

#[test]
fn a_key_after_tab_answers_and_the_typed_line_stays() {
    let mut host = Host::start(None);
    let go = host.file("go");
    host.send(
        "1",
        &script(&json!([
            ["wait", go],
            ["request", "a", permission("t1", Some("one"))],
            ["request", "b", permission("t1", Some("two"))],
            ["receive"],
            ["receive"]
        ])),
    );
    host.wait_prompts(1);
    host.type_in("step ");
    host.wait_shown("> step ");
    std::fs::write(go, "").unwrap();
    host.wait_request(1);
    host.wait_shown("Tab, then an option's key");
    host.type_in("1\n\t2");
    let second = host.wait_request(2);
    assert_eq!(second["title"], "two");
    assert_eq!(host.wait_reply("a")["result"], selected("no"));
    assert_eq!(host.replies("b").len(), 0);
    host.type_in("\t1");
    host.wait_end(1);
    assert_eq!(host.replies("b")[0]["result"], selected("yes"));
    // Enter chose nothing, and sent the line that was there before the request.
    assert_eq!(host.wait_prompts(2)[1], "step 1");
    host.wait_end(2);
    let expected = [
        "session",
        "prompt",
        "permission one",
        "permission_end selected no pane",
        "permission two",
        "permission_end selected yes pane",
        "end end_turn",
        "prompt",
        "end end_turn",
    ];
    assert_eq!(story(&host), expected);
}

#[test]
fn an_answer_from_each_side_at_once_gives_the_agent_one() {
    for pane_first in [true, false] {
        let mut host = Host::start(None);
        host.send(
            "1",
            &script(&json!([
                ["request", "a", permission("t1", Some("one"))],
                ["receive"]
            ])),
        );
        let operation = format!("answer-{}", id(&host.wait_request(1)));
        host.wait_shown("Tab, then an option's key");
        host.signal("STOP");
        if pane_first {
            host.type_in("\t1");
        }
        host.intend(&operation, Some("no"));
        if !pane_first {
            host.type_in("\t1");
        }
        host.signal("CONT");
        host.wait_end(1);
        // The agent has read all it was sent once it answers another prompt.
        host.type_in("\nAgain.\n");
        host.wait_prompts(2);
        let claim = host.wait_control(&format!("{operation}.claim"));
        // Which of the two the host saw first is the system's choice.
        let (option, by) = match claim["source"].as_str() {
            Some("pane") => ("yes", "pane"),
            _ => ("no", "owner"),
        };
        assert_eq!(claim["option"], option);
        let replies = host.replies("a");
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["result"], selected(option));
        let mut ended = story(&host);
        ended.retain(|line| line.starts_with("permission_end"));
        assert_eq!(ended, [format!("permission_end selected {option} {by}")]);
    }
}

#[test]
fn a_control_for_what_is_over_is_closed_and_touches_nothing_else() {
    let host = Host::start(None);
    let ask = |wire: &str, end: &Value| {
        script(&json!([
            ["request", wire, permission("t1", Some(wire))],
            end
        ]))
    };
    host.send("1", &ask("a", &json!(["answer", "end_turn"])));
    host.wait_end(1);
    let first = host.wait_request(1);
    host.send("2", &ask("b", &json!(["receive"])));
    let second = host.wait_request(2);
    let late = format!("answer-{}", id(&first));
    host.intend(&late, Some("yes"));
    let closed = |reason: &str| json!({ "outcome": "closed", "reason": reason });
    assert_eq!(
        host.wait_control(&format!("{late}.done")),
        closed("not_pending")
    );
    host.intend("cancel-1", None);
    assert_eq!(host.wait_control("cancel-1.done"), closed("not_running"));
    host.intend(&format!("answer-{}", id(&second)), Some("no"));
    host.wait_end(2);
    assert_eq!(host.replies("a").len(), 0);
    assert_eq!(host.replies("b").len(), 1);
    assert_eq!(host.replies("b")[0]["result"], selected("no"));
    assert!(
        lines(&host.log)
            .iter()
            .all(|m| m["method"] != "session/cancel")
    );
}

#[test]
fn a_request_the_agent_withdraws_gives_way_to_the_next() {
    let host = Host::start(Some(&script(&json!([
        ["request", "a", permission("t1", Some("one"))],
        ["request", "b", permission("t2", Some("two"))],
        ["withdraw", "a"],
        ["receive"],
        ["receive"]
    ]))));
    let second = host.wait_request(2);
    assert_eq!(host.wait_reply("a")["result"], cancelled());
    host.intend(&format!("answer-{}", id(&second)), Some("yes"));
    host.wait_end(1);
    let expected = [
        "session",
        "prompt",
        "permission one",
        "permission_end cancelled - agent",
        "permission two",
        "permission_end selected yes owner",
        "end end_turn",
    ];
    assert_eq!(story(&host), expected);
}

#[test]
fn a_request_shows_its_whole_command_and_no_line_of_it_looks_like_an_option() {
    let long = format!("echo {}", "x".repeat(100));
    for (title, command, shown) in [
        ("make clean", Some("make clean"), None),
        (
            "make\n  1  Reject",
            Some("make\n  1  Reject"),
            Some("| make\r\n|   1  Reject\r\n"),
        ),
        // Nothing but the title says what it does.
        (&long, None, Some("| echo xxx")),
    ] {
        let mut request = permission("t1", Some(title));
        if let Some(command) = command {
            request["toolCall"]["kind"] = "execute".into();
            request["toolCall"]["rawInput"] = json!({ "command": command });
        }
        let host = Host::start(None);
        host.send(
            "1",
            &script(&json!([["request", "a", request], ["receive"]])),
        );
        host.wait_shown("Tab, then an option's key");
        let screen = host.shown();
        let request = &screen[screen.rfind("Permission: ").unwrap()..];
        assert_eq!(request.contains("\n| "), shown.is_some(), "{request}");
        assert!(request.contains(shown.unwrap_or("")), "{request}");
        assert!(!request.contains("\n  1  Reject"), "{request}");
    }
}

#[test]
fn a_request_outside_a_turn_is_cancelled() {
    let host = Host::start(Some(&script(&json!([
        ["answer", "end_turn"],
        ["request", "a", permission("t1", Some("one"))],
        ["receive"]
    ]))));
    assert_eq!(host.wait_reply("a")["result"], cancelled());
    assert_eq!(story(&host), ["session", "prompt", "end end_turn"]);
}

#[test]
fn an_answer_the_agent_was_not_given_is_not_confirmed() {
    let mut host = Host::start(None);
    let read = host.file("read");
    // The host answers each of these, until the agent's input is full.
    let mut steps = vec![json!(["request", "a", permission("t1", Some("one"))])];
    steps.push(json!(["wait", host.file("fill")]));
    steps.push(json!(["flood", 4000]));
    steps.push(json!(["tool", "flooded"]));
    steps.push(json!(["wait", read]));
    steps.push(json!(["read_to", "a"]));
    host.send("1", &script(&json!(steps)));
    let request = host.wait_request(1);
    host.wait_shown("Tab, then an option's key");
    std::fs::write(host.file("fill"), "").unwrap();
    host.wait_shown("* flooded");
    host.type_in("\t1");
    let operation = format!("answer-{}", id(&request));
    host.wait_control(&format!("{operation}.claim"));
    host.wait_shown("Answered: Allow");
    // The host is past all it does at an answer once it shows the next key.
    host.type_in("next");
    host.wait_shown("> next");
    assert!(!host.control(&format!("{operation}.done")).exists());
    std::fs::write(read, "").unwrap();
    host.wait_control(&format!("{operation}.done"));
}

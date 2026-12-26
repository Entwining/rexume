use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::runtime::control::Control;
use crate::runtime::control::tests::harness::{Owner, record_lines};
use crate::runtime::input_request::InputRequests;
use crate::runtime::opencode::{PLUGIN, record};
use crate::runtime::tests::transcript;
use crate::runtime::{Runtime, Taken, Tracker, Turn};

const HARNESS: &str = concat!(include_str!("tui.mjs"), include_str!("controls.mjs"));
const EDGES: &str = concat!(include_str!("tui.mjs"), include_str!("edges.mjs"));
const SUBAGENT: &str = concat!(include_str!("tui.mjs"), include_str!("subagent.mjs"));

#[test]
fn the_plugin_takes_the_owners_answers_and_cancels_once() -> Result<()> {
    let home = tempfile::tempdir()?;
    let owner = Owner {
        runtime: Runtime::OpenCode,
        home: home.path(),
        native_id: "s",
    };
    let cancel = |turn| Control::Cancel { turn };
    let answer = |request, option| Control::Answer { request, option };
    owner.intend(&cancel("old"))?;
    for control in [
        cancel("u1"),
        answer("id1", "once"),
        answer("id2", "once"),
        answer("id3", "once"),
        answer("id4", "once"),
        cancel("u2"),
        cancel("nosuch"),
        cancel("u3"),
        cancel("u4"),
        cancel("msg_h"),
    ] {
        owner.stage(&control)?;
    }
    std::fs::create_dir_all(owner.state().join("opencode"))?;

    let calls = owner.run(PLUGIN, HARNESS)?;
    assert_eq!(owner.reported()?["controls"], json!(["cancel", "answer"]));
    assert_eq!(
        calls,
        json!({
            "replies": [["p1", "once"], ["p3", "once"], ["p4", "once"]],
            "prompted": ["msg_q", "msg_r", "msg_h"],
            "interrupts": 3,
            "held": true,
        })
    );
    assert_seen(&owner)?;
    assert_requests(&record_lines(&record(&owner.state(), "s"))?)
}

fn assert_seen(owner: &Owner) -> Result<()> {
    let cancel = |turn| Control::Cancel { turn };
    let answer = |request| Control::Answer {
        request,
        option: "once",
    };
    let closed = |reason: &str| json!({ "state": "closed", "reason": reason });
    let pane = json!({ "state": "closed", "reason": "answered_by", "by": "pane",
                       "answered_option": "reject" });
    for (control, seen) in [
        (cancel("old"), closed("turn_cut_off")),
        // Both the prompt an earlier TUI left queued and the one this TUI submitted.
        (cancel("u1"), closed("queued_prompt")),
        (
            answer("id1"),
            json!({ "state": "confirmed", "outcome": "selected" }),
        ),
        (answer("id2"), pane),
        (answer("id3"), closed("not_pending")),
        (answer("id4"), closed("not_pending")),
        (cancel("u2"), closed("queued_prompt")),
        (cancel("nosuch"), closed("not_running")),
        (cancel("u3"), closed("not_running")),
        (
            cancel("u4"),
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        (
            cancel("msg_h"),
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
    ] {
        assert_eq!(owner.sees(&control)?, seen, "{}", control.name());
    }
    Ok(())
}

fn assert_requests(lines: &[Value]) -> Result<()> {
    let asked: Vec<&Value> = lines.iter().filter(|l| l["type"] == "permission").collect();
    assert_eq!(asked.len(), 5);
    assert_eq!(asked[0]["input_preview"], "make");
    let ids = |line: &Value| -> Vec<Value> {
        let options = line["options"].as_array().into_iter().flatten();
        options.map(|option| option["id"].clone()).collect()
    };
    assert_eq!(ids(asked[0]), ["once", "always", "reject"]);
    assert_eq!(ids(asked[1]), ["once", "reject"], "nothing to remember");

    let ended = resolutions(lines);
    let selected = |id: &str, option: &str, by: &str| json!([id, { "outcome": "selected", "option": option, "by": by }]);
    assert_eq!(
        ended,
        [
            selected("id1", "once", "owner"),
            selected("id2", "reject", "pane"),
            selected("id3", "reject", "pane"),
            selected("id4", "reject", "pane"),
            json!(["id5", { "outcome": "cancelled", "by": "cancel" }]),
        ]
    );
    Ok(())
}

#[test]
fn a_permission_keeps_its_own_answer_through_failures_and_siblings() -> Result<()> {
    let home = tempfile::tempdir()?;
    let owner = Owner {
        runtime: Runtime::OpenCode,
        home: home.path(),
        native_id: "s",
    };
    let cancel = |turn| Control::Cancel { turn };
    let answer = |request, option| Control::Answer { request, option };
    owner.intend(&cancel("old"))?;
    for control in [
        cancel("u1"),
        answer("id2", "once"),
        answer("id3", "always"),
        answer("id4", "reject"),
        answer("id5", "reject"),
        cancel("u2"),
        answer("id7", "once"),
        answer("id8", "once"),
    ] {
        owner.stage(&control)?;
    }
    std::fs::create_dir_all(owner.state().join("opencode"))?;
    owner.run(PLUGIN, EDGES)?;

    assert_eq!(
        owner.sees(&cancel("u1"))?,
        json!({ "state": "closed", "reason": "not_running" })
    );
    // Whether OpenCode took a reply whose call failed is not known.
    for request in ["id7", "id8"] {
        assert_eq!(
            owner.sees(&answer(request, "once"))?,
            json!({ "state": "unknown" }),
            "{request}"
        );
    }
    let ended = resolutions(&record_lines(&record(&owner.state(), "s"))?);
    let by_owner =
        |id, option| json!([id, { "outcome": "selected", "option": option, "by": "owner" }]);
    assert_eq!(
        ended,
        [
            by_owner("id2", "once"),
            by_owner("id3", "always"),
            by_owner("id4", "reject"),
            by_owner("id5", "reject"),
            json!(["id6", { "outcome": "selected", "option": "once", "by": "pane" }]),
            json!(["id7", { "outcome": "selected", "option": "once" }]),
            json!(["id8", { "outcome": "selected", "option": "reject", "by": "pane" }]),
        ]
    );
    Ok(())
}

#[test]
fn a_subagents_permission_outlasts_its_parents_turns() -> Result<()> {
    let home = tempfile::tempdir()?;
    let owner = Owner {
        runtime: Runtime::OpenCode,
        home: home.path(),
        native_id: "s",
    };
    let cancel = Control::Cancel { turn: "u2" };
    let answer = Control::Answer {
        request: "id1",
        option: "once",
    };
    owner.stage(&cancel)?;
    owner.stage(&answer)?;
    let path = record(&owner.state(), "s");
    std::fs::create_dir_all(owner.state().join("opencode"))?;
    let left = json!({ "type": "permission", "id": "left", "title": "shell" });
    std::fs::write(&path, format!("{left}\n"))?;

    assert_eq!(owner.run(PLUGIN, SUBAGENT)?, json!([["p1", "once"]]));
    assert_eq!(
        owner.sees(&cancel)?,
        json!({ "state": "confirmed", "outcome": "cancelled" })
    );
    assert_eq!(
        owner.sees(&answer)?,
        json!({ "state": "confirmed", "outcome": "selected" })
    );
    let mut lines = record_lines(&path)?;
    lines.retain(|line| line.get("type").is_some());
    let written: Vec<String> = lines
        .iter()
        .map(|line| format!("{} {}", line["type"], line["id"]).replace('"', ""))
        .collect();
    assert_eq!(
        written,
        [
            "permission left",
            "permission_end left",
            "permission id1",
            "user u1",
            "permission id1",
            "assistant a1",
            "permission id1",
            "user u2",
            "permission id1",
            "idle i2",
            "permission id1",
            "permission_end id1",
            "user u3",
            "permission id2",
            "idle i3",
            "permission_end id2",
        ]
    );
    assert_waits_past_each_turn(&lines[..11])
}

/// A tracker that starts where a task's position moves after each turn still reads the request.
fn assert_waits_past_each_turn(lines: &[Value]) -> Result<()> {
    let lines: Vec<String> = lines.iter().map(Value::to_string).collect();
    let file = transcript(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    let mut position = 0;
    for cancelled in [false, true] {
        let taken = Taken::default();
        let mut tracker = Tracker::new(Runtime::OpenCode, file.path(), position, taken, None);
        tracker.update()?;
        let request = tracker.pending_request().map(|request| request.id.as_str());
        assert_eq!(request, Some("id1"));
        let turn = tracker.chosen().context("no turn ended")?;
        assert_eq!(turn.turn == Turn::Cancelled, cancelled);
        position = tracker.position_after(turn.span);
    }
    let mut tracker = Tracker::new(
        Runtime::OpenCode,
        file.path(),
        position,
        Taken::default(),
        None,
    );
    tracker.update()?;
    assert!(tracker.pending_request().is_some());
    Ok(())
}

fn resolutions(lines: &[Value]) -> Vec<Value> {
    let mut requests = InputRequests::default();
    for line in lines {
        requests.feed(line, false);
    }
    assert_eq!(requests.pending, None);
    let ended = requests.resolutions.iter();
    ended.map(|r| json!([r.id, r.response])).collect()
}

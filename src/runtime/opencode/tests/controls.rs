use anyhow::Result;
use serde_json::{Value, json};

use crate::runtime::Runtime;
use crate::runtime::control::Control;
use crate::runtime::control::tests::harness::{Owner, record_lines};
use crate::runtime::input_request::InputRequests;
use crate::runtime::opencode::{PLUGIN, record};

const HARNESS: &str = concat!(include_str!("tui.mjs"), include_str!("controls.mjs"));
const EDGES: &str = concat!(include_str!("tui.mjs"), include_str!("edges.mjs"));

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
    assert_eq!(owner.reported()?, json!(["cancel", "answer"]));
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

fn resolutions(lines: &[Value]) -> Vec<Value> {
    let mut requests = InputRequests::default();
    for line in lines {
        requests.feed(line, false);
    }
    assert_eq!(requests.pending, None);
    let ended = requests.resolutions.iter();
    ended.map(|r| json!([r.id, r.response])).collect()
}

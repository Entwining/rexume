use anyhow::Result;
use serde_json::{Value, json};

use crate::runtime::Runtime;
use crate::runtime::control::Control;
use crate::runtime::control::tests::harness::{Owner, record_lines};
use crate::runtime::input_request::InputRequests;
use crate::runtime::omp::{EXTENSION, record};

const HARNESS: &str = include_str!("controls.mjs");

#[test]
fn the_extension_takes_the_owners_answers_and_cancels_once() -> Result<()> {
    let home = tempfile::tempdir()?;
    let owner = Owner {
        runtime: Runtime::Omp,
        home: home.path(),
        native_id: "s",
    };
    let cancel = |turn| Control::Cancel { turn };
    let answer = |request, option| Control::Answer { request, option };
    owner.intend(&cancel("old"))?;
    for control in [
        answer("id2", "once"),
        answer("id3", "deny"),
        answer("id4", "once"),
        answer("id5", "grant-always:folder"),
        answer("id9", "once"),
        cancel("nosuch"),
        cancel("id1"),
        cancel("id8"),
        cancel("id10"),
        cancel("id14"),
        cancel("id16"),
        cancel("id18"),
    ] {
        owner.stage(&control)?;
    }
    std::fs::create_dir_all(owner.state().join("omp"))?;

    let calls = owner.run(EXTENSION, HARNESS)?;
    assert_eq!(owner.reported()?["controls"], json!(["cancel", "answer"]));
    assert_eq!(
        calls,
        json!({
            "resolved": [["a1", "once"], ["a4", { "grant": "folder", "always": true }]],
            "aborted": 5,
            "settledEarly": false,
        })
    );

    let closed = |reason: &str| json!({ "state": "closed", "reason": reason });
    let by = |source: &str| json!({ "state": "closed", "reason": "answered_by", "by": source });
    let mut pane = by("pane");
    pane["answered_option"] = "once".into();
    let mut denied = by("pane");
    denied["answered_option"] = "deny".into();
    for (control, seen) in [
        (cancel("old"), closed("turn_cut_off")),
        (
            answer("id2", "once"),
            json!({ "state": "confirmed", "outcome": "selected" }),
        ),
        (answer("id3", "deny"), pane),
        (answer("id4", "once"), denied),
        (answer("id5", "grant-always:folder"), closed("not_pending")),
        (answer("id9", "once"), closed("not_pending")),
        (cancel("nosuch"), closed("not_running")),
        (
            cancel("id8"),
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        (
            cancel("id1"),
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        (cancel("id10"), closed("turn_completed")),
        (cancel("id14"), closed("queued_prompt")),
    ] {
        assert_eq!(owner.sees(&control)?, seen, "{}", control.name());
    }
    // The cancel claimed the request it closed.
    assert_eq!(owner.sees(&answer("id6", "once"))?, by("cancel"));

    assert_requests(&record_lines(&record(&owner.state(), "s"))?)
}

fn assert_requests(lines: &[Value]) -> Result<()> {
    let asked: Vec<&Value> = lines
        .iter()
        .filter(|l| l["event"] == "permission")
        .collect();
    assert_eq!(asked.len(), 7);
    assert_eq!(asked[0]["title"], "Allow tool: bash");
    assert_eq!(asked[0]["truncated"], true);
    assert_eq!(asked[0]["input_preview"].as_str().map(str::len), Some(4096));
    let ids = |line: &Value| -> Vec<Value> {
        let options = line["options"].as_array().into_iter().flatten();
        options.map(|option| option["id"].clone()).collect()
    };
    assert_eq!(ids(asked[0]), ["once", "session", "deny"]);
    assert_eq!(asked[2]["answerable"], false);
    assert_eq!(
        ids(asked[3]),
        ["grant:folder", "grant-always:folder", "once", "deny"]
    );

    let mut requests = InputRequests::default();
    for line in lines {
        requests.feed(line, false);
    }
    assert_eq!(requests.pending, None);
    let ended: Vec<Value> = requests
        .resolutions
        .iter()
        .map(|r| json!([r.id, r.response]))
        .collect();
    assert_eq!(
        ended,
        [
            json!(["id2", { "outcome": "selected", "option": "once", "by": "owner" }]),
            json!(["id3", { "outcome": "selected", "option": "once", "by": "pane" }]),
            json!(["id4", { "outcome": "selected", "option": "deny", "by": "pane" }]),
            // omp does not say which of the approving choices a grant prompt got.
            json!(["id5", { "outcome": "selected", "by": "pane" }]),
            json!(["id6", { "outcome": "cancelled", "by": "cancel" }]),
            json!(["id20", { "outcome": "selected", "option": "once", "by": "pane" }]),
            json!(["id21", { "outcome": "selected", "option": "once", "by": "pane" }]),
        ]
    );
    Ok(())
}

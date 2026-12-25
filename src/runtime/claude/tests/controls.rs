use super::*;

const HARNESS: &str = include_str!("controls.mjs");

#[test]
fn the_plugin_stops_only_the_named_turn_and_follows_each_dialog_from_either_side() -> Result<()> {
    let node = crate::runtime::tests::node()?;
    let dir = tempfile::tempdir()?;
    let plugin = dir.path().join("rexume.ts");
    std::fs::write(&plugin, PLUGIN)?;
    let out = std::process::Command::new(&node)
        .args(["--input-type=module", "-e", HARNESS])
        .arg(&plugin)
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    anyhow::ensure!(out.status.success(), "{stderr}");
    let seen: Value = serde_json::from_slice(&out.stdout)?;

    assert_eq!(seen["controls"], json!(["cancel", "answer"]));
    assert_eq!(seen["steers"], true);
    assert_eq!(
        seen["versions"],
        json!({ "2.1.332": false, "2.1.358-dev": true, "2.2.0": true, "3.0.0": true,
            "undefined": false })
    );
    // Its own hook has to close what was asked for in the last process first.
    assert_eq!(seen["early"], 0);
    assert_eq!(seen["canceller"], json!(["rexume", "claude-cancel", "s"]));
    assert_eq!(seen["compacted"], json!([[], false]));
    assert_eq!(seen["cleared"], json!([["s2"], true]));
    assert_eq!(seen["reloaded"], json!(["s"]));
    // `claude -p` would exit later for it.
    assert_eq!(seen["printed"], 0);
    assert_eq!(seen["outside"], 0);
    let input = json!({ "hook_event_name": "Interrupt", "session_id": "s", "prompt_id": "p0" });
    assert_eq!(
        seen["reported"],
        json!(["rexume", "report", "claude", input])
    );
    for (when, aborted, ends) in [
        ("left", None, Some("p0")),
        ("continuing", None, None),
        ("continued", Some("t2"), Some("p2")),
        ("submitted", None, None),
        ("started", Some("t3"), None),
        ("completed", None, Some("p3")),
        ("escaped", None, Some("p6")),
        ("running", Some("t7"), Some("p7")),
        ("refused", None, None),
        ("interrupted", None, Some("p8")),
    ] {
        let list = |id: Option<&str>| Vec::from_iter(id.map(str::to_owned));
        let expected = json!({ "aborted": list(aborted), "ends": list(ends) });
        assert_eq!(seen[when], expected, "{when}");
    }

    for (why, result) in seen["skipped"].as_object().unwrap() {
        assert_eq!(result, &json!([{}, 0]), "{why}");
    }
    let allow = json!({ "decision": { "behavior": "allow" } });
    assert_eq!(seen["argv"], json!(["rexume", "claude-permission"]));
    assert_eq!(seen["waiting"], allow);
    assert_eq!(seen["turn"]["results"], json!([{}, {}]));
    assert_eq!(seen["other"]["result"], allow);
    // An answer that comes after the cancel is not given, and one given is left to Claude Code.
    assert_eq!(seen["used"], json!([{}, allow]));
    // Each child is told what it was asked first.
    let told = |sent: &Value| -> Vec<Vec<String>> {
        let mut children: Vec<Vec<String>> = serde_json::from_value(sent.clone()).unwrap();
        for child in &mut children {
            assert!(child.remove(0).starts_with(r#"{"tool_name":"Bash""#));
        }
        children
    };
    assert_eq!(
        told(&seen["turn"]["sent"]),
        [
            vec!["shown", "accept user_temporary"],
            vec!["shown", "reject user_reject"],
            vec!["shown", "accept hook"],
            vec!["over"],
        ]
    );
    assert_eq!(told(&seen["apart"]), [Vec::<&str>::new()]);
    let judged = json!({ "decision": "deny", "reason": "[Rule]\n\u{85}It says why." });
    assert_eq!(seen["judged"], judged);
    assert_eq!(
        told(&seen["flagged"]),
        [
            ["shown [Rule] It says why."],
            ["shown no reason given"],
            ["shown"],
        ]
    );
    let note = "Claude Code stopped: auto mode's safety check gave no verdict";
    let input = json!({ "hook_event_name": "GiveUp", "session_id": "s",
        "prompt_id": "unchecked", "last_assistant_message": note });
    assert_eq!(
        seen["unchecked"],
        json!([["rexume", "report", "claude", input]])
    );
    assert_eq!(told(&seen["other"]["sent"]), [vec!["other"], vec!["shown"]]);
    assert_eq!(
        told(&seen["ended"]),
        [vec!["cancel"], vec!["shown", "over"]]
    );
    Ok(())
}

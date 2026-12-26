use anyhow::Result;
use serde_json::json;

use crate::runtime::control::Control;
use crate::runtime::control::tests::harness::Owner;
use crate::runtime::pi::EXTENSION;
use crate::runtime::pi::tests::retries::pi_package;
use crate::runtime::{Runtime, Target};

const HARNESS: &str = include_str!("controls.mjs");

#[test]
fn the_extension_stops_only_the_named_turn() -> Result<()> {
    let home = tempfile::tempdir()?;
    let owner = Owner {
        runtime: Runtime::Pi,
        home: home.path(),
        native_id: "s",
    };
    let cancel = |turn| Control::Cancel { turn };
    pi_package(home.path(), "1.11.0")?;
    let target = Target {
        pid: None,
        native_id: owner.native_id,
        transport: &Default::default(),
        steer: true,
    };
    Runtime::Pi.send(&target, &owner.state(), "f0", "[rexume f0] failed")?;
    for id in ["f1", "f2", "f3", "f4"] {
        Runtime::Pi.send(&target, home.path(), id, &format!("[rexume {id}] failed"))?;
    }
    owner.intend(&cancel("old"))?;
    for turn in [
        "u1", "a1", "n1", "u2", "u3", "u4", "u5", "u6", "u7", "u8", "u9",
    ] {
        owner.stage(&cancel(turn))?;
    }

    assert_eq!(owner.run(EXTENSION, HARNESS)?, json!({ "aborted": 6 }));
    let report = owner.reported()?;
    assert_eq!(report["controls"], json!(["cancel"]));
    assert_eq!(report["steers"], true);

    let closed = |reason: &str| json!({ "state": "closed", "reason": reason });
    for (turn, seen) in [
        ("old", closed("turn_cut_off")),
        ("u1", closed("not_running")),
        ("a1", closed("not_running")),
        (
            "n1",
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        // It finished before the abort took effect.
        ("u2", closed("turn_completed")),
        // It ended without an answer.
        (
            "u3",
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        ("u4", closed("not_running")),
        ("u5", closed("queued_prompt")),
        (
            "u6",
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        (
            "u7",
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        // Waiting to retry, with no run for `agent_end` to close.
        (
            "u8",
            json!({ "state": "confirmed", "outcome": "cancelled" }),
        ),
        // Pi had settled on the error.
        ("u9", closed("not_running")),
    ] {
        assert_eq!(owner.sees(&cancel(turn))?, seen, "{turn}");
    }
    Ok(())
}

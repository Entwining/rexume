use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use super::super::record;
use super::*;
use crate::runtime::control::{Control, State};

fn asked(tool: &str, input: &Value) -> Value {
    json!({ "session_id": "s", "tool_name": tool, "tool_input": input })
}

fn lines(state_dir: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(record(state_dir, "s")).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn answer(state_dir: &Path, id: &str, option: &str) -> Operation {
    let answer = Control::Answer {
        request: id,
        option,
    };
    Operation::new(Runtime::Claude, state_dir, "s", &answer).unwrap()
}

/// What an owner who answers `option` from now on is told.
fn told(state_dir: &Path, id: &str, option: &str) -> Value {
    let operation = answer(state_dir, id, option);
    operation.intend(None).unwrap();
    json!(operation.look().unwrap().unwrap().state)
}

fn feed(text: &str) -> File {
    let (read, mut write) = std::io::pipe().unwrap();
    write.write_all(text.as_bytes()).unwrap();
    File::from(std::os::fd::OwnedFd::from(read))
}

/// Presents a request, answers it with `option` for its owner, and then ends it as `ended`. Returns
/// the state directory, the request's ID, and what Claude Code was given.
fn answered(option: &str, ended: &str) -> (tempfile::TempDir, String, Value) {
    let dir = tempfile::tempdir().unwrap();
    let (input, mut plugin) = std::io::pipe().unwrap();
    let (mut given, mut out) = std::io::pipe().unwrap();
    let state_dir: PathBuf = dir.path().into();
    let child = std::thread::spawn(move || {
        let input = File::from(std::os::fd::OwnedFd::from(input));
        present(&state_dir, input, &mut out).unwrap();
    });
    let asked = asked("Bash", &json!({ "command": "make" }));
    write!(plugin, "{asked}\nshown\n").unwrap();
    let id = loop {
        if let Some(request) = lines(dir.path()).first() {
            break request["id"].as_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    answer(dir.path(), &id, option).intend(None).unwrap();
    let mut result = String::new();
    BufReader::new(&mut given).read_line(&mut result).unwrap();
    writeln!(plugin, "{ended}").unwrap();
    child.join().unwrap();
    let mut rest = String::new();
    given.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "");
    (dir, id, serde_json::from_str(&result).unwrap())
}

#[test]
fn the_owners_answer_is_given_once_and_confirmed_only_when_claude_code_took_it() {
    let selected =
        |option: &str, by: &str| json!({ "outcome": "selected", "option": option, "by": by });
    let confirmed = json!({ "state": "confirmed", "outcome": "selected" });
    let closed = json!({ "state": "closed", "reason": "not_pending" });
    let cancelled = json!({ "outcome": "cancelled", "by": "cancel" });
    let claimed = json!({ "state": "claimed" });
    for (option, ended, end, seen) in [
        (
            "allow",
            "accept hook",
            selected("allow", "owner"),
            &confirmed,
        ),
        ("deny", "reject hook", selected("deny", "owner"), &confirmed),
        (
            "deny",
            "accept user_temporary",
            selected("allow", "pane"),
            &closed,
        ),
        ("allow", "cancel", cancelled, &closed),
        ("allow", "other", json!({}), &closed),
        // Another hook's decision was the one used.
        ("allow", "reject hook", json!({}), &closed),
        // The claimant lives on in this test; `task answer` prints `unknown` once it is gone.
        ("allow", "over", json!({}), &claimed),
        ("allow", "accept someone", json!({}), &claimed),
        ("allow", "allowed hook", json!({}), &claimed),
        ("allow", "undefined undefined", json!({}), &claimed),
    ] {
        let (dir, id, given) = answered(option, ended);
        assert_eq!(given["decision"]["behavior"], option);
        let mut recorded = lines(dir.path()).pop().unwrap();
        let kept = recorded.as_object_mut().unwrap();
        assert_eq!(kept.remove("event"), Some(json!("permission_end")));
        assert_eq!(kept.remove("id"), Some(json!(id)));
        assert_eq!(recorded, end, "{ended}");
        assert_eq!(&told(dir.path(), &id, option), seen, "{ended}");
    }
}

#[test]
fn an_owner_who_answers_late_reads_who_settled_the_request() {
    let by = |by: &str| json!({ "state": "closed", "reason": "answered_by", "by": by });
    let by_pane = |option: &str| {
        let mut state = by("pane");
        state["answered_option"] = option.into();
        state
    };
    let closed = json!({ "state": "closed", "reason": "not_pending" });
    for (ended, outcome, seen) in [
        ("accept user_temporary", Some("selected"), by_pane("allow")),
        ("accept user_permanent", Some("selected"), by_pane("allow")),
        ("reject user_reject", Some("selected"), by_pane("deny")),
        ("cancel", Some("cancelled"), by("cancel")),
        // The turn ended with it, or something else than the dialog decided.
        ("reject user_abort", None, closed.clone()),
        ("accept hook", None, closed.clone()),
        ("other", None, closed.clone()),
        ("allowed user_temporary", None, closed.clone()),
        ("over", None, closed),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        let input = feed(&format!("{}\nshown\n{ended}\n", asked("Bash", &json!({}))));
        present(dir.path(), input, &mut out).unwrap();
        assert!(out.is_empty());
        let recorded = lines(dir.path());
        let [request, end] = &recorded[..] else {
            panic!("{recorded:?}");
        };
        assert_eq!(end["id"], request["id"]);
        assert_eq!(
            end.get("outcome").and_then(Value::as_str),
            outcome,
            "{ended}"
        );
        let id = request["id"].as_str().unwrap();
        assert_eq!(told(dir.path(), id, "deny"), seen, "{ended}");
    }
}

#[test]
fn a_request_that_ends_before_its_dialog_is_drawn_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let asked = asked("Bash", &json!({}));
    for rest in ["", "other\n", "cancel\n", "over\n", "accept hook\n"] {
        let input = feed(&format!("{asked}\n{rest}"));
        present(dir.path(), input, &mut Vec::new()).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{rest}");
    }
}

#[test]
fn a_request_stays_waiting_in_the_record_when_claude_code_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let asked = asked("Bash", &json!({}));
    present(
        dir.path(),
        feed(&format!("{asked}\nshown\n")),
        &mut Vec::new(),
    )
    .unwrap();
    let recorded = lines(dir.path());
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["event"], "permission");
    let id = recorded[0]["id"].as_str().unwrap();
    assert_eq!(
        answer(dir.path(), id, "allow")
            .look()
            .unwrap()
            .map(|look| look.state),
        None::<State>
    );
}

#[test]
fn a_request_shows_a_command_as_it_is_and_other_input_as_json_within_bounds() {
    let shown = |tool: &str, input: Value| {
        let request = request(&asked(tool, &input), "", "r");
        let text = |key: &str| request[key].as_str().unwrap().to_owned();
        (
            text("title"),
            text("input_preview"),
            request.get("truncated").is_some(),
        )
    };
    assert_eq!(
        shown(
            "Bash",
            json!({ "command": "make\ntest", "description": "Run the tests" })
        ),
        ("Bash: Run the tests".into(), "make\ntest".into(), false)
    );
    assert_eq!(
        shown("Read", json!({ "file_path": "/etc/hosts" })),
        ("Read".into(), r#"{"file_path":"/etc/hosts"}"#.into(), false)
    );
    let long = "é".repeat(3000);
    let (title, preview, truncated) = shown(
        "Bash",
        json!({ "command": format!("x{long}"), "description": long }),
    );
    assert_eq!((title.len(), preview.len(), truncated), (256, 4095, true));
}

#[test]
fn a_request_for_a_call_auto_mode_refused_says_so_and_why() {
    let shown = |description: &str, reason: &str| {
        let asked = asked(
            "Bash",
            &json!({ "command": "make", "description": description }),
        );
        let dir = tempfile::tempdir().unwrap();
        let input = feed(&format!("{asked}\nshown {reason}\n"));
        present(dir.path(), input, &mut Vec::new()).unwrap();
        let request = lines(dir.path()).pop().unwrap();
        let text = |key: &str| request[key].as_str().unwrap().to_owned();
        (text("title"), text("input_preview"))
    };
    assert_eq!(
        shown("Run the tests", "[Rule] It (the check) says why."),
        (
            "Bash (auto mode flagged this call: [Rule] It [the check] says why.): Run the tests"
                .into(),
            "make".into()
        )
    );
    let (title, _) = shown("Run the tests", &"é".repeat(300));
    assert!(title.ends_with("é): Run the tests"));
    assert_eq!(title.len(), 255);
}

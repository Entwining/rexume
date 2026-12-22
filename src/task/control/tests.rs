use std::cell::Cell;
use std::io::Write as _;

use serde_json::json;

use super::*;
use crate::runtime::control::tests::{claim_cancel, request_cancel};
use crate::runtime::control::{Outcome, Winner};
use crate::task::tests::{ANSWER, PROMPT, PROMPT_2, record, task_world};

const NOW: Duration = Duration::ZERO;
/// Longer than any test may take, so that only a file event ends the wait.
const LONG: Duration = Duration::from_secs(600);

/// Task `t`, whose Claude Code worker runs turn `p1` and declared `controls`.
fn world(dir: &Path, transcript: &Path, controls: &Value) -> Result<Store> {
    let store = task_world(dir, transcript, None)?;
    store.conn().execute(
        "UPDATE occupant SET transport = ?1 WHERE block_lineage = 'b'",
        params![json!({ "controls": controls }).to_string()],
    )?;
    Ok(store)
}

fn cancel_operation(dir: &Path, turn: &str) -> Operation {
    let cancel = Control::Cancel { turn };
    Operation::new(Runtime::Claude, dir, "worker", &cancel).unwrap()
}

/// Shows request `r1`, with options `x` and `y`, as what the worker is blocked on.
fn show_request(store: &Store, answerable: Option<bool>) -> Result<()> {
    let mut request = json!({
        "type": "permission", "id": "r1", "title": "Run a command",
        "options": [{"id": "x", "name": "Allow"}, {"id": "y", "name": "Deny"}],
    });
    if let Some(answerable) = answerable {
        request["answerable"] = json!(answerable);
    }
    store.conn().execute(
        "INSERT INTO blocked_episode (id, task_id, started_at, input_request)
           VALUES ('e', 't', 1, ?1)",
        params![request.to_string()],
    )?;
    Ok(())
}

fn nothing_sent(_: Runtime, _: &Target, _: &Path, _: &Control) -> Result<()> {
    bail!("a control was sent")
}

#[test]
fn a_cancel_is_sent_once_and_its_outcome_stays_readable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut transcript = record(&[PROMPT])?;
    let store = world(dir.path(), transcript.path(), &json!(["cancel"]))?;
    let sends = Cell::new(0);
    let stand_in = |runtime: Runtime, target: &Target, dir: &Path, control: &Control| {
        let Control::Cancel { turn } = control else {
            bail!("not a cancel");
        };
        sends.set(sends.get() + 1);
        claim_cancel(runtime, dir, target.native_id, turn)
    };
    let cancelled = |turn: Option<&str>| cancel_turn(&store, "t", turn, NOW, stand_in);
    let claimed = (Some("p1".to_owned()), State::Claimed);
    assert_eq!(cancelled(None)?, claimed);
    assert_eq!(cancelled(None)?, claimed);
    assert_eq!(cancelled(Some("p1"))?, claimed);
    assert_eq!(sends.get(), 1);
    // The turn ended and its process is gone, and the claim still tells what became of it.
    writeln!(transcript, "{ANSWER}")?;
    store
        .conn()
        .execute_batch("DELETE FROM occupant WHERE block_lineage = 'b'")?;
    assert_eq!(cancelled(Some("p1"))?, claimed);
    assert_eq!(sends.get(), 1);
    Ok(())
}

#[test]
fn a_cancel_nothing_took_up_is_sent_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let store = world(dir.path(), transcript.path(), &json!(["cancel"]))?;
    let failed = cancel_turn(&store, "t", None, NOW, nothing_sent);
    assert!(failed.is_err_and(|e| e.to_string().contains("a control was sent")));
    let state = cancel_turn(&store, "t", None, NOW, |_, _, _, _| Ok(()))?.1;
    assert_eq!(state, State::Pending);
    Ok(())
}

#[test]
fn a_cancel_names_a_turn_that_ended_and_leaves_the_next_one_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut transcript = record(&[PROMPT, ANSWER])?;
    let store = world(dir.path(), transcript.path(), &json!(["cancel"]))?;
    let cancelled = |turn: Option<&str>| cancel_turn(&store, "t", turn, NOW, nothing_sent);
    let not_running = |turn: Option<&str>| (turn.map(str::to_owned), State::closed("not_running"));
    assert_eq!(cancelled(None)?, not_running(None));
    writeln!(transcript, "{PROMPT_2}")?;
    assert_eq!(cancelled(Some("p1"))?, not_running(Some("p1")));
    assert!(!Runtime::Claude.control_dir(dir.path(), "worker").exists());
    Ok(())
}

#[test]
fn a_worker_that_cannot_take_a_cancel_is_unsupported() -> Result<()> {
    let undeclared = "the worker's claude integration did not report that it handles `cancel`";
    let absent = "no process runs the worker's conversation in its pane";
    let unnamed = "the worker's record gives its turn no name a cancel can use";
    let spaced = r#"{"event":"prompt","prompt_id":"p 1","token":null}"#;
    let nameless = r#"{"event":"prompt","token":null}"#;
    let left = "UPDATE block SET fg_pid = 7 WHERE lineage = 'b'";
    let run = "UPDATE task SET result_file = '/r', worker_runtime = NULL, worker_native_id = NULL";
    for (prompt, controls, change, expected) in [
        (PROMPT, json!(null), "", undeclared),
        (PROMPT, json!(["answer"]), "", undeclared),
        (PROMPT, json!(["cancel"]), left, absent),
        (spaced, json!(["cancel"]), "", unnamed),
        (nameless, json!(["cancel"]), "", unnamed),
        (
            PROMPT,
            json!(["cancel"]),
            run,
            "the task's worker is not an interactive conversation",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[prompt])?;
        let store = world(dir.path(), transcript.path(), &controls)?;
        store.conn().execute_batch(change)?;
        let (_, state) = cancel_turn(&store, "t", None, NOW, nothing_sent)?;
        assert_eq!(state, unsupported(expected));
        assert!(!Runtime::Claude.control_dir(dir.path(), "worker").exists());
    }
    Ok(())
}

#[test]
fn concurrent_cancels_leave_one_intent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    drop(world(dir.path(), transcript.path(), &json!(["cancel"]))?);
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let cancel = || {
            let store = Store::open(dir.path())?;
            ready.wait();
            cancel_turn(&store, "t", None, NOW, |_, _, _, _| Ok(()))
        };
        for thread in [scope.spawn(cancel), scope.spawn(cancel)] {
            let (turn, state) = thread.join().unwrap()?;
            assert_eq!((turn.as_deref(), state), (Some("p1"), State::Pending));
        }
        anyhow::Ok(())
    })?;
    let files: Vec<_> = std::fs::read_dir(Runtime::Claude.control_dir(dir.path(), "worker"))?
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["cancel-p1.intent"]);
    Ok(())
}

#[test]
fn the_wait_goes_on_for_an_end_whose_claimant_cannot_be_seen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    request_cancel(Runtime::Claude, dir.path(), "worker", "p1")?;
    let operation = cancel_operation(dir.path(), "p1");
    let publish = |file: &str, content: Value| {
        let temporary = operation.dir().join(".temporary");
        std::fs::write(&temporary, content.to_string()).unwrap();
        std::fs::rename(temporary, operation.dir().join(file)).unwrap();
    };
    // No process has this ID, as none seems to have one a sandbox hides.
    publish(
        "cancel-p1.claim",
        json!({"source": "owner", "pid": -1, "at": 1}),
    );
    assert_eq!(settle(&operation, NOW)?, State::Unknown);
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| settle(&operation, LONG));
        std::thread::sleep(Duration::from_millis(50));
        publish("cancel-p1.done", json!({"outcome": "cancelled"}));
        let outcome = Outcome::Cancelled;
        assert_eq!(waiting.join().unwrap()?, State::Confirmed { outcome });
        Ok(())
    })
}

#[test]
fn the_wait_ends_at_once_for_a_claim_of_its_own() -> Result<()> {
    let dir = tempfile::tempdir()?;
    request_cancel(Runtime::Claude, dir.path(), "worker", "p1")?;
    claim_cancel(Runtime::Claude, dir.path(), "worker", "p1")?;
    let operation = cancel_operation(dir.path(), "p1");
    assert_eq!(settle(&operation, LONG)?, State::Claimed);
    Ok(())
}

#[test]
fn an_answer_goes_only_to_the_request_and_the_options_its_owner_was_shown() -> Result<()> {
    let undeclared = "the worker's claude integration did not report that it handles `answer`";
    let only_user = "only the user can answer this request";
    for (controls, answerable, given, expected) in [
        (
            json!(["cancel"]),
            None,
            ("r1", "x"),
            Ok(unsupported(undeclared)),
        ),
        (
            json!(["answer"]),
            Some(false),
            ("r1", "x"),
            Ok(unsupported(only_user)),
        ),
        (
            json!(["answer"]),
            None,
            ("r2", "x"),
            Err("is not waiting on request r2"),
        ),
        (
            json!(["answer"]),
            None,
            ("r/1", "x"),
            Err("is not waiting on request r/1"),
        ),
        (
            json!(["answer"]),
            None,
            ("r1", "z"),
            Err("offers no option z"),
        ),
        (json!(["answer"]), None, ("r1", "x"), Ok(State::Pending)),
    ] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT])?;
        let store = world(dir.path(), transcript.path(), &controls)?;
        show_request(&store, answerable)?;
        let requested = expected == Ok(State::Pending);
        let sends = Cell::new(0);
        let state = answer_request(&store, "t", given, NOW, |_, _, _, _| {
            sends.set(sends.get() + 1);
            Ok(())
        });
        match (state, expected) {
            (Ok(state), Ok(expected)) => assert_eq!(state, expected),
            (Err(e), Err(expected)) => assert!(e.to_string().contains(expected), "{e}"),
            (state, expected) => panic!("{state:?} instead of {expected:?}"),
        }
        assert_eq!(sends.get() == 1, requested);
        let intent = Runtime::Claude
            .control_dir(dir.path(), "worker")
            .join("answer-r1.intent");
        assert_eq!(intent.exists(), requested);
    }
    Ok(())
}

#[test]
fn an_owner_whose_answer_lost_reads_who_answered_and_with_what() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let store = world(dir.path(), transcript.path(), &json!(["answer"]))?;
    show_request(&store, None)?;
    let sends = Cell::new(0);
    let pane_wins = |runtime: Runtime, target: &Target, dir: &Path, control: &Control| {
        sends.set(sends.get() + 1);
        let operation = Operation::new(runtime, dir, target.native_id, control).unwrap();
        let claimed = operation.claim(Winner::Pane { option: "x" })?.unwrap();
        claimed.done(Outcome::Selected, None)
    };
    let answered = |option| answer_request(&store, "t", ("r1", option), LONG, pane_wins);
    let lost = json!({
        "state": "closed", "reason": "answered_by", "by": "pane", "answered_option": "x",
    });
    assert_eq!(serde_json::to_value(answered("y")?)?, lost);
    // The request is over by the time the owner repeats the answer.
    store
        .conn()
        .execute_batch("UPDATE blocked_episode SET ended_at = 2, end_reason = 'status_changed'")?;
    assert_eq!(serde_json::to_value(answered("y")?)?, lost);
    let other = answered("x").unwrap_err().to_string();
    assert!(
        other.contains("already answered with the option y"),
        "{other}"
    );
    assert_eq!(sends.get(), 1);
    Ok(())
}

#[test]
fn concurrent_answers_leave_one_intent_and_the_other_option_fails() -> Result<()> {
    for (options, failures) in [(["x", "x"], 0), (["x", "y"], 1)] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT])?;
        let store = world(dir.path(), transcript.path(), &json!(["answer"]))?;
        show_request(&store, None)?;
        let ready = std::sync::Barrier::new(2);
        let failed = std::thread::scope(|scope| {
            options
                .map(|option| {
                    let (dir, ready) = (dir.path(), &ready);
                    scope.spawn(move || {
                        let store = Store::open(dir).unwrap();
                        ready.wait();
                        answer_request(&store, "t", ("r1", option), NOW, |_, _, _, _| Ok(()))
                    })
                })
                .map(|thread| thread.join().unwrap().is_err())
        });
        assert_eq!(failed.iter().filter(|failed| **failed).count(), failures);
        let files = std::fs::read_dir(Runtime::Claude.control_dir(dir.path(), "worker"))?;
        assert_eq!(files.count(), 1);
    }
    Ok(())
}

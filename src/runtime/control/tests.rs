use std::sync::Barrier;

use serde_json::{Value, json};

use super::claim::Winner;
use super::*;
pub(crate) mod harness;

const CANCEL: Control = Control::Cancel { turn: "t1" };

fn answer(option: &str) -> Control<'_> {
    Control::Answer {
        request: "r1",
        option,
    }
}

fn operation(dir: &Path, control: &Control) -> Operation {
    Operation::new(Runtime::Omp, dir, "c", control).unwrap()
}

pub(crate) fn request_cancel(
    runtime: Runtime,
    state_dir: &Path,
    native_id: &str,
    turn: &str,
) -> Result<()> {
    let cancel = Control::Cancel { turn };
    Operation::new(runtime, state_dir, native_id, &cancel)
        .unwrap()
        .intend()
}

pub(crate) fn claim_cancel(
    runtime: Runtime,
    state_dir: &Path,
    native_id: &str,
    turn: &str,
) -> Result<()> {
    let cancel = Control::Cancel { turn };
    let operation = Operation::new(runtime, state_dir, native_id, &cancel).unwrap();
    assert!(operation.claim(Winner::Owner)?.is_some());
    Ok(())
}

/// Writes one of the operation's files as another program would.
fn write(operation: &Operation, file: &str, content: &str) {
    create_private_dir(&operation.dir).unwrap();
    std::fs::write(operation.path(file), content).unwrap();
}

fn state(operation: &Operation) -> Option<Value> {
    operation
        .look()
        .unwrap()
        .map(|look| serde_json::to_value(look.state).unwrap())
}

fn files(operation: &Operation) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(&operation.dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A process that has exited and one that has not, which the drop ends.
struct Processes {
    gone: i64,
    alive: std::process::Child,
}

impl Processes {
    fn new() -> Self {
        let spawn = || {
            std::process::Command::new("sleep")
                .arg("600")
                .spawn()
                .unwrap()
        };
        let mut gone = spawn();
        gone.kill().unwrap();
        gone.wait().unwrap();
        Self {
            gone: gone.id().into(),
            alive: spawn(),
        }
    }
}

impl Drop for Processes {
    fn drop(&mut self) {
        let _ = self.alive.kill();
        let _ = self.alive.wait();
    }
}

#[test]
fn an_operations_state_follows_from_its_files() {
    let processes = Processes::new();
    let claim = |source: &str, pid: i64, at: i64| {
        let mut claim = json!({"source": source, "pid": pid, "at": at});
        match source {
            "owner" => claim["option"] = json!("y"),
            "pane" => claim["option"] = json!("x"),
            _ => {}
        }
        claim.to_string()
    };
    let alive = i64::from(processes.alive.id());
    let now = now_ms();
    let intent = json!({"option": "y", "at": now}).to_string();
    let held = claim("owner", alive, now);
    let done = |outcome: &str| json!({"outcome": outcome}).to_string();
    let unknown = json!({"state": "unknown"});
    let lost = |by: &str, option: Option<&str>| {
        let mut lost = json!({"state": "closed", "reason": "answered_by", "by": by});
        if let Some(option) = option {
            lost["answered_option"] = json!(option);
        }
        lost
    };
    let closed = |reason: &str| json!({"state": "closed", "reason": reason});
    let confirmed = |outcome: &str| json!({"state": "confirmed", "outcome": outcome});
    let expired = r#"{"outcome":"closed","reason":"not_pending","later":1}"#.to_owned();
    for (claim, done, expected) in [
        (None, None, json!({"state": "pending"})),
        (Some(held.clone()), None, json!({"state": "claimed"})),
        (
            Some(held.clone()),
            Some(done("selected")),
            confirmed("selected"),
        ),
        (
            Some(held.clone()),
            Some(done("cancelled")),
            confirmed("cancelled"),
        ),
        (
            Some(held.clone()),
            Some(done("completed")),
            closed("turn_completed"),
        ),
        (Some(held.clone()), Some(expired), closed("not_pending")),
        // Another program answered the request, so the owner's option was not chosen.
        (
            Some(claim("pane", alive, now)),
            Some(done("selected")),
            lost("pane", Some("x")),
        ),
        (
            Some(claim("pane", processes.gone, now)),
            None,
            lost("pane", Some("x")),
        ),
        (
            Some(claim("cancel", alive, now)),
            Some(done("cancelled")),
            lost("cancel", None),
        ),
        (Some(claim("agent", alive, now)), None, lost("agent", None)),
        (
            Some(claim("owner", processes.gone, now)),
            None,
            unknown.clone(),
        ),
        // The claimant's ID belongs to a process that started later, or the clock was set back.
        (
            Some(claim("owner", alive, now - 60_000)),
            None,
            unknown.clone(),
        ),
        (
            Some(claim("owner", alive, now + 60_000)),
            None,
            unknown.clone(),
        ),
        (Some(String::new()), None, unknown.clone()),
        (Some("{\"source\": \"own".into()), None, unknown.clone()),
        (Some(claim("someone", alive, now)), None, unknown.clone()),
        (Some(held.clone()), Some(String::new()), unknown.clone()),
        (None, Some(done("selected")), unknown),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let operation = operation(dir.path(), &answer("y"));
        assert_eq!(state(&operation), None);
        write(&operation, "intent", &intent);
        for (file, content) in [("claim", &claim), ("done", &done)] {
            if let Some(content) = content {
                write(&operation, file, content);
            }
        }
        assert_eq!(state(&operation), Some(expected), "{claim:?} {done:?}");
    }
}

#[test]
fn one_of_two_racing_claims_wins_and_the_other_writes_nothing() -> Result<()> {
    for _ in 0..20 {
        let dir = tempfile::tempdir()?;
        operation(dir.path(), &answer("y")).intend()?;
        let ready = Barrier::new(2);
        let won: Vec<bool> = std::thread::scope(|scope| {
            [Winner::Owner, Winner::Pane { option: "x" }]
                .map(|winner| {
                    let (dir, ready) = (dir.path(), &ready);
                    scope.spawn(move || {
                        let operation = operation(dir, &answer("y"));
                        ready.wait();
                        operation.claim(winner).unwrap().is_some()
                    })
                })
                .map(|thread| thread.join().unwrap())
                .into()
        });
        assert_ne!(won[0], won[1]);
        let operation = operation(dir.path(), &answer("y"));
        assert_eq!(files(&operation), ["answer-r1.claim", "answer-r1.intent"]);
        let claim = operation.read::<Claim>("claim").unwrap()?;
        let expected = if won[0] {
            (Source::Owner, Some("y"))
        } else {
            (Source::Pane, Some("x"))
        };
        assert_eq!((claim.source, claim.option.as_deref()), expected);
    }
    Ok(())
}

#[test]
fn a_claim_and_its_end_are_what_the_owner_reads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cancel = operation(dir.path(), &CANCEL);
    assert!(
        cancel.claim(Winner::Owner).is_err(),
        "nothing was requested"
    );
    cancel.intend()?;
    assert!(cancel.has_intent());
    let claimed = cancel.claim(Winner::Owner)?.unwrap();
    assert_eq!(state(&cancel), Some(json!({"state": "claimed"})));
    claimed.done(Outcome::Closed, Some("queued_prompt"))?;
    let closed = json!({"state": "closed", "reason": "queued_prompt"});
    assert_eq!(state(&cancel), Some(closed));
    for winner in [Winner::Cancel, Winner::Agent] {
        let dir = tempfile::tempdir()?;
        let request = operation(dir.path(), &answer("y"));
        assert!(request.claim(winner)?.is_some());
        assert!(request.claim(Winner::Pane { option: "y" })?.is_none());
    }
    Ok(())
}

#[test]
fn only_a_plain_reference_names_a_file() {
    let long = "a".repeat(65);
    for (reference, turn, request) in [
        ("0199-aB_9", true, true),
        ("turn.7", false, true),
        ("", false, false),
        ("../x", false, false),
        ("a b", false, false),
        (long.as_str(), false, false),
    ] {
        let new = |control| Operation::new(Runtime::Pi, Path::new("/s"), "c", &control).is_some();
        assert_eq!(
            new(Control::Cancel { turn: reference }),
            turn,
            "{reference}"
        );
        let option = "y";
        let request_control = Control::Answer {
            request: reference,
            option,
        };
        assert_eq!(new(request_control), request, "{reference}");
    }
}

#[test]
fn a_resumed_conversation_closes_what_nothing_took_up_and_leaves_the_rest() -> Result<()> {
    let dir = tempfile::tempdir()?;
    close_left(Runtime::Omp, dir.path(), "c")?;
    let (cancel, answered) = (
        operation(dir.path(), &CANCEL),
        operation(dir.path(), &answer("y")),
    );
    let claimed = Control::Cancel { turn: "t2" };
    let claimed = operation(dir.path(), &claimed);
    for operation in [&cancel, &answered, &claimed] {
        operation.intend()?;
    }
    claimed.claim(Winner::Owner)?;
    close_left(Runtime::Omp, dir.path(), "c")?;
    let closed = |reason: &str| Some(json!({"state": "closed", "reason": reason}));
    assert_eq!(state(&cancel), closed("turn_cut_off"));
    assert_eq!(state(&answered), closed("not_pending"));
    assert_eq!(state(&claimed), Some(json!({"state": "claimed"})));
    Ok(())
}

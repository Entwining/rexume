use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::net::UnixListener;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::super::append;
use super::super::tests::{ANSWER, ANSWER_2, PROMPT, PROMPT_2};
use super::*;
use crate::runtime::control::State;
use crate::runtime::tests::transcript;

const LONG: Duration = Duration::from_secs(20);

fn worker(dir: &Path) -> Map<String, Value> {
    let socket = json!({ "messaging_socket": dir.join("s.sock").to_string_lossy() });
    socket.as_object().unwrap().clone()
}

fn cancel_p1(dir: &Path, wait: Duration) -> Result<()> {
    let target = Target {
        native_id: "s",
        transport: &worker(dir),
    };
    let cancel = Control::Cancel { turn: "p1" };
    Runtime::Claude.control(&target, dir, &cancel, Instant::now() + wait)
}

fn operation(dir: &Path) -> Operation {
    let cancel = Control::Cancel { turn: "p1" };
    Operation::new(Runtime::Claude, dir, "s", &cancel).unwrap()
}

fn state(dir: &Path) -> Result<State> {
    Ok(operation(dir).look()?.unwrap().state)
}

/// Runs a cancel of `p1` with Claude Code's side of it: `ends` is recorded once the line arrived.
fn cancelled(ends: Option<Value>, wait: Duration) -> Result<State> {
    let dir = tempfile::tempdir()?;
    append(dir.path(), "s", &serde_json::from_str(PROMPT)?)?;
    operation(dir.path()).intend()?;
    let listener = UnixListener::bind(dir.path().join("s.sock"))?;
    std::thread::scope(|scope| {
        let claude = scope.spawn(|| -> Result<Value> {
            let mut line = String::new();
            BufReader::new(listener.accept()?.0).read_line(&mut line)?;
            anyhow::ensure!(state(dir.path())? == State::Claimed, "sent without a claim");
            if let Some(ends) = ends {
                append(dir.path(), "s", &ends)?;
            }
            Ok(serde_json::from_str(&line)?)
        });
        cancel_p1(dir.path(), wait)?;
        let content = "[rexume cancel p1]";
        assert_eq!(
            claude.join().unwrap()?,
            json!({ "type": "user", "message": { "role": "user", "content": content } })
        );
        anyhow::Ok(())
    })?;
    state(dir.path())
}

#[test]
fn a_cancel_ends_as_the_record_shows_the_turn_ended() -> Result<()> {
    let interrupt = json!({ "event": "interrupt", "prompt_id": "p1" });
    let failure = json!({ "event": "failure", "prompt_id": "p1", "text": "overloaded" });
    for end in [interrupt, failure] {
        let outcome = Outcome::Cancelled;
        assert_eq!(cancelled(Some(end), LONG)?, State::Confirmed { outcome });
    }
    let answer = serde_json::from_str(ANSWER)?;
    assert_eq!(
        cancelled(Some(answer), LONG)?,
        State::closed("turn_completed")
    );
    // Nothing tells whether Claude Code took it.
    assert_eq!(cancelled(None, Duration::ZERO)?, State::Claimed);
    Ok(())
}

#[test]
fn a_cancel_another_command_claimed_is_not_sent_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let operation = operation(dir.path());
    operation.intend()?;
    let listener = UnixListener::bind(dir.path().join("s.sock"))?;
    assert!(operation.claim(Winner::Owner)?.is_some());
    cancel_p1(dir.path(), LONG)?;
    let mut sent = String::new();
    listener.accept()?.0.read_to_string(&mut sent)?;
    assert_eq!(sent, "");
    Ok(())
}

#[test]
fn a_cancel_that_cannot_be_sent_is_not_claimed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    operation(dir.path()).intend()?;
    assert!(cancel_p1(dir.path(), LONG).is_err());
    assert_eq!(state(dir.path())?, State::Pending);
    Ok(())
}

#[test]
fn only_the_named_turns_end_ends_the_wait() -> Result<()> {
    let interrupt = r#"{"event":"interrupt","prompt_id":"p1"}"#;
    let continuation = r#"{"event":"prompt","prompt_id":"p2","token":"[rexume i/b]"}"#;
    let completed = |id: &str, text: &str| {
        Some(Turn::Completed {
            reference: id.into(),
            text: text.into(),
        })
    };
    for (lines, end) in [
        (vec![PROMPT], None),
        (vec![PROMPT, interrupt], Some(Turn::Cancelled)),
        (vec![PROMPT, ANSWER, PROMPT_2], completed("s1", "Done.")),
        (vec![PROMPT, PROMPT_2, ANSWER_2], Some(Turn::Cancelled)),
        (vec![PROMPT, continuation], None),
        (
            vec![PROMPT, continuation, ANSWER_2],
            completed("s2", "Again."),
        ),
        (vec![PROMPT_2, ANSWER_2], None),
    ] {
        let record = transcript(&lines);
        assert_eq!(
            end_of("p1", record.path(), Instant::now())?,
            end,
            "{lines:?}"
        );
    }
    Ok(())
}

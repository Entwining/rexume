use std::io::{BufRead as _, BufReader, PipeWriter};
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use serde_json::{Value, json};

use super::super::append;
use super::super::tests::{ANSWER, ANSWER_2, PROMPT, PROMPT_2};
use super::*;
use crate::runtime::control::tests::{claim_cancel, request_cancel};
use crate::runtime::control::{Control, Operation, State};
use crate::runtime::tests::transcript;

/// Claude Code's side of a running `rexume claude-cancel`: what it is told, and its hold on it.
struct Canceller {
    dir: tempfile::TempDir,
    told: std::sync::mpsc::Receiver<String>,
    input: PipeWriter,
    process: std::thread::JoinHandle<Result<()>>,
}

impl Canceller {
    /// Started on a conversation whose turn `p1` runs, after `before` acted on its state directory.
    fn start(before: impl FnOnce(&Path) -> Result<()>) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        record_line(dir.path(), PROMPT)?;
        before(dir.path())?;
        let (read, input) = std::io::pipe()?;
        let (out, mut told) = std::io::pipe()?;
        let state_dir = dir.path().to_owned();
        let process = std::thread::spawn(move || {
            let conversation = (state_dir.as_path(), "s", Some("block:worker"));
            follow(conversation, &File::from(OwnedFd::from(read)), &mut told)
        });
        let (hear, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                hear.send(line.unwrap()).unwrap();
            }
        });
        Ok(Self {
            dir,
            told: heard,
            input,
            process,
        })
    }

    fn told(&self) -> Result<String> {
        let line = self.told.recv_timeout(Duration::from_secs(20));
        line.context("nothing was told")
    }

    /// The state of the cancel of `turn` once `reached` accepts it.
    fn state(&self, turn: &str, reached: impl Fn(&State) -> bool) -> Result<State> {
        let cancel = Control::Cancel { turn };
        let operation = Operation::new(Runtime::Claude, self.dir.path(), "s", &cancel).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let state = operation.look()?.context("no such cancel")?.state;
            if reached(&state) {
                return Ok(state);
            }
            anyhow::ensure!(Instant::now() < until, "still {state:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn end(self) -> Result<Vec<String>> {
        drop(self.input);
        self.process.join().unwrap()?;
        Ok(self.told.iter().collect())
    }
}

fn record_line(state_dir: &Path, line: &str) -> Result<()> {
    append(state_dir, "s", &serde_json::from_str::<Value>(line)?)
}

fn request(state_dir: &Path, turn: &str) -> Result<()> {
    request_cancel(Runtime::Claude, state_dir, "s", turn)
}

#[test]
fn each_cancel_is_claimed_before_claude_code_is_told_and_ends_as_the_record_shows() -> Result<()> {
    let interrupt = json!({ "event": "interrupt", "prompt_id": "p1" }).to_string();
    let failure = json!({ "event": "failure", "prompt_id": "p1", "text": "busy" }).to_string();
    let cancelled = || State::Confirmed {
        outcome: Outcome::Cancelled,
    };
    for (end, expected) in [
        (interrupt.as_str(), cancelled()),
        (failure.as_str(), cancelled()),
        (ANSWER, State::closed("turn_completed")),
    ] {
        let claude = Canceller::start(|_| Ok(()))?;
        request(claude.dir.path(), "p1")?;
        assert_eq!(claude.told()?, "p1");
        assert_eq!(claude.state("p1", |_| true)?, State::Claimed);
        record_line(claude.dir.path(), end)?;
        assert_eq!(claude.state("p1", |s| *s != State::Claimed)?, expected);
        // The process goes on for the conversation's next turn.
        record_line(claude.dir.path(), PROMPT_2)?;
        request(claude.dir.path(), "p2")?;
        assert_eq!(claude.told()?, "p2");
        assert!(claude.end()?.is_empty());
    }
    Ok(())
}

#[test]
fn a_cancel_asked_for_before_the_process_ran_is_taken_up_and_a_claimed_one_is_not() -> Result<()> {
    let claude = Canceller::start(|dir| request(dir, "p1"))?;
    assert_eq!(claude.told()?, "p1");
    assert!(claude.end()?.is_empty());
    let claude = Canceller::start(|dir| {
        request(dir, "p1")?;
        claim_cancel(Runtime::Claude, dir, "s", "p1")
    })?;
    assert!(claude.end()?.is_empty());
    Ok(())
}

#[test]
fn a_cancel_that_names_another_pane_is_left_to_it() -> Result<()> {
    let claude = Canceller::start(|dir| {
        for (turn, block) in [("p1", "block:other"), ("p2", "block:worker")] {
            let cancel = Control::Cancel { turn };
            let operation = Operation::new(Runtime::Claude, dir, "s", &cancel).unwrap();
            operation.intend(Some(block))?;
        }
        Ok(())
    })?;
    assert_eq!(claude.told()?, "p2");
    assert_eq!(claude.state("p1", |_| true)?, State::Pending);
    assert!(claude.end()?.is_empty());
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
        assert_eq!(End::new("p1", record.path()).read()?, end, "{lines:?}");
    }
    Ok(())
}

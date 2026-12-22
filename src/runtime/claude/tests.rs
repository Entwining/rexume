use serde_json::Value;

use super::super::tests::transcript;
use super::super::{Lines, Runtime, last_turn};
use super::*;

pub(super) const PROMPT: &str = r#"{"event":"prompt","prompt_id":"p1","token":null}"#;
pub(super) const ANSWER: &str = r#"{"event":"stop","prompt_id":"p1","id":"s1","answer":"Done."}"#;
pub(super) const PROMPT_2: &str = r#"{"event":"prompt","prompt_id":"p2","token":null}"#;
pub(super) const ANSWER_2: &str =
    r#"{"event":"stop","prompt_id":"p2","id":"s2","answer":"Again."}"#;

fn turn(lines: &[&str]) -> Result<Option<Turn>> {
    last_turn(Runtime::Claude, transcript(lines).path(), 0)
}

fn sealed(lines: &[&str]) -> Result<Vec<Sealed>> {
    let file = transcript(lines);
    let mut records = Lines::new(file.path(), 0);
    let mut batch = records.read()?;
    let mut parser = Parser::default();
    let mut sealed = Vec::new();
    while let Some(record) = batch.next_spanned() {
        let (record, span) = record?;
        parser.feed(&record, span, &mut sealed);
    }
    Ok(sealed)
}

fn offset(lines: &[&str]) -> u64 {
    lines.iter().map(|line| line.len() as u64 + 1).sum()
}

fn completed(reference: &str, text: &str) -> Turn {
    Turn::Completed {
        reference: reference.into(),
        text: text.into(),
    }
}

#[test]
fn input_a_running_turn_takes_in_belongs_to_it() -> Result<()> {
    let peer = r#"{"event":"prompt","prompt_id":"p1","token":"[rexume d1]"}"#;
    let lines = [PROMPT, peer, ANSWER];
    let found = sealed(&lines)?;
    assert_eq!(
        found,
        [Sealed {
            turn: completed("s1", "Done."),
            span: Span {
                start: 0,
                end: offset(&lines)
            },
            took: vec!["[rexume d1]".into()],
            answered: true,
        }]
    );
    assert!(found[0].received("[rexume d1]"));
    Ok(())
}

#[test]
fn a_prompt_without_an_end_is_cancelled_when_another_starts() -> Result<()> {
    let rejected = r#"{"event":"prompt","prompt_id":"p1","token":"[rexume r1]"}"#;
    let next = r#"{"event":"prompt","prompt_id":"p2","token":"[rexume r2]"}"#;
    let found = sealed(&[rejected, next, ANSWER_2])?;
    assert_eq!(
        found,
        [
            Sealed {
                turn: Turn::Cancelled,
                span: Span {
                    start: 0,
                    end: offset(&[rejected])
                },
                took: vec!["[rexume r1]".into()],
                answered: true,
            },
            Sealed {
                turn: completed("s2", "Again."),
                span: Span {
                    start: offset(&[rejected]),
                    end: offset(&[rejected, next, ANSWER_2])
                },
                took: vec!["[rexume r2]".into()],
                answered: true,
            }
        ]
    );
    assert!(!found[0].received("[rexume r1]"));
    assert!(found[1].received("[rexume r2]"));
    Ok(())
}

#[test]
fn each_stop_ends_a_turn() -> Result<()> {
    let again = r#"{"event":"stop","prompt_id":"p1","id":"s2","answer":"More."}"#;
    let found = sealed(&[PROMPT, ANSWER, again])?;
    assert_eq!(
        found,
        [
            Sealed {
                turn: completed("s1", "Done."),
                span: Span {
                    start: 0,
                    end: offset(&[PROMPT, ANSWER])
                },
                took: Vec::new(),
                answered: true,
            },
            Sealed {
                turn: completed("s2", "More."),
                span: Span {
                    start: offset(&[PROMPT, ANSWER]),
                    end: offset(&[PROMPT, ANSWER, again])
                },
                took: Vec::new(),
                answered: true,
            }
        ]
    );
    Ok(())
}

#[test]
fn turn_states_follow_the_records() -> Result<()> {
    let failure = r#"{"event":"failure","prompt_id":"p1","text":"API Error"}"#;
    let open = |turn: &str| {
        Some(Turn::Open {
            reference: Some(turn.into()),
        })
    };
    assert_eq!(turn(&[])?, Some(Turn::None));
    assert_eq!(turn(&[PROMPT])?, open("p1"));
    assert_eq!(turn(&[PROMPT, ANSWER])?, Some(completed("s1", "Done.")));
    let failed = |text: &str| Some(Turn::Failed { text: text.into() });
    assert_eq!(turn(&[PROMPT, failure])?, failed("API Error"));
    // Claude Code can end a turn under an ID it gave no prompt hook.
    assert_eq!(turn(&[PROMPT_2, failure])?, failed("API Error"));
    let give_up = r#"{"event":"give_up","prompt_id":"p1","text":"No verdict"}"#;
    assert_eq!(turn(&[PROMPT, give_up])?, failed("No verdict"));
    assert_eq!(turn(&[PROMPT, PROMPT_2, give_up])?, open("p2"));
    assert_eq!(turn(&[PROMPT, ANSWER, PROMPT_2])?, open("p2"));
    let interrupt = r#"{"event":"interrupt","prompt_id":"p1"}"#;
    assert_eq!(turn(&[PROMPT, interrupt])?, Some(Turn::Cancelled));
    assert_eq!(
        turn(&[PROMPT, ANSWER, interrupt])?,
        Some(completed("s1", "Done."))
    );
    assert_eq!(turn(&[PROMPT, PROMPT_2, interrupt])?, open("p2"));
    Ok(())
}

#[test]
fn a_hook_input_becomes_its_turn_event() {
    let event = |input: Value| turn_event(&input);
    let prompt = |text: &str| {
        event(json!({ "hook_event_name": "UserPromptSubmit", "prompt_id": "p", "prompt": text }))
    };
    assert_eq!(
        prompt("[rexume d1] Worker task t finished."),
        Some(json!({ "event": "prompt", "prompt_id": "p", "token": "[rexume d1]" }))
    );
    for text in ["count", "see [rexume d1]", "[rexume ] x", "[rexume a b] x"] {
        assert_eq!(prompt(text).unwrap()["token"], Value::Null, "{text}");
    }
    let resumed = prompt(&super::super::continuation_prompt(
        "0f8e7d6c-5b4a-4392-8170-6f5e4d3c2b1a",
        "block:01a00000-0000-7000-8000-000000000001",
        &["t".into()],
    ));
    assert!(
        resumed.unwrap()["token"]
            .as_str()
            .is_some_and(super::super::is_continuation)
    );
    let stop = event(json!({ "hook_event_name": "Stop", "prompt_id": "p",
        "last_assistant_message": "Done." }))
    .unwrap();
    assert_eq!(
        (&stop["event"], &stop["answer"]),
        (&json!("stop"), &json!("Done."))
    );
    assert!(stop["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(
        event(
            json!({ "hook_event_name": "StopFailure", "prompt_id": "p", "error": "rate_limit",
            "last_assistant_message": "API Error: rate limited" })
        ),
        Some(json!({ "event": "failure", "prompt_id": "p", "text": "API Error: rate limited" }))
    );
    assert_eq!(
        event(json!({ "hook_event_name": "Stop", "agent_id": "a", "prompt_id": "p" })),
        None
    );
    assert_eq!(event(json!({ "hook_event_name": "SessionStart" })), None);
    assert_eq!(
        event(json!({ "hook_event_name": "Interrupt", "prompt_id": "p" })),
        Some(json!({ "event": "interrupt", "prompt_id": "p" }))
    );
    assert_eq!(
        event(json!({ "hook_event_name": "GiveUp", "prompt_id": "p",
            "last_assistant_message": "No verdict" })),
        Some(json!({ "event": "give_up", "prompt_id": "p", "text": "No verdict" }))
    );
}

#[test]
fn a_record_is_appended_only_under_a_plain_session_id() -> Result<()> {
    let dir = tempfile::tempdir()?;
    append(dir.path(), "s", &json!({ "event": "prompt" }))?;
    append(dir.path(), "s", &json!({ "event": "stop" }))?;
    assert_eq!(
        std::fs::read_to_string(record(dir.path(), "s"))?,
        "{\"event\":\"prompt\"}\n{\"event\":\"stop\"}\n"
    );
    for id in ["", "../s", ".hidden"] {
        assert!(append(dir.path(), id, &json!({})).is_err(), "{id}");
    }
    Ok(())
}

#[test]
fn a_resume_sets_the_launch_environment_and_puts_launch_flags_before_resume() {
    let c = Conversation {
        native_id: "id".into(),
        settings: serde_json::from_value(json!({
            "model": "big",
            "launch_flags": ["--rc", "--add-dir", "/x"],
            "launch_env": ["CLAUDE_CODE_USE_VERTEX=1", "CLOUD_ML_REGION=global"]
        }))
        .unwrap(),
        ..Conversation::default()
    };
    assert_eq!(
        resume_argv(&c),
        [
            "claude",
            "--rc",
            "--add-dir",
            "/x",
            "--resume",
            "id",
            "--model",
            "big"
        ]
    );
    assert_eq!(
        resume_env(&c),
        [
            ("CLAUDE_CODE_USE_VERTEX".into(), "1".into()),
            ("CLOUD_ML_REGION".into(), "global".into())
        ]
    );
}

#[test]
fn a_declared_launch_command_starts_the_resume_in_place_of_claude() {
    let c = Conversation {
        native_id: "id".into(),
        settings: serde_json::from_value(json!({
            "model": "big",
            "launch_command": ["w", "--a"],
            "launch_flags": ["--rc"]
        }))
        .unwrap(),
        ..Conversation::default()
    };
    assert_eq!(
        resume_argv(&c),
        ["w", "--a", "--rc", "--resume", "id", "--model", "big"]
    );
}

mod controls;
mod plugin;

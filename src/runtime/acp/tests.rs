use serde_json::{Value, json};

use super::super::{Conversation, Runtime, Turn};

fn prompt(turn: u64, token: &str) -> Value {
    json!({ "type": "prompt", "turn": turn, "tokens": [token] })
}

fn end(turn: u64, stop_reason: &str, text: &Value) -> Value {
    let mut line = json!({ "type": "end", "turn": turn, "stop_reason": stop_reason });
    line.as_object_mut()
        .into_iter()
        .for_each(|line| line.extend(text.as_object().cloned().unwrap_or_default()));
    line
}

/// The turns a record with `lines` ends, each with whether it received the token `[rexume a]`.
fn turns(lines: &[Value]) -> Vec<(Turn, bool)> {
    let mut parser = super::Parser::default();
    let mut sealed = Vec::new();
    for (at, line) in (0..).zip(lines) {
        let span = super::Span {
            start: at,
            end: at + 1,
        };
        parser.feed(line, span, &mut sealed);
    }
    sealed
        .into_iter()
        .map(|sealed| (sealed.turn.clone(), sealed.received("[rexume a]")))
        .collect()
}

#[test]
fn a_stop_reason_says_how_a_turn_ended() {
    let completed = |text: &str| Turn::Completed {
        reference: "3".into(),
        text: text.into(),
    };
    let failed = |text: &str| Turn::Failed { text: text.into() };
    for (stop_reason, text, turn) in [
        ("end_turn", json!({ "answer": "Done." }), completed("Done.")),
        ("end_turn", json!({ "answer": "" }), completed("")),
        ("max_tokens", json!({ "answer": "Do" }), completed("Do")),
        (
            "max_turn_requests",
            json!({ "answer": "Do" }),
            completed("Do"),
        ),
        ("cancelled", json!({}), Turn::Cancelled),
        ("refusal", json!({ "error": "no" }), failed("no")),
        ("interrupted", json!({ "error": "quit" }), failed("quit")),
        (
            "error",
            json!({}),
            failed("the turn ended with stop reason `error`"),
        ),
    ] {
        let lines = [prompt(3, "[rexume a]"), end(3, stop_reason, &text)];
        let received = !matches!(stop_reason, "cancelled" | "interrupted");
        assert_eq!(turns(&lines), [(turn, received)], "{stop_reason}");
    }
}

#[test]
fn a_prompt_is_received_by_the_end_of_its_own_turn_alone() {
    let answer = json!({ "answer": "Done." });
    let received = |lines: &[Value]| -> Vec<bool> {
        turns(lines)
            .into_iter()
            .map(|(_, received)| received)
            .collect()
    };
    let (first, second) = (prompt(1, "[rexume b]"), prompt(2, "[rexume a]"));
    assert_eq!(
        received(&[
            first,
            end(1, "end_turn", &answer),
            second.clone(),
            end(2, "end_turn", &answer)
        ]),
        [false, true]
    );
    assert_eq!(
        received(&[second.clone(), end(1, "end_turn", &answer)]),
        [false]
    );
}

#[test]
fn a_prompt_after_a_turn_without_an_end_cancels_that_turn() {
    let mut parser = super::Parser::default();
    let mut sealed = Vec::new();
    for (at, turn) in [(0, 1), (1, 2)] {
        let span = super::Span {
            start: at,
            end: at + 1,
        };
        parser.feed(&prompt(turn, "[rexume a]"), span, &mut sealed);
        let reference = Some(turn.to_string());
        assert_eq!(parser.turn(), Turn::Open { reference });
    }
    let [cut_off] = &sealed[..] else {
        panic!("{sealed:?}");
    };
    assert_eq!(cut_off.turn, Turn::Cancelled);
    assert_eq!((cut_off.span.start, cut_off.span.end), (0, 1));
    assert!(!cut_off.received("[rexume a]"));
}

#[test]
fn a_continuation_goes_on_with_the_turn_that_was_cut_off() {
    let answer = json!({ "answer": "Done." });
    let done = |reference: &str| Turn::Completed {
        reference: reference.into(),
        text: "Done.".into(),
    };
    let lines = [
        prompt(1, "[rexume a]"),
        prompt(2, "[rexume i/block:b]"),
        end(2, "end_turn", &answer),
    ];
    assert_eq!(turns(&lines), [(done("2"), true)]);
}

#[test]
fn only_the_hosts_own_end_by_a_signal_counts_as_one() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let conversation = Conversation {
        native_id: "c".into(),
        ..Conversation::default()
    };
    let killed = |pid| Runtime::Acp.killed_at(dir.path(), &conversation, pid);
    let record = super::record(dir.path(), "c");
    std::fs::create_dir_all(record.parent().unwrap())?;
    let session = json!({ "type": "session", "pid": 8, "started": 5 });
    let quit = json!({ "type": "exit", "reason": "quit" });
    std::fs::write(&record, format!("{session}\n{quit}\n"))?;
    assert_eq!(killed(None)?, None);
    let signal = json!({ "type": "exit", "reason": "signal", "pid": 7, "at": 6 });
    std::fs::write(&record, format!("{session}\n{signal}\n{session}\n"))?;
    assert_eq!((killed(None)?, killed(Some(7))?), (Some(6), Some(6)));
    assert_eq!(killed(Some(8))?, None);
    Ok(())
}

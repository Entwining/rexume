use serde_json::{Value, json};

use super::super::Turn;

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

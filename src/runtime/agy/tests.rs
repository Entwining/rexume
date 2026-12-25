use std::io::Write;

use super::*;
use crate::runtime::{Runtime, Taken, Tracker, last_turn, tests::transcript};

#[test]
fn only_the_first_invocation_of_a_standalone_root_turn_reports() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut input = json!({"hookEventName":"PreInvocation","invocationNum":0,
        "conversationId":"child","rootConversationId":"root"});
    assert!(!begin(dir.path(), &input)?);
    input["conversationId"] = "root".into();
    assert!(begin(dir.path(), &input)?);
    input["invocationNum"] = 1.into();
    assert!(!begin(dir.path(), &input)?);
    let flags = |args: &str| {
        launch_flags(
            &args
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(flags("agy -c"), Some(vec![]));
    assert_eq!(
        flags("agy -r story -i --print --sandbox --mode plan --model=m").unwrap(),
        ["--sandbox", "--mode=plan", "--model=m"]
    );
    for cmd in [
        "agy --server=local",
        "agy --server local",
        "agy -server",
        "agy --settings=session.json",
        "agy -print=one",
        "agy server start",
        "agy acp",
        "agy -p one",
    ] {
        assert!(flags(cmd).is_none(), "{cmd}");
    }
    Ok(())
}

const MESSAGE: &str = r#"{"type":"SYSTEM_MESSAGE","content":"<SYSTEM_MESSAGE>\n[Message] sender=system priority=MESSAGE_PRIORITY_HIGH content=[rexume request] continue\n</SYSTEM_MESSAGE>"}"#;
const ANSWER: &str = r#"{"type":"PLANNER_RESPONSE","status":"DONE","content":"answer"}"#;

#[test]
fn a_continued_request_keeps_its_receipt_and_takes_only_the_new_answer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = record(dir.path(), "story");
    let mut file = transcript(&[ANSWER]);
    let mut input = json!({"conversationId":"story","transcriptPath":file.path()});
    started(dir.path(), &input, 0)?;
    writeln!(file, "{MESSAGE}")?;
    writeln!(
        file,
        "{}",
        json!({"type":"PLANNER_RESPONSE","status":"CANCELED"})
    )?;
    assert!(matches!(
        last_turn(Runtime::Agy, &path, 0)?,
        Some(Turn::Open { .. })
    ));
    input["lastUserInput"] = "[rexume server/pane] continue".into();
    started(
        dir.path(),
        &input,
        crate::proc::program_above(std::process::id()).unwrap(),
    )?;
    writeln!(file, "unknown")?;
    writeln!(file, r#"{{"type":"USER_INPUT","status":"DONE"}}"#)?;
    writeln!(file, "{ANSWER}")?;
    let stop = json!({"hookEventName":"Stop","rootConversationId":"story","conversationId":"story","terminationReason":"NO_TOOL_CALL"});
    assert!(!begin(dir.path(), &stop)?);
    let mut tracker = Tracker::new(
        Runtime::Agy,
        &path,
        0,
        Taken::default(),
        Some(&("request".into(), false)),
    );
    tracker.update()?;
    assert!(tracker.received());
    assert_eq!(tracker.unread(), 1);
    let turn = tracker.chosen().context("no reply to the request")?;
    assert_eq!(turn.span.start, 0);
    assert!(matches!(&turn.turn,Turn::Completed{text,..} if text=="answer"));
    Ok(())
}

#[test]
fn esc_ends_a_follow_up_without_a_stop_hook() -> Result<()> {
    for cancelled in [
        json!({"type":"PLANNER_RESPONSE","status":"ERROR","error":"context canceled by user"}),
        json!({"type":"GENERIC","status":"CANCELED"}),
        json!({"type":"GENERIC","status":"ERROR","error":"user denied"}),
        Value::Null,
    ] {
        let dir = tempfile::tempdir()?;
        let path = record(dir.path(), "story");
        let mut file = transcript(&[]);
        started(
            dir.path(),
            &json!({"conversationId":"story","transcriptPath":file.path()}),
            123,
        )?;
        let mut tracker = Tracker::new(
            Runtime::Agy,
            &path,
            0,
            Taken::default(),
            Some(&("request".into(), false)),
        );
        writeln!(file, "{MESSAGE}")?;
        tracker.update()?;
        assert!(tracker.chosen().is_none());
        if !cancelled.is_null() {
            writeln!(file, "{cancelled}")?;
        }
        let last = last_turn(Runtime::Agy, &path, 0)?;
        if cancelled["type"] == "PLANNER_RESPONSE" {
            assert_eq!(last, Some(Turn::Cancelled));
        } else {
            assert!(matches!(last, Some(Turn::Open { .. })));
        }
        let idle = Idle {
            pid: -1,
            at: i64::MAX,
            reopened: false,
        };
        tracker.update_with_idle(Some(idle))?;
        let idle = Idle {
            pid: 123,
            at: i64::MAX,
            reopened: false,
        };
        if cancelled["type"] != "PLANNER_RESPONSE" {
            assert!(tracker.chosen().is_none());
        }
        tracker.update_with_idle(Some(idle))?;
        assert_eq!(
            tracker.chosen().context("still waiting")?.turn,
            Turn::Cancelled
        );
    }
    Ok(())
}

#[test]
fn an_agentapi_message_with_a_stale_continuation_prompt_starts_a_new_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = transcript(&[]);
    let input = json!({"conversationId":"story","transcriptPath":file.path(),
        "lastUserInput":"[rexume server/pane] continue"});
    started(dir.path(), &input, 123)?;
    started(dir.path(), &input, 123)?;
    let path = record(dir.path(), "story");
    let mut tracker = Tracker::new(Runtime::Agy, &path, 0, Taken::default(), None);
    tracker.update()?;
    assert_eq!(
        tracker.chosen().context("lost cancellation")?.turn,
        Turn::Cancelled
    );
    assert!(matches!(tracker.turn(), Turn::Open { .. }));
    Ok(())
}

#[test]
fn an_error_or_missing_answer_never_returns_an_earlier_reply() -> Result<()> {
    let mut file = transcript(&[ANSWER]);
    let start = json!({"transcript":file.path(),"offset":file.as_file().metadata()?.len()});
    writeln!(
        file,
        "{}",
        json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"checking","tool_calls":[{}]})
    )?;
    let failed = end(&json!({"terminationReason":"NO_TOOL_CALL"}), &start);
    assert_eq!(failed["outcome"], "failed");
    assert!(
        failed["text"]
            .as_str()
            .is_some_and(|t| t.contains("final answer"))
    );
    writeln!(file, "{ANSWER}")?;
    for (error, text) in [
        ("", "agy stopped: ERROR"),
        ("quota reached", "agy stopped: ERROR: quota reached"),
    ] {
        let failed = end(&json!({"terminationReason":"ERROR","error":error}), &start);
        assert_eq!(failed["outcome"], "failed");
        assert_eq!(failed["text"], text);
    }
    Ok(())
}

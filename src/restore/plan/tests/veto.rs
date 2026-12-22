use super::*;
use crate::runtime::control::tests::{claim_cancel, request_cancel};

/// The plan of a Claude Code conversation whose turn `p1` the server's end cut off, with `later`
/// lines after its prompt, made after `controlled` acted on its control directory.
fn planned(later: &[&str], controlled: impl FnOnce(&Path) -> Result<()>) -> Result<(Start, Plan)> {
    let dir = tempfile::tempdir()?;
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(&transcript, [&[PROMPT], later].concat().join("\n") + "\n")?;
    let store = Store::open(dir.path())?;
    conversation(&store, "b", "claude", &transcript)?;
    store.conn().execute_batch(
        "INSERT INTO block (lineage, instance_id, fg_pid, status, status_pid, status_name)
           VALUES ('b', 'i1', 10, 'working', 10, 'claude')",
    )?;
    ended(&store, "server_gone")?;
    controlled(dir.path())?;
    let candidate = candidate(store.conn(), store.dir(), "i2", "b")?;
    Ok((candidate.start, candidate.plan))
}

#[test]
fn a_turn_whose_cancel_was_requested_is_not_continued() -> Result<()> {
    let (start, plan) = planned(&[], |dir| {
        request_cancel(Runtime::Claude, dir, "b-conversation", "p0")
    })?;
    assert_eq!((start, plan.turn.as_deref()), (Start::Continue, Some("p1")));
    // Nothing took this one up before Claude Code was gone. The owner asked for the turn to stop all
    // the same, and only a worker whose integration takes cancels up is asked.
    let (start, plan) = planned(&[], |dir| {
        request_cancel(Runtime::Claude, dir, "b-conversation", "p1")
    })?;
    assert_eq!((start, plan.prompt), (Start::Agent, None));
    assert!(plan.reason.contains("cancel was requested"));
    let (start, _) = planned(&[], |dir| {
        request_cancel(Runtime::Claude, dir, "b-conversation", "p1")?;
        claim_cancel(Runtime::Claude, dir, "b-conversation", "p1")
    })?;
    assert_eq!(start, Start::Agent);
    // Work a Stop hook had go on after the turn's answer is still that turn's.
    let answer = r#"{"event":"stop","prompt_id":"p1","id":"s1","answer":"Done."}"#;
    let answered = |cancelled: &str| {
        planned(&[answer], |dir| {
            request_cancel(Runtime::Claude, dir, "b-conversation", cancelled)
        })
    };
    assert_eq!(answered("p0")?.0, Start::Continue);
    assert_eq!(answered("p1")?.0, Start::Agent);
    Ok(())
}

#[test]
fn a_turn_that_waits_on_a_request_is_not_continued_whatever_the_status() -> Result<()> {
    let asked = r#"{"event":"permission","id":"r1","title":"Run a command"}"#;
    let ended = r#"{"event":"permission_end","id":"r1"}"#;
    let (start, plan) = planned(&[asked], |_| Ok(()))?;
    assert_eq!(start, Start::Agent);
    assert!(plan.reason.contains("waiting on a request"));
    let (start, _) = planned(&[asked, ended], |_| Ok(()))?;
    assert_eq!(start, Start::Continue);
    Ok(())
}

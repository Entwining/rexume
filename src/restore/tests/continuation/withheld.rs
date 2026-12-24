use std::fs::OpenOptions;
use std::io::Write as _;
use std::sync::Barrier;
use std::time::Duration;

use super::*;
use crate::runtime::control::tests::request_cancel;

#[test]
fn a_cancel_requested_after_the_plan_leaves_the_turn_uncontinued() -> Result<()> {
    for (turn, expected) in [("p1", "skipped"), ("p0", "sent")] {
        let dir = tempfile::tempdir()?;
        let (mut store, mut rex, socket, listener) = cut_off(dir.path())?;
        let mut restorer = new_restorer();
        restorer.start(&mut rex, &mut store, "i2")?;
        assert_eq!(continuation_of(&store)?.0, "continue");
        request_cancel(Runtime::Claude, dir.path(), "worker", turn)?;
        resumed_report(&mut store, dir.path(), &socket)?;
        shown(&store, None)?;
        restorer.reconcile(&mut rex, &mut store, "i2");
        restorer.reconcile(&mut rex, &mut store, "i2");
        let (_, continuation, note) = continuation_of(&store)?;
        assert_eq!(continuation.as_deref(), Some(expected), "{turn}: {note:?}");
        assert_eq!(listener.accept().is_ok(), expected == "sent", "{turn}");
    }
    Ok(())
}

/// Whoever holds the write lock keeps the daemon from its claim for seconds, and a cancel needs no
/// lock.
#[test]
fn a_cancel_requested_while_the_claim_waits_for_a_writer_leaves_the_turn_uncontinued() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let (mut store, mut rex, socket, listener) = cut_off(dir.path())?;
    let mut restorer = new_restorer();
    restorer.start(&mut rex, &mut store, "i2")?;
    resumed_report(&mut store, dir.path(), &socket)?;
    restorer.reconcile(&mut rex, &mut store, "i2");
    assert_eq!(continuation_of(&store)?.1.as_deref(), Some("pending"));
    shown(&store, None)?;
    let held = Barrier::new(2);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| -> Result<()> {
            let mut store = Store::open(dir.path())?;
            let tx = store.write()?;
            held.wait();
            std::thread::sleep(Duration::from_millis(300));
            request_cancel(Runtime::Claude, dir.path(), "worker", "p1")?;
            Ok(tx.commit()?)
        });
        held.wait();
        restorer.reconcile(&mut rex, &mut store, "i2");
        writer.join().unwrap()
    })?;
    assert_eq!(continuation_of(&store)?.1.as_deref(), Some("skipped"));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    Ok(())
}

/// The server stopped before the pane's status showed the request, and the resumed process writes
/// its own `session` line before it reports.
#[test]
fn a_request_the_resumed_session_found_unanswered_leaves_the_turn_uncontinued() -> Result<()> {
    let asked = r#"{"event":"permission","id":"r1","title":"Run a command"}"#;
    let session = r#"{"event":"session"}"#;
    // The lines before the plan, those after it, and whether the report precedes the plan too.
    for (before, after, report_first) in [
        (vec![asked, session], vec![], true),
        (vec![asked], vec![session], false),
        (vec![], vec![asked, session], false),
    ] {
        let dir = tempfile::tempdir()?;
        let (mut store, mut rex, socket, listener) = cut_off(dir.path())?;
        let mut record = OpenOptions::new()
            .append(true)
            .open(dir.path().join("worker.jsonl"))?;
        let mut restorer = new_restorer();
        for line in &before {
            writeln!(record, "{line}")?;
        }
        if report_first {
            resumed_report(&mut store, dir.path(), &socket)?;
        }
        restorer.start(&mut rex, &mut store, "i2")?;
        for line in &after {
            writeln!(record, "{line}")?;
        }
        if !report_first {
            resumed_report(&mut store, dir.path(), &socket)?;
        }
        shown(&store, None)?;
        restorer.reconcile(&mut rex, &mut store, "i2");
        restorer.reconcile(&mut rex, &mut store, "i2");
        let (start, continuation, _) = continuation_of(&store)?;
        let expected = if before.is_empty() {
            ("continue", Some("skipped"))
        } else {
            ("agent", None)
        };
        assert_eq!((start.as_str(), continuation.as_deref()), expected);
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
    Ok(())
}

#[test]
fn resuming_here_does_not_continue_a_turn_finished_in_another_pane() -> Result<()> {
    for report_first in [false, true] {
        let dir = tempfile::tempdir()?;
        let (mut store, mut rex, socket, listener) = cut_off(dir.path())?;
        let tx = store.write()?;
        let report = report::parse(Runtime::Claude, &json!({ "session_id": "worker" }))?;
        let other = Process {
            transport: Map::new(),
            instance: "i2".into(),
            observed_at: 120,
            pid: 400,
            pid_start: None,
            agent_pid: None,
            agent_start: None,
            name: Some("claude".into()),
            own_program: true,
            start_position: 0,
        };
        report::record(&tx, "c", Runtime::Claude, &report, &other)?;
        crate::store::forget_block(&tx, "c")?;
        // The daemon can notice the old server's end after the new one accepts reports.
        tx.execute_batch(
            "UPDATE epoch SET ended_at = 130 WHERE instance_id = 'i1';
             UPDATE epoch SET started_at = 140 WHERE instance_id = 'i2';",
        )?;
        tx.commit()?;
        let answer = crate::task::tests::ANSWER.replace("p1", "p2");
        std::fs::write(
            dir.path().join("worker.jsonl"),
            format!("{PROMPT}\n{PROMPT_2}\n{answer}\n"),
        )?;
        if report_first {
            resumed_report(&mut store, dir.path(), &socket)?;
        }
        let mut restorer = new_restorer();
        restorer.start(&mut rex, &mut store, "i2")?;
        if !report_first {
            resumed_report(&mut store, dir.path(), &socket)?;
        }
        shown(&store, None)?;
        restorer.reconcile(&mut rex, &mut store, "i2");
        assert_eq!(
            continuation_of(&store)?.0,
            "agent",
            "report first: {report_first}"
        );
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
    Ok(())
}

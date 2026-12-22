use serde_json::json;

use super::*;
use crate::runtime::claude;
use crate::runtime::control::tests::request_cancel;
use crate::task::Follow;
use crate::task::tests::{record, task_world, turn_record};

const PROMPT: &str = r#"{"event":"prompt","prompt_id":"p1","token":null}"#;
const ANSWER: &str = r#"{"event":"stop","prompt_id":"p1","id":"s1","answer":"Done."}"#;

fn typed(dir: &Path, transcript: &Path) -> Result<Store> {
    turn_record(dir, "c", transcript)?;
    let mut store = Store::open(dir)?;
    let plan = Plan {
        argv: vec!["claude".into(), "--resume".into(), "c".into()],
        prompt: Some("go on".into()),
        transcript: Some(transcript.to_string_lossy().into_owned()),
        record_length: Some(std::fs::metadata(transcript)?.len()),
        ..Plan::default()
    };
    let tx = store.write()?;
    tx.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('claude', 'c', 1, 0);
         INSERT INTO live (instance_id, live_id, lineage) VALUES ('i2', 'b', 'b');
         INSERT INTO block (lineage, instance_id, fg_pid) VALUES ('b', 'i2', 7);",
    )?;
    tx.execute(
        "INSERT INTO restore (id, instance_id, block_lineage, start, runtime, native_id, plan,
           state, created_at, typed_at)
         VALUES ('r', 'i2', 'b', 'continue', 'claude', 'c', ?1, 'typed', 100, 101)",
        params![serde_json::to_string(&plan)?],
    )?;
    tx.commit()?;
    Ok(store)
}

fn started(store: &Store) -> Result<(String, Option<String>)> {
    Ok(store.conn().query_row(
        "SELECT state, started FROM restore WHERE id = 'r'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

#[test]
fn a_claim_continues_a_turn_still_open_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(&transcript, format!("{PROMPT}\n"))?;
    let mut store = typed(dir.path(), &transcript)?;
    store
        .conn()
        .execute("UPDATE restore SET state = 'unknown'", [])?;
    let (start, plan) = claim(&mut store, "r", "b", 42)?;
    assert_eq!(
        (start, plan.prompt.as_deref()),
        (Start::Continue, Some("go on"))
    );
    assert_eq!(
        started(&store)?,
        ("claimed".into(), Some("continue".into()))
    );
    let fg: Option<i64> =
        store
            .conn()
            .query_row("SELECT fg_pid FROM block WHERE lineage = 'b'", [], |row| {
                row.get(0)
            })?;
    assert_eq!(fg, Some(7));
    let again = claim(&mut store, "r", "b", 43).unwrap_err().to_string();
    assert!(
        again.contains("with:\n  claude --resume c\nthe conversation's record"),
        "{again}"
    );
    std::fs::write(&transcript, format!("{PROMPT}\n{ANSWER}\n"))?;
    let again = claim(&mut store, "r", "b", 43).unwrap_err().to_string();
    assert!(again.ends_with("with:\n  claude --resume c"), "{again}");
    store.conn().execute(
        "INSERT INTO occupant (block_lineage, runtime, native_id, pid, reported_at)
           VALUES ('other', 'claude', 'c', 1, 300)",
        [],
    )?;
    let again = claim(&mut store, "r", "b", 43).unwrap_err().to_string();
    assert!(
        again.ends_with("look there before starting it again") && !again.contains("with:"),
        "{again}"
    );
    let pid: Option<i64> =
        store
            .conn()
            .query_row("SELECT pid FROM restore WHERE id = 'r'", [], |row| {
                row.get(0)
            })?;
    assert_eq!(pid, Some(42));

    let other = tempfile::tempdir()?;
    let mut store = typed(other.path(), &transcript)?;
    store
        .conn()
        .execute("UPDATE restore SET state = 'planned', typed_at = NULL", [])?;
    let refused = claim(&mut store, "r", "b", 42).unwrap_err().to_string();
    assert_eq!(refused, "restore r is planned; its gate starts nothing");
    assert_eq!(started(&store)?, ("planned".into(), None));
    Ok(())
}

fn typed_acp(dir: &Path) -> Result<Store> {
    let transcript = dir.join("t.jsonl");
    std::fs::write(&transcript, format!("{PROMPT}\n"))?;
    let store = typed(dir, &transcript)?;
    let record = crate::runtime::acp::record(dir, "c");
    std::fs::create_dir_all(record.parent().unwrap())?;
    std::fs::write(&record, "{\"type\":\"prompt\",\"turn\":1,\"tokens\":[]}\n")?;
    store.conn().execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('acp', 'c', 1, 0);
         UPDATE restore SET runtime = 'acp', plan = json_remove(json_set(plan, '$.turn', '1',
           '$.argv', json('[\"rexume\",\"acp\",\"--resume\",\"c\"]')), '$.transcript');",
    )?;
    Ok(store)
}

#[test]
fn rexume_acp_is_told_that_the_prompt_continues_the_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = typed_acp(dir.path())?;
    let (_, plan) = claim(&mut store, "r", "b", 42)?;
    assert_eq!(plan.argv, ["rexume", "acp", "--resume", "c", "--continue"]);
    let again = claim(&mut store, "r", "b", 43).unwrap_err().to_string();
    assert!(again.contains("  rexume acp --resume c\n"), "{again}");
    Ok(())
}

#[test]
fn rexume_acp_is_not_told_to_continue_a_turn_cancelled_after_the_plan() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = typed_acp(dir.path())?;
    request_cancel(Runtime::Acp, dir.path(), "c", "1")?;
    let (_, plan) = claim(&mut store, "r", "b", 42)?;
    assert_eq!(plan.argv, ["rexume", "acp", "--resume", "c"]);
    Ok(())
}

#[test]
fn a_turn_end_or_a_prompt_after_the_plan_reopens_without_the_prompt() -> Result<()> {
    let prompt = r#"{"event":"prompt","prompt_id":"p2","token":null}"#;
    for since in [ANSWER, prompt] {
        let dir = tempfile::tempdir()?;
        let transcript = dir.path().join("t.jsonl");
        std::fs::write(&transcript, format!("{PROMPT}\n"))?;
        let mut store = typed(dir.path(), &transcript)?;
        std::fs::write(&transcript, format!("{PROMPT}\n{since}\n"))?;
        let (start, _) = claim(&mut store, "r", "b", 42)?;
        assert_eq!(start, Start::Agent, "{since}");
        assert_eq!(started(&store)?, ("claimed".into(), Some("agent".into())));
    }
    Ok(())
}

#[test]
fn a_cancel_requested_after_the_plan_reopens_without_the_prompt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(&transcript, format!("{PROMPT}\n"))?;
    let mut store = typed(dir.path(), &transcript)?;
    store.conn().execute(
        "UPDATE restore SET plan = json_set(plan, '$.turn', 'p1')",
        [],
    )?;
    // Requested while the gate waits for whoever holds the write lock.
    let held = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| -> Result<()> {
            let mut store = Store::open(dir.path())?;
            let tx = store.write()?;
            held.wait();
            std::thread::sleep(std::time::Duration::from_millis(300));
            request_cancel(Runtime::Claude, dir.path(), "c", "p1")?;
            Ok(tx.commit()?)
        });
        held.wait();
        assert_eq!(claim(&mut store, "r", "b", 42)?.0, Start::Agent);
        writer.join().unwrap()
    })?;
    assert_eq!(started(&store)?, ("claimed".into(), Some("agent".into())));
    Ok(())
}

#[test]
fn work_after_a_turn_end_the_plan_read_continues() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(&transcript, format!("{PROMPT}\n{ANSWER}\n"))?;
    let mut store = typed(dir.path(), &transcript)?;
    let (start, _) = claim(&mut store, "r", "b", 42)?;
    assert_eq!(start, Start::Continue);
    Ok(())
}

#[test]
fn a_conversation_reported_elsewhere_since_the_plan_starts_nothing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(&transcript, format!("{PROMPT}\n"))?;
    let mut store = typed(dir.path(), &transcript)?;
    store.conn().execute(
        "INSERT INTO occupant (block_lineage, runtime, native_id, pid, reported_at)
           VALUES ('other', 'claude', 'c', 1, 100)",
        [],
    )?;
    let (start, _) = claim(&mut store, "r", "b", 42)?;
    assert_eq!(start, Start::Shell);
    assert_eq!(started(&store)?, ("claimed".into(), Some("shell".into())));
    let again = claim(&mut store, "r", "b", 43).unwrap_err().to_string();
    assert!(
        again.ends_with("look there before starting it again"),
        "{again}"
    );
    let occupants: i64 = store.conn().query_row(
        "SELECT COUNT(*) FROM occupant WHERE block_lineage = 'b'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(occupants, 0);
    Ok(())
}

#[test]
fn a_claim_refuses_a_pane_bound_to_another_lineage() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(&transcript, format!("{PROMPT}\n"))?;
    let mut store = typed(dir.path(), &transcript)?;
    store.conn().execute(
        "INSERT INTO live (instance_id, live_id, lineage) VALUES ('i2', 'block:other', 'other')",
        [],
    )?;
    let claimed = claim(&mut store, "r", "block:other", 42);
    assert!(claimed.unwrap_err().to_string().contains("bound to other"));
    assert_eq!(started(&store)?, ("typed".into(), None));
    Ok(())
}

#[test]
fn a_reopen_command_takes_its_variables_as_assignments() -> Result<()> {
    let plan = Plan {
        argv: vec!["claude".into(), "--resume".into(), "c".into()],
        env: vec![("CLOUD_ML_REGION".into(), "us east".into())],
        ..Plan::default()
    };
    assert_eq!(
        command_line(&plan, Some("go on"))?,
        "CLOUD_ML_REGION='us east' claude --resume c 'go on'"
    );
    Ok(())
}

#[test]
fn the_round_a_cut_off_turn_left_takes_the_answer_its_continuation_finishes() -> Result<()> {
    for request in [None, Some("[rexume q]")] {
        let dir = tempfile::tempdir()?;
        let prompt = json!({ "event": "prompt", "prompt_id": "p1", "token": request });
        let transcript = record(&[&prompt.to_string()])?;
        let mut store = task_world(dir.path(), transcript.path(), None)?;
        if request.is_some() {
            store.conn().execute_batch(
                "INSERT INTO request (id, task_id, round, text, state)
                   VALUES ('q', 't', 1, 'Count.', 'sent')",
            )?;
        }
        store.conn().execute_batch(
            "UPDATE epoch SET ended_at = 60, end_reason = 'server_gone';
             INSERT INTO epoch (id, instance_id, started_at) VALUES (2, 'i2', 70);",
        )?;
        let mut follow = Follow::default();
        follow.instance_started(&mut store, "i2")?;
        let id = restore::plan(&mut store, "i2", "b", None)?.unwrap();
        store.conn().execute(
            "UPDATE restore SET state = 'typed', typed_at = 80 WHERE id = ?1",
            [&id],
        )?;
        let (start, plan) = claim(&mut store, &id, "b", 200)?;
        assert_eq!(start, Start::Continue);
        for input in [
            json!({ "hook_event_name": "UserPromptSubmit", "prompt_id": "p2", "prompt": plan.prompt }),
            json!({ "hook_event_name": "Stop", "prompt_id": "p2", "last_assistant_message": "Counted." }),
        ] {
            claude::append(dir.path(), "worker", &claude::turn_event(&input).unwrap())?;
            follow.pass(&mut store, None)?;
        }
        let round: (String, Option<String>) = store.conn().query_row(
            "SELECT state, result FROM task_round WHERE task_id = 't'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(
            round,
            ("completed".into(), Some("Counted.".into())),
            "{request:?}"
        );
    }
    Ok(())
}

mod occupant;

use super::*;
use crate::task::Follow;
use crate::task::tests::{record, task_world};

type Occupant = (
    String,
    Option<String>,
    i64,
    Option<String>,
    Option<bool>,
    i64,
);

fn occupant(store: &Store) -> Result<Option<Occupant>> {
    Ok(store
        .conn()
        .query_row(
            "SELECT native_id, instance_id, pid, pid_name, own_program, start_position
             FROM occupant WHERE block_lineage = 'b'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?)
}

#[test]
fn a_typed_gate_waits_for_undo_and_refuses_a_closed_pane() -> Result<()> {
    for undo in [true, false] {
        let dir = tempfile::tempdir()?;
        let transcript = dir.path().join("t.jsonl");
        std::fs::write(&transcript, format!("{PROMPT}\n"))?;
        let mut store = typed(dir.path(), &transcript)?;
        store
            .conn()
            .execute("UPDATE block SET missing_since = 102", [])?;
        assert!(try_claim(&mut store, "r", "b", 42)?.is_none());
        assert_eq!(started(&store)?, ("typed".into(), None));
        let mut daemon = Store::open(dir.path())?;
        std::thread::scope(|scope| -> Result<()> {
            let gate = scope.spawn(move || claim(&mut store, "r", "b", 42));
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::fs::write(&transcript, format!("{PROMPT}\n{ANSWER}\n"))?;
            let tx = daemon.write()?;
            if undo {
                tx.execute("UPDATE block SET missing_since = NULL", [])?;
            } else {
                crate::task::block_gone(&tx, "b")?;
            }
            tx.commit()?;
            let result = gate.join().unwrap();
            if undo {
                assert_eq!(result?.0, Start::Agent);
                assert_eq!(
                    occupant(&daemon)?.unwrap().5,
                    i64::try_from(transcript.metadata()?.len())?
                );
                assert!(claim(&mut daemon, "r", "b", 43).is_err());
            } else {
                assert!(result.is_err());
                assert!(occupant(&daemon)?.is_none());
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn a_claim_records_the_conversation_it_starts_as_the_gates_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(&transcript, format!("{PROMPT}\n"))?;
    let length = i64::try_from(std::fs::metadata(&transcript)?.len())?;
    let mut store = typed(dir.path(), &transcript)?;
    claim(&mut store, "r", "b", 42)?;
    assert_eq!(
        occupant(&store)?,
        Some(("c".into(), Some("i2".into()), 42, None, Some(false), length))
    );
    let process = |start_position| Process {
        transport: Map::new(),
        instance: "i2".into(),
        observed_at: now_ms(),
        pid: 42,
        pid_start: None,
        agent_pid: None,
        agent_start: None,
        name: Some("claude".into()),
        own_program: false,
        start_position,
    };
    let report = |native_id: &str, role| Report {
        native_id: native_id.into(),
        role,
        transcript: None,
        resumable: role == Role::Own,
        settings: Map::new(),
        record_length: None,
    };
    let tx = store.write()?;
    report::record(
        &tx,
        "b",
        Runtime::Claude,
        &report("inner", Role::Unmarked),
        &process(0),
    )?;
    report::record(
        &tx,
        "b",
        Runtime::Claude,
        &report("c", Role::Own),
        &process(900),
    )?;
    tx.commit()?;
    assert_eq!(
        occupant(&store)?,
        Some((
            "c".into(),
            Some("i2".into()),
            42,
            Some("claude".into()),
            Some(false),
            length
        ))
    );
    Ok(())
}

#[test]
fn a_request_reaches_a_restored_worker_that_has_not_reported() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    let plan = Plan {
        transcript: Some(transcript.path().to_string_lossy().into_owned()),
        ..Plan::default()
    };
    store.conn().execute(
        "INSERT INTO conversation (runtime, native_id, transcript, resumable, reported_at)
         VALUES ('pi', 'w', ?1, 1, 50)",
        params![transcript.path().to_string_lossy()],
    )?;
    store.conn().execute_batch(
        "UPDATE occupant SET runtime = 'pi', native_id = 'w', instance_id = 'i1'
           WHERE block_lineage = 'b';
         UPDATE task SET worker_runtime = 'pi', worker_native_id = 'w';
         UPDATE task_round SET state = 'completed', result = 'Done.', result_ref = 'a0',
           finished_at = 1;
         INSERT INTO task_round (task_id, round, state, created_at) VALUES ('t', 2, 'running', 2);
         INSERT INTO request (id, task_id, round, text) VALUES ('q', 't', 2, 'go');
         UPDATE epoch SET ended_at = 3, end_reason = 'server_gone';
         INSERT INTO epoch (id, instance_id, started_at) VALUES (2, 'i2', 4);
         UPDATE block SET instance_id = 'i2', fg_pid = 42, status = NULL, status_pid = NULL
           WHERE lineage = 'b';",
    )?;
    store.conn().execute(
        "INSERT INTO restore (id, instance_id, block_lineage, start, runtime, native_id, plan,
           state, created_at, typed_at) VALUES ('r', 'i2', 'b', 'agent', 'pi', 'w', ?1, 'typed', 5, 6)",
        params![serde_json::to_string(&plan)?],
    )?;
    let request = |store: &Store| -> Result<(String, Option<String>)> {
        Ok(store
            .conn()
            .query_row("SELECT state, note FROM request", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?)
    };
    let mut follow = Follow::default();
    follow.pass(&mut store, None)?;
    assert_eq!(
        request(&store)?.1.as_deref(),
        Some("waiting for the worker's conversation to run in its pane")
    );
    claim(&mut store, "r", "b", 42)?;
    follow.pass(&mut store, None)?;
    assert_eq!(request(&store)?, ("sent".into(), None));
    Ok(())
}

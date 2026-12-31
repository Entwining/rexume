use super::*;
use crate::report::{self, Process};
use crate::task::Follow;
use serde_json::json;

fn process(at: i64) -> Process {
    Process {
        transport: serde_json::Map::new(),
        instance: "i1".into(),
        observed_at: at,
        pid: 100,
        pid_start: Some(1),
        agent_pid: None,
        agent_start: None,
        name: Some("claude".into()),
        own_program: true,
        start_position: 0,
    }
}

fn observe(store: &mut Store, native: &str, source: &str, mut process: Process) -> Result<()> {
    let input = json!({"session_id": native, "source": source, "model": source});
    process
        .transport
        .insert("messaging_socket".into(), json!(source));
    let tx = store.write()?;
    let report = report::parse(Runtime::Claude, &input)?;
    report::record(&tx, "b", Runtime::Claude, &report, &process)?;
    tx.commit()?;
    Runtime::Claude.started(store.dir(), &input)
}

fn completed(dir: &Path, transcript: &Path) -> Result<Store> {
    let mut store = task_world(dir, transcript, None)?;
    observe(&mut store, "worker", "startup", process(60))?;
    store
        .conn()
        .execute_batch("UPDATE block SET status = 'done' WHERE lineage = 'b'")?;
    Follow::default().pass(&mut store, None)?;
    store.conn().execute_batch(
        "UPDATE task_round SET acked_at = 120, finished_at = 100 WHERE state = 'completed';
         UPDATE task SET released_at = 120;",
    )?;
    Ok(store)
}

#[test]
fn repeated_starts_and_compaction_refresh_settings_without_taking_the_pane() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT, ANSWER])?;
    let mut store = completed(dir.path(), transcript.path())?;
    for (source, at) in [("startup", 150), ("compact", 160)] {
        observe(&mut store, "worker", source, process(at))?;
        let saved: (String, String, i64, i64) = store.conn().query_row(
            "SELECT settings ->> 'model', transport ->> 'messaging_socket', bound_at, occupant.reported_at
             FROM occupant JOIN conversation USING (runtime, native_id) WHERE block_lineage = 'b'",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        assert_eq!(saved, (source.into(), source.into(), 60, at));
        assert_eq!(
            retired_workers(store.conn(), store.dir())?,
            [("t".into(), "b".into())]
        );
    }
    Ok(())
}

#[test]
fn returning_to_the_worker_or_reusing_its_pid_does_not_restore_cleanup_rights() -> Result<()> {
    for (native, start) in [("other", Some(1)), ("worker", Some(2)), ("worker", None)] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT, ANSWER])?;
        let mut store = completed(dir.path(), transcript.path())?;
        let changed = Process {
            pid_start: start,
            ..process(100)
        };
        observe(&mut store, native, "startup", changed)?;
        observe(&mut store, "worker", "startup", process(100))?;
        assert!(retired_workers(store.conn(), store.dir())?.is_empty());
    }
    Ok(())
}

#[test]
fn a_late_report_cannot_replace_newer_settings_or_a_newer_occupant() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT, ANSWER])?;
    let mut store = completed(dir.path(), transcript.path())?;
    observe(&mut store, "worker", "compact", process(150))?;
    observe(&mut store, "worker", "startup", process(120))?;
    assert_eq!(retired_workers(store.conn(), store.dir())?.len(), 1);
    observe(&mut store, "other", "startup", process(140))?;
    assert!(retired_workers(store.conn(), store.dir())?.is_empty());
    let saved: (String, String, String) = store.conn().query_row(
        "SELECT native_id, settings ->> 'model', transport ->> 'messaging_socket'
         FROM occupant JOIN conversation USING (runtime, native_id) WHERE block_lineage = 'b'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(saved, ("worker".into(), "compact".into(), "compact".into()));
    Ok(())
}

#[test]
fn the_live_check_verifies_the_foreground_and_the_agent_behind_a_launcher() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT, ANSWER])?;
    let store = completed(dir.path(), transcript.path())?;
    let pid = i64::from(std::process::id());
    let start = proc::start_key(pid).ok_or_else(|| anyhow::anyhow!("test process hidden"))?;
    let conn = store.conn();
    let Untouched::Yes(task) = untouched(conn, store.dir(), "t")? else {
        anyhow::bail!("the completed worker was not eligible for cleanup");
    };
    conn.execute(
        "UPDATE occupant SET pid = ?1, pid_start = ?2 WHERE block_lineage = 'b'",
        params![pid, start],
    )?;
    assert!(still_running(conn, &task, Some(pid))?);
    conn.execute_batch("UPDATE occupant SET pid_start = pid_start + 1")?;
    assert!(!still_running(conn, &task, Some(pid))?);
    conn.execute_batch(
        "UPDATE occupant SET pid_start = pid_start - 1, agent_pid = pid, agent_start = pid_start",
    )?;
    assert!(!still_running(conn, &task, Some(pid))?);
    Ok(())
}

#[test]
fn a_side_chat_protects_the_worker_even_if_cleanup_already_selected_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[])?;
    let store = released_worker(dir.path(), transcript.path())?;
    let pid = i64::from(std::process::id());
    let start = proc::start_key(pid).ok_or_else(|| anyhow::anyhow!("test process hidden"))?;
    let conn = store.conn();
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at, transcript)
           SELECT 'codex', 'main', 1, 0, transcript FROM conversation WHERE native_id='worker';
         UPDATE task SET worker_runtime='codex',worker_native_id='main';",
    )?;
    conn.execute(
        "UPDATE occupant SET runtime='codex',native_id='main',pid=?1,pid_start=?2 WHERE block_lineage='b'",
        params![pid, start],
    )?;
    conn.execute(
        "UPDATE block SET fg_pid=?1,fg_start=?2 WHERE lineage='b'",
        params![pid, start],
    )?;
    let Untouched::Yes(candidate) = untouched(conn, store.dir(), "t")? else {
        anyhow::bail!("the main conversation should be eligible");
    };
    assert!(still_running(conn, &candidate, Some(pid))?);
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at) VALUES ('codex','side',1,1);
         INSERT INTO codex_side SELECT 'side',native_id,binding_id FROM occupant WHERE block_lineage='b';",
    )?;
    assert!(!still_running(conn, &candidate, Some(pid))?);
    assert!(matches!(
        untouched(conn, store.dir(), "t")?,
        Untouched::No(_)
    ));
    Ok(())
}

#[test]
fn an_undated_execution_cannot_gain_cleanup_rights_from_a_later_report() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT, ANSWER])?;
    let mut store = completed(dir.path(), transcript.path())?;
    store
        .conn()
        .execute_batch("UPDATE task_round SET finished_binding_id = NULL")?;
    observe(&mut store, "worker", "compact", process(150))?;
    assert!(retired_workers(store.conn(), store.dir())?.is_empty());
    Ok(())
}

#[test]
fn a_new_turn_or_a_pending_request_survives_a_refresh() -> Result<()> {
    use crate::task::tests::{ANSWER_2, PROMPT_2};
    let permission = r#"{"event":"permission","id":"p","title":"Run a command"}"#;
    for lines in [&[PROMPT_2][..], &[PROMPT_2, ANSWER_2], &[permission]] {
        let dir = tempfile::tempdir()?;
        let mut transcript = record(&[PROMPT, ANSWER])?;
        let mut store = completed(dir.path(), transcript.path())?;
        for line in lines {
            writeln!(transcript, "{line}")?;
        }
        transcript.flush()?;
        observe(&mut store, "worker", "compact", process(150))?;
        assert!(
            retired_workers(store.conn(), store.dir())?.is_empty(),
            "{lines:?}"
        );
    }
    Ok(())
}

#[test]
fn switching_away_and_back_before_collection_preserves_the_worker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT, ANSWER])?;
    let mut store = task_world(dir.path(), transcript.path(), None)?;
    for (at, native) in [(60, "worker"), (70, "other"), (80, "worker")] {
        observe(&mut store, native, "startup", process(at))?;
    }
    store
        .conn()
        .execute_batch("UPDATE block SET status='done' WHERE lineage='b'")?;
    Follow::default().pass(&mut store, None)?;
    let states: (String, String) = store.conn().query_row(
        "SELECT state,pane_state FROM task_round r JOIN task t ON r.task_id=t.id WHERE t.id='t'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(states, ("completed".into(), "kept".into()));
    Ok(())
}

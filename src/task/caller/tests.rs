use super::*;

#[test]
fn a_worker_is_local_only_when_its_host_equals_the_servers() {
    let list = json!({ "blocks": [
        { "block_id": "block:here", "host_id": "h1" },
        { "block_id": "block:there", "host_id": "h2" },
        { "block_id": "block:unknown" },
    ] });
    assert!(on_host(&list, "block:here", Some("h1")).is_ok());
    assert!(on_host(&list, "block:unknown", None).is_ok());
    for (worker, host) in [
        ("block:there", Some("h1")),
        ("block:unknown", Some("h1")),
        ("block:here", None),
    ] {
        let refused = on_host(&list, worker, host).unwrap_err().to_string();
        assert!(refused.contains("another machine"), "{worker}: {refused}");
    }
    let missing = on_host(&list, "block:gone", Some("h1"))
        .unwrap_err()
        .to_string();
    assert_eq!(missing, "pane block:gone is not on the server");
}

#[test]
fn an_opencode_command_belongs_to_the_recorded_session_that_runs_it() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path())?;
    store.conn().execute(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
         VALUES ('opencode', 'ses_a', 1, 0)",
        [],
    )?;
    assert_eq!(recorded_session(store.conn(), "ses_a".into())?, "ses_a");
    assert!(recorded_session(store.conn(), "ses_subagent".into()).is_err());
    Ok(())
}

#[test]
fn a_command_in_an_acp_conversations_pane_belongs_to_it() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path())?;
    let conn = store.conn();
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('acp', 'host', 0, 0), ('claude', 'tui', 1, 0), ('opencode', 'ses_a', 1, 0);
         INSERT INTO occupant (block_lineage, runtime, native_id, pid, reported_at)
           VALUES ('a', 'acp', 'host', 1, 0), ('c', 'claude', 'tui', 2, 0);",
    )?;
    let caller = |lineage: &str, session: &str| conversation(conn, lineage, Some(session.into()));
    let host = Some((Runtime::Acp, "host".to_owned()));
    assert_eq!(caller("a", "ses_unrecorded")?, host);
    let session = Some((Runtime::OpenCode, "ses_a".to_owned()));
    assert_eq!(caller("c", "ses_a")?, session);
    Ok(())
}

#[test]
fn a_codex_id_is_local_to_its_reported_pane_process_and_server() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path())?;
    let conn = store.conn();
    conn.execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('codex', 'main', 1, 0), ('codex', 'side', 1, 0), ('codex', 'other', 1, 0);
         INSERT INTO occupant (block_lineage, instance_id, runtime, native_id, pid, pid_start, binding_id, reported_at)
           VALUES ('a', 'i', 'codex', 'main', 1, 2, 'first', 0),
                  ('b', 'i', 'codex', 'other', 3, 4, 'second', 0);
         INSERT INTO block (lineage, instance_id, fg_pid, fg_start) VALUES ('a', 'i', 1, 2);
         INSERT INTO codex_side VALUES ('side', 'main', 'first');",
    )?;
    let check = |id| codex_thread(conn, "i", "a", id, || Ok(None));
    check("main")?;
    check("side")?;
    assert!(check("other").is_err());
    assert!(codex_thread(conn, "old", "a", "main", || Ok(None)).is_err());
    assert!(codex_thread(conn, "i", "b", "side", || Ok(None)).is_err());
    for cached in [None, Some(9)] {
        conn.execute("UPDATE block SET fg_pid = ?1", [cached])?;
        codex_thread(conn, "i", "a", "side", || Ok(Some(1)))?;
        assert!(codex_thread(conn, "i", "a", "side", || Ok(Some(9))).is_err());
        assert!(check("main").is_err());
    }
    conn.execute_batch("UPDATE block SET fg_pid = 1, fg_start = 3")?;
    assert!(check("side").is_err());
    conn.execute_batch("UPDATE block SET fg_start = 2, missing_since = 1")?;
    assert!(check("main").is_err());
    conn.execute_batch(
        "UPDATE block SET missing_since = NULL;
         UPDATE occupant SET binding_id = 'new' WHERE block_lineage = 'a'",
    )?;
    check("main")?;
    assert!(check("side").is_err());
    Ok(())
}

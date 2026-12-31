use super::*;
use crate::store::archive;

fn observe(
    store: &mut Store,
    process: &Process,
    id: &str,
    source: &str,
    meta: Value,
) -> Result<()> {
    let path = store.dir().join(format!("{id}.jsonl"));
    if !meta.is_null() {
        let header = json!({"type":"session_meta", "payload":meta});
        std::fs::write(&path, format!("{header}\n"))?;
    }
    let input = json!({"session_id":id, "source":source, "transcript_path":path});
    let report = parse(Runtime::Codex, &input)?;
    let tx = store.write()?;
    record(&tx, "b", Runtime::Codex, &report, process)?;
    tx.commit()?;
    Ok(())
}

fn side(id: &str) -> Value {
    json!({"id":id, "thread_source":"tui_side_chat", "attached_thread":true, "forked_from_id":"main"})
}

fn callers(store: &Store) -> Result<Value> {
    Ok(store.conn().query_row(
        "SELECT json_group_array(json_array(caller_id, native_id) ORDER BY caller_id) FROM task_host",
        [],
        |r| r.get(0),
    )?)
}

#[test]
fn side_chats_share_one_execution_without_replacing_its_worker_or_restore_target() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let mut host = process(10);
    host.start_position = 123;
    host.observed_at = 1;
    let main = json!({"id":"main", "thread_source":"user"});
    observe(&mut store, &host, "main", "startup", main.clone())?;
    store.conn().execute_batch(
        "INSERT INTO conversation (runtime, native_id, resumable, reported_at)
           VALUES ('claude','owner',1,1);
         INSERT INTO task (id, title, worker_lineage, worker_runtime, worker_native_id,
           owner_runtime, owner_native_id, keep_pane, created_at)
         VALUES ('t','test','b','codex','main','claude','owner',0,0)",
    )?;
    host.start_position = 456;
    for id in ["left", "right"] {
        observe(&mut store, &host, id, "fork", side(id))?;
    }
    observe(&mut store, &host, "main", "compact", main)?;
    observe(&mut store, &host, "right", "compact", side("right"))?;
    archive::sweep(&mut store, "i1", now_ms())?;
    assert_eq!(
        callers(&store)?,
        json!([["left", "main"], ["main", "main"], ["right", "main"]])
    );
    let kept: (i64, String) = store.conn().query_row(
        "SELECT o.start_position, t.pane_state FROM occupant o JOIN task t
           ON t.worker_lineage = o.block_lineage AND t.worker_native_id = o.native_id",
        [],
        |r| r.try_into(),
    )?;
    assert_eq!(kept, (123, "kept".into()));

    let fork = json!({"id":"branch","forked_from_id":"main","thread_source":"user"});
    observe(&mut store, &host, "branch", "fork", fork)?;
    assert_eq!(callers(&store)?, json!([["branch", "branch"]]));
    archive::sweep(&mut store, "i1", now_ms())?;
    let remaining: i64 = store
        .conn()
        .query_row("SELECT count(*) FROM codex_side", [], |r| r.get(0))?;
    assert_eq!(remaining, 0);
    Ok(())
}

#[test]
fn a_side_report_needs_its_parent_in_the_same_execution() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let mut host = process(10);
    host.observed_at = 5;
    let chat = side("side");
    observe(&mut store, &host, "side", "fork", chat.clone())?;
    assert_eq!(callers(&store)?, json!([]));
    let main = json!({"id":"main"});
    observe(&mut store, &host, "main", "startup", main.clone())?;
    for other in [
        process(11),
        Process {
            observed_at: 4,
            ..process(10)
        },
        Process {
            instance: "i2".into(),
            ..process(10)
        },
        Process {
            pid_start: None,
            ..process(10)
        },
        Process {
            pid_start: Some(2),
            ..process(10)
        },
        Process {
            agent_pid: Some(11),
            ..process(10)
        },
    ] {
        observe(&mut store, &other, "side", "fork", chat.clone())?;
    }
    for (key, value) in [
        ("id", json!("other")),
        ("session_id", json!("main")),
        ("attached_thread", Value::Null),
        ("thread_source", json!("user")),
        ("forked_from_id", Value::Null),
        ("forked_from_id", json!("elsewhere")),
    ] {
        let mut meta = chat.clone();
        meta[key] = value;
        observe(&mut store, &host, "side", "fork", meta)?;
    }
    for source in ["fork", "compact", "resume"] {
        observe(&mut store, &host, "absent", source, Value::Null)?;
    }
    assert_eq!(callers(&store)?, json!([["main", "main"]]));
    observe(&mut store, &host, "side", "fork", chat)?;
    assert_eq!(
        callers(&store)?,
        json!([["main", "main"], ["side", "main"]])
    );
    observe(&mut store, &process(11), "main", "startup", main)?;
    assert_eq!(callers(&store)?, json!([["main", "main"]]));
    Ok(())
}

#[test]
fn resuming_a_saved_chat_shares_only_its_own_parent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let mut host = process(10);
    observe(&mut store, &host, "main", "startup", json!({"id":"main"}))?;
    host.pid_start = None;
    observe(&mut store, &host, "side", "resume", side("side"))?;
    assert_eq!(callers(&store)?, json!([["main", "main"]]));
    let host = process(10);
    observe(&mut store, &host, "side", "resume", side("side"))?;
    assert_eq!(
        callers(&store)?,
        json!([["main", "main"], ["side", "main"]])
    );

    let fresh = process(11);
    observe(&mut store, &fresh, "side", "resume", side("side"))?;
    observe(&mut store, &fresh, "side", "compact", side("side"))?;
    assert_eq!(callers(&store)?, json!([["side", "side"]]));
    observe(
        &mut store,
        &fresh,
        "other",
        "startup",
        json!({"id":"other"}),
    )?;
    observe(&mut store, &fresh, "side", "resume", side("side"))?;
    assert_eq!(callers(&store)?, json!([["side", "side"]]));
    Ok(())
}

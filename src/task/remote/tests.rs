mod observe;

use std::io::Write;
use std::os::unix::net::UnixStream;

use super::*;
use crate::task::tests::{record, round, task_world};

fn binding() -> Binding {
    Binding {
        grant_id: "grant".into(),
        block: "block:backing".into(),
        pid: 517,
        start_key: 123,
        plan: Plan {
            task: "t".into(),
            operation: "op".into(),
            cwd: "/work".into(),
            revision: "1".repeat(40),
            source: Server {
                host: "layout".into(),
                instance: "i1".into(),
            },
            target: Server {
                host: "execution".into(),
                instance: "i2".into(),
            },
            program: "pi".into(),
            result_file: None,
        },
    }
}

fn layout(dir: &std::path::Path, binding: &Binding) -> Result<Store> {
    let transcript = record(&[])?;
    let store = task_world(dir, transcript.path(), Some("/unused"))?;
    store.conn().execute(
        "UPDATE task SET worker_pid=NULL, keep_pane=1, result_file=?1",
        [binding
            .plan
            .result_file
            .as_ref()
            .map(|p| p.to_string_lossy())],
    )?;
    let route = Route {
        host: "executor".into(),
        session: "session:channel".into(),
        binding: binding.clone(),
    };
    store.conn().execute(
        "INSERT INTO remote_task(task_id,route) VALUES ('t', ?1)",
        [serde_json::to_string(&route)?],
    )?;
    Ok(store)
}

fn executor_store(dir: &std::path::Path) -> Result<Store> {
    let store = Store::open(dir)?;
    store.conn().execute(
        "INSERT INTO epoch (instance_id,host_id,daemon_version,started_at)
        VALUES ('i2','execution',?1,0)",
        [env!("CARGO_PKG_VERSION")],
    )?;
    Ok(store)
}

fn apply(store: &mut Store, receipt: &Receipt) -> Result<()> {
    let tx = store.write()?;
    collect::apply(&tx, "t", receipt)?;
    Ok(tx.commit()?)
}

#[test]
fn proxy_and_backing_block_are_distinct_but_must_agree_on_the_process() -> Result<()> {
    let binding = binding();
    let list = json!({"blocks":[{"block_id":"block:proxy","host_id":"execution"}]});
    let process = json!({"foreground":{"pid":517}});
    launch::verify_proxy(&list, &process, "block:proxy", &binding)?;
    assert!(launch::verify_proxy(&list, &process, &binding.block, &binding).is_err());
    let mut wrong = binding.clone();
    wrong.pid += 1;
    assert!(launch::verify_proxy(&list, &process, "block:proxy", &wrong).is_err());
    wrong = binding;
    wrong.plan.target.host = "layout".into();
    assert!(launch::verify_proxy(&list, &process, "block:proxy", &wrong).is_err());
    Ok(())
}

#[test]
fn executor_claim_rejects_replay_and_cross_instance_delivery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = executor_store(dir.path())?;
    let mut binding = binding();
    let tx = store.write()?;
    executor::claim(&tx, &binding)?;
    tx.commit()?;
    assert!(executor::claim(&store.write()?, &binding).is_err());
    receiver::check(&store, &binding, &binding.plan.target)?;
    assert!(receiver::check(&store, &binding, &binding.plan.source).is_err());
    binding.start_key += 1;
    assert!(receiver::check(&store, &binding, &binding.plan.target).is_err());
    executor::record(&mut store, "op", &Event::Finished(End::Cancelled))?;
    assert!(executor::claim(&store.write()?, &binding).is_err());
    binding.plan.operation = "different".into();
    assert!(executor::claim(&store.write()?, &binding).is_err());
    binding.plan.task = "another".into();
    binding.plan.target.instance = "replaced".into();
    assert!(executor::claim(&store.write()?, &binding).is_err());
    Ok(())
}

#[test]
fn remote_receipts_cross_stores_after_disconnect_without_repeating_the_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let remote = tempfile::tempdir()?;
    let mut binding = binding();
    binding.plan.result_file = Some("/unused".into());
    let mut source = layout(dir.path(), &binding)?;
    let mut target = executor_store(remote.path())?;
    let tx = target.write()?;
    executor::claim(&tx, &binding)?;
    tx.commit()?;
    apply(
        &mut source,
        &Receipt {
            operation: "op".into(),
            sequence: 1,
            event: Event::Accepted,
        },
    )?;
    executor::record(
        &mut target,
        "op",
        &Event::Finished(End::Completed {
            reference: "/unused".into(),
            text: "server result".into(),
        }),
    )?;
    drop(source);
    let mut source = Store::open(dir.path())?;
    let cursor = describe(source.conn(), "t")?.and_then(|d| d["cursor"].as_i64());
    assert_eq!(cursor, Some(1));
    let (a, b) = UnixStream::pair()?;
    channel::deadline(&a)?;
    receiver::follow(&b, &mut target, "op", 1)?;
    let receipt: Receipt = channel::read(&a)?;
    apply(&mut source, &receipt)?;
    apply(&mut source, &receipt)?;
    assert_eq!(
        round(&source)?,
        ("completed".into(), Some("server result".into()), None)
    );
    assert_eq!(
        source
            .conn()
            .query_row("SELECT COUNT(*) FROM notice", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert!(local_only(source.conn(), "t").is_err());
    Ok(())
}

#[test]
fn controls_follow_the_active_remote_request_and_no_other() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = layout(dir.path(), &binding())?;
    let mut receipt = Receipt {
        operation: "unrelated".into(),
        sequence: 1,
        event: Event::Accepted,
    };
    assert!(apply(&mut store, &receipt).is_err());
    receipt.operation = "op".into();
    apply(&mut store, &receipt)?;
    receipt.sequence = 3;
    let mut worker = Observation {
        native_id: "agent".into(),
        turn: Some("turn".into()),
        request: Some(serde_json::from_value(
            json!({"id":"q","title":"Choose","answerable":false,"options":[{"id":"never","name":"Never"}]}),
        )?),
        blocked: None,
        resolutions: vec![],
        end: None,
    };
    receipt.event = Event::Native(Box::new(worker.clone()));
    assert!(apply(&mut store, &receipt).is_err());
    receipt.sequence = 2;
    apply(&mut store, &receipt)?;
    assert_eq!(round(&store)?.0, "blocked");
    assert_eq!(
        answer(&store, "t", "q", "never", Duration::ZERO)
            .unwrap_err()
            .to_string(),
        "remote request does not offer that answer"
    );
    assert_eq!(
        cancel(&store, "t", Some("other"), Duration::ZERO)
            .unwrap_err()
            .to_string(),
        "remote worker is on a different turn"
    );
    receipt.sequence = 3;
    worker.native_id = "replacement".into();
    receipt.event = Event::Native(Box::new(worker.clone()));
    assert!(apply(&mut store, &receipt).is_err());
    worker.native_id = "agent".into();
    worker.turn = None;
    worker.request = None;
    worker.end = Some(End::Cancelled);
    worker.resolutions.push(serde_json::from_value(
        json!({"id":"q","response":{"outcome":"cancelled","by":"agent"}}),
    )?);
    receipt.event = Event::Native(Box::new(worker));
    apply(&mut store, &receipt)?;
    assert_eq!(round(&store)?.0, "cancelled");
    let by: String = store.conn().query_row(
        "SELECT input_response ->> 'by' FROM blocked_episode",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(by, "agent");
    assert!(crate::task::control::shown_request(store.conn(), "t")?.is_none());
    Ok(())
}

#[test]
fn refuse_unsupported_interactive_modes_and_unbounded_frames() -> Result<()> {
    for mode in ["-p", "--no-extensions", "--mode=json"] {
        assert!(executor::check_interactive(&["pi".into(), mode.into()]).is_err());
    }
    for flag in [
        "--conversation",
        "-conversation=x",
        "-resume",
        "--r=x",
        "-continue",
    ] {
        assert!(executor::check_interactive(&["agy".into(), flag.into(), "x".into()]).is_err());
    }
    executor::check_interactive(&["agy".into(), "--".into(), "--conversation".into()])?;
    assert!(executor::check_interactive(&["shell".into()]).is_err());
    let (mut left, right) = UnixStream::pair()?;
    left.write_all(&u32::MAX.to_be_bytes())?;
    assert!(channel::read::<Request>(&right).is_err());
    Ok(())
}

#[test]
fn only_the_launchers_own_connection_can_receive_the_grant() -> Result<()> {
    use super::channel::{deadline, read, send};
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path)?;
    for wrong_pid in [true, false] {
        let gates = Arc::new(receiver::Gates::default());
        let (owner, server) = UnixStream::pair()?;
        deadline(&owner)?;
        deadline(&server)?;
        let mut worker = binding();
        worker.pid = i64::from(std::process::id()) + i64::from(wrong_pid);
        let plan = worker.plan.clone();
        let table = Arc::clone(&gates);
        let prepare = std::thread::spawn(move || receiver::prepare(&server, &plan, &table));
        assert!(read::<bool>(&owner)?);
        let launcher = UnixStream::connect(&path)?;
        deadline(&launcher)?;
        let (gate, _) = listener.accept()?;
        deadline(&gate)?;
        let sender = gates
            .lock()
            .map_err(|_| anyhow::anyhow!("launch table"))?
            .remove("op")
            .ok_or_else(|| anyhow::anyhow!("missing grant"))?;
        sender.send(gate)?;
        assert_eq!(read::<Plan>(&launcher)?, worker.plan);
        send(&launcher, &Ok::<_, String>(&worker))?;
        if wrong_pid {
            assert!(read::<(Binding, Vec<String>)>(&launcher).is_err());
        } else {
            let hello: Result<Binding, String> = read(&owner)?;
            assert_eq!(hello, Ok(worker.clone()));
            send(&owner, &(&worker, ["pi", "review"]))?;
            let (grant, args): (Binding, Vec<String>) = read(&launcher)?;
            assert_eq!(grant, worker);
            assert_eq!(args, ["pi", "review"]);
            send(&launcher, &"op")?;
            assert_eq!(read::<String>(&owner)?, "op");
        }
        let result = prepare
            .join()
            .map_err(|_| anyhow::anyhow!("prepare panicked"))?;
        assert_eq!(result.is_err(), wrong_pid);
    }
    Ok(())
}

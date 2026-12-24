use super::*;

#[test]
fn only_the_launchers_own_connection_can_receive_the_grant() -> Result<()> {
    use super::channel::{deadline, read, send};
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path)?;
    for (wrong_pid, reserved) in [(true, true), (false, false), (false, true)] {
        let mut store = executor_store(&dir.path().join(format!("{wrong_pid}-{reserved}")))?;
        let gates = Arc::new(receiver::Gates::default());
        let (owner, server) = UnixStream::pair()?;
        deadline(&owner)?;
        deadline(&server)?;
        let mut worker = binding();
        worker.pid = i64::from(std::process::id()) + i64::from(wrong_pid);
        if reserved {
            let tx = store.write()?;
            receipt::reserve(&tx, &worker)?;
            tx.commit()?;
        }
        let plan = worker.plan.clone();
        let table = Arc::clone(&gates);
        let prepare = std::thread::spawn(move || receiver::prepare(&server, &plan, &table, &store));
        assert_eq!(read::<Result<(), String>>(&owner)?, Ok(()));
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
        if wrong_pid || !reserved {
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
        assert_eq!(result.is_err(), wrong_pid || !reserved);
    }
    Ok(())
}

#[test]
fn a_rejected_or_missing_grant_is_replayable_but_cannot_start_the_command() -> Result<()> {
    for grant in [false, true] {
        let remote = tempfile::tempdir()?;
        let local = tempfile::tempdir()?;
        let mut target = executor_store(remote.path())?;
        let mut binding = binding();
        binding.plan.cwd = remote.path().to_owned();
        let tx = target.write()?;
        receipt::reserve(&tx, &binding)?;
        tx.commit()?;
        let mut source = layout(local.path(), &binding)?;
        let (gate, launcher) = UnixStream::pair()?;
        channel::deadline(&launcher)?;
        if grant {
            channel::send(&gate, &(&binding, ["pi"]))?;
        }
        gate.shutdown(std::net::Shutdown::Write)?;
        let error = executor::authorize(&mut target, &launcher, &binding)
            .expect_err("the launcher must not run the command");
        if grant {
            assert!(error.to_string().contains("worktree root"));
        }
        drop(target);
        let mut target = Store::open(remote.path())?;
        assert!(receipt::accept(&target.write()?, &binding).is_err());
        assert!(receipt::reserve(&target.write()?, &binding).is_err());
        receiver::check(target.conn(), &binding, &binding.plan.target)?;
        let (reader, writer) = UnixStream::pair()?;
        channel::deadline(&reader)?;
        receiver::follow(&writer, &mut target, "op", 0)?;
        let refusal: Receipt = channel::read(&reader)?;
        assert!(matches!(refusal.event, Event::Refused(_)));
        apply(&mut source, &refusal)?;
        apply(&mut source, &refusal)?;
        let (state, result, note) = round(&source)?;
        assert_eq!(state, "failed");
        assert!(result.is_none());
        assert!(note.is_some_and(|s| s.contains(&error.to_string())));
    }
    Ok(())
}

#[test]
fn the_executor_settles_a_launcher_that_died_before_acceptance() -> Result<()> {
    let remote = tempfile::tempdir()?;
    let mut target = executor_store(remote.path())?;
    let mut binding = binding();
    binding.pid = i64::from(std::process::id());
    binding.start_key = -1;
    let tx = target.write()?;
    receipt::reserve(&tx, &binding)?;
    tx.commit()?;
    Observers::default().pass(&mut target, &mut Default::default())?;
    assert!(receipt::accept(&target.write()?, &binding).is_err());
    let event: String = target.conn().query_row(
        "SELECT event FROM remote_receipt JOIN remote_execution USING(operation)
         WHERE ended_at IS NOT NULL AND sequence=1",
        [],
        |r| r.get(0),
    )?;
    assert!(matches!(
        serde_json::from_str::<Event>(&event)?,
        Event::Refused(_)
    ));
    Ok(())
}

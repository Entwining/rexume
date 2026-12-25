mod startup;

use super::*;
use crate::runtime::control::{Control, Operation, Outcome, State, Winner};
use crate::runtime::{Runtime, omp};

const USER: &str = r#"{"type":"message","id":"u1","message":{"role":"user","content":[]}}"#;
const STOP: &str = r#"{"type":"message","id":"a1","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}}"#;

fn report(store: &mut Store, transcript: &std::path::Path, runtime: Runtime) -> Result<Binding> {
    let binding = reserve(store, transcript, runtime)?;
    let tx = store.write()?;
    receipt::accept(&tx, &binding)?;
    tx.commit()?;
    Ok(binding)
}

fn reserve(store: &mut Store, transcript: &std::path::Path, runtime: Runtime) -> Result<Binding> {
    let mut binding = binding();
    binding.plan.program = runtime.as_str().into();
    binding.pid = i64::from(std::process::id());
    binding.start_key = crate::proc::start_key(binding.pid).context("no process")?;
    let tx = store.write()?;
    receipt::reserve(&tx, &binding)?;
    tx.execute(
        "INSERT INTO block(lineage,instance_id,fg_pid,fg_start) VALUES ('block:backing','i2',?1,?2)",
        (binding.pid,binding.start_key),
    )?;
    tx.execute(
        "INSERT INTO conversation(runtime,native_id,transcript,resumable,reported_at)
        VALUES (?1,'agent',?2,1,0)",
        (runtime.as_str(), transcript.to_string_lossy()),
    )?;
    let controls = if runtime == Runtime::Omp {
        json!(["cancel", "answer"])
    } else {
        json!(["cancel"])
    };
    tx.execute("INSERT INTO occupant(block_lineage,instance_id,runtime,native_id,pid,pid_start,reported_at,transport)
        VALUES ('block:backing','i2',?1,'agent',?2,?3,0,?4)",(runtime.as_str(),binding.pid,binding.start_key,json!({"controls":controls})))?;
    tx.commit()?;
    Ok(binding)
}

fn deliver(target: &Store, source: &mut Store) -> Result<()> {
    let mut query = target.conn().prepare(
        "SELECT sequence,event FROM remote_receipt WHERE operation='op' ORDER BY sequence",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let event = serde_json::from_str(&row.get::<_, String>(1)?)?;
        apply(
            source,
            &Receipt {
                operation: "op".into(),
                sequence: row.get(0)?,
                event,
            },
        )?;
    }
    Ok(())
}

#[test]
fn a_reserved_launcher_with_a_matching_report_is_not_a_running_worker() -> Result<()> {
    let remote = tempfile::tempdir()?;
    let mut target = executor_store(remote.path())?;
    let transcript = record(&[USER])?;
    let binding = reserve(&mut target, transcript.path(), Runtime::Pi)?;
    let mut interest = Default::default();
    Observers::default().pass(&mut target, &mut interest)?;
    assert!(interest.pids.contains(&binding.pid));
    assert_eq!(
        target
            .conn()
            .query_row("SELECT COUNT(*) FROM remote_receipt", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    let action = Action {
        command: Command::Cancel("u1".into()),
        lookup: false,
    };
    assert!(executor::control(&target, &binding, "agent", action, Duration::ZERO).is_err());
    Ok(())
}

#[test]
fn a_turn_already_complete_at_first_observation_keeps_its_native_id() -> Result<()> {
    let remote = tempfile::tempdir()?;
    let local = tempfile::tempdir()?;
    let mut target = executor_store(remote.path())?;
    let transcript = record(&[USER, STOP])?;
    let binding = report(&mut target, transcript.path(), Runtime::Pi)?;
    let mut source = layout(local.path(), &binding)?;
    target.conn().execute("UPDATE block SET fg_pid=NULL", [])?;
    Observers::default().pass(&mut target, &mut Default::default())?;
    deliver(&target, &mut source)?;
    assert_eq!(
        round(&source)?,
        ("completed".into(), Some("ok".into()), None)
    );
    let remote = describe(source.conn(), "t")?.context("no route")?;
    assert_eq!(remote["native_id"], "agent");
    assert_eq!(remote["cursor"], 2);
    Ok(())
}

#[test]
fn status_without_a_request_observes_the_executors_grace_and_only_notifies_once() -> Result<()> {
    let remote = tempfile::tempdir()?;
    let local = tempfile::tempdir()?;
    let mut target = executor_store(remote.path())?;
    let transcript = record(&[USER])?;
    let binding = report(&mut target, transcript.path(), Runtime::Pi)?;
    let mut source = layout(local.path(), &binding)?;
    target.conn().execute(
        "UPDATE block SET status='blocked',status_pid=fg_pid,status_kind='question',
         status_message='Which branch?',status_at=?1",
        [crate::store::now_ms() + 30000],
    )?;
    let mut observer = Observers::default();
    observer.pass(&mut target, &mut Default::default())?;
    assert!(observer.deadline().is_some());
    deliver(&target, &mut source)?;
    assert_eq!(round(&source)?.0, "running");
    target.conn().execute("UPDATE block SET status_at=1", [])?;
    observer.pass(&mut target, &mut Default::default())?;
    assert!(observer.deadline().is_none());
    target.conn().execute(
        "UPDATE block SET status_at=?1",
        [crate::store::now_ms() + 30000],
    )?;
    observer.pass(&mut target, &mut Default::default())?;
    assert!(observer.deadline().is_none());
    deliver(&target, &mut source)?;
    assert_eq!(round(&source)?.0, "blocked");
    let count: i64 = source.conn().query_row(
        "SELECT COUNT(*) FROM notice n JOIN blocked_episode e ON e.id=n.blocked_episode_id
         WHERE e.kind='question' AND e.message='Which branch?'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 1);
    target
        .conn()
        .execute("UPDATE block SET status='working'", [])?;
    observer.pass(&mut target, &mut Default::default())?;
    deliver(&target, &mut source)?;
    assert_eq!(round(&source)?.0, "running");
    Ok(())
}

#[test]
fn a_cancel_is_bound_to_the_reported_pi_turn_and_remains_readable_after_exit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut target = executor_store(dir.path())?;
    let transcript = record(&[USER])?;
    let binding = report(&mut target, transcript.path(), Runtime::Pi)?;
    Observers::default().pass(&mut target, &mut Default::default())?;
    let local = tempfile::tempdir()?;
    let mut source = layout(local.path(), &binding)?;
    deliver(&target, &mut source)?;
    source
        .conn()
        .execute("UPDATE block SET missing_since=1 WHERE lineage='b'", [])?;
    assert!(matches!(
        cancel(&source, "t", None, Duration::ZERO)?,
        Some((_, State::Unsupported { .. }))
    ));
    let request = |store: &Store, turn: &str, lookup| {
        let action = Action {
            command: Command::Cancel(turn.into()),
            lookup,
        };
        executor::control(store, &binding, "agent", action, Duration::ZERO)
    };
    let operation = Operation::new(
        Runtime::Pi,
        dir.path(),
        "agent",
        &Control::Cancel { turn: "u1" },
    )
    .context("invalid turn")?;
    assert!(request(&target, "u2", false).is_err());
    assert_eq!(request(&target, "u1", true)?, State::Unknown);
    target
        .conn()
        .execute("UPDATE block SET missing_since=1", [])?;
    assert_eq!(request(&target, "u1", false)?, State::closed("not_running"));
    target.conn().execute(
        "UPDATE block SET missing_since=NULL,fg_start=fg_start+1",
        [],
    )?;
    assert_eq!(request(&target, "u1", false)?, State::closed("not_running"));
    target
        .conn()
        .execute("UPDATE block SET fg_start=fg_start-1", [])?;
    assert!(!operation.has_intent());
    assert_eq!(request(&target, "u1", false)?, State::Pending);
    target.conn().execute("UPDATE block SET fg_pid=NULL", [])?;
    assert_eq!(request(&target, "u1", false)?, State::Pending);
    operation
        .claim(Winner::Owner)?
        .context("missing claim")?
        .done(Outcome::Cancelled, None)?;
    receipt::record(&mut target, "op", &Event::Finished(End::Cancelled))?;
    assert_eq!(
        request(&target, "u1", true)?,
        State::Confirmed {
            outcome: Outcome::Cancelled
        }
    );
    Ok(())
}

#[test]
fn a_lost_answer_reply_can_be_read_after_the_request_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let local = tempfile::tempdir()?;
    let mut target = executor_store(dir.path())?;
    let transcript = record(&[
        r#"{"event":"start","turn":"u1"}"#,
        r#"{"event":"permission","id":"q","title":"Write?","options":[{"id":"y","name":"Yes"},{"id":"n","name":"No"}]}"#,
    ])?;
    std::fs::create_dir_all(omp::records(dir.path()))?;
    std::os::unix::fs::symlink(transcript.path(), omp::record(dir.path(), "agent"))?;
    let binding = report(&mut target, transcript.path(), Runtime::Omp)?;
    let mut observer = Observers::default();
    observer.pass(&mut target, &mut Default::default())?;
    let mut source = layout(local.path(), &binding)?;
    deliver(&target, &mut source)?;
    assert_eq!(round(&source)?.0, "blocked");
    let respond = |store: &Store, option: &str, lookup| {
        let action = Action {
            command: Command::Answer("q".into(), option.into()),
            lookup,
        };
        executor::control(store, &binding, "agent", action, Duration::ZERO)
    };
    assert_eq!(respond(&target, "y", false)?, State::Pending);
    assert!(respond(&target, "n", true).is_err());
    let operation = Operation::new(
        Runtime::Omp,
        dir.path(),
        "agent",
        &Control::Answer {
            request: "q",
            option: "y",
        },
    )
    .context("invalid answer")?;
    operation
        .claim(Winner::Owner)?
        .context("missing claim")?
        .done(Outcome::Selected, None)?;
    let mut file = transcript.as_file();
    file.write_all(b"{\"event\":\"permission_end\",\"id\":\"q\",\"outcome\":\"selected\",\"option\":\"y\",\"by\":\"owner\"}\n")?;
    observer.pass(&mut target, &mut Default::default())?;
    deliver(&target, &mut source)?;
    assert_eq!(round(&source)?.0, "running");
    let option: String = source.conn().query_row(
        "SELECT input_response ->> 'option' FROM blocked_episode",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(option, "y");
    assert_eq!(
        respond(&target, "y", true)?,
        State::Confirmed {
            outcome: Outcome::Selected
        }
    );
    Ok(())
}

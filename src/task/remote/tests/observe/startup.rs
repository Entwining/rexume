use super::*;

#[test]
fn a_dialog_before_the_conversation_starts_reaches_the_owner_and_ends() -> Result<()> {
    let remote = tempfile::tempdir()?;
    let local = tempfile::tempdir()?;
    let mut target = executor_store(remote.path())?;
    let transcript = record(&[USER, STOP])?;
    let binding = report(&mut target, transcript.path(), Runtime::Pi)?;
    let mut source = layout(local.path(), &binding)?;
    target.conn().execute_batch(
        "CREATE TEMP TABLE later AS SELECT * FROM occupant; DELETE FROM occupant;
         UPDATE block SET status='blocked',status_pid=fg_pid,status_kind='auth';",
    )?;
    let mut observer = Observers::default();
    let mut step = |target: &mut Store| -> Result<(String, i64, Option<String>)> {
        observer.pass(target, &mut Default::default())?;
        deliver(target, &mut source)?;
        let episodes = source.conn().query_row(
            "SELECT COUNT(*), (SELECT native_id FROM remote_task) FROM blocked_episode",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (episodes, native): (i64, Option<String>) = episodes;
        Ok((round(&source)?.0, episodes, native))
    };
    let since = |target: &Store, at: i64| {
        let sql = "UPDATE block SET status_at=?1";
        target.conn().execute(sql, [at])
    };
    since(&target, crate::store::now_ms() - 2000)?;
    assert_eq!(step(&mut target)?, ("running".into(), 0, None));
    since(&target, 1)?;
    assert_eq!(step(&mut target)?, ("blocked".into(), 1, None));
    assert_eq!(step(&mut target)?, ("blocked".into(), 1, None));
    target
        .conn()
        .execute("UPDATE block SET status='working', status_at=2", [])?;
    assert_eq!(step(&mut target)?, ("running".into(), 1, None));
    target
        .conn()
        .execute("INSERT INTO occupant SELECT * FROM later", [])?;
    assert_eq!(
        step(&mut target)?,
        ("completed".into(), 1, Some("agent".into()))
    );
    Ok(())
}

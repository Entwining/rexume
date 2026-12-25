use super::*;
use crate::task::remote::channel::greeted;
use crate::task::remote::launch::Progress;

#[test]
fn an_executor_that_cannot_be_used_says_what_to_fix() {
    let current = binding().plan.target;
    let here = env!("CARGO_PKG_VERSION");
    let refused = |greeting| format!("{:#}", greeted(greeting, "laptop", &current).unwrap_err());

    let ended = refused(Err(
        std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into()
    ));
    assert!(ended.contains("`laptop` did not answer"), "{ended}");
    assert!(ended.contains(here), "{ended}");

    let older = refused(Ok(("remote-1/0.1.1".into(), current.clone())));
    assert!(older.contains("runs Rexume 0.1.1"), "{older}");
    assert!(older.contains(here), "{older}");

    let mut other = current.clone();
    other.instance = "another".into();
    let other = refused(Ok((VERSION.into(), other)));
    assert!(other.contains("another Rex server"), "{other}");

    greeted(Ok((VERSION.into(), current.clone())), "laptop", &current).unwrap();
}

#[test]
fn a_failed_launch_says_whether_a_worker_may_have_started() {
    for progress in [
        Progress::Reserved,
        Progress::Creating,
        Progress::Created("block:proxy".into()),
    ] {
        let outcome = progress.outcome("t", None);
        assert!(outcome.contains("no worker was started"), "{outcome}");
        assert!(outcome.contains("new --key"), "{outcome}");
    }
    let scoped = Progress::Reserved.outcome("t", Some("s"));
    assert!(scoped.contains("task scope dismiss s t"), "{scoped}");
    let created = Progress::Created("block:proxy".into()).outcome("t", None);
    assert!(created.contains("close its pane block:proxy"), "{created}");
    let registered = Progress::Registered.outcome("t", None);
    assert!(registered.contains("may have started"), "{registered}");
    assert!(!registered.contains("new --key"), "{registered}");
}

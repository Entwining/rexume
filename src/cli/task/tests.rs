use super::input::META_LIMIT;
use super::*;
use std::ffi::OsString;

#[test]
fn task_wait_exits_by_why_it_returned() {
    for (returned, status) in [
        (task::Returned::Finished, 0),
        (task::Returned::Blocked, 3),
        (task::Returned::Question, 4),
        (task::Returned::TimedOut, 124),
    ] {
        assert_eq!(exit_status(returned), status, "{returned:?}");
    }
}

#[test]
fn task_meta_is_a_small_json_object_or_nothing() {
    let meta = |value: Option<&str>| meta(value.map(OsString::from)).map_err(|e| e.to_string());
    assert_eq!(meta(None), Ok("{}".to_owned()));
    assert_eq!(meta(Some("")), Ok("{}".to_owned()));
    let given = r#"{"eval": "e1", "arm": 2}"#;
    assert_eq!(meta(Some(given)), Ok(given.to_owned()));
    let at_limit = format!(r#"{{"k": "{}"}}"#, "x".repeat(META_LIMIT - 9));
    assert_eq!(meta(Some(&at_limit)), Ok(at_limit.clone()));
    let over = format!(r#"{{"k": "{}"}}"#, "x".repeat(META_LIMIT - 8));
    assert_eq!(
        meta(Some(&over)),
        Err("REXUME_TASK_META is larger than 1 KiB".to_owned())
    );
    for refused in ["[1]", "\"e1\"", "eval=e1", "{\"eval\":"] {
        assert_eq!(
            meta(Some(refused)),
            Err("REXUME_TASK_META is not a JSON object".to_owned()),
            "{refused}"
        );
    }
}

#[test]
fn a_message_over_the_limit_is_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let limit = usize::try_from(task::MESSAGE_LIMIT)?;
    let state = dir.path().join("state");
    let error = task::send(&state, "t", &"x".repeat(limit + 1))
        .err()
        .map(|e| e.to_string());
    assert_eq!(error.as_deref(), Some("the message is larger than 127 KiB"));
    assert!(!state.exists());
    let file = dir.path().join("message.md");
    std::fs::write(&file, "é".repeat(limit))?;
    let error = Message {
        message: None,
        message_file: Some(file),
    }
    .read()
    .err()
    .map(|e| e.to_string());
    assert_eq!(error.as_deref(), Some("the message is larger than 127 KiB"));
    Ok(())
}

#[test]
fn start_requires_one_result_mode_and_a_command_boundary() {
    use clap::Parser;
    let parse = |args: &[&str]| {
        super::super::Args::try_parse_from(
            ["rexume", "task", "start", "--title", "run", "--key", "once"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .is_ok()
    };
    assert!(parse(&["--interactive", "--", "app", "--key", "other"]));
    assert!(!parse(&["--", "app"]));
    assert!(!parse(&["--interactive", "app"]));
    assert!(!parse(&["--result-file", "relative", "--", "app"]));
    assert!(!parse(&[
        "--interactive",
        "--result-file",
        "/tmp/file",
        "--",
        "app"
    ]));
}

#[test]
fn a_batch_wait_cannot_silently_ignore_questions() {
    use clap::Parser;
    for flag in ["--any", "--all"] {
        let args = ["rexume", "task", "wait", "a", "b", flag, "--questions"];
        assert!(
            matches!(super::super::Args::try_parse_from(args), Err(e) if e.kind() == clap::error::ErrorKind::ArgumentConflict)
        );
    }
}

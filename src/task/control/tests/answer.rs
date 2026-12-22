use super::*;

/// Shows request `r1`, with options `x` and `y`, as what the worker is blocked on.
fn show_request(store: &Store, answerable: Option<bool>) -> Result<()> {
    let mut request = json!({
        "type": "permission", "id": "r1", "title": "Run a command",
        "options": [{"id": "x", "name": "Allow"}, {"id": "y", "name": "Deny"}],
    });
    if let Some(answerable) = answerable {
        request["answerable"] = json!(answerable);
    }
    store.conn().execute(
        "INSERT INTO blocked_episode (id, task_id, started_at, input_request)
           VALUES ('e', 't', 1, ?1)",
        params![request.to_string()],
    )?;
    Ok(())
}

#[test]
fn an_answer_goes_only_to_the_request_and_the_options_its_owner_was_shown() -> Result<()> {
    let undeclared = "the worker's claude integration did not report that it handles `answer`";
    let only_user = "only the user can answer this request";
    for (controls, answerable, given, expected) in [
        (
            json!(["cancel"]),
            None,
            ("r1", "x"),
            Ok(unsupported(undeclared)),
        ),
        (
            json!(["answer"]),
            Some(false),
            ("r1", "x"),
            Ok(unsupported(only_user)),
        ),
        (
            json!(["answer"]),
            None,
            ("r2", "x"),
            Err("is not waiting on request r2"),
        ),
        (
            json!(["answer"]),
            None,
            ("r/1", "x"),
            Err("is not waiting on request r/1"),
        ),
        (
            json!(["answer"]),
            None,
            ("r1", "z"),
            Err("offers no option z"),
        ),
        (json!(["answer"]), None, ("r1", "x"), Ok(State::Pending)),
    ] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT])?;
        let store = world(dir.path(), transcript.path(), &controls)?;
        show_request(&store, answerable)?;
        let requested = expected == Ok(State::Pending);
        let sends = Cell::new(0);
        let state = answer_request(&store, "t", given, NOW, |_, _, _, _, _| {
            sends.set(sends.get() + 1);
            Ok(())
        });
        match (state, expected) {
            (Ok(state), Ok(expected)) => assert_eq!(state, expected),
            (Err(e), Err(expected)) => assert!(e.to_string().contains(expected), "{e}"),
            (state, expected) => panic!("{state:?} instead of {expected:?}"),
        }
        assert_eq!(sends.get() == 1, requested);
        let intent = Runtime::Claude
            .control_dir(dir.path(), "worker")
            .join("answer-r1.intent");
        assert_eq!(intent.exists(), requested);
    }
    Ok(())
}

#[test]
fn an_owner_whose_answer_lost_reads_who_answered_and_with_what() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let transcript = record(&[PROMPT])?;
    let store = world(dir.path(), transcript.path(), &json!(["answer"]))?;
    show_request(&store, None)?;
    let sends = Cell::new(0);
    let pane_wins =
        |runtime: Runtime, target: &Target, dir: &Path, control: &Control, _: Instant| {
            sends.set(sends.get() + 1);
            let operation = Operation::new(runtime, dir, target.native_id, control).unwrap();
            let claimed = operation.claim(Winner::Pane { option: "x" })?.unwrap();
            claimed.done(Outcome::Selected, None)
        };
    let answered = |option| answer_request(&store, "t", ("r1", option), LONG, pane_wins);
    let lost = json!({
        "state": "closed", "reason": "answered_by", "by": "pane", "answered_option": "x",
    });
    assert_eq!(serde_json::to_value(answered("y")?)?, lost);
    // The request is over by the time the owner repeats the answer.
    store
        .conn()
        .execute_batch("UPDATE blocked_episode SET ended_at = 2, end_reason = 'status_changed'")?;
    assert_eq!(serde_json::to_value(answered("y")?)?, lost);
    let other = answered("x").unwrap_err().to_string();
    assert!(
        other.contains("already answered with the option y"),
        "{other}"
    );
    assert_eq!(sends.get(), 1);
    Ok(())
}

#[test]
fn concurrent_answers_leave_one_intent_and_the_other_option_fails() -> Result<()> {
    for (options, failures) in [(["x", "x"], 0), (["x", "y"], 1)] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT])?;
        let store = world(dir.path(), transcript.path(), &json!(["answer"]))?;
        show_request(&store, None)?;
        let ready = std::sync::Barrier::new(2);
        let failed = std::thread::scope(|scope| {
            options
                .map(|option| {
                    let (dir, ready) = (dir.path(), &ready);
                    scope.spawn(move || {
                        let store = Store::open(dir).unwrap();
                        ready.wait();
                        answer_request(&store, "t", ("r1", option), NOW, |_, _, _, _, _| Ok(()))
                    })
                })
                .map(|thread| thread.join().unwrap().is_err())
        });
        assert_eq!(failed.iter().filter(|failed| **failed).count(), failures);
        let files = std::fs::read_dir(Runtime::Claude.control_dir(dir.path(), "worker"))?;
        assert_eq!(files.count(), 1);
    }
    Ok(())
}

#[test]
fn a_claim_for_another_option_is_not_the_owners_answer_whatever_the_intent_holds() -> Result<()> {
    let intent = json!({"option": "y", "at": 1}).to_string();
    for (intent, claimed, outcome) in [
        (Some(intent.as_str()), Some("y"), Err("with the option y")),
        (Some("{"), Some("y"), Err("with the option y")),
        (None, Some("y"), Err("with the option y")),
        (Some("{"), Some("x"), Ok("confirmed")),
        (Some("{"), None, Ok("unknown")),
    ] {
        let dir = tempfile::tempdir()?;
        let transcript = record(&[PROMPT])?;
        let store = world(dir.path(), transcript.path(), &json!(["answer"]))?;
        let files = Runtime::Claude.control_dir(dir.path(), "worker");
        std::fs::create_dir_all(&files)?;
        let mut claim = json!({"source": "owner", "pid": 1, "at": 1});
        if let Some(option) = claimed {
            claim["option"] = json!(option);
        }
        for (file, content) in [
            ("intent", intent),
            ("claim", Some(&*claim.to_string())),
            ("done", Some(r#"{"outcome":"selected"}"#)),
        ] {
            if let Some(content) = content {
                std::fs::write(files.join(format!("answer-r1.{file}")), content)?;
            }
        }
        let state = answer_request(&store, "t", ("r1", "x"), NOW, nothing_sent);
        match (state, outcome) {
            (Ok(state), Ok(expected)) => {
                assert_eq!(
                    serde_json::to_value(&state)?["state"],
                    expected,
                    "{intent:?}"
                );
            }
            (Err(e), Err(expected)) => assert!(e.to_string().contains(expected), "{e}"),
            (state, expected) => panic!("{state:?} instead of {expected:?}"),
        }
    }
    Ok(())
}

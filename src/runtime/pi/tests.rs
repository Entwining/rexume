use anyhow::Result;
use serde_json::json;

use super::super::tests::{settings, transcript};
use super::super::{Runtime, last_turn};
use super::*;

#[test]
fn turn_states_follow_the_records() -> Result<()> {
    let user = r#"{"type":"message","id":"u1","message":{"role":"user","content":[{"type":"text","text":"go"}]}}"#;
    let tool = r#"{"type":"message","id":"a0","message":{"role":"assistant","stopReason":"toolUse","content":[]}}"#;
    let stop = r#"{"type":"message","id":"a1","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}}"#;
    let aborted = r#"{"type":"message","id":"a2","message":{"role":"assistant","stopReason":"aborted","errorMessage":"Operation aborted","content":[{"type":"thinking"}]}}"#;
    let notice = r#"{"type":"custom_message","id":"n1","customType":"rexume","content":"[rexume d1] done","display":true}"#;
    let steer = r#"{"type":"custom_message","id":"n2","customType":"rexume","details":"steer","content":"[rexume d2] blocked"}"#;
    let turn = |lines: &[&str]| last_turn(Runtime::Pi, transcript(lines).path(), 0);
    let open = |turn: Option<&str>| {
        Some(Turn::Open {
            reference: turn.map(str::to_owned),
        })
    };
    assert_eq!(turn(&[user])?, open(Some("u1")));
    assert_eq!(turn(&[user, tool])?, open(Some("u1")));
    assert_eq!(turn(&[tool])?, open(None));
    assert_eq!(
        turn(&[user, stop])?,
        Some(Turn::Completed {
            reference: "a1".into(),
            text: "ok".into()
        })
    );
    assert_eq!(turn(&[user, aborted])?, Some(Turn::Cancelled));
    assert_eq!(turn(&[user, stop, notice])?, open(Some("n1")));
    assert_eq!(turn(&[user, tool, steer])?, open(Some("u1")));
    assert_eq!(turn(&[user, stop, steer])?, open(Some("n2")));
    Ok(())
}

#[test]
fn a_session_with_a_file_reopens_without_model_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("session.jsonl");
    let path = session.to_string_lossy().into_owned();
    let meta = r#"{"eval":"e1"}"#;
    let reported = Conversation {
        native_id: "s".into(),
        transcript: Some(path.clone()),
        settings: settings(&[
            ("model", "fast"),
            ("effort", "low"),
            ("provider", "gw"),
            ("task_meta", meta),
        ]),
    };
    let reopened = || -> Result<Conversation> {
        let mut c = reported.clone();
        Runtime::Pi.settings(&mut c)?;
        Ok(c)
    };
    let argv = || -> Result<Vec<String>> { Ok(Runtime::Pi.resume_argv(&reopened()?)) };
    assert_eq!(
        argv()?,
        [
            "pi",
            "--session",
            &path,
            "--provider",
            "gw",
            "--model",
            "fast",
            "--thinking",
            "low"
        ]
    );
    std::fs::write(&session, "")?;
    assert_eq!(argv()?, ["pi", "--session", &path]);
    assert_eq!(
        Runtime::Pi.resume_env(&reopened()?),
        [("REXUME_TASK_META".to_owned(), meta.to_owned())]
    );
    Ok(())
}

#[test]
fn a_report_keeps_the_launch_flags_pi_reports_for_a_resume_and_they_reopen_it() -> Result<()> {
    let reported = |args: Option<&str>| -> Result<Option<Value>> {
        let argv = args.map(|args| args.split(' ').collect::<Vec<_>>());
        let input = json!({ "session_id": "s", "mode": "tui", "argv": argv });
        let mut settings = crate::report::parse(Runtime::Pi, &input)?.settings;
        Ok(settings.remove("launch_flags"))
    };
    let flags = |kept: &str| Some(json!(kept.split(' ').collect::<Vec<_>>()));
    let started = "--provider gw --tools read,grep -ne -e ./x.ts --session s --api-key k prompt";
    assert_eq!(
        reported(Some(started))?,
        flags("--tools read,grep -ne -e ./x.ts")
    );
    // A value is taken whatever it looks like, and a flag without one is left out.
    let kept = reported(Some("--append-system-prompt -nt --no-mcp --skill"))?;
    assert_eq!(kept, flags("--append-system-prompt -nt --no-mcp"));
    assert_eq!(reported(Some("-a -- -nt"))?, flags("-a"));
    // No flag to keep removes the saved ones, and an extension that passes no arguments keeps them.
    assert_eq!(reported(Some("--name x"))?, Some(Value::Null));
    assert_eq!(reported(None)?, None);
    let mut reopened = Conversation {
        native_id: "s".into(),
        transcript: None,
        settings: settings(&[("model", "fast"), ("provider", "gw")]),
    };
    reopened
        .settings
        .extend(reported(Some("-t read"))?.map(|flags| ("launch_flags".into(), flags)));
    let argv = resume_argv(&reopened).join(" ");
    assert_eq!(argv, "pi --session s -t read --provider gw --model fast");
    Ok(())
}

mod controls;
mod extension;
mod retries;

#[test]
fn a_marked_error_ends_the_turn_only_once_settled() -> Result<()> {
    let user = r#"{"type":"message","id":"u1","message":{"role":"user","content":[{"type":"text","text":"go"}]}}"#;
    let marker = r#"{"type":"custom","id":"m","customType":"rexume-unsettled"}"#;
    let first = r#"{"type":"message","id":"e1","message":{"role":"assistant","stopReason":"error","errorMessage":"504","content":[]}}"#;
    let edit = r#"{"type":"context_edit","id":"c","targetId":"e1","replacement":null}"#;
    let last = r#"{"type":"message","id":"e2","message":{"role":"assistant","stopReason":"error","errorMessage":"529","content":[]}}"#;
    let settled =
        r#"{"type":"custom","id":"s","customType":"rexume-settled","data":{"aborted":false}}"#;
    let aborted =
        r#"{"type":"custom","id":"s","customType":"rexume-settled","data":{"aborted":true}}"#;
    let stop = r#"{"type":"message","id":"a1","message":{"role":"assistant","stopReason":"stop","content":[{"type":"text","text":"ok"}]}}"#;
    let turns = |lines: &[&str]| -> Result<(Vec<Turn>, Option<Turn>)> {
        let (mut parser, mut sealed) = (Parser::default(), Vec::new());
        for line in lines {
            let span = Span { start: 0, end: 0 };
            parser.feed(&serde_json::from_str(line)?, span, &mut sealed);
        }
        let ended = sealed.into_iter().map(|s| s.turn).collect();
        Ok((ended, last_turn(Runtime::Pi, transcript(lines).path(), 0)?))
    };
    let failed = |text: &str| Turn::Failed { text: text.into() };
    let answered = Turn::Completed {
        reference: "a1".into(),
        text: "ok".into(),
    };
    let open = Some(Turn::Open {
        reference: Some("u1".into()),
    });
    let retried = [user, marker, first, edit];
    assert_eq!(turns(&retried)?, (vec![], open.clone()));
    assert_eq!(
        turns(&[user, marker, first, edit, stop])?,
        (vec![answered.clone()], Some(answered))
    );
    let gave_up = [user, marker, first, edit, marker, last];
    assert_eq!(turns(&gave_up)?, (vec![], open));
    assert_eq!(
        turns(&[user, marker, first, edit, marker, last, settled])?,
        (vec![failed("529")], Some(failed("529")))
    );
    assert_eq!(
        turns(&[user, marker, first, edit, aborted])?,
        (vec![Turn::Cancelled], Some(Turn::Cancelled))
    );
    assert_eq!(
        turns(&[user, first])?,
        (vec![failed("504")], Some(failed("504")))
    );
    Ok(())
}

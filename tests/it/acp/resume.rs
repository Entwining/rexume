use std::process::Command;
use std::rc::Rc;

use rusqlite::params;
use serde_json::{Value, json};

use super::{Host, WAIT, agent, lines, prompts, script};
use crate::common::{REXUME, db, wait_until};

mod controls;
mod last;

const CONTINUATION: &str = "[rexume i/block:b] Go on.";
const CANCELLED: &str = "a cancel was requested for the turn the server's end cut off";
const ASKED: &str = "the turn the server's end cut off was waiting on a request";
const NOT_CONTINUED: &str = "the process that ran the turn ended, and the turn was not continued";

impl Host {
    fn native_id(&self) -> String {
        let record = self.record_path().unwrap();
        record.file_stem().unwrap().to_str().unwrap().to_owned()
    }

    /// Saves the conversation as the host's report does in a Rex pane, with an agent that does
    /// `instead` once it is reopened.
    fn save(&self, instead: &Value) {
        let argv = [&agent(&self.log)[..], &[instead.to_string()]].concat();
        let conn = db(&self.state);
        conn.execute_batch(include_str!("../../fixtures/schema-v16.sql"))
            .unwrap();
        let settings = json!({ "argv": argv, "cwd": self.dir.path(), "session_id": "s1",
                               "agent": { "name": "scripted" } });
        conn.execute(
            "INSERT INTO conversation (runtime, native_id, resumable, settings, reported_at)
             VALUES ('acp', ?1, 1, ?2, 0)",
            params![self.native_id(), settings.to_string()],
        )
        .unwrap();
    }

    fn reopen(&self, args: &[&str]) -> Self {
        let id = self.native_id();
        let args: Vec<String> = [&["--resume", &id], args]
            .concat()
            .into_iter()
            .map(str::to_owned)
            .collect();
        Self::open(Command::new(REXUME), Rc::clone(&self.dir), &args)
    }

    fn wait_method(&self, method: &str) -> Value {
        wait_until(method, WAIT, || {
            let mut read = lines(&self.log).into_iter();
            read.find(|message| message["method"] == method)
        })
    }

    fn types(&self) -> Vec<String> {
        self.record()
            .iter()
            .map(|line| line["type"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The states the pane was given, in order.
    fn statuses(&self) -> Vec<String> {
        self.shown()
            .split("\u{1b}]7501;state=")
            .skip(1)
            .map(|rest| rest.split(':').next().unwrap().to_owned())
            .collect()
    }

    fn agent_pid(&self) -> u32 {
        let started = |line: &Value| line["type"] == "session";
        let session = self.record().into_iter().rfind(started).unwrap();
        u32::try_from(session["pid"].as_u64().unwrap()).unwrap()
    }
}

/// A host that a signal ended while its first turn ran.
fn cut(steps: &Value) -> Host {
    let mut host = Host::start(None);
    host.send("1", &script(steps));
    host.wait_prompts(1);
    host.signal("HUP");
    host.exit_code();
    host
}

fn hold() -> Value {
    json!([["say", "Half"], ["hold"]])
}

#[test]
fn a_cut_turn_goes_on_with_its_continuation_and_what_the_agent_replays_is_no_answer() {
    let host = cut(&hold());
    host.save(&json!({}));
    let host = host.reopen(&["--continue", CONTINUATION]);
    assert_eq!(host.wait_end(2)["answer"], CONTINUATION);
    assert_eq!(
        host.types(),
        ["session", "prompt", "exit", "session", "prompt", "end"]
    );
    let record = host.record();
    assert_eq!(record[3]["loaded"], true);
    assert_eq!(record[4]["tokens"], json!(["[rexume i/block:b]"]));
    host.wait_shown("> An earlier prompt");
    host.wait_shown("An earlier answer.");
    host.wait_shown("state=done");
    assert_eq!(host.statuses(), ["working", "working", "done"]);
    let opened = host.wait_method("session/load");
    let params = &opened["params"];
    assert_eq!(
        (&params["sessionId"], &params["cwd"], &params["mcpServers"]),
        (&json!("s1"), &json!(host.dir.path()), &json!([]))
    );
    let program = format!("Reopening the conversation with {}", agent(&host.log)[0]);
    host.wait_shown(&program);
    assert!(!host.shown().contains(&(program + " ")), "{}", host.shown());
}

#[test]
fn a_cut_turn_ends_without_a_continuation_or_against_a_cancel_or_a_request() {
    let intent = json!({ "at": 1 });
    let claim = json!({ "source": "owner", "pid": 1, "at": 1 });
    let permission = json!({ "type": "permission", "turn": 1, "id": "r", "title": "Run" });
    let closed = json!({ "outcome": "closed", "reason": "turn_cut_off" });
    let go_on = &["--continue", CONTINUATION][..];
    for (args, files, asked, ended, done) in [
        (
            &[][..],
            &[][..],
            false,
            ("interrupted", NOT_CONTINUED),
            None,
        ),
        (
            go_on,
            &[("intent", &intent)],
            false,
            ("cancelled", CANCELLED),
            Some(&closed),
        ),
        (
            &[],
            &[("intent", &intent)],
            false,
            ("cancelled", CANCELLED),
            Some(&closed),
        ),
        (
            go_on,
            &[("intent", &intent), ("claim", &claim)],
            false,
            ("cancelled", CANCELLED),
            None,
        ),
        (go_on, &[], true, ("interrupted", ASKED), None),
    ] {
        let case = format!("{args:?} {files:?} {asked}");
        let host = cut(&hold());
        host.save(&json!({}));
        for (name, content) in files {
            std::fs::write(
                host.control(&format!("cancel-1.{name}")),
                content.to_string(),
            )
            .unwrap();
        }
        if asked {
            let record = host.record_path().unwrap();
            let before = std::fs::read_to_string(&record).unwrap();
            std::fs::write(record, format!("{before}{permission}\n")).unwrap();
        }
        let host = host.reopen(args);
        let end = host.wait_end(1);
        assert_eq!(
            (end["stop_reason"].as_str(), end["error"].as_str()),
            (Some(ended.0), Some(ended.1)),
            "{case}"
        );
        // The conversation goes on with what else comes, and the continuation was not sent.
        host.send("2", "[rexume 2] Next.");
        assert_eq!(host.wait_end(2)["answer"], "[rexume 2] Next.", "{case}");
        assert_eq!(prompts(&host.log).len(), 2, "{case}");
        let written = std::fs::read(host.control("cancel-1.done")).ok();
        let written = written.map(|text| serde_json::from_slice::<Value>(&text).unwrap());
        assert_eq!(written.as_ref(), done, "{case}");
    }
}

#[test]
fn a_cancel_asked_for_while_the_agent_opens_the_session_ends_the_cut_turn() {
    let host = cut(&hold());
    let go = host.file("go");
    host.save(&json!({ "session/load": [["say", "Loading"], ["wait", go], ["replay"]] }));
    let host = host.reopen(&["--continue", CONTINUATION]);
    host.wait_method("session/load");
    // The turn still counts as running for a restore after another end of the server.
    assert_eq!(host.statuses(), ["working"]);
    host.intend("cancel-1", None);
    let closed = json!({ "outcome": "closed", "reason": "turn_cut_off" });
    assert_eq!(host.wait_control("cancel-1.done"), closed);
    std::fs::write(go, "").unwrap();
    assert_eq!(host.wait_end(1)["stop_reason"], "cancelled");
    host.wait_shown(&format!("Nothing is continued: {CANCELLED}."));
    assert_eq!(
        host.types(),
        ["session", "prompt", "exit", "session", "dropped", "end"]
    );
    host.wait_shown("state=idle");
    assert_eq!(host.statuses(), ["working", "idle"]);
    assert_eq!(prompts(&host.log).len(), 1);
}

#[test]
fn a_session_the_agent_cannot_open_ends_the_turn_and_the_waiting_messages_with_the_reason() {
    let gone = json!({ "code": -32002, "message": "Resource not found", "data": "s1" });
    let sign_in = json!({ "code": -32000, "message": "Log in" });
    let bare = json!({ "protocolVersion": 1 });
    for (instead, reason, waiting_ends) in [
        (
            json!({ "session/load": [["fail", gone]] }),
            "the agent failed to reopen its session: Resource not found: s1",
            true,
        ),
        (
            json!({ "initialize": [["result", bare]] }),
            "the agent cannot reopen its sessions any more",
            true,
        ),
        (
            json!({ "session/load": [["fail", sign_in]] }),
            "the agent needs you to sign in",
            false,
        ),
        (json!({ "start": [["exit", 3]] }), "exit status: 3", false),
    ] {
        let host = cut(&hold());
        host.save(&instead);
        let accepted = host.send("2", "[rexume 2] Next.");
        let mut host = host.reopen(&["--continue", CONTINUATION]);
        assert_eq!(host.exit_code(), Some(1), "{reason}");
        let end = host.wait_end(1);
        assert_eq!(end["stop_reason"], "interrupted");
        assert!(end["error"].as_str().unwrap().contains(reason), "{end}");
        host.wait_shown(reason);
        assert_eq!(host.statuses(), ["working", "error"], "{reason}");
        assert_eq!(accepted.exists(), waiting_ends, "{reason}");
        let mut expected = vec!["session", "prompt", "exit", "end"];
        if waiting_ends {
            expected.extend(["prompt", "end"]);
            let undelivered = format!(
                "the message was not delivered: {}",
                end["error"].as_str().unwrap()
            );
            assert_eq!(host.wait_end(2)["error"], undelivered);
        }
        expected.push("exit");
        assert_eq!(host.types(), expected, "{reason}");
        assert_eq!(prompts(&host.log).len(), 1);
    }
}

#[test]
fn an_agent_that_only_resumes_sessions_goes_on_without_a_replay() {
    let host = cut(&hold());
    let resumes = json!({ "protocolVersion": 1,
                          "agentCapabilities": { "sessionCapabilities": { "resume": {} } } });
    host.save(&json!({ "initialize": [["result", resumes]], "session/resume": [["result", {}]] }));
    let host = host.reopen(&["--continue", CONTINUATION]);
    assert_eq!(host.wait_end(2)["answer"], CONTINUATION);
    let params = &host.wait_method("session/resume")["params"];
    assert_eq!(params["sessionId"], "s1");
    let loads = |message: &Value| message["method"] == "session/load";
    assert!(!lines(&host.log).iter().any(loads));
    assert_eq!(host.record()[3]["loaded"], true);
}

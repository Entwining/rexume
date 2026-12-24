//! What a worker's integration asks its user while a turn runs, from the `permission` and
//! `permission_end` lines it appends to the record Rexume keeps of the conversation. Codex's and
//! Pi's own records hold no such lines.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `src/store/schema.sql` describes the keys, at `blocked_episode.input_request`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputRequest {
    #[serde(rename = "type", default)]
    pub interaction: Interaction,
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answerable: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<RequestOption>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interaction {
    #[default]
    Permission,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestOption {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// `src/store/schema.sql` describes the keys, at `blocked_episode.input_response`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputResponse {
    pub outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<Source>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Selected,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Owner,
    Pane,
    Cancel,
    Agent,
}

/// How request `id` ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub id: String,
    pub response: InputResponse,
}

/// The lines read so far, folded: the request that still waits, and how each earlier one ended.
#[derive(Default)]
pub struct InputRequests {
    pub pending: Option<InputRequest>,
    /// The process that presented a request of the latest turn ended without a response, so nobody
    /// can answer it any more, and the turn did not get past it.
    pub left_unanswered: bool,
    pub resolutions: Vec<Resolution>,
}

impl InputRequests {
    pub fn stopped_turn(&self) -> bool {
        self.pending.is_some() || self.left_unanswered
    }

    /// `turn_ended`: the runtime's parser found that `record` ends a turn or starts another.
    pub fn feed(&mut self, record: &Value, turn_ended: bool) {
        if turn_ended {
            self.pending = None;
            self.left_unanswered = false;
        }
        let text = |key: &str| record.get(key).and_then(Value::as_str);
        match text("event").or_else(|| text("type")) {
            Some("permission") => {
                self.pending = InputRequest::deserialize(record)
                    .inspect_err(|e| log::warn!("a permission request was not understood: {e}"))
                    .ok();
            }
            Some("permission_end") => {
                let Some(id) = text("id") else { return };
                self.pending.take_if(|request| request.id == id);
                // An integration that cannot know who answered records no outcome.
                if record.get("outcome").is_none() {
                    return;
                }
                match InputResponse::deserialize(record) {
                    Ok(response) => self.resolutions.push(Resolution {
                        id: id.to_owned(),
                        response,
                    }),
                    Err(e) => log::warn!("the end of permission request {id}: {e}"),
                }
            }
            Some("session") => self.left_unanswered |= self.pending.take().is_some(),
            // Whether the turn a signal cut off goes on depends on what it waited for.
            Some("exit") if text("reason") != Some("signal") => self.pending = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use serde_json::json;

    use super::*;
    use crate::runtime::tests::{answer_lines, transcript};
    use crate::runtime::{Runtime, Taken, Tracker};

    fn asked(id: &str) -> Value {
        json!({ "event": "permission", "type": "permission", "id": id, "title": "Run a command" })
    }

    fn fold(records: &[Value]) -> InputRequests {
        let mut requests = InputRequests::default();
        for record in records {
            requests.feed(record, false);
        }
        requests
    }

    fn pending(requests: &InputRequests) -> Option<&str> {
        requests.pending.as_ref().map(|r| r.id.as_str())
    }

    #[test]
    fn a_request_keeps_the_keys_its_line_gave() -> anyhow::Result<()> {
        let request = json!({
            "type": "permission", "id": "a", "title": "Run a command", "kind": "execute",
            "input_preview": "cargo test", "truncated": true, "answerable": false,
            "options": [{ "id": "o1", "name": "Allow once", "kind": "allow_once" }],
        });
        let mut line = request.clone();
        line["turn"] = json!("7");
        let read = fold(&[line]).pending;
        assert_eq!(serde_json::to_value(read)?, request);
        Ok(())
    }

    #[test]
    fn a_request_waits_until_its_end_its_turn_s_a_new_session_or_an_exit() {
        let end = |id: &str| json!({ "event": "permission_end", "id": id });
        let exit = |reason: &str| json!({ "type": "exit", "reason": reason });
        for (line, waits) in [
            (end("a"), None),
            (end("b"), Some("a")),
            (json!({ "event": "session" }), None),
            (exit("quit"), None),
            (exit("signal"), Some("a")),
            (asked("b"), Some("b")),
            (json!({ "event": "permission", "id": "b" }), None),
            (json!({ "event": "prompt" }), Some("a")),
        ] {
            assert_eq!(pending(&fold(&[asked("a"), line.clone()])), waits, "{line}");
        }
        let mut requests = fold(&[asked("a")]);
        requests.feed(&json!({ "event": "stop" }), true);
        assert_eq!(pending(&requests), None);
    }

    #[test]
    fn a_request_a_new_session_found_unanswered_holds_its_turn_until_that_ends() {
        let session = || json!({ "event": "session" });
        let ended = json!({ "event": "permission_end", "id": "a" });
        assert!(!fold(&[asked("a"), ended.clone(), session()]).left_unanswered);
        // An end the old process still managed to write says nothing about the turn it was in.
        let mut requests = fold(&[asked("a"), session(), session(), ended]);
        assert!(requests.left_unanswered);
        requests.feed(&json!({ "event": "prompt" }), true);
        assert!(!requests.left_unanswered);
    }

    #[test]
    fn each_outcome_is_kept_and_an_end_without_one_leaves_none() {
        let requests = fold(&[
            asked("a"),
            json!({ "event": "permission_end", "id": "a", "outcome": "selected", "option": "o1",
                    "by": "pane" }),
            asked("b"),
            json!({ "event": "permission_end", "id": "b" }),
            asked("c"),
            json!({ "event": "permission_end", "id": "c", "outcome": "cancelled" }),
        ]);
        let resolved = |id: &str, outcome, option: Option<&str>, by| Resolution {
            id: id.into(),
            response: InputResponse {
                outcome,
                option: option.map(Into::into),
                by,
            },
        };
        assert_eq!(
            requests.resolutions,
            [
                resolved("a", Outcome::Selected, Some("o1"), Some(Source::Pane)),
                resolved("c", Outcome::Cancelled, None, None),
            ]
        );
    }

    #[test]
    fn a_request_written_after_its_turn_ended_does_not_hold_the_next_turn() -> anyhow::Result<()> {
        let stop = json!({ "event": "stop", "prompt_id": "p1", "id": "m", "answer": "Done." });
        for (runtime, key, turns, same_turn, answer) in [
            (
                Runtime::Claude,
                "event",
                ["p1", "p2"].map(|id| json!({ "event": "prompt", "prompt_id": id })),
                json!({ "event": "prompt", "prompt_id": "p2" }),
                vec![stop],
            ),
            (
                Runtime::Omp,
                "event",
                [json!({ "event": "start" }), json!({ "event": "start" })],
                json!({ "event": "start" }),
                answer_lines(Runtime::Omp, "m", "Done."),
            ),
            (
                Runtime::OpenCode,
                "type",
                ["u1", "u2"].map(|id| json!({ "type": "user", "id": id })),
                json!({ "type": "user", "id": "u3" }),
                answer_lines(Runtime::OpenCode, "m", "Done."),
            ),
            (
                Runtime::Acp,
                "type",
                [7, 8].map(|turn| json!({ "type": "prompt", "turn": turn })),
                json!({ "type": "prompt", "turn": 9, "tokens": ["[rexume i/b]"] }),
                answer_lines(Runtime::Acp, "", "Done."),
            ),
        ] {
            let [first, second] = turns.map(|turn| turn.to_string());
            let answer = answer.iter().map(Value::to_string).collect::<Vec<_>>();
            let asked = |id: &str| {
                json!({ key: "permission", "id": id, "title": "Run a command" }).to_string()
            };
            let (late, live) = (asked("late"), asked("live"));
            let mut lines = vec![first.as_str()];
            lines.extend(answer.iter().map(String::as_str));
            lines.extend([late.as_str(), &second]);
            let mut file = transcript(&lines);
            let mut tracker = Tracker::new(runtime, file.path(), 0, Taken::default(), None);
            tracker.update()?;
            assert!(!tracker.stopped_at_request(), "{runtime}");
            // Input the running turn takes in, or a continuation, starts no other turn.
            writeln!(file, "{live}\n{same_turn}")?;
            tracker.update()?;
            let pending = tracker.pending_request().map(|r| r.id.as_str());
            assert_eq!(pending, Some("live"), "{runtime}");
        }
        Ok(())
    }

    #[test]
    fn a_tracker_reads_requests_beside_the_turns_of_each_record_rexume_keeps() -> anyhow::Result<()>
    {
        let stop = json!({ "event": "stop", "prompt_id": "p", "id": "m", "answer": "Done." });
        for (runtime, key, start, answer) in [
            (
                Runtime::Claude,
                "event",
                json!({ "event": "prompt", "prompt_id": "p" }),
                vec![stop],
            ),
            (
                Runtime::Omp,
                "event",
                json!({ "event": "start" }),
                answer_lines(Runtime::Omp, "m", "Done."),
            ),
            (
                Runtime::OpenCode,
                "type",
                json!({ "type": "user", "id": "u" }),
                answer_lines(Runtime::OpenCode, "m", "Done."),
            ),
        ] {
            let lines = [
                start,
                json!({ key: "permission", "id": "a", "title": "Run a command" }),
                json!({ key: "permission_end", "id": "a", "outcome": "cancelled" }),
                json!({ key: "permission", "id": "b", "title": "Run another" }),
            ]
            .map(|line| line.to_string());
            let mut file = transcript(&lines.each_ref().map(String::as_str));
            let mut tracker = Tracker::new(runtime, file.path(), 0, Taken::default(), None);
            tracker.update()?;
            assert_eq!(
                tracker.pending_request().map(|r| r.id.as_str()),
                Some("b"),
                "{runtime}"
            );
            assert!(tracker.chosen().is_none(), "{runtime}");
            for line in answer {
                writeln!(file, "{line}")?;
            }
            tracker.update()?;
            assert_eq!(tracker.pending_request(), None, "{runtime}");
            assert!(tracker.chosen().is_some(), "{runtime}");
            assert_eq!(tracker.resolutions().len(), 1, "{runtime}");
            tracker.resolutions_saved();
            tracker.update()?;
            assert!(tracker.resolutions().is_empty(), "{runtime}");
        }
        Ok(())
    }
}

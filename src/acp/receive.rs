use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;

use super::answer::Answer;
use super::terminal::Style;
use super::{Host, Request, protocol};

impl Host<'_> {
    pub(super) fn receive(&mut self, message: &Value) -> Result<()> {
        let params = message.get("params").unwrap_or(&Value::Null);
        match (message["method"].as_str(), message.get("id")) {
            (Some("session/request_permission"), Some(id)) => self.ask(id, params),
            (Some(method), Some(id)) => {
                let error = format!("Rexume does not support {method}");
                let failure = protocol::failure(id, protocol::METHOD_NOT_FOUND, &error);
                self.agent.send(&failure, &self.queue)
            }
            (Some("session/update"), None) => {
                if params["sessionId"].as_str() == self.session.id.as_deref() {
                    self.update(&params["update"]);
                }
                Ok(())
            }
            (Some("$/cancel_request"), None) => self.withdraw(&params["requestId"]),
            (Some(protocol::NOT_STARTED), None) => {
                let error = params["error"].as_str().unwrap_or("");
                bail!("failed to start `{}`: {error}", self.session.argv[0])
            }
            (None, Some(id)) => {
                let awaited = self.awaited.take_if(|(sent, _)| id.as_u64() == Some(*sent));
                match awaited {
                    Some((_, request)) => self.answered(request, message),
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    fn update(&mut self, update: &Value) {
        // A replayed tool call is no part of what a request may refer to.
        let (answer, asked) = match &mut self.awaited {
            Some((_, Request::Prompt(turn))) => (&mut turn.answer, Some(&mut turn.asked)),
            Some((_, Request::OpenSession(history))) => (history, None),
            _ => return,
        };
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                let text = update["content"]["text"].as_str().unwrap_or("");
                if answer.chunk(update["messageId"].as_str(), text) {
                    self.terminal.end_stream();
                }
                self.terminal.stream(text);
            }
            Some(kind @ ("tool_call" | "tool_call_update" | "plan")) => {
                answer.tool();
                if let Some(asked) = asked {
                    asked.tool(kind, update);
                }
                self.terminal.end_stream();
                if kind == "tool_call" {
                    let title = update["title"].as_str().unwrap_or("");
                    self.terminal.row(Style::Dim, &format!("* {title}"));
                }
            }
            Some("user_message_chunk") if asked.is_none() => {
                answer.tool();
                self.terminal.end_stream();
                let text = update["content"]["text"].as_str().unwrap_or("");
                self.terminal.print(Style::Bold, &format!("> {text}"));
            }
            _ => {}
        }
    }

    fn answered(&mut self, request: Request, response: &Value) -> Result<()> {
        let error = response.get("error").filter(|error| !error.is_null());
        match request {
            Request::Initialize => {
                self.refused("start", error)?;
                let result = &response["result"];
                let version = &result["protocolVersion"];
                ensure!(
                    version.as_u64() == Some(protocol::VERSION),
                    "the agent speaks version {version} of the Agent Client Protocol; Rexume speaks \
                     version {}",
                    protocol::VERSION
                );
                self.info = result["agentInfo"].clone();
                self.sign_ins = result["authMethods"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|method| method["name"].as_str())
                    .map(str::to_owned)
                    .collect();
                let opening = protocol::opening(&result["agentCapabilities"]);
                self.session.resumable = opening.is_some();
                let cwd = &self.session.cwd;
                let Some(id) = &self.session.id else {
                    let params = protocol::new_session(cwd);
                    return self.request(Request::NewSession, "session/new", &params);
                };
                let params = protocol::open_session(id, cwd);
                let Some(method) = opening else {
                    return self.lost("the agent cannot reopen its sessions any more");
                };
                self.request(Request::OpenSession(Answer::default()), method, &params)
            }
            Request::NewSession => {
                self.refused("start a session", error)?;
                let id = response["result"]["sessionId"]
                    .as_str()
                    .context("the agent started a session without an ID")?;
                self.session.id = Some(id.to_owned());
                self.begin(false)
            }
            Request::OpenSession(_) => {
                self.terminal.end_stream();
                match self.refused("reopen its session", error) {
                    Err(e)
                        if error
                            .is_some_and(|e| e["code"] != protocol::AUTHENTICATION_REQUIRED) =>
                    {
                        self.lost(&e.to_string())
                    }
                    opened => opened.and_then(|()| self.begin(true)),
                }
            }
            Request::Prompt(turn) => {
                match error {
                    Some(error) => {
                        let error = protocol::error_text(error);
                        self.finish(*turn, "error", Some(&error))?;
                    }
                    None => {
                        let reason = response["result"]["stopReason"].as_str().unwrap_or("");
                        self.finish(*turn, reason, None)?;
                    }
                }
                self.take_prompt()
            }
        }
    }

    /// Stops the host because no later one can reopen the conversation either.
    fn lost(&mut self, why: &str) -> Result<()> {
        self.session.fail_waiting(why)?;
        bail!("{why}")
    }

    fn refused(&self, what: &str, error: Option<&Value>) -> Result<()> {
        let Some(error) = error else {
            return Ok(());
        };
        let text = protocol::error_text(error);
        if error["code"] == protocol::AUTHENTICATION_REQUIRED {
            bail!(
                "the agent needs you to sign in with its own program first ({}): {text}",
                self.sign_ins.join(", ")
            );
        }
        bail!("the agent failed to {what}: {text}")
    }
}

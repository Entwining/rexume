use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;

use super::terminal::Style;
use super::{Host, Request, protocol};

impl Host<'_> {
    pub(super) fn receive(&mut self, message: &Value) -> Result<()> {
        let params = message.get("params").unwrap_or(&Value::Null);
        match (message["method"].as_str(), message.get("id")) {
            (Some("session/request_permission"), Some(id)) => {
                self.terminal.end_stream();
                let title = params["toolCall"]["title"]
                    .as_str()
                    .unwrap_or("a tool call");
                self.terminal.row(
                    Style::Dim,
                    &format!("Refused, as Rexume cannot ask: {title}"),
                );
                let refusal = protocol::refusal(params);
                self.agent
                    .send(&protocol::response(id, &refusal), &self.queue)
            }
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
        let Some((_, Request::Prompt(turn))) = &mut self.awaited else {
            return;
        };
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                let text = update["content"]["text"].as_str().unwrap_or("");
                if turn.answer.chunk(update["messageId"].as_str(), text) {
                    self.terminal.end_stream();
                }
                self.terminal.stream(text);
            }
            Some(kind @ ("tool_call" | "tool_call_update" | "plan")) => {
                turn.answer.tool();
                self.terminal.end_stream();
                if kind == "tool_call" {
                    let title = update["title"].as_str().unwrap_or("");
                    self.terminal.row(Style::Dim, &format!("* {title}"));
                }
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
                let params = protocol::new_session(&self.session.cwd);
                self.request(Request::NewSession, "session/new", &params)
            }
            Request::NewSession => {
                self.refused("start a session", error)?;
                let id = response["result"]["sessionId"]
                    .as_str()
                    .context("the agent started a session without an ID")?;
                self.begin(id.to_owned())
            }
            Request::Prompt(turn) => {
                match error {
                    Some(error) => {
                        let error = protocol::error_text(error);
                        self.finish(&turn, "error", Some(&error))?;
                    }
                    None => {
                        let reason = response["result"]["stopReason"].as_str().unwrap_or("");
                        self.finish(&turn, reason, None)?;
                    }
                }
                self.take_prompt()
            }
        }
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

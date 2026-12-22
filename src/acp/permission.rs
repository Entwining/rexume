use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};

use crate::runtime::control::Claimed;
use crate::runtime::{InputRequest, Interaction, RequestOption};
use crate::store::new_id;

const TITLE_LIMIT: usize = 256;
const PREVIEW_LIMIT: usize = 4096;
const OPTION_LIMIT: usize = 128;
const OPTIONS_LIMIT: usize = 16;

#[derive(Default)]
pub struct Asked {
    /// What the agent said of each tool call, by its ID, since a request may name only that.
    tools: HashMap<String, Value>,
    /// Unanswered. The first is the one presented, once `presented` is set.
    pub waiting: VecDeque<Permission>,
    pub presented: bool,
    /// Answers whose message the agent may not have been given whole yet.
    pub answered: Vec<(String, Claimed)>,
}

pub struct Permission {
    /// The agent's own ID of its request.
    pub wire_id: Value,
    pub request: InputRequest,
    /// The ID and name of each, uncut.
    pub options: Vec<(String, String)>,
}

impl Asked {
    /// Keeps what an update says of a tool call. An agent may use the ID of an earlier call again.
    pub fn tool(&mut self, kind: &str, update: &Value) {
        if kind == "tool_call"
            && let Some(id) = update["toolCallId"].as_str()
        {
            self.tools.remove(id);
        }
        self.complete(update);
    }

    /// The tool call with what earlier messages said of it.
    fn complete(&mut self, call: &Value) -> Value {
        let id = call["toolCallId"].as_str();
        let mut whole = id
            .and_then(|id| self.tools.remove(id))
            .unwrap_or_else(|| json!({}));
        for key in ["title", "kind", "rawInput"] {
            if let Some(value) = call.get(key).filter(|value| !value.is_null()) {
                whole[key] = value.clone();
            }
        }
        if let Some(content) = call["content"].as_array() {
            whole["content"] = shown(content).into();
        }
        if let Some(id) = id {
            self.tools.insert(id.to_owned(), whole.clone());
        }
        whole
    }

    pub fn add(&mut self, wire_id: &Value, params: &Value) {
        let call = self.complete(&params["toolCall"]);
        let options: Vec<&Value> = params["options"].as_array().into_iter().flatten().collect();
        let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
        let recorded: Vec<RequestOption> = options
            .iter()
            .map(|option| RequestOption {
                id: text(&option["optionId"]),
                name: text(&option["name"]),
                kind: option["kind"].as_str().map(str::to_owned),
            })
            .collect();
        let fits = recorded.len() <= OPTIONS_LIMIT
            && recorded
                .iter()
                .all(|o| o.id.len() <= OPTION_LIMIT && o.name.len() <= OPTION_LIMIT);
        let input = input(&call);
        let preview = input.as_deref().map(|input| cut(input, PREVIEW_LIMIT));
        let request = InputRequest {
            interaction: Interaction::Permission,
            id: new_id(),
            title: cut(call["title"].as_str().unwrap_or("a tool call"), TITLE_LIMIT).to_owned(),
            kind: call["kind"].as_str().map(str::to_owned),
            input_preview: preview.map(str::to_owned),
            truncated: (preview != input.as_deref()).then_some(true),
            answerable: (!fits).then_some(false),
            options: if fits { recorded } else { Vec::new() },
        };
        self.waiting.push_back(Permission {
            wire_id: wire_id.clone(),
            request,
            options: options
                .iter()
                .map(|option| (text(&option["optionId"]), text(&option["name"])))
                .collect(),
        });
    }

    pub fn presented(&self) -> Option<&Permission> {
        self.waiting.front().filter(|_| self.presented)
    }

    pub fn take(&mut self, at: usize) -> Option<Permission> {
        if at == 0 {
            self.presented = false;
        }
        self.waiting.remove(at)
    }
}

/// What the tool will do: a shell command as it is, anything else as JSON. Some agents, such as
/// Gemini CLI, give no input and describe the call in its content.
fn input(call: &Value) -> Option<String> {
    let Some(input) = call.get("rawInput") else {
        return call["content"].as_str().map(str::to_owned);
    };
    let command = input["command"]
        .as_str()
        .filter(|_| call["kind"] == "execute");
    Some(command.map_or_else(|| input.to_string(), str::to_owned))
}

/// A tool call's content as JSON, no longer than shows that the preview cuts it, since it can be the
/// tool's output.
fn shown(content: &[Value]) -> Option<String> {
    let mut content = content.to_vec();
    for item in &mut content {
        if let (Some(old), Some(new)) = (item["oldText"].as_str(), item["newText"].as_str()) {
            let (old, new) = changed(old, new);
            (item["oldText"], item["newText"]) = (old.into(), new.into());
        }
    }
    let text = Value::from(content).to_string();
    (text != "[]").then(|| cut(&text, PREVIEW_LIMIT + char::MAX.len_utf8()).to_owned())
}

/// Two texts without the lines they share at their start and end. A diff can hold a whole file twice,
/// of which the preview would show only the start.
fn changed<'a>(old: &'a str, new: &'a str) -> (&'a str, &'a str) {
    let lines = |text: &'a str| text.split_inclusive('\n');
    let start: usize = lines(old)
        .zip(lines(new))
        .take_while(|(old, new)| old == new)
        .map(|(line, _)| line.len())
        .sum();
    let (old, new) = (&old[start..], &new[start..]);
    let end: usize = lines(old)
        .rev()
        .zip(lines(new).rev())
        .take_while(|(old, new)| old == new)
        .map(|(line, _)| line.len())
        .sum();
    (&old[..old.len() - end], &new[..new.len() - end])
}

fn cut(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

#[cfg(test)]
mod tests;

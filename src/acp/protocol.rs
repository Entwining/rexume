//! The messages of the Agent Client Protocol, version 1, that the host sends. Rexume writes them by
//! hand: it needs about ten shapes, and reads an agent's messages without requiring the fields it
//! does not use.

use serde_json::{Value, json};

pub const VERSION: u64 = 1;

/// Rexume's own message, from the process that would have become the agent.
pub const NOT_STARTED: &str = "_rexume/not_started";

pub const METHOD_NOT_FOUND: i64 = -32601;
pub const AUTHENTICATION_REQUIRED: i64 = -32000;

pub fn request(id: u64, method: &str, params: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

pub fn response(id: &Value, result: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

pub fn not_started(error: &str) -> Value {
    json!({ "jsonrpc": "2.0", "method": NOT_STARTED, "params": { "error": error } })
}

pub fn initialize() -> Value {
    json!({
        "protocolVersion": VERSION,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
        "clientInfo": {
            "name": "rexume",
            "title": "Rexume",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

pub fn new_session(cwd: &str) -> Value {
    json!({ "cwd": cwd, "mcpServers": [] })
}

pub fn open_session(id: &str, cwd: &str) -> Value {
    json!({ "sessionId": id, "cwd": cwd, "mcpServers": [] })
}

/// The method that opens an earlier session, by the agent's `agentCapabilities`. `session/load`
/// first, since it also replays the conversation, which the pane then shows.
pub fn opening(capabilities: &Value) -> Option<&'static str> {
    if capabilities["loadSession"] == true {
        Some("session/load")
    } else if capabilities["sessionCapabilities"]["resume"].is_object() {
        Some("session/resume")
    } else {
        None
    }
}

pub fn prompt(session: &str, text: &str) -> Value {
    json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] })
}

pub fn cancel(session: &str) -> Value {
    json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": session } })
}

/// Answers a permission request with one of its options, or without one as cancelled.
pub fn permission(option: Option<&str>) -> Value {
    json!({ "outcome": match option {
        Some(id) => json!({ "outcome": "selected", "optionId": id }),
        None => json!({ "outcome": "cancelled" }),
    } })
}

/// `data` often holds the only useful part of an error whose message is "Internal error".
pub fn error_text(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("unknown error");
    match error.get("data") {
        None | Some(Value::Null) => message.to_owned(),
        Some(Value::String(data)) => format!("{message}: {data}"),
        Some(data) => format!("{message}: {data}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_opened_with_what_the_agent_declares() {
        let both = json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } });
        assert_eq!(opening(&both), Some("session/load"));
        let resume = json!({ "loadSession": false, "sessionCapabilities": { "resume": {} } });
        assert_eq!(opening(&resume), Some("session/resume"));
        for neither in [
            json!({ "sessionCapabilities": { "resume": null } }),
            Value::Null,
        ] {
            assert_eq!(opening(&neither), None);
        }
    }
}

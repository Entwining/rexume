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

pub fn prompt(session: &str, text: &str) -> Value {
    json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] })
}

/// Refuses one permission request. Only an option that refuses this one call is chosen: one that
/// refuses such calls from now on would outlast the request. The other answer version 1 has is that
/// the turn was cancelled, after which an agent may stop the turn.
pub fn refusal(params: &Value) -> Value {
    let option = params
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|option| option["kind"] == "reject_once")
        .and_then(|option| option.get("optionId"));
    match option {
        Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    }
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
    fn a_permission_request_is_refused_once_or_cancelled_and_never_allowed() {
        let option = |id: &str, kind: &str| json!({ "optionId": id, "name": id, "kind": kind });
        let refused = |options: &[Value]| refusal(&json!({ "options": options }))["outcome"].take();
        assert_eq!(
            refused(&[
                option("a", "allow_once"),
                option("b", "reject_always"),
                option("c", "reject_once"),
            ]),
            json!({ "outcome": "selected", "optionId": "c" })
        );
        for options in [
            &[option("a", "allow_once"), option("b", "reject_always")][..],
            &[],
        ] {
            assert_eq!(refused(options), json!({ "outcome": "cancelled" }));
        }
    }
}

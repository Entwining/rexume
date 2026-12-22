use super::*;

fn asked(updates: &[(&str, Value)], params: &Value) -> InputRequest {
    let mut asked = Asked::default();
    for (kind, update) in updates {
        asked.tool(kind, update);
    }
    asked.add(&json!(0), params);
    asked.waiting.remove(0).unwrap().request
}

fn call(id: &str) -> Value {
    json!({ "toolCall": { "toolCallId": id }, "options": [] })
}

#[test]
fn a_request_shows_what_the_tool_will_do() {
    let option = json!({ "optionId": "once", "name": "Allow once", "kind": "allow_once" });
    for (call, shown) in [
        (
            json!({ "toolCallId": "t", "title": "echo hi", "kind": "execute",
                    "rawInput": { "command": "echo hi", "description": "Greets" } }),
            json!({ "title": "echo hi", "kind": "execute", "input_preview": "echo hi" }),
        ),
        // An editor's `command` says little of what it does.
        (
            json!({ "toolCallId": "t", "title": "Edit", "kind": "edit",
                    "rawInput": { "command": "create", "path": "a" } }),
            json!({ "title": "Edit", "kind": "edit",
                    "input_preview": r#"{"command":"create","path":"a"}"# }),
        ),
        (
            json!({ "toolCallId": "t", "title": null, "rawInput": null }),
            json!({ "title": "a tool call" }),
        ),
    ] {
        let request = asked(&[], &json!({ "toolCall": call, "options": [option] }));
        let mut shown = shown;
        shown["type"] = "permission".into();
        shown["id"] = request.id.clone().into();
        shown["options"] = json!([{ "id": "once", "name": "Allow once", "kind": "allow_once" }]);
        assert_eq!(serde_json::to_value(request).unwrap(), shown);
    }
}

#[test]
fn a_request_that_only_names_its_tool_call_shows_what_updates_said_of_it() {
    let started = |command: &str| {
        json!({ "toolCallId": "t", "title": "Shell", "kind": "execute",
                "rawInput": { "command": command } })
    };
    let updates = [
        ("tool_call", started("make")),
        (
            "tool_call_update",
            json!({ "toolCallId": "t", "title": "Shell: make", "rawInput": null }),
        ),
        ("tool_call", json!({ "toolCallId": "u", "title": "Read" })),
    ];
    let request = asked(&updates, &call("t"));
    assert_eq!(
        (request.title.as_str(), request.input_preview.as_deref()),
        ("Shell: make", Some("make"))
    );
    // The same ID names another call now.
    let again = [
        ("tool_call", started("make")),
        ("tool_call", json!({ "toolCallId": "t", "title": "Write" })),
    ];
    assert_eq!(asked(&again, &call("t")).input_preview, None);
}

/// As Gemini CLI asks for an edit: the whole file before and after, and no input.
#[test]
fn a_request_without_input_shows_the_lines_its_diff_changes() {
    let file = |line: &str| format!("{}{line}{}", "same\n".repeat(2000), "rest\n".repeat(2000));
    let content = |old: &str, new: &str| {
        json!([
            { "type": "diff", "path": "/w/a.txt", "oldText": old, "newText": new,
              "_meta": { "kind": "modify" } },
            { "type": "content", "content": { "type": "text", "text": "Renames it." } }
        ])
    };
    let edit = |id: &str, content: &Value| {
        json!({ "toolCallId": id, "status": "pending", "title": "a.txt: one => two",
                "kind": "edit", "content": content, "locations": [{ "path": "/w/a.txt" }] })
    };
    let whole = edit("t", &content(&file("one\n"), &file("two\n")));
    let shown = content("one\n", "two\n").to_string();
    let request = asked(&[], &json!({ "toolCall": whole, "options": [] }));
    assert_eq!(request.input_preview.as_ref(), Some(&shown));
    assert_eq!(request.truncated, None);
    let done = json!({ "toolCallId": "t", "status": "in_progress" });
    let updates = [("tool_call", whole), ("tool_call_update", done)];
    assert_eq!(asked(&updates, &call("t")).input_preview, Some(shown));

    let new = "x".repeat(2 * PREVIEW_LIMIT);
    let mut remembered = Asked::default();
    remembered.tool("tool_call", &edit("t", &content("", &new)));
    assert!(remembered.tools["t"].to_string().len() < PREVIEW_LIMIT + 200);
    remembered.add(&json!(0), &call("t"));
    let request = &remembered.waiting[0].request;
    assert_eq!(request.input_preview.as_ref().unwrap().len(), PREVIEW_LIMIT);
    assert_eq!(request.truncated, Some(true));
    // Gemini CLI's shell command is only in the title.
    let request = asked(
        &[],
        &json!({ "toolCall": edit("t", &json!([])), "options": [] }),
    );
    assert_eq!(request.input_preview, None);
}

#[test]
fn lines_that_stay_are_left_out_of_a_diff() {
    for (old, new, changes) in [
        ("a\nb\nc\n", "a\nB\nc\n", ("b\n", "B\n")),
        ("a\nc\n", "a\nb\nc\n", ("", "b\n")),
        ("a\na\n", "a\n", ("a\n", "")),
        ("", "a\n", ("", "a\n")),
        ("a", "a\n", ("a", "a\n")),
        ("same\n", "same\n", ("", "")),
    ] {
        assert_eq!(changed(old, new), changes, "{old:?} {new:?}");
    }
}

#[test]
fn what_is_too_long_is_cut_or_left_to_the_person() {
    let long = "\u{4e2d}".repeat(2000);
    let params = |options: Value| {
        json!({ "toolCall": { "toolCallId": "t", "title": long, "kind": "execute",
                              "rawInput": { "command": long } },
                "options": options })
    };
    let request = asked(&[], &params(json!([])));
    assert_eq!(request.title.len(), 255);
    assert_eq!(request.input_preview.unwrap().len(), 4095);
    assert_eq!(request.truncated, Some(true));
    let option = |id: &str, name: &str| json!({ "optionId": id, "name": name });
    let exact = "x".repeat(OPTION_LIMIT);
    let over = "x".repeat(OPTION_LIMIT + 1);
    for (options, answerable) in [
        (vec![option(&exact, &exact); OPTIONS_LIMIT], None),
        (vec![option("a", "A"); OPTIONS_LIMIT + 1], Some(false)),
        (vec![option("a", "A"), option(&over, "B")], Some(false)),
        (vec![option("a", "A"), option("b", &over)], Some(false)),
    ] {
        let request = asked(&[], &params(json!(options)));
        assert_eq!(request.answerable, answerable);
        assert_eq!(request.options.is_empty(), answerable.is_some());
    }
}

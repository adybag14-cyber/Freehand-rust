use super::*;

#[test]
fn streamed_items_override_empty_terminal_output_in_index_order() {
    let s = Sandbox::new();
    let tool = tool_call("printf parity", 2)["output"][0].clone();
    let thinking = json!({"type":"reasoning","id":"r","summary":[],"encrypted_content":"fixture"});
    let frames = [
        json!({"type":"response.output_item.done","output_index":1,"item":tool}),
        json!({"type":"response.output_item.done","output_index":0,"item":thinking}),
        json!({"type":"response.completed","response":{"status":"completed","output":[],"usage":{"input_tokens":9,"output_tokens":3}}}),
    ];
    let body = frames
        .iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>();
    let server = Mock::new(vec![
        (200, "text/event-stream", body),
        ok(response_answer("Finished")),
    ]);
    s.config("openai-responses", &server.base);
    let events = json_lines(&success(s.run(&[
        "--json",
        "--allow-command",
        "printf parity",
        "-p",
        "Read fixture",
    ])));
    let result = events.last().unwrap();
    assert_eq!(result["session"], events[0]["path"]);
    assert_eq!(result["usage"]["model_calls"], 2);
    assert_eq!(result["usage"]["tool_calls"], 1);
    let reqs = server.finish();
    let next = &reqs[1].1["input"];
    assert_eq!(next[1]["type"], "reasoning");
    assert_eq!(next[2]["type"], "function_call");
    assert!(next[3]["output"].as_str().unwrap().contains("parity"));
}

#[test]
fn filtered_response_discards_every_tool_and_is_not_retried() {
    let s = Sandbox::new();
    let mut response = tool_call("touch forbidden", 2);
    response["output"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"message","role":"assistant",
        "content":[{"type":"refusal","refusal":"Declined"}]}));
    let server = Mock::new(vec![ok(response)]);
    s.config("openai-responses", &server.base);
    let rows = json_lines(&success(s.run(&[
        "-p",
        "Example",
        "--json",
        "--allow-command",
        "touch forbidden",
    ])));
    assert_eq!(rows.last().unwrap()["status"], "stopped_refusal");
    assert!(!rows.iter().any(|v| v["type"] == "tool_start"));
    assert!(!s.cwd.join("forbidden").exists());
    assert_eq!(server.finish().len(), 1);
}

#[test]
fn idle_session_can_be_removed_with_its_trace() {
    let s = Sandbox::new();
    let server = Mock::new(vec![ok(response_answer("recorded"))]);
    s.config("openai-responses", &server.base);
    let rows = json_lines(&success(s.run(&["-p", "save", "--json"])));
    let id = rows[0]["id"].as_str().unwrap();
    assert!(
        s.home
            .join("trace")
            .join(id)
            .join("requests.jsonl")
            .is_file()
    );
    assert!(success(s.run(&["sessions", "rm", id, "--yes"])).contains("Deleted"));
    assert!(!s.home.join("sessions").join(id).exists());
    assert!(!s.home.join("trace").join(id).exists());
    server.finish();
}

use super::*;
fn receive(r: &mut BufReader<std::process::ChildStdout>) -> Value {
    let mut s = String::new();
    assert!(r.read_line(&mut s).unwrap() > 0, "ACP closed unexpectedly");
    serde_json::from_str(&s).unwrap()
}
#[test]
fn editor_client_sends_and_reloads_a_session() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![ok(response_answer("editor answer"))]);
    s.config("openai-responses", &mock.base);
    let mut child = s
        .cmd()
        .arg("acp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut post = |id: u64, method: &str, p: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":p})
        )
        .unwrap();
        input.flush().unwrap();
    };
    post(1, "initialize", json!({"protocolVersion":1}));
    assert_eq!(receive(&mut out)["result"]["protocolVersion"], 1);
    post(2, "session/new", json!({"cwd":s.cwd,"mcpServers":[]}));
    let sid = receive(&mut out)["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    post(
        3,
        "session/prompt",
        json!({"sessionId":sid,"prompt":[{"type":"resource","resource":{"uri":"file:///guide","text":"embedded fixture"}}]}),
    );
    let update = receive(&mut out);
    assert_eq!(
        update["params"]["update"]["content"]["text"],
        "editor answer"
    );
    assert_eq!(receive(&mut out)["result"]["stopReason"], "end_turn");
    post(
        4,
        "session/load",
        json!({"sessionId":sid,"cwd":s.cwd,"mcpServers":[]}),
    );
    let mut replayed = false;
    loop {
        let v = receive(&mut out);
        if v["id"] == 4 {
            assert!(v.get("result").is_some());
            break;
        }
        if v["params"]["update"]["content"]["text"] == "editor answer" {
            replayed = true
        }
    }
    assert!(replayed);
    drop(input);
    assert!(child.wait().unwrap().success());
    assert!(
        mock.finish()[0].1["input"]
            .to_string()
            .contains("embedded fixture")
    );
}
fn sse(events: Vec<Value>) -> HttpReply {
    (
        200,
        "text/event-stream",
        events
            .into_iter()
            .map(|v| format!("data: {v}\n\n"))
            .collect(),
    )
}
#[test]
fn chat_stream_reassembles_fragmented_tool_calls() {
    let s = Sandbox::new();
    let cmd = "printf streaming";
    let one = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"bash","arguments":"{\"command\":\"printf "}}]}}]});
    let two = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"streaming\",\"description\":\"Print\"}"}}]},"finish_reason":"tool_calls"}]});
    let reply = json!({"choices":[{"delta":{"content":"finished"},"finish_reason":"stop"}]});
    let mock = Mock::new(vec![sse(vec![one, two]), sse(vec![reply])]);
    s.config("openai-chat", &mock.base);
    let events = json_lines(&success(s.run(&[
        "--json",
        "-p",
        "test",
        "--allow-command",
        cmd,
    ])));
    assert_eq!(events.last().unwrap()["summary"], "finished");
    assert!(
        mock.finish()[1].1["messages"]
            .to_string()
            .contains("exit code 0")
    );
}
#[test]
fn anthropic_stream_replays_signed_thinking() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![sse(vec![
        json!({"type":"message_start","message":{"type":"message","role":"assistant","usage":{"input_tokens":22}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"A thought"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture-signed"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"hello"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"}),
    ])]);
    s.config("anthropic", &mock.base);
    let lines = json_lines(&success(s.run(&["-p", "hello", "--json"])));
    assert_eq!(lines.last().unwrap()["usage"]["input_tokens"], 22);
    let file = Path::new(lines[0]["path"].as_str().unwrap()).join("transcript.json");
    assert!(fs::read_to_string(file).unwrap().contains("fixture-signed"));
    mock.finish();
}

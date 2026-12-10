use super::*;

#[test]
fn approved_editor_command_can_use_its_scoped_mcp_binding() {
    editor_mcp_command(false);
}

#[test]
fn acp_forwards_allow_all_to_its_prompt_process() {
    editor_mcp_command(true);
}

fn editor_mcp_command(allow_all: bool) {
    let s = Sandbox::new();
    let endpoint = Mock::new(vec![
        ok(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}),
        ),
        (202, "application/json", String::new()),
        ok(
            json!({"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"scoped-ok"}]}}),
        ),
    ]);
    let exe = env!("CARGO_BIN_EXE_freehand").replace('\\', "/");
    let command = format!(
        "'{}' mcp call docs lookup '{{}}'",
        exe.replace('\'', "'\\''")
    );
    let model = Mock::new(vec![
        ok(tool_call(&command, 10)),
        ok(response_answer("complete")),
    ]);
    s.config("openai-responses", &model.base);
    let mut launch = s.cmd();
    if allow_all {
        launch.arg("--allow-all-commands");
    } else {
        launch.args(["--allow-command", &command]);
    }
    let mut child = launch
        .arg("acp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}})
    )
    .unwrap();
    receive(&mut out);
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":s.cwd,"mcpServers":[{"name":"docs","type":"http","url":endpoint.base,"headers":[]}]}})).unwrap();
    let id = receive(&mut out)["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":id,"prompt":[{"type":"text","text":"use the local fixture"}]}})).unwrap();
    loop {
        let v = receive(&mut out);
        if v["id"] == 3 {
            assert_eq!(v["result"]["stopReason"], "end_turn");
            break;
        }
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    assert!(
        model.finish()[1].1["input"]
            .to_string()
            .contains("scoped-ok")
    );
    assert_eq!(endpoint.finish().len(), 3);
}

#[test]
fn session_mcp_bindings_are_literal_and_do_not_write_secrets_to_disk() {
    let s = Sandbox::new();
    let cfg = s.home.join("config.json");
    fs::write(&cfg, "{}").unwrap();
    let mut child = s
        .cmd()
        .arg("acp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}})
    )
    .unwrap();
    assert_eq!(
        receive(&mut out)["result"]["agentCapabilities"]["mcpCapabilities"]["http"],
        true
    );
    let secret = "literal private test value";
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":s.cwd,"mcpServers":[{"type":"http","name":"docs","url":"http://127.0.0.1:1","headers":[{"name":"X-Test","value":secret}]}]}})).unwrap();
    let id = receive(&mut out)["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let record = fs::read_to_string(
        s.home
            .join("sessions")
            .join(&id)
            .join(".state/acp-mcp.json"),
    )
    .unwrap();
    assert!(record.contains("docs") && !record.contains(secret) && !record.contains("127.0.0.1"));
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":3,"method":"session/load","params":{"cwd":s.cwd,"sessionId":id,"mcpServers":[]}})).unwrap();
    assert!(receive(&mut out).get("result").is_some());
    drop(input);
    assert!(child.wait().unwrap().success());
}
#[test]
fn persistent_server_keeps_state_and_releases_it_on_removal() {
    let s = Sandbox::new();
    let bash = if cfg!(windows) {
        std::path::PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join("Git/bin/bash.exe")
    } else {
        "bash".into()
    };
    let script = r#"read -r line; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'; read -r notice; id=1; while read -r request; do id=$((id+1)); echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"structuredContent\":{\"count\":$id}}}"; done"#;
    success(s.run(&[
        "mcp",
        "add",
        "counter",
        "--persistent",
        "--",
        bash.to_str().unwrap(),
        "-c",
        script,
    ]));
    for n in [2, 3] {
        let result = success(s.run(&["mcp", "call", "counter", "count"]));
        assert_eq!(serde_json::from_str::<Value>(&result).unwrap()["count"], n);
    }
    success(s.run(&["mcp", "remove", "counter"]));
    let state = fs::read_dir(s.home.join("mcp"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("endpoint.json");
    let start = Instant::now();
    while state.exists() && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(40));
    }
    assert!(!state.exists(), "owned broker did not exit after removal");
}
#[test]
fn tool_free_compaction_archives_the_full_transcript() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![
        ok(response_answer("first")),
        ok(response_answer("a summary")),
        ok(response_answer("second")),
    ]);
    s.config("openai-responses", &mock.base);
    let p = s.home.join("config.json");
    let mut c: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    c["compaction"] = json!({"enabled":true,"threshold_tokens":120,"keep_recent_tokens":1});
    fs::write(&p, c.to_string()).unwrap();
    let task = "earlier detail ".repeat(350);
    success(s.run(&["-p", &task]));
    let out = json_lines(&success(s.run(&["-c", "-p", "next", "--json"])));
    let archive = out.iter().find(|v| v["type"] == "compaction").unwrap()["archive"]
        .as_str()
        .unwrap();
    assert!(
        fs::read_to_string(archive)
            .unwrap()
            .contains("earlier detail")
    );
    let seen = mock.finish();
    assert!(seen[1].1.get("tools").is_none());
    assert!(seen[2].1["input"].to_string().contains("a summary"));
}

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
            .contains("[exit 0,")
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

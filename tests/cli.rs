use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
#[path = "cli/features.rs"]
mod features;
#[path = "cli/parity.rs"]
mod parity;
#[path = "cli/protocols.rs"]
mod protocols;
#[path = "cli/surface.rs"]
mod surface;

struct Mock {
    base: String,
    worker: thread::JoinHandle<Vec<(String, Value)>>,
}
type HttpReply = (u16, &'static str, String);
fn ok(v: Value) -> HttpReply {
    (200, "application/json", v.to_string())
}
impl Mock {
    fn new(responses: Vec<HttpReply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let worker = thread::spawn(move || {
            let mut seen = vec![];
            for (status, mime, data) in responses {
                let start = Instant::now();
                let mut socket = loop {
                    if let Ok((s, _)) = listener.accept() {
                        break s;
                    }
                    assert!(
                        start.elapsed() < Duration::from_secs(15),
                        "expected a provider request"
                    );
                    thread::sleep(Duration::from_millis(10));
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut r = BufReader::new(&socket);
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        len = v.trim().parse().unwrap()
                    }
                }
                let mut buf = vec![0; len];
                r.read_exact(&mut buf).unwrap();
                seen.push((
                    first,
                    if len > 0 {
                        serde_json::from_slice(&buf).unwrap()
                    } else {
                        Value::Null
                    },
                ));
                write!(socket,"HTTP/1.1 {status} Response\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).unwrap();
            }
            seen
        });
        Self { base, worker }
    }
    fn finish(self) -> Vec<(String, Value)> {
        self.worker.join().unwrap()
    }
}
struct Sandbox {
    _tmp: TempDir,
    home: std::path::PathBuf,
    cwd: std::path::PathBuf,
}
impl Sandbox {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("state");
        let cwd = tmp.path().join("sample project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir(&cwd).unwrap();
        Self {
            _tmp: tmp,
            home,
            cwd,
        }
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_freehand"));
        c.current_dir(&self.cwd)
            .env("FREEHAND_HOME", &self.home)
            .env("NO_PROXY", "127.0.0.1")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY");
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }
    fn config(&self, p: &str, base: &str) {
        fs::write(self.home.join("config.json"),json!({"model":"fixture","provider":p,"api_base":base,"auth":"none","request_max_retries":0,"stream_max_retries":0,"max_turns":5}).to_string()).unwrap()
    }
}
fn success(o: Output) -> String {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}
fn response_answer(answer: &str) -> Value {
    json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":answer}]}],"usage":{"input_tokens":12,"output_tokens":3}})
}
fn tool_call(command: &str, timeout: u64) -> Value {
    json!({"status":"completed","output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"bash","arguments":json!({"command":command,"description":"Inspect project","timeout_s":timeout}).to_string()}]})
}
fn json_lines(s: &str) -> Vec<Value> {
    s.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn responses_tool_roundtrip_and_resume() {
    let s = Sandbox::new();
    let cmd = "printf 'working' > sample.txt; cat sample.txt";
    let mock = Mock::new(vec![
        ok(tool_call(cmd, 5)),
        ok(response_answer("created sample")),
        ok(response_answer("continued")),
    ]);
    s.config("openai-responses", &mock.base);
    let out = json_lines(&success(s.run(&[
        "-p",
        "make sample",
        "--allow-command",
        cmd,
        "--json",
    ])));
    assert_eq!(out.first().unwrap()["type"], "session");
    assert_eq!(out.last().unwrap()["summary"], "created sample");
    assert_eq!(out.last().unwrap()["usage"]["input_tokens"], 12);
    assert_eq!(
        fs::read_to_string(s.cwd.join("sample.txt")).unwrap(),
        "working"
    );
    assert_eq!(
        success(s.run(&["-c", "-p", "follow-up"])).trim(),
        "continued"
    );
    let seen = mock.finish();
    assert!(seen.iter().all(|(p, _)| p.contains("/v1/responses ")));
    assert_eq!(seen[0].1["tools"][0]["name"], "bash");
    assert!(
        seen[1].1["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["type"] == "function_call_output"
                && v["output"].as_str().unwrap().contains("working"))
    );
    assert!(seen[2].1.to_string().contains("created sample"));
    assert!(success(s.run(&["sessions", "--all"])).contains(out[0]["id"].as_str().unwrap()));
}
#[test]
fn chat_and_anthropic_return_native_tool_messages() {
    let cmd = "printf 'checked'";
    let args = json!({"command":cmd,"description":"Print fixture"});
    for provider in ["openai-chat", "anthropic"] {
        let s = Sandbox::new();
        let (call, answer, path) = if provider == "anthropic" {
            (
                json!({"type":"message","content":[{"type":"tool_use","id":"a","name":"bash","input":args}],"stop_reason":"tool_use"}),
                json!({"type":"message","content":[{"type":"text","text":"finished"}],"stop_reason":"end_turn"}),
                "/v1/messages ",
            )
        } else {
            (
                json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"a","type":"function","function":{"name":"bash","arguments":args.to_string()}}]}}]}),
                json!({"choices":[{"message":{"role":"assistant","content":"finished"},"finish_reason":"stop"}]}),
                "/v1/chat/completions ",
            )
        };
        let mock = Mock::new(vec![ok(call), ok(answer)]);
        s.config(provider, &mock.base);
        assert_eq!(
            success(s.run(&["-p", "test", "--allow-command", cmd])).trim(),
            "finished"
        );
        let seen = mock.finish();
        assert!(seen[0].0.contains(path));
        let content = seen[1].1["messages"].to_string();
        assert!(content.contains("checked") && content.contains("[exit 0,"));
        assert!(content.contains(if provider == "anthropic" {
            "tool_use_id"
        } else {
            "tool_call_id"
        }));
    }
}
#[test]
fn interrupted_sse_is_not_a_success() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![(
        200,
        "text/event-stream",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n".into(),
    )]);
    s.config("openai-responses", &mock.base);
    let out = s.run(&["-p", "test", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        json_lines(std::str::from_utf8(&out.stdout).unwrap())
            .last()
            .unwrap()["status"],
        "error"
    );
    mock.finish();
}
#[test]
fn sse_streams_text_then_finishes_with_one_result() {
    let s = Sandbox::new();
    let stream = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"type":"response.output_text.delta","delta":"hello"}),
        json!({"type":"response.completed","response":response_answer("hello")})
    );
    let mock = Mock::new(vec![(200, "text/event-stream", stream)]);
    s.config("openai-responses", &mock.base);
    let out = json_lines(&success(s.run(&["-p", "hi", "--json"])));
    assert_eq!(out.iter().filter(|v| v["type"] == "text").count(), 1);
    assert_eq!(out.last().unwrap()["summary"], "hello");
    mock.finish();
}
#[test]
fn tool_can_edit_context_and_rejected_edit_recovers() {
    let s = Sandbox::new();
    let cmd = r#"printf '%s' '{"items":[{"role":"user","content":"edited text"}]}' > "$FREEHAND_SESSION/transcript.json""#;
    let mock = Mock::new(vec![
        ok(tool_call(cmd, 5)),
        (
            422,
            "application/json",
            json!({"error":{"message":"fixture rejects edit"}}).to_string(),
        ),
        ok(response_answer("recovered")),
    ]);
    s.config("openai-responses", &mock.base);
    let out = json_lines(&success(s.run(&[
        "--allow-command",
        cmd,
        "-p",
        "original task",
        "--json",
    ])));
    assert!(out.iter().any(|v| v["type"] == "context_edit"));
    let seen = mock.finish();
    assert!(seen[1].1["input"].to_string().contains("edited text"));
    assert_eq!(seen[1].1["input"][0]["content"], "edited text");
    assert!(
        seen[2].1["input"][0]["content"]
            .to_string()
            .contains("original task")
    );
    assert!(
        seen[2].1["input"]
            .to_string()
            .contains("function_call_output")
    );
    assert_eq!(out.last().unwrap()["status"], "done");
}
#[test]
fn unapproved_commands_cannot_execute_in_headless_mode() {
    let s = Sandbox::new();
    let cmd = "touch unapproved";
    let mock = Mock::new(vec![ok(tool_call(cmd, 5)), ok(response_answer("done"))]);
    s.config("openai-responses", &mock.base);
    success(s.run(&["-p", "test", "--allow-command", "touch approved"]));
    assert!(!s.cwd.join("unapproved").exists());
    assert!(
        mock.finish()[1].1["input"]
            .to_string()
            .contains("not approved")
    );
}

#[test]
fn allow_all_runs_commands_but_still_applies_pre_bash_hooks() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![
        ok(tool_call("printf permitted > first", 5)),
        ok(tool_call("printf refused > blocked", 5)),
        ok(response_answer("done")),
    ]);
    s.config("openai-responses", &mock.base);
    let path = s.home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cfg["hooks"] =
        json!({"pre_bash": "if grep -q 'refused' ; then echo 'fixture refused' >&2; exit 1; fi"});
    fs::write(path, cfg.to_string()).unwrap();
    success(s.run(&["--allow-all-commands", "-p", "test"]));
    let wire = mock.finish();
    assert_eq!(fs::read(s.cwd.join("first")).unwrap(), b"permitted");
    assert!(!s.cwd.join("blocked").exists());
    assert!(
        wire.last().unwrap().1["input"]
            .to_string()
            .contains("Command blocked by pre_bash hook")
    );
}
#[test]
fn timeout_stops_descendants() {
    let s = Sandbox::new();
    let cmd = "(sleep 3; touch late) & wait";
    let mock = Mock::new(vec![
        ok(tool_call(cmd, 1)),
        ok(response_answer("timed out")),
    ]);
    s.config("openai-responses", &mock.base);
    success(s.run(&["-p", "test", "--allow-command", cmd]));
    assert!(
        mock.finish()[1].1["input"]
            .to_string()
            .contains("[killed after 1s timeout]")
    );
    thread::sleep(Duration::from_secs(3));
    assert!(!s.cwd.join("late").exists());
}
#[test]
fn trust_controls_project_instructions_and_skills() {
    let s = Sandbox::new();
    fs::write(s.cwd.join("AGENTS.md"), "PROJECT_SENTINEL").unwrap();
    let skills = s.cwd.join(".agents/skills/test");
    fs::create_dir_all(&skills).unwrap();
    fs::write(
        skills.join("SKILL.md"),
        "---\nname: local-skill\ndescription: Test the CLI\n---\n",
    )
    .unwrap();
    let mock = Mock::new(vec![ok(response_answer("ok")), ok(response_answer("ok"))]);
    s.config("openai-responses", &mock.base);
    success(s.run(&["-p", "first"]));
    success(s.run(&["trust"]));
    success(s.run(&["-p", "second"]));
    let seen = mock.finish();
    assert!(!seen[0].1["input"].to_string().contains("PROJECT_SENTINEL"));
    let context = seen[1].1["input"].to_string();
    assert!(context.contains("PROJECT_SENTINEL") && context.contains("local-skill"));
}
#[test]
fn stdin_limits_and_startup_errors() {
    let s = Sandbox::new();
    let empty = s.run(&["-p", " "]);
    assert_eq!(empty.status.code(), Some(2));
    let no_key = s.run(&["-p", "hello", "--json"]);
    assert_eq!(no_key.status.code(), Some(2));
    let mock = Mock::new(vec![ok(response_answer("piped"))]);
    s.config("openai-responses", &mock.base);
    let mut child = s
        .cmd()
        .args(["-p", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"piped task")
        .unwrap();
    assert_eq!(success(child.wait_with_output().unwrap()).trim(), "piped");
    assert!(
        mock.finish()[0].1["input"]
            .to_string()
            .contains("piped task")
    );
}
#[test]
fn fork_and_export_preserve_original_session() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![
        ok(response_answer("<first>")),
        ok(response_answer("fork reply")),
    ]);
    s.config("openai-responses", &mock.base);
    let out = json_lines(&success(s.run(&["-p", "first", "--json"])));
    let id = out[0]["id"].as_str().unwrap();
    let prior = success(s.run(&["sessions", "export", id]));
    let fork = json_lines(&success(
        s.run(&["--resume", id, "--fork", "-p", "second", "--json"]),
    ));
    assert_ne!(fork[0]["id"], id);
    assert_eq!(success(s.run(&["sessions", "export", id])), prior);
    let html = success(s.run(&["sessions", "export", id, "--html"]));
    assert!(html.contains("&lt;first&gt;"));
    mock.finish();
}
#[test]
fn invalid_settings_are_preserved() {
    let s = Sandbox::new();
    let file = s.home.join("config.json");
    fs::write(&file, "{damaged").unwrap();
    assert_ne!(s.run(&["-p", "hello"]).status.code(), Some(0));
    assert_eq!(fs::read_to_string(file).unwrap(), "{damaged");
}
#[test]
fn doctor_finds_real_bash() {
    let s = Sandbox::new();
    let out = s
        .cmd()
        .env("OPENAI_API_KEY", "fixture")
        .arg("doctor")
        .output()
        .unwrap();
    assert!(success(out).to_lowercase().contains("bash"));
    assert!(Path::new(env!("CARGO_BIN_EXE_freehand")).is_file());
}

#[test]
fn http_mcp_tools_pagination_and_call() {
    let s = Sandbox::new();
    let hello = || {
        ok(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}),
        )
    };
    let notify = || (202, "application/json", String::new());
    let mock = Mock::new(vec![
        hello(),
        notify(),
        ok(
            json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"one"}],"nextCursor":"page2"}}),
        ),
        ok(json!({"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"two"}]}})),
        hello(),
        notify(),
        ok(json!({"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"hello"}]}})),
    ]);
    success(s.run(&["mcp", "add", "fixture", "--url", &mock.base]));
    let listed = success(s.run(&["mcp", "tools", "fixture", "--json"]));
    assert_eq!(
        serde_json::from_str::<Value>(&listed)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        success(s.run(&["mcp", "call", "fixture", "two", "{\"text\":\"hello\"}"]))
            .contains("hello")
    );
    let seen = mock.finish();
    assert_eq!(seen[3].1["params"]["cursor"], "page2");
    assert_eq!(seen[6].1["params"]["arguments"]["text"], "hello");
    success(s.run(&["mcp", "remove", "fixture"]));
    assert!(success(s.run(&["mcp"])).starts_with("No MCP servers."));
}
#[test]
fn stdio_mcp_round_trip() {
    let s = Sandbox::new();
    let bash = if cfg!(windows) {
        let root = std::env::var_os("ProgramFiles").unwrap();
        std::path::PathBuf::from(root).join("Git/bin/bash.exe")
    } else {
        "bash".into()
    };
    let script = r#"read -r input; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}'; read -r notice; read -r request; echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"local"}]}}';"#;
    success(s.run(&[
        "mcp",
        "add",
        "stdio",
        "--",
        bash.to_str().unwrap(),
        "-c",
        script,
    ]));
    assert!(success(s.run(&["mcp", "tools", "stdio"])).contains("local"));
}
#[test]
fn invalid_offline_transcript_edit_recovers() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![
        ok(response_answer("first answer")),
        ok(response_answer("second answer")),
    ]);
    s.config("openai-responses", &mock.base);
    let first = json_lines(&success(s.run(&["-p", "first question", "--json"])));
    let path = Path::new(first[0]["path"].as_str().unwrap()).join("transcript.json");
    fs::write(path, b"{broken").unwrap();
    assert_eq!(
        success(s.run(&["-c", "-p", "another question"])).trim(),
        "second answer"
    );
    assert!(
        mock.finish()[1].1["input"]
            .to_string()
            .contains("first question")
    );
}

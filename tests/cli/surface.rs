use super::*;
/// Extracted from the top-level parsers in microsoft/FreeHand 7c8013e, excluding the web workbench.
#[test]
fn upstream_terminal_commands_and_options_are_reachable() {
    let s = Sandbox::new();
    for (cmd, options) in [
        (
            "login",
            &[
                "--key-env",
                "--default",
                "--region",
                "--resource",
                "--deployment",
                "--project",
                "--new-account",
                "--port",
                "--no-browser",
                "--allow-plaintext",
            ][..],
        ),
        ("logout", &["--key-env"]),
        ("status", &[]),
        ("models", &["--provider", "--sync", "--catalog-url"]),
        ("sessions", &["--all", "--limit"]),
        ("trace", &["--request", "--verify", "--output"]),
        ("skills", &[]),
        ("mcp", &["add", "remove", "tools", "call"]),
        ("acp", &[]),
        ("stats", &["--days", "--by-model"]),
        ("doctor", &[]),
        ("gc", &["--days", "--dry-run"]),
        ("update", &[]),
        (
            "check",
            &[
                "--provider",
                "--api-base",
                "--api-key-env",
                "--model",
                "--effort",
            ],
        ),
    ] {
        let help = success(s.run(&[cmd, "--help"]));
        for option in options {
            assert!(help.contains(option), "missing {cmd} {option}");
        }
    }
    assert!(success(s.run(&["mcp", "add", "--help"])).contains("--persistent"));
    assert!(success(s.run(&["sessions", "rm", "--help"])).contains("--yes"));
}
#[test]
fn old_session_keeps_metadata_and_repairs_incomplete_tool_pair() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![ok(response_answer("resumed"))]);
    let id = "20261201-130501-a1b2c3";
    let dir = s.home.join("sessions").join(id);
    fs::create_dir_all(dir.join(".state")).unwrap();
    fs::write(
        dir.join("session.json"),
        json!({"id":id,"cwd":s.cwd,"interactive":false}).to_string(),
    )
    .unwrap();
    fs::write(dir.join("config.json"),json!({"provider":"openai-responses","model":"fixture","api_base":mock.base,"auth":"none","project_instructions":false,"max_cost_usd":null,"request_max_retries":null}).to_string()).unwrap();
    fs::write(dir.join("prompt.md"), "Use {transcript_path}").unwrap();
    fs::write(dir.join("transcript.json"),json!({"items":[{"type":"function_call","call_id":"old","name":"bash","arguments":"{\"command\":\"touch should-not-run\"}"}]}).to_string()).unwrap();
    fs::write(dir.join(".state/meta.json"),json!({"t0":1.0,"turn":5,"version":"upstream","session_id":"e022184d-406e-4e24-bf21-c0063e99c3a7"}).to_string()).unwrap();
    assert_eq!(
        success(s.run(&["--resume", id, "-p", "follow up"])).trim(),
        "resumed"
    );
    let seen = mock.finish();
    assert_eq!(seen[0].1["input"][1]["type"], "function_call_output");
    assert!(!s.cwd.join("should-not-run").exists());
    let m: Value =
        serde_json::from_slice(&fs::read(dir.join(".state/meta.json")).unwrap()).unwrap();
    assert_eq!(m["turn"], 6);
    assert_eq!(m["version"], "upstream");
}
#[test]
fn interrupted_stream_retries_before_any_shell_command() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![
        (
            200,
            "text/event-stream",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n".into(),
        ),
        ok(response_answer("recovered")),
    ]);
    s.config("openai-responses", &mock.base);
    let path = s.home.join("config.json");
    let mut c: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    c["stream_max_retries"] = 1.into();
    fs::write(path, c.to_string()).unwrap();
    let out = json_lines(&success(s.run(&["-p", "test", "--json"])));
    assert!(out.iter().any(|e| e["type"] == "retry"));
    assert_eq!(out.last().unwrap()["summary"], "recovered");
    assert_eq!(mock.finish().len(), 2);
}

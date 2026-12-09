use super::*;
#[test]
fn trace_verifies_and_rebuilds_the_wire_request() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![ok(response_answer("ok"))]);
    s.config("openai-responses", &mock.base);
    let out = json_lines(&success(s.run(&["-p", "record this", "--json"])));
    let id = out[0]["id"].as_str().unwrap();
    assert!(
        success(s.run(&["trace", id, "--verify"]))
            .contains("1 of 1 requests rebuild exactly as sent")
    );
    let original = mock.finish().remove(0).1;
    let rebuilt: Value =
        serde_json::from_str(&success(s.run(&["trace", id, "--request", "1"]))).unwrap();
    assert_eq!(original, rebuilt);
}
#[test]
fn profile_hook_and_environment_policy() {
    let s = Sandbox::new();
    let denied = "touch blocked";
    let allowed = "printf '%s' \"$UNIT_TOKEN-$NONSECRET\"";
    let mock = Mock::new(vec![
        ok(tool_call(denied, 3)),
        ok(tool_call(allowed, 3)),
        ok(response_answer("ok")),
    ]);
    s.config("openai-responses", &mock.base);
    let p = s.home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    cfg["hooks"] =
        json!({"pre_bash":"read -r event; case \"$event\" in *'touch blocked'*) exit 1;; esac"});
    cfg["shell_environment_policy"] =
        json!({"ignore_default_excludes":false,"set":{"NONSECRET":"fixture"}});
    fs::write(&p, cfg.to_string()).unwrap();
    let o = s
        .cmd()
        .env("UNIT_TOKEN", "do-not-forward")
        .args([
            "-p",
            "try tools",
            "--allow-command",
            denied,
            "--allow-command",
            allowed,
        ])
        .output()
        .unwrap();
    success(o);
    assert!(!s.cwd.join("blocked").exists());
    let rows = mock.finish();
    assert!(
        rows[1].1["input"]
            .to_string()
            .contains("blocked by pre_bash")
    );
    let final_body = rows[2].1["input"].to_string();
    assert!(final_body.contains("-fixture") && !final_body.contains("do-not-forward"));
}
#[test]
fn file_command_expands_arguments_and_strips_front_matter() {
    let s = Sandbox::new();
    let mock = Mock::new(vec![ok(response_answer("ok"))]);
    s.config("openai-responses", &mock.base);
    let commands = s.home.join("commands");
    fs::create_dir(&commands).unwrap();
    fs::write(
        commands.join("audit.md"),
        "---\ndescription: hidden label\n---\nReview $ARGUMENTS here",
    )
    .unwrap();
    success(s.run(&["-p", "/audit widgets"]));
    let text = mock.finish()[0].1["input"].to_string();
    assert!(text.contains("Review widgets here") && !text.contains("hidden label"));
}
#[test]
fn azure_and_bedrock_presets_validate_places_before_reading_a_key() {
    let s = Sandbox::new();
    let bad = s.run(&["login", "azure", "--resource", "azure.com/foreign"]);
    assert!(!bad.status.success());
    let mut p = s
        .cmd()
        .args(["login", "bedrock", "--region", "eu-west-2", "--default"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    p.stdin
        .take()
        .unwrap()
        .write_all(b"dummy-unit-key\n")
        .unwrap();
    assert!(p.wait().unwrap().success());
    let cfg: Value =
        serde_json::from_slice(&fs::read(s.home.join("config.json")).unwrap()).unwrap();
    assert_eq!(
        cfg["api_base"],
        "https://bedrock-runtime.eu-west-2.amazonaws.com/anthropic"
    );
    assert!(!cfg.to_string().contains("dummy-unit-key"));
}

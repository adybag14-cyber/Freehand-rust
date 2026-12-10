use crate::{Args, config, content::Content, context, session, settings};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};
const MAX_FRAME: u64 = 16 * 1024 * 1024;
type Ids = Arc<Mutex<HashSet<String>>>;
struct Active {
    input: Option<ChildStdin>,
    cancelled: bool,
}
#[derive(Debug)]
struct Fault(i32, &'static str);
impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for Fault {}
struct Open {
    refresh: Arc<std::sync::atomic::AtomicBool>,
    dir: PathBuf,
    broker: crate::mcp::scoped::Broker,
    cwd: PathBuf,
    active: Arc<Mutex<Option<Active>>>,
    _owner: fs::File,
}
mod stdio;
use stdio::send;
fn reply(id: &Value, result: Value) -> Result<()> {
    send(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn error(id: &Value, code: i32, message: &str) -> Result<()> {
    send(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
}
fn update(id: &str, u: Value) -> Result<()> {
    send(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":id,"update":u}}))
}
fn text_update(id: &str, kind: &str, text: &str) -> Result<()> {
    update(
        id,
        json!({"sessionUpdate":kind,"content":{"type":"text","text":text}}),
    )
}
fn replay(s: &session::Session) -> Result<()> {
    fn call(id: &str, tool: &Value, name: &Value, args: &Value) -> Result<()> {
        update(
            id,
            json!({"sessionUpdate":"tool_call","toolCallId":tool,"title":name,"kind":"execute","status":"in_progress","rawInput":args}),
        )
    }
    fn result(id: &str, tool: &Value, output: &Value) -> Result<()> {
        update(
            id,
            json!({"sessionUpdate":"tool_call_update","toolCallId":tool,"status":"completed","content":[{"type":"content","content":{"type":"text","text":output.as_str().map(str::to_owned).unwrap_or_else(||output.to_string())}}]}),
        )
    }
    for it in crate::history::read(&s.dir)? {
        match it["type"].as_str() {
            Some("function_call") => {
                call(&s.id, &it["call_id"], &it["name"], &it["arguments"])?;
                continue;
            }
            Some("function_call_output") => {
                result(&s.id, &it["call_id"], &it["output"])?;
                continue;
            }
            Some("reasoning") => {
                for p in it["summary"].as_array().into_iter().flatten() {
                    if let Some(t) = p["text"].as_str() {
                        text_update(&s.id, "agent_thought_chunk", t)?;
                    }
                }
                continue;
            }
            _ => {}
        }
        if it["role"] == "tool" {
            result(&s.id, &it["tool_call_id"], &it["content"])?;
            continue;
        }
        let kind = match it["role"].as_str() {
            Some("assistant") => "agent_message_chunk",
            Some("user") => "user_message_chunk",
            _ => continue,
        };
        if let Some(t) = it["content"]
            .as_str()
            .filter(|t| !t.starts_with("[harness]"))
        {
            text_update(&s.id, kind, t)?;
        }
        for p in it["content"].as_array().into_iter().flatten() {
            match p["type"].as_str() {
                Some("text" | "input_text" | "output_text") => {
                    if let Some(t) = p["text"].as_str().filter(|t| !t.starts_with("[harness]")) {
                        text_update(&s.id, kind, t)?
                    }
                }
                Some("tool_use") => call(&s.id, &p["id"], &p["name"], &p["input"])?,
                Some("tool_result") => result(&s.id, &p["tool_use_id"], &p["content"])?,
                Some("thinking") => {
                    if let Some(t) = p["thinking"].as_str() {
                        text_update(&s.id, "agent_thought_chunk", t)?
                    }
                }
                Some("image") => update(
                    &s.id,
                    json!({"sessionUpdate":kind,"content":{"type":"image","data":p["source"]["data"],"mimeType":p["source"]["media_type"]}}),
                )?,
                Some("image_url" | "input_image") => {
                    if let Some((mime, raw)) = p["image_url"]
                        .as_str()
                        .or_else(|| p["image_url"]["url"].as_str())
                        .and_then(|u| u.strip_prefix("data:")?.split_once(";base64,"))
                    {
                        update(
                            &s.id,
                            json!({"sessionUpdate":kind,"content":{"type":"image","data":raw,"mimeType":mime}}),
                        )?
                    }
                }
                _ => {}
            }
        }
        for c in it["tool_calls"].as_array().into_iter().flatten() {
            call(
                &s.id,
                &c["id"],
                &c["function"]["name"],
                &c["function"]["arguments"],
            )?;
        }
    }
    Ok(())
}
fn stream_event(sid: &str, event: &Value, tool: &mut String) -> Result<()> {
    match event["type"].as_str() {
        Some("text") => text_update(
            sid,
            "agent_message_chunk",
            event["delta"].as_str().unwrap_or(""),
        )?,
        Some("reasoning") => text_update(
            sid,
            "agent_thought_chunk",
            event["delta"].as_str().unwrap_or(""),
        )?,
        Some("retry") => text_update(sid, "agent_message_chunk", "\n[Retrying model request]\n")?,
        Some("tool_start") => {
            *tool = uuid::Uuid::new_v4().to_string();
            update(
                sid,
                json!({"sessionUpdate":"tool_call","toolCallId":tool,"title":event["args"]["description"].as_str().unwrap_or("Run command"),"kind":"execute","status":"in_progress","rawInput":event["args"]}),
            )?;
        }
        Some("tool_output") if !tool.is_empty() => update(
            sid,
            json!({"sessionUpdate":"tool_call_update","toolCallId":tool,"status":"in_progress","content":[{"type":"content","content":{"type":"text","text":event["output"]}}]}),
        )?,
        Some("tool_end") => {
            let output = event["result"].as_str().unwrap_or("");
            update(
                sid,
                json!({"sessionUpdate":"tool_call_update","toolCallId":tool,"status":if output.lines().last().is_some_and(|l|l.starts_with("[exit 0,")){"completed"}else{"failed"},"content":[{"type":"content","content":{"type":"text","text":output}}]}),
            )?;
        }
        _ => {}
    }
    Ok(())
}
fn prompt(
    sid: &str,
    opened: &Open,
    rid: &Value,
    blocks: &Value,
    args: &Args,
    ids: &Ids,
) -> Result<thread::JoinHandle<()>> {
    Content::parse(blocks)?;
    let guard = settings::lock(&opened.dir.join(".state"), "session.lock", false)?;
    drop(guard);
    let mut state = opened.active.lock().unwrap();
    if state.is_some() {
        return Err(Fault(-32000, "A prompt is already running in this session.").into());
    }
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["--resume", sid, "-p", "-", "--content-blocks", "--json"]);
    if args.allow_all_commands {
        cmd.arg("--allow-all-commands");
    }
    for command in &args.allow_command {
        cmd.arg("--allow-command").arg(command);
    }
    opened.broker.env(&mut cmd);
    let refresh = Arc::clone(&opened.refresh);
    if refresh.load(std::sync::atomic::Ordering::Acquire) {
        cmd.env("FREEHAND_ACP_REFRESH", "1");
    }
    let mut child = cmd
        .current_dir(&opened.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("missing worker input")?;
    let output = child.stdout.take().context("missing worker output")?;
    writeln!(input, "{blocks}")?;
    input.flush()?;
    *state = Some(Active {
        input: Some(input),
        cancelled: false,
    });
    drop(state);
    let active = Arc::clone(&opened.active);
    let sid = sid.to_owned();
    let rid = rid.clone();
    let ids = Arc::clone(ids);
    Ok(thread::spawn(move || {
        let mut outcome = String::new();
        let mut streamed = false;
        let mut tool = String::new();
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                break;
            };
            if v["type"] == "model_call" {
                streamed = false;
                refresh.store(false, std::sync::atomic::Ordering::Release);
            }
            if v["type"] == "text" {
                streamed = true;
            }
            if v["type"] == "result" {
                if !streamed
                    && matches!(v["status"].as_str(), Some("done" | "replied"))
                    && let Some(t) = v["summary"].as_str().filter(|s| !s.is_empty())
                {
                    let _ = text_update(&sid, "agent_message_chunk", t);
                }
                outcome = v["status"].as_str().unwrap_or("error").to_owned();
            } else if stream_event(&sid, &v, &mut tool).is_err() {
                break;
            }
        }
        let status = child.wait().ok();
        let mut state = active.lock().unwrap();
        let cancelled = state.take().is_some_and(|v| v.cancelled);
        let _ = if outcome == "not_sent" {
            error(
                &rid,
                -32000,
                "Session is running in another Freehand process; the prompt was not sent.",
            )
        } else if cancelled {
            reply(&rid, json!({"stopReason":"cancelled"}))
        } else {
            match (outcome.as_str(), status.is_some_and(|s| s.success())) {
                ("done" | "replied", true) => reply(&rid, json!({"stopReason":"end_turn"})),
                ("stopped_max_turns", _) => reply(&rid, json!({"stopReason":"max_turn_requests"})),
                ("stopped_refusal", _) => reply(&rid, json!({"stopReason":"refusal"})),
                ("context_full", _) => reply(&rid, json!({"stopReason":"max_tokens"})),
                _ => error(
                    &rid,
                    -32603,
                    "The Freehand turn failed or reached a usage limit.",
                ),
            }
        };
        ids.lock().unwrap().remove(&rid.to_string());
    }))
}
fn open(
    home: &Path,
    args: &Args,
    params: &Value,
    load: bool,
    opened: &mut HashMap<String, Open>,
) -> Result<Value> {
    let cwd = Path::new(params["cwd"].as_str().context("missing cwd")?);
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "cwd must be an existing absolute directory."
    );
    ensure!(
        opened.len() < 64
            || (load
                && params["sessionId"]
                    .as_str()
                    .is_some_and(|id| opened.contains_key(id))),
        "too many sessions"
    );
    let global = settings::optional(&home.join("config.json"))?;
    let specs = crate::mcp::scoped::validate(&params["mcpServers"], cwd, &global["mcp_servers"])?;
    let s = if load {
        let id = params["sessionId"].as_str().context("missing sessionId")?;
        let e = session::find(home, id)?;
        ensure!(
            e.id == id && fs::canonicalize(&e.cwd)? == fs::canonicalize(cwd)?,
            "session does not match requested directory"
        );
        if let Some(prior) = opened.get(id) {
            ensure!(prior.active.lock().unwrap().is_none(), "session is busy")
        }
        session::Session::open(e)?
    } else {
        session::Session::create(
            home,
            cwd,
            config(home, args, true)?,
            context::trusted(home, cwd)?,
            true,
        )?
    };
    let make_broker = || crate::mcp::scoped::Broker::start(&s.dir, specs);
    if let Some(prior) = opened.get_mut(&s.id) {
        prior.broker = make_broker()?;
        prior
            .refresh
            .store(!s.items.is_empty(), std::sync::atomic::Ordering::Release);
    } else {
        let owner = settings::lock(&s.dir, "acp.lock", false)?;
        let broker = make_broker()?;
        opened.insert(
            s.id.clone(),
            Open {
                refresh: Arc::new((load && !s.items.is_empty()).into()),
                dir: s.dir.clone(),
                broker,
                cwd: cwd.to_owned(),
                active: Arc::new(Mutex::new(None)),
                _owner: owner,
            },
        );
    }
    if load {
        replay(&s)?;
        Ok(json!({}))
    } else {
        Ok(json!({"sessionId":s.id}))
    }
}
pub fn serve(home: &Path, args: &Args) -> Result<()> {
    let mut initialized = false;
    let mut opened = HashMap::<String, Open>::new();
    let mut workers: Vec<thread::JoinHandle<()>> = vec![];
    let ids: Ids = Default::default();
    let input = stdio::input()?;
    let result = (|| -> Result<()> {
        while !stdio::stopped() {
            let frame = match input.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(frame) => frame?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            };
            let bytes = frame.len();
            if bytes as u64 > MAX_FRAME {
                error(&Value::Null, -32700, "oversized ACP frame")?;
                break;
            }
            let Ok(msg) = serde_json::from_slice::<Value>(&frame) else {
                error(&Value::Null, -32700, "Parse error")?;
                continue;
            };
            let id = &msg["id"];
            let notify = msg.get("id").is_none();
            let method = msg["method"].as_str().unwrap_or("");
            if msg["jsonrpc"] != "2.0"
                || !msg["method"].is_string()
                || !(id.is_null() || id.is_i64() || id.is_u64() || id.is_string())
            {
                error(&Value::Null, -32600, "Invalid request")?;
                continue;
            }
            if notify && method != "session/cancel" {
                continue;
            }
            if !notify && !ids.lock().unwrap().insert(id.to_string()) {
                error(&Value::Null, -32600, "Duplicate outstanding request id")?;
                continue;
            }
            let empty = json!({});
            let p = msg.get("params").unwrap_or(&empty);
            let result = match method {
                _ if !p.is_object() => Err(Fault(-32602, "params must be an object.").into()),
                "initialize" if initialized => Err(Fault(-32600, "Already initialized.").into()),
                "initialize" if p.get("clientCapabilities").is_some_and(|v| !v.is_object()) => {
                    Err(Fault(-32602, "clientCapabilities must be an object.").into())
                }
                "initialize"
                    if !initialized && p["protocolVersion"].as_u64().is_some_and(|v| v >= 1) =>
                {
                    initialized = true;
                    Ok(
                        json!({"protocolVersion":1,"agentInfo":{"name":"freehand","version":env!("CARGO_PKG_VERSION")},
                    "agentCapabilities":{"loadSession":true,"promptCapabilities":{"embeddedContext":true,"image":true},"mcpCapabilities":{"http":true,"sse":false}},"authMethods":[]}),
                    )
                }
                "initialize" => {
                    Err(Fault(-32602, "protocolVersion must be a positive integer.").into())
                }
                _ if !initialized => Err(Fault(-32600, "Initialize the connection first.").into()),
                "session/new" | "session/load" => {
                    open(home, args, p, method == "session/load", &mut opened)
                }
                "session/prompt" | "session/cancel" => {
                    match p["sessionId"]
                        .as_str()
                        .and_then(|id| opened.get_key_value(id))
                    {
                        Some((_, s)) if method == "session/cancel" => {
                            s.broker.cancel();
                            if let Some(a) = s.active.lock().unwrap().as_mut() {
                                a.cancelled = true;
                                a.input.take();
                            }
                            Ok(json!({}))
                        }
                        Some((sid, s)) if !notify => {
                            match prompt(sid, s, id, &p["prompt"], args, &ids) {
                                Ok(w) => {
                                    workers.retain(|w| !w.is_finished());
                                    workers.push(w);
                                    continue;
                                }
                                Err(e) => Err(e),
                            }
                        }
                        _ => Err(Fault(
                            -32602,
                            "Unknown sessionId; create or load the session first.",
                        )
                        .into()),
                    }
                }
                _ => {
                    if !notify {
                        error(id, -32601, "Method not found")?;
                        ids.lock().unwrap().remove(&id.to_string());
                    }
                    continue;
                }
            };
            if !notify {
                match result {
                    Ok(v) => reply(id, v)?,
                    Err(e) => {
                        if let Some(f) = e.downcast_ref::<Fault>() {
                            error(id, f.0, f.1)?
                        } else if e.downcast_ref::<settings::Busy>().is_some() {
                            error(id, -32000, "Session is busy or unavailable.")?
                        } else {
                            error(id, -32602, &e.to_string())?
                        }
                    }
                };
                ids.lock().unwrap().remove(&id.to_string());
            }
        }
        Ok(())
    })();
    for s in opened.values() {
        s.broker.cancel();
        if let Some(a) = s.active.lock().unwrap().as_mut() {
            a.cancelled = true;
            a.input.take();
        }
    }
    for w in workers {
        let _ = w.join();
    }
    stdio::flush();
    result
}

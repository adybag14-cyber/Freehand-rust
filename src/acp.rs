use crate::{Args, config, content::Content, context, session, settings};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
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
struct Open {
    cwd: PathBuf,
    active: Arc<Mutex<Option<Active>>>,
    _owner: fs::File,
}
fn send(v: Value) -> Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    serde_json::to_writer(&mut out, &v)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}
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
    for it in &s.items {
        let kind = match it["role"].as_str() {
            Some("assistant") => "agent_message_chunk",
            Some("user") => "user_message_chunk",
            _ => continue,
        };
        let content = &it["content"];
        if let Some(txt) = content.as_str() {
            text_update(&s.id, kind, txt)?
        } else if let Some(parts) = content.as_array() {
            for p in parts {
                if let Some(txt) = p["text"].as_str() {
                    text_update(&s.id, kind, txt)?
                }
            }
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
        Some("tool_end") => {
            let output = event["result"].as_str().unwrap_or("");
            update(
                sid,
                json!({"sessionUpdate":"tool_call_update","toolCallId":tool,"status":if output.starts_with("[exit code 0]"){"completed"}else{"failed"},"content":[{"type":"content","content":{"type":"text","text":output}}]}),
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
    let mut state = opened.active.lock().unwrap();
    ensure!(state.is_none(), "session is busy");
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["--resume", sid, "-p", "-", "--content-blocks", "--json"]);
    for command in &args.allow_command {
        cmd.arg("--allow-command").arg(command);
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
        let mut completed = false;
        let mut tool = String::new();
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                break;
            };
            if v["type"] == "result" {
                completed = v["status"] == "done";
            } else if stream_event(&sid, &v, &mut tool).is_err() {
                break;
            }
        }
        let status = child.wait().ok();
        let mut state = active.lock().unwrap();
        let cancelled = state.take().is_some_and(|v| v.cancelled);
        let _ = if cancelled {
            reply(&rid, json!({"stopReason":"cancelled"}))
        } else if completed && status.is_some_and(|s| s.success()) {
            reply(&rid, json!({"stopReason":"end_turn"}))
        } else {
            error(
                &rid,
                -32000,
                "Freehand could not complete this turn. Check the local provider settings and sign-in.",
            )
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
        "cwd must be an existing absolute directory"
    );
    ensure!(
        params["mcpServers"].is_null()
            || params["mcpServers"].as_array().is_some_and(Vec::is_empty),
        "client-supplied MCP bindings are unavailable in this adapter"
    );
    ensure!(
        opened.len() < 64
            || (load
                && params["sessionId"]
                    .as_str()
                    .is_some_and(|id| opened.contains_key(id))),
        "too many sessions"
    );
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
        session::Session::new(
            home,
            cwd,
            config(home, args, true)?,
            context::trusted(home, cwd)?,
        )?
    };
    if !opened.contains_key(&s.id) {
        let owner = settings::lock(&s.dir, "acp.lock", false)?;
        opened.insert(
            s.id.clone(),
            Open {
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
    let stdin = io::stdin();
    let mut input = stdin.lock();
    loop {
        let mut frame = Vec::new();
        let bytes = (&mut input)
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut frame)?;
        if bytes == 0 {
            break;
        }
        if bytes as u64 > MAX_FRAME {
            error(&Value::Null, -32700, "oversized ACP frame")?;
            break;
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&frame) else {
            error(&Value::Null, -32700, "invalid JSON")?;
            continue;
        };
        let id = &msg["id"];
        let notify = msg.get("id").is_none();
        let method = msg["method"].as_str().unwrap_or("");
        if msg["jsonrpc"] != "2.0"
            || method.is_empty()
            || !(notify || id.is_number() || id.is_string())
        {
            error(id, -32600, "invalid request")?;
            continue;
        }
        if !notify && !ids.lock().unwrap().insert(id.to_string()) {
            error(&Value::Null, -32600, "duplicate outstanding request ID")?;
            continue;
        }
        let p = &msg["params"];
        let result = match method {
            "initialize"
                if !initialized && p["protocolVersion"].as_u64().is_some_and(|v| v >= 1) =>
            {
                initialized = true;
                Ok(
                    json!({"protocolVersion":1,"agentInfo":{"name":"freehand","version":env!("CARGO_PKG_VERSION")},
                    "agentCapabilities":{"loadSession":true,"promptCapabilities":{"embeddedContext":true,"image":true},"mcpCapabilities":{"http":false,"sse":false}},"authMethods":[]}),
                )
            }
            "initialize" => Err(anyhow::anyhow!("invalid or repeated initialize")),
            _ if !initialized => Err(anyhow::anyhow!("initialize the connection first")),
            "session/new" | "session/load" => {
                open(home, args, p, method == "session/load", &mut opened)
            }
            "session/prompt" | "session/cancel" => {
                match p["sessionId"]
                    .as_str()
                    .and_then(|id| opened.get_key_value(id))
                {
                    Some((_, s)) if method == "session/cancel" => {
                        if let Some(a) = s.active.lock().unwrap().as_mut() {
                            a.cancelled = true;
                            a.input.take();
                        }
                        Ok(json!({}))
                    }
                    Some((sid, s)) if !notify => match prompt(sid, s, id, &p["prompt"], args, &ids)
                    {
                        Ok(w) => {
                            workers.retain(|w| !w.is_finished());
                            workers.push(w);
                            continue;
                        }
                        Err(e) => Err(e),
                    },
                    _ => Err(anyhow::anyhow!("unknown session or invalid prompt ID")),
                }
            }
            _ => {
                if !notify {
                    error(id, -32601, "method not found")?;
                    ids.lock().unwrap().remove(&id.to_string());
                }
                continue;
            }
        };
        if !notify {
            match result {
                Ok(v) => reply(id, v)?,
                Err(e) => error(id, -32602, &e.to_string())?,
            };
            ids.lock().unwrap().remove(&id.to_string());
        }
    }
    for s in opened.values() {
        if let Some(a) = s.active.lock().unwrap().as_mut() {
            a.cancelled = true;
            a.input.take();
        }
    }
    for w in workers {
        let _ = w.join();
    }
    Ok(())
}

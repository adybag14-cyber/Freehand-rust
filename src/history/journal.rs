use crate::{auth, settings};
use anyhow::Result;
use serde_json::{Value, json};
use std::{collections::HashMap, fs, io::Write, path::Path};

pub fn write(dir: &Path, entries: &[Value]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let log = dir.join("log");
    fs::create_dir_all(&log)?;
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(log.join("journal.jsonl"))?;
    let mut data = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut data, entry)?;
        data.push(b'\n');
    }
    file.write_all(&data)?;
    Ok(())
}
pub fn append(dir: &Path, items: &[Value], first: bool) -> Result<()> {
    let mut journal = vec![];
    let mut commands = HashMap::<String, String>::new();
    let ts = auth::now();
    let mut tool = |id: &Value, name: &Value, args: &Value| {
        let args = args
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| args.to_string());
        let cmd: Value = serde_json::from_str(&args).unwrap_or(Value::Null);
        commands.insert(
            id.as_str().unwrap_or("").into(),
            cmd["command"].as_str().unwrap_or("").into(),
        );
        json!({"kind":"tool_call","ts":ts,"tool":name,"args":args})
    };
    // Calls and results are written in one completed-turn batch.
    for (i, v) in items.iter().enumerate() {
        if v["type"] == "function_call" {
            journal.push(tool(&v["call_id"], &v["name"], &v["arguments"]));
            continue;
        }
        if v["type"] == "function_call_output" || v["role"] == "tool" {
            journal.push(json!({"kind":"pending_result","id":v.get("call_id").unwrap_or(&v["tool_call_id"]),"text":v.get("output").unwrap_or(&v["content"])}));
            continue;
        }
        if v["role"] == "user" || v["role"] == "assistant" {
            let text = super::text(v);
            if !(text.is_empty()
                || text.starts_with("[harness]")
                || (first
                    && i == 0
                    && dir.join("task.md").is_file()
                    && text.starts_with("<context>")))
            {
                journal.push(json!({"kind":v["role"],"ts":ts,"text":text,"queued":v["queued"]==true,"context_only":v["shared"]==true}));
            }
        }
        for c in v["tool_calls"].as_array().into_iter().flatten() {
            journal.push(tool(
                &c["id"],
                &c["function"]["name"],
                &c["function"]["arguments"],
            ));
        }
        for b in v["content"].as_array().into_iter().flatten() {
            if b["type"] == "tool_use" {
                journal.push(tool(&b["id"], &b["name"], &b["input"]));
            }
            if b["type"] == "tool_result" {
                journal.push(
                    json!({"kind":"pending_result","id":b["tool_use_id"],"text":b["content"]}),
                );
            }
        }
    }
    for v in &mut journal {
        if v["kind"] != "pending_result" {
            continue;
        }
        let result = v["text"].as_str().unwrap_or("");
        let (body, tail) = result.rsplit_once('\n').unwrap_or(("", result));
        let exit = tail.strip_prefix("[exit ").and_then(|v| v.split_once(", "));
        let code = exit
            .and_then(|(code, _)| code.parse::<i64>().ok())
            .unwrap_or(-1);
        let duration = exit
            .and_then(|(_, s)| s.strip_suffix("s]")?.parse::<f64>().ok())
            .unwrap_or(0.);
        let cmd = commands
            .get(v["id"].as_str().unwrap_or(""))
            .map_or("", String::as_str);
        let path = dir
            .join("log/outputs")
            .join(format!("{}.txt", uuid::Uuid::new_v4()));
        let body = if exit.is_some() || tail.starts_with("[killed ") {
            body
        } else {
            result
        };
        settings::write(&path, format!("$ {cmd}\n{body}\n").as_bytes())?;
        *v = json!({"kind":"tool_result","ts":ts,"tool":"bash","exit_code":code,"duration_s":duration,"killed":tail.starts_with("[killed "),"output":path});
    }
    write(dir, &journal)
}

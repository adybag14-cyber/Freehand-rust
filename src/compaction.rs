use crate::{provider::Endpoint, session::Session, settings};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::sync::LazyLock;
pub static NOTES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../assets/runtime-notes.json")).expect("bundled prompts")
});
pub fn note(name: &str) -> &'static str {
    NOTES[name].as_str().unwrap()
}
fn estimate(v: &Value) -> usize {
    fn chars(v: &Value) -> usize {
        match v {
            Value::String(s) => s.chars().count(),
            Value::Array(a) => a.iter().map(chars).sum(),
            Value::Object(_)
                if matches!(
                    v["type"].as_str(),
                    Some("image" | "image_url" | "input_image")
                ) =>
            {
                4800
            }
            Value::Object(m) => m
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "id" | "signature" | "encrypted_content"))
                .map(|(_, v)| chars(v))
                .sum(),
            _ => 0,
        }
    }
    chars(v).div_ceil(4)
}
fn sanitize(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            if matches!(
                v["type"].as_str(),
                Some("image" | "input_image" | "image_url")
            ) {
                return json!("[image]");
            }
            if matches!(
                v["type"].as_str(),
                Some("reasoning" | "thinking" | "redacted_thinking")
            ) {
                return Value::Null;
            }
            Value::Object(
                m.iter()
                    .filter(|(k, _)| {
                        !matches!(
                            k.as_str(),
                            "signature" | "reasoning" | "reasoning_content" | "encrypted_content"
                        )
                    })
                    .map(|(k, v)| (k.clone(), sanitize(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(sanitize).filter(|v| !v.is_null()).collect()),
        Value::String(s) => json!(s.chars().take(2000).collect::<String>()),
        _ => v.clone(),
    }
}
fn boundary(it: &Value) -> bool {
    let tool_result = it["content"]
        .as_array()
        .is_some_and(|a| a.iter().any(|b| b["type"] == "tool_result"));
    it["role"] == "user" && !tool_result
        || it["role"] == "assistant"
        || it["type"] == "function_call"
}
fn cut(items: &[Value], keep: usize) -> Option<usize> {
    let mut budget = 0;
    let mut start = items.len();
    while start > 0 && (budget < keep || start == items.len()) {
        start -= 1;
        budget += estimate(&items[start]);
    }
    while start > 0 && !boundary(&items[start]) {
        start -= 1
    }
    // Parallel Responses calls share a contiguous group.
    while start > 0
        && items[start]["type"] == "function_call"
        && items[start - 1]["type"] == "function_call"
    {
        start -= 1
    }
    (start > 0).then_some(start)
}
pub fn compact(
    s: &mut Session,
    endpoint: &Endpoint<'_>,
    force: bool,
    mut event: impl FnMut(Value),
) -> Result<bool> {
    let mut opts = s.config.compaction.clone();
    if opts["enabled"] != true {
        return Ok(false);
    }
    let key = format!(
        "{}/{}",
        serde_json::to_value(s.config.provider)?.as_str().unwrap(),
        s.config.model
    );
    if let Some(overrides) = opts["model_overrides"][&key].as_object().cloned() {
        for (k, v) in overrides {
            opts[k] = v
        }
    }
    let known: Value = serde_json::from_str(include_str!("../assets/windows.json"))?;
    let window = s
        .config
        .context_window
        .or_else(|| known[&s.config.model].as_u64())
        .unwrap_or(128000);
    let threshold = opts["threshold_tokens"]
        .as_u64()
        .unwrap_or_else(|| window.saturating_sub(opts["reserve_tokens"].as_u64().unwrap_or(16384)));
    let estimate_before: usize = s.items.iter().map(estimate).sum();
    if !force && estimate_before as u64 <= threshold {
        return Ok(false);
    }
    let Some(at) = cut(
        &s.items,
        opts["keep_recent_tokens"].as_u64().unwrap_or(20000) as usize,
    ) else {
        return Ok(false);
    };
    event(json!({"type":"compaction_start","tokens_before":estimate_before}));
    let prefix = Value::Array(
        s.items[..at]
            .iter()
            .map(sanitize)
            .filter(|v| !v.is_null())
            .collect(),
    );
    let query = format!(
        "{}\n\n<conversation>\n{}\n</conversation>",
        note("format"),
        prefix
    );
    let msg = s.config.provider.message(&query, false);
    let reply = match endpoint.with_tools(note("summary"), &[msg], false, &mut |_| {}) {
        Ok(r) => r,
        Err(_) => {
            event(json!({"type":"compaction_failed","reason":"summary request failed"}));
            return Ok(false);
        }
    };
    s.meter.account(&s.config, &reply.usage);
    if !reply.calls.is_empty() || reply.incomplete || reply.text.trim().is_empty() {
        s.persist()?;
        event(json!({"type":"compaction_failed","reason":"no complete summary"}));
        return Ok(false);
    }
    let summary = s.config.provider.message(
        &format!("{}{}{}", note("prefix"), reply.text, note("suffix")),
        false,
    );
    if estimate(&summary) >= s.items[..at].iter().map(estimate).sum::<usize>() {
        s.persist()?;
        event(json!({"type":"compaction_failed","reason":"summary did not shrink context"}));
        return Ok(false);
    }
    let archive = s
        .dir
        .join("log/outputs")
        .join(format!("compaction-{}.json", uuid::Uuid::new_v4()));
    settings::save(&archive, &json!({"items":s.items}))?;
    s.items.splice(..at, [summary]);
    if s.last_good.is_some() {
        s.accept().context("accept compacted context")?;
    }
    s.persist()?;
    event(
        json!({"type":"compaction","archive":archive,"tokens_before":estimate_before,"tokens_after":s.items.iter().map(estimate).sum::<usize>()}),
    );
    Ok(true)
}

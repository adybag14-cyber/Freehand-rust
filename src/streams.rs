use crate::settings::Provider;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::BufRead};

fn append(to: &mut Value, key: &str, v: &Value) {
    if let Some(s) = v.as_str() {
        let mut text = to[key].as_str().unwrap_or_default().to_owned();
        text.push_str(s);
        to[key] = text.into();
    }
}
pub fn read(
    reader: impl BufRead,
    provider: Provider,
    event: &mut impl FnMut(Value),
) -> Result<Value> {
    let mut data = String::new();
    let mut chat = json!({"role":"assistant","content":""});
    let mut response_items = BTreeMap::new();
    let mut event_type = String::new();
    let mut calls = BTreeMap::new();
    let mut message = json!({});
    let mut blocks = BTreeMap::new();
    let mut partial = BTreeMap::<u64, String>::new();
    let mut usage = Value::Null;
    let mut finish = Value::Null;
    for line in reader.lines().chain(std::iter::once(Ok(String::new()))) {
        let l = line?;
        if let Some(ty) = l.strip_prefix("event:") {
            event_type = ty.trim().to_owned();
            continue;
        }
        if let Some(d) = l.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n')
            }
            data.push_str(d.trim_start());
            continue;
        }
        if !l.is_empty() || data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            break;
        }
        let payload = std::mem::take(&mut data);
        let ty = std::mem::take(&mut event_type);
        let v: Value = match serde_json::from_str(&payload) {
            Ok(v) => v,
            Err(_) if provider == Provider::OpenaiResponses => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            v.get("error").is_none(),
            "provider reported an error during streaming"
        );
        match provider {
            Provider::OpenaiResponses => match v["type"].as_str().or(Some(ty.as_str())) {
                Some("response.output_item.done") if v["item"].is_object() => {
                    let index = v["output_index"]
                        .as_u64()
                        .unwrap_or(response_items.len() as u64);
                    response_items.insert(index, v["item"].clone());
                }
                Some("response.completed" | "response.incomplete") => {
                    let mut final_response = v["response"].clone();
                    ensure!(
                        final_response.is_object(),
                        "missing terminal response object"
                    );
                    if !response_items.is_empty() {
                        final_response["output"] =
                            json!(response_items.into_values().collect::<Vec<_>>());
                    }
                    return Ok(final_response);
                }
                Some("response.output_text.delta") => {
                    event(json!({"type":"text","delta":v["delta"]}))
                }
                Some("response.reasoning_summary_text.delta") => {
                    event(json!({"type":"reasoning","delta":v["delta"]}))
                }
                Some("response.failed" | "error") => bail!("provider stream failed"),
                _ => {}
            },
            Provider::OpenaiChat | Provider::Copilot => {
                if v["usage"].is_object() {
                    usage = v["usage"].clone()
                }
                let choice = &v["choices"][0];
                let delta = &choice["delta"];
                for (key, kind) in [
                    ("content", "text"),
                    ("reasoning_content", "reasoning"),
                    ("reasoning", "reasoning"),
                ] {
                    if let Some(txt) = delta[key].as_str() {
                        event(json!({"type":kind,"delta":txt}));
                        append(&mut chat, key, &delta[key]);
                    }
                }
                if let Some(parts) = delta["reasoning_details"].as_array() {
                    if !chat["reasoning_details"].is_array() {
                        chat["reasoning_details"] = json!([])
                    }
                    let all = chat["reasoning_details"].as_array_mut().unwrap();
                    for entry in parts.iter().filter(|it| it.is_object()) {
                        if let Some(prior) = entry["index"]
                            .as_u64()
                            .and_then(|i| all.get_mut(i as usize))
                            .filter(|v| v["type"] == entry["type"])
                        {
                            for (k, v) in entry.as_object().unwrap() {
                                if matches!(k.as_str(), "text" | "summary" | "data" | "signature")
                                    && v.is_string()
                                {
                                    append(prior, k, v)
                                } else if !v.is_null() {
                                    prior[k] = v.clone();
                                }
                            }
                        } else {
                            all.push(entry.clone());
                        }
                    }
                }
                if let Some(items) = delta["tool_calls"].as_array() {
                    for item in items {
                        let i = item["index"]
                            .as_u64()
                            .context("missing tool stream index")?;
                        let call=calls.entry(i).or_insert_with(||json!({"id":"","type":"function","function":{"name":"","arguments":""}}));
                        for (k, value) in item.as_object().into_iter().flatten() {
                            if !matches!(k.as_str(), "index" | "id" | "type" | "function") {
                                call[k] = value.clone();
                            }
                        }
                        append(call, "id", &item["id"]);
                        for k in ["name", "arguments"] {
                            append(&mut call["function"], k, &item["function"][k]);
                        }
                    }
                }
                if choice["finish_reason"].is_string() {
                    finish = choice["finish_reason"].clone()
                }
            }
            Provider::Anthropic => match v["type"].as_str() {
                Some("message_start") => message = v["message"].clone(),
                Some("content_block_start") => {
                    blocks.insert(
                        v["index"].as_u64().context("missing content index")?,
                        v["content_block"].clone(),
                    );
                }
                Some("content_block_delta") => {
                    let i = v["index"].as_u64().context("missing content index")?;
                    let b = blocks.get_mut(&i).context("unknown content block")?;
                    let d = &v["delta"];
                    match d["type"].as_str() {
                        Some("thinking_delta") => {
                            append(b, "thinking", &d["thinking"]);
                            event(json!({"type":"reasoning","delta":d["thinking"]}));
                        }
                        Some("signature_delta") => append(b, "signature", &d["signature"]),
                        Some("text_delta") => {
                            append(b, "text", &d["text"]);
                            event(json!({"type":"text","delta":d["text"]}));
                        }
                        Some("input_json_delta") => partial
                            .entry(i)
                            .or_default()
                            .push_str(d["partial_json"].as_str().context("missing JSON chunk")?),
                        _ => {}
                    }
                }
                Some("content_block_stop") => {
                    if let Some(i) = v["index"].as_u64()
                        && let Some(s) = partial.remove(&i)
                    {
                        blocks.get_mut(&i).context("missing tool block")?["input"] =
                            serde_json::from_str(&s)?;
                    }
                }
                Some("message_delta") => {
                    message["stop_reason"] = v["delta"]["stop_reason"].clone();
                    if let Some(details) = v["delta"].get("stop_details") {
                        message["stop_details"] = details.clone();
                    }
                    if let Some(u) = v["usage"].as_object() {
                        for (k, val) in u {
                            message["usage"][k] = val.clone()
                        }
                    }
                }
                Some("message_stop") => {
                    ensure!(
                        message["type"] == "message" && partial.is_empty(),
                        "incomplete Anthropic stream"
                    );
                    message["content"] = json!(blocks.into_values().collect::<Vec<_>>());
                    return Ok(message);
                }
                Some("error") => bail!("Anthropic stream failed"),
                _ => {}
            },
        }
    }
    if provider == Provider::OpenaiChat && !finish.is_null() {
        if !calls.is_empty() {
            chat["tool_calls"] = json!(calls.into_values().collect::<Vec<_>>());
        }
        return Ok(json!({"choices":[{"message":chat,"finish_reason":finish}],"usage":usage}));
    }
    bail!("response stream closed before completion")
}

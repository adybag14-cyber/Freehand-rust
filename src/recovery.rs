use crate::settings::Provider;
use serde_json::{Value, json};
use std::collections::HashSet;
const INTERRUPTED: &str = "[harness] execution was interrupted before a result was recorded. Inspect the work directory before repeating the command.";
pub fn repair(items: &mut Vec<Value>, p: Provider) -> bool {
    let mut changed = false;
    let mut at = 0;
    while at < items.len() {
        let (ids, end) = match p {
            Provider::OpenaiResponses if items[at]["type"] == "function_call" => {
                let len = items[at..]
                    .iter()
                    .take_while(|v| {
                        matches!(
                            v["type"].as_str(),
                            Some("function_call" | "function_call_output")
                        )
                    })
                    .count();
                let end = at + len;
                let answered: HashSet<_> = items[at..end]
                    .iter()
                    .filter(|v| v["type"] == "function_call_output")
                    .filter_map(|v| v["call_id"].as_str())
                    .collect();
                let ids = items[at..end]
                    .iter()
                    .filter(|v| v["type"] == "function_call")
                    .filter_map(|v| v["call_id"].as_str())
                    .filter(|id| !answered.contains(id))
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                (ids, end)
            }
            Provider::OpenaiChat | Provider::Copilot if items[at]["tool_calls"].is_array() => {
                let end = at
                    + 1
                    + items[at + 1..]
                        .iter()
                        .take_while(|v| v["role"] == "tool")
                        .count();
                let actual: HashSet<_> = items[at + 1..end]
                    .iter()
                    .filter_map(|v| v["tool_call_id"].as_str())
                    .collect();
                let ids = items[at]["tool_calls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|v| v["id"].as_str())
                    .filter(|id| !actual.contains(id))
                    .map(str::to_owned)
                    .collect();
                (ids, end)
            }
            Provider::Anthropic if items[at]["role"] == "assistant" => {
                let calls = items[at]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| v["type"] == "tool_use")
                    .filter_map(|v| v["id"].as_str());
                let actual: HashSet<_> = items[at + 1..]
                    .iter()
                    .take_while(|v| v["role"] == "user")
                    .flat_map(|v| v["content"].as_array().into_iter().flatten())
                    .filter(|v| v["type"] == "tool_result")
                    .filter_map(|v| v["tool_use_id"].as_str())
                    .collect();
                (
                    calls
                        .filter(|id| !actual.contains(id))
                        .map(str::to_owned)
                        .collect(),
                    at + 1,
                )
            }
            _ => {
                at += 1;
                continue;
            }
        };
        if ids.is_empty() {
            at = end;
            continue;
        }
        let out: Vec<_> = ids.into_iter().map(|id| (id, INTERRUPTED.into())).collect();
        let results = p.results(&out);
        at = end + results.len();
        items.splice(end..end, results);
        changed = true;
    }
    changed
}
pub fn sanitize_unsupported(items: &mut Vec<Value>, detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    let image = ["image", "multimodal", "vision"]
        .iter()
        .any(|s| detail.contains(s));
    let thought = ["reasoning", "signature", "thinking", "encrypted"]
        .iter()
        .any(|s| detail.contains(s));
    if !image && !thought {
        return false;
    }
    let mut changed = false;
    items.retain(|item| {
        if thought && item["type"] == "reasoning" {
            changed = true;
            false
        } else {
            true
        }
    });
    for item in items.iter_mut() {
        let input = item["type"] == "message";
        if thought && let Some(obj) = item.as_object_mut() {
            for k in ["reasoning_content", "reasoning", "reasoning_details"] {
                changed |= obj.remove(k).is_some();
            }
        }
        if let Some(parts) = item["content"].as_array_mut() {
            parts.retain_mut(|part|{
                if image && matches!(part["type"].as_str(),Some("image"|"input_image"|"image_url")){
                    *part=json!({"type":if input{"input_text"}else{"text"},"text":"[An earlier image was removed after the provider rejected it.]"});changed=true;
                }
                if thought && matches!(part["type"].as_str(),Some("thinking"|"redacted_thinking")){changed=true;return false}true
            });
        }
    }
    changed
}

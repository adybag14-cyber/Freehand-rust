use crate::{
    session::Session,
    settings::{Config, Provider},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

impl Config {
    pub fn gateway(&mut self) -> Result<()> {
        let Some(base) = self.gateway["api_base"].as_str() else {
            return Ok(());
        };
        let m = self.model.to_ascii_lowercase();
        self.provider = if m.contains("claude-") {
            Provider::Anthropic
        } else if m.contains("gemini-") {
            Provider::OpenaiChat
        } else {
            Provider::OpenaiResponses
        };
        self.api_base = if self.provider == Provider::Anthropic {
            self.gateway["anthropic_api_base"]
                .as_str()
                .unwrap_or(
                    base.trim_end_matches('/')
                        .strip_suffix("/v1")
                        .unwrap_or(base),
                )
                .into()
        } else {
            base.into()
        };
        self.api_key_env = self.gateway["api_key_env"]
            .as_str()
            .unwrap_or("OPENAI_API_KEY")
            .into();
        self.auth = self.gateway["auth"].as_str().unwrap_or("api_key").into();
        self.accounts = self.gateway["accounts"].clone();
        Ok(())
    }
    pub fn deployment(&self) -> String {
        for (prefix, a) in self.accounts.as_object().into_iter().flatten() {
            if !prefix.is_empty()
                && let Some(suffix) = self.model.strip_prefix(prefix).filter(|v| !v.is_empty())
                && let Some(account) = a.as_str().filter(|s| !s.is_empty())
            {
                return format!("{}/{}@{account}", prefix.trim_end_matches('-'), suffix);
            }
        }
        self.model.clone()
    }
}
fn neutral(items: &[Value]) -> Vec<Value> {
    let mut out = vec![];
    for v in items {
        if matches!(
            v["type"].as_str(),
            Some("function_call" | "function_call_output")
        ) {
            out.push(v.clone());
            continue;
        }
        if v["type"] == "reasoning" {
            continue;
        }
        if v["role"] == "tool" {
            out.push(json!({"type":"function_call_output","call_id":v["tool_call_id"],"output":v["content"]}));
            continue;
        }
        let role = v["role"].as_str().unwrap_or("user");
        let mut parts = vec![];
        let new_text = |text: &str| json!({"type":if role=="assistant"{"output_text"}else{"input_text"},"text":text});
        if let Some(s) = v["content"].as_str().filter(|s| !s.is_empty()) {
            parts.push(new_text(s))
        }
        for b in v["content"].as_array().into_iter().flatten() {
            match b["type"].as_str() {
                Some("input_text" | "output_text" | "text") => {
                    parts.push(new_text(b["text"].as_str().unwrap_or("")))
                }
                Some("input_image") => parts.push(b.clone()),
                Some("image_url") => {
                    parts.push(json!({"type":"input_image","image_url":b["image_url"]["url"]}))
                }
                Some("image") => {
                    if let (Some(m), Some(data)) = (
                        b["source"]["media_type"].as_str(),
                        b["source"]["data"].as_str(),
                    ) {
                        parts.push(json!({"type":"input_image","image_url":format!("data:{m};base64,{data}")}))
                    }
                }
                Some("tool_use" | "tool_result") => {
                    if !parts.is_empty() {
                        out.push(json!({"type":"message","role":role,"content":std::mem::take(&mut parts)}));
                    }
                    if b["type"] == "tool_use" {
                        out.push(json!({"type":"function_call","call_id":b["id"],"name":b["name"],"arguments":b["input"].to_string()}))
                    } else {
                        out.push(json!({"type":"function_call_output","call_id":b["tool_use_id"],"output":b["content"]}))
                    }
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            out.push(json!({"type":"message","role":role,"content":parts}));
        }
        for c in v["tool_calls"].as_array().into_iter().flatten() {
            out.push(json!({"type":"function_call","call_id":c["id"],"name":c["function"]["name"],"arguments":c["function"]["arguments"]}))
        }
    }
    out
}
pub fn convert(items: &[Value], dst: Provider) -> Result<Vec<Value>> {
    let neutral = neutral(items);
    if dst == Provider::OpenaiResponses {
        return Ok(neutral);
    }
    let mut out = Vec::<Value>::new();
    for v in neutral {
        match v["type"].as_str() {
            Some("function_call") => {
                if out.last().is_none_or(|m| m["role"] != "assistant") {
                    out.push(json!({"role":"assistant","content":[]}));
                }
                let m = out.last_mut().unwrap();
                if dst == Provider::Anthropic {
                    let args: Value = serde_json::from_str(v["arguments"].as_str().unwrap_or("{}"))
                        .context("invalid saved tool arguments")?;
                    m["content"].as_array_mut().unwrap().push(
                        json!({"type":"tool_use","id":v["call_id"],"name":v["name"],"input":args}),
                    );
                } else {
                    if !m["tool_calls"].is_array() {
                        m["tool_calls"] = json!([])
                    }
                    m["tool_calls"].as_array_mut().unwrap().push(json!({"id":v["call_id"],"type":"function","function":{"name":v["name"],"arguments":v["arguments"]}}));
                }
            }
            Some("function_call_output") => {
                let data = v["output"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v["output"].to_string());
                if dst == Provider::Anthropic {
                    if out.last().is_none_or(|m| {
                        m["role"] != "user" || m["content"][0]["type"] != "tool_result"
                    }) {
                        out.push(json!({"role":"user","content":[]}));
                    }
                    out.last_mut().unwrap()["content"]
                        .as_array_mut()
                        .unwrap()
                        .push(
                            json!({"type":"tool_result","tool_use_id":v["call_id"],"content":data}),
                        );
                } else {
                    out.push(json!({"role":"tool","tool_call_id":v["call_id"],"content":data}))
                }
            }
            _ => {
                let mut blocks = vec![];
                for p in v["content"].as_array().into_iter().flatten() {
                    if p["type"] == "input_image" {
                        let url = p["image_url"].as_str().context("invalid image")?;
                        if dst == Provider::Anthropic {
                            let (mime, data) = url
                                .strip_prefix("data:")
                                .and_then(|s| s.split_once(";base64,"))
                                .context("Anthropic requires an inline image")?;
                            blocks.push(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}));
                        } else {
                            blocks.push(json!({"type":"image_url","image_url":{"url":url}}))
                        }
                    } else {
                        blocks.push(json!({"type":"text","text":p["text"]}));
                    }
                }
                let role = if v["role"] == "assistant" {
                    "assistant"
                } else {
                    "user"
                };
                out.push(json!({"role":role,"content":blocks}));
            }
        }
    }
    Ok(out)
}
pub fn switch(s: &mut Session, model: &str) -> Result<()> {
    ensure!(!model.trim().is_empty(), "empty model ID");
    let mut next = s.config.clone();
    next.model = model.into();
    next.gateway()?;
    next.resolve()?;
    if next.provider != s.config.provider {
        let mut items = convert(&s.items, next.provider)?;
        items.push(next.provider.message("[harness] the person switched model providers. The editable transcript was converted to this provider's format.",true));
        s.items = items;
        s.accept()?;
        s.persist()?;
    }
    s.config = next;
    s.save_config()?;
    Ok(())
}

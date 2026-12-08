use crate::settings::Config;
use serde_json::{Value, json};
pub fn chat(c: &Config) -> Value {
    let Some(eff) = c.reasoning_effort.as_deref() else {
        return json!({});
    };
    let off = matches!(eff, "none" | "off");
    let model = c
        .model
        .rsplit('/')
        .next()
        .unwrap_or(&c.model)
        .to_ascii_lowercase();
    let m = model.as_str();
    let url = reqwest::Url::parse(&c.api_base).expect("validated");
    let host = url.host_str().unwrap_or("");
    let effort = || json!({"reasoning_effort":eff});
    let thinking = || json!({"thinking":{"type":if off{"disabled"}else{"enabled"}}});
    if host.ends_with("openrouter.ai") {
        return json!({"reasoning":{"effort":eff}});
    }
    if host.ends_with("mistral.ai") && m.starts_with("deepseek-v4") {
        return effort();
    }
    if host.ends_with("deepseek.com") || m.starts_with("deepseek-") {
        let mut v = thinking();
        if !off && (m.starts_with("deepseek-v4") || m.starts_with("deepseek-flash")) {
            v["reasoning_effort"] = eff.into()
        }
        return v;
    }
    if m.starts_with("kimi-") || host.contains("moonshot.") {
        if m.starts_with("kimi-k3") {
            return if off { json!({}) } else { effort() };
        }
        if m.starts_with("kimi-k2.7") {
            return json!({"thinking":{"type":"enabled"}});
        }
        return if m.starts_with("kimi-k2.5") || m.starts_with("kimi-k2.6") {
            thinking()
        } else {
            json!({})
        };
    }
    if m.starts_with("glm-") || host.ends_with("bigmodel.cn") || host.ends_with("z.ai") {
        let mut v = thinking();
        if !off && m.starts_with("glm-5.2") {
            v["reasoning_effort"] = eff.into()
        }
        return v;
    }
    if m.starts_with("minimax-") {
        if m.starts_with("minimax-m3.1") || m == "minimax-m4" {
            return if off { json!({}) } else { effort() };
        }
        if m.starts_with("minimax-m3") {
            return json!({"thinking":{"type":if off{"disabled"}else{"adaptive"}}});
        }
        return json!({});
    }
    if host.ends_with("aliyuncs.com") || host.ends_with("qwencloud.com") {
        let mut v = json!({"enable_thinking":!off});
        if !off && (m.starts_with("qwen3.8") || m.starts_with("qwen4")) {
            v["reasoning_effort"] = eff.into()
        }
        return v;
    }
    if host.ends_with("mistral.ai") {
        return if m.starts_with("mistral-medium-") {
            effort()
        } else {
            json!({})
        };
    }
    if host.ends_with("groq.com") && m.starts_with("gpt-oss") {
        return if off { json!({}) } else { effort() };
    }
    if [
        "gemini-2.5",
        "gemini-3",
        "gemini-4",
        "o1",
        "o3",
        "o4",
        "gpt-5",
        "gpt-6",
        "grok-3-mini",
        "grok-4",
        "qwen3",
        "qwen4",
    ]
    .iter()
    .any(|p| m.starts_with(p))
        || host == "generativelanguage.googleapis.com"
    {
        return if off && host == "generativelanguage.googleapis.com" {
            json!({})
        } else {
            effort()
        };
    }
    json!({})
}

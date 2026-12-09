use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::Value;
use std::fs;

pub fn pretty(v: &impl Serialize) -> Result<String> {
    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    v.serialize(&mut serde_json::Serializer::with_formatter(
        &mut bytes, formatter,
    ))?;
    Ok(String::from_utf8(bytes)?)
}
pub fn text(result: &Value) -> Result<String> {
    let mut parts = Vec::new();
    for p in result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p.is_object())
    {
        let kind = p["type"].as_str().unwrap_or("");
        let s = match kind {
            "text" => p["text"].as_str().unwrap_or("").to_owned(),
            "resource" => p["resource"]["text"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "[resource {}]",
                        p["resource"]["uri"].as_str().unwrap_or("None")
                    )
                }),
            "resource_link" => format!("[resource {}]", p["uri"].as_str().unwrap_or("None")),
            "image" | "audio" if p["data"].as_str().is_some_and(|s| !s.is_empty()) => {
                let mime = p["mimeType"].as_str().unwrap_or("application/octet-stream");
                let ext = mime
                    .split('/')
                    .next_back()
                    .unwrap_or("")
                    .split(['+', ';'])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let ext = if (1..=10).contains(&ext.len())
                    && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    ext.as_str()
                } else {
                    "bin"
                };
                let save = (|| -> Result<_> {
                    let data =
                        STANDARD.decode(p["data"].as_str().context("missing media data")?)?;
                    let dir = tempfile::Builder::new().prefix("freehand-mcp-").tempdir()?;
                    let path = dir.path().join(format!("{kind}-{}.{ext}", parts.len() + 1));
                    fs::write(&path, data)?;
                    let _ = dir.keep();
                    Ok(path)
                })();
                match save {
                    Ok(path) => format!("[{kind} ({mime}) saved to {}]", path.display()),
                    Err(e) => format!("[{kind} ({mime}) could not be saved: {e}]"),
                }
            }
            _ => serde_json::to_string(p)?,
        };
        parts.push(s);
    }
    if parts.is_empty()
        && let Some(v) = result.get("structuredContent").filter(|v| !v.is_null())
    {
        parts.push(pretty(v)?);
    }
    Ok(parts.join("\n"))
}

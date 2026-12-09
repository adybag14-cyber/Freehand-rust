use crate::settings::Provider;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
#[derive(Default)]
pub struct Content {
    pub text: String,
    pub images: Vec<(String, String)>,
}
fn mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}
impl Content {
    pub fn parse(blocks: &Value) -> Result<Self> {
        let mut result = Self::default();
        let mut texts = vec![];
        ensure!(
            blocks.as_array().is_some_and(|v| !v.is_empty()),
            "prompt must be a nonempty list of content blocks."
        );
        for b in blocks.as_array().context("expected a prompt array")? {
            match b["type"].as_str() {
                Some("text") => texts.push(b["text"].as_str().context("expected text")?.into()),
                Some("resource_link") => texts.push(format!(
                    "{}: {}",
                    b["name"].as_str().context("missing name")?,
                    b["uri"].as_str().context("missing URI")?
                )),
                Some("resource" | "image") => {
                    let image = b["type"] == "image";
                    let r = if image { b } else { &b["resource"] };
                    let label = if image {
                        "image"
                    } else {
                        r["uri"].as_str().context("missing URI")?
                    };
                    if !image && let Some(txt) = r["text"].as_str() {
                        texts.push(format!("{label}:\n{txt}"));
                        continue;
                    }
                    let data = r[if image { "data" } else { "blob" }]
                        .as_str()
                        .context("missing base64 payload")?;
                    ensure!(data.len() <= 16 * 1024 * 1024, "payload too large");
                    let raw = STANDARD.decode(data)?;
                    if let Some(expected) =
                        r["mimeType"].as_str().filter(|s| s.starts_with("image/"))
                    {
                        ensure!(mime(&raw) == Some(expected), "image MIME type mismatch");
                        ensure!(result.images.len() < 8, "at most eight images per prompt");
                        result.images.push((expected.into(), data.into()));
                    } else if !image {
                        texts.push(format!("{label}:\n{}", String::from_utf8(raw)?))
                    } else {
                        bail!("missing image MIME type")
                    }
                }
                _ => bail!("unsupported prompt block"),
            }
        }
        result.text = texts.join("\n\n");
        ensure!(
            !result.text.trim().is_empty() || !result.images.is_empty(),
            "empty prompt"
        );
        Ok(result)
    }
    pub fn append_images(&self, provider: Provider, user: &mut Value) {
        if self.images.is_empty() {
            return;
        }
        if let Some(text) = user["content"].as_str() {
            user["content"] = json!([{"type":"text","text":text}]);
        }
        let parts = user["content"].as_array_mut().unwrap();
        for (mime, data) in &self.images {
            let url = || format!("data:{mime};base64,{data}");
            parts.push(match provider {
                Provider::OpenaiResponses => json!({"type":"input_image","image_url":url()}),
                Provider::OpenaiChat | Provider::Copilot => {
                    json!({"type":"image_url","image_url":{"url":url()}})
                }
                Provider::Anthropic => {
                    json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}})
                }
            })
        }
    }
}

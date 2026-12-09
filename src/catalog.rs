use crate::settings;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
pub fn sync(home: &Path, url: Option<&str>) -> Result<usize> {
    let cfg = settings::optional(&home.join("config.json"))?;
    let url = url
        .or_else(|| {
            cfg.get("model_catalog_url")
                .map(|v| v.as_str().unwrap_or(""))
        })
        .unwrap_or("https://models.dev/api.json");
    if url.is_empty() {
        return Ok(0);
    }
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()?;
    let raw: Value = http.get(url).send()?.error_for_status()?.json()?;
    let _guard = settings::lock(home, "config.lock", true)?;
    let path = home.join("models.json");
    let mut cache = settings::optional(&path)?;
    let mut names = std::collections::BTreeSet::new();
    for p in raw
        .as_object()
        .context("expected a model catalog object")?
        .values()
    {
        let Some(models) = p["models"].as_object() else {
            continue;
        };
        for (name, m) in models {
            let mut info = json!({});
            for (k, dest) in [
                ("context", "context_window"),
                ("output", "max_output_tokens"),
            ] {
                if let Some(n) = m["limit"][k].as_u64() {
                    info[dest] = json!(n)
                }
            }
            if let Some(n) = m["name"].as_str() {
                info["display_name"] = n.into()
            }
            for k in ["reasoning", "tool_call", "attachment", "modalities"] {
                if let Some(v) = m.get(k) {
                    info[k] = v.clone()
                }
            }
            let cost = &m["cost"];
            if let (Some(i), Some(o)) = (cost["input"].as_f64(), cost["output"].as_f64()) {
                info["pricing"] = json!({"input":i/1e6,"output":o/1e6,"cached_input":cost["cache_read"].as_f64().unwrap_or(0.)/1e6,"cache_write":cost["cache_write"].as_f64().unwrap_or(i)/1e6});
            }
            for key in [name.as_str(), name.rsplit('/').next().unwrap()] {
                names.insert(key.to_owned());
                let entry = &mut cache["models"][key];
                if !entry.is_object() {
                    *entry = json!({})
                }
                entry
                    .as_object_mut()
                    .unwrap()
                    .extend(info.as_object().unwrap().clone());
            }
        }
    }
    settings::save(&path, &cache)?;
    Ok(names.len())
}

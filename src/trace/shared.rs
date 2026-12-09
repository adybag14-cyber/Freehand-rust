use super::{digest, format};
use crate::{auth, settings};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};

fn lines(path: &Path, mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
    if path.is_file() {
        for line in BufReader::new(fs::File::open(path)?).lines() {
            if let Ok(v) = serde_json::from_str(&line?) {
                visit(v)?;
            }
        }
    }
    Ok(())
}
fn append(path: &Path, v: &Value) -> Result<()> {
    let mut opt = fs::OpenOptions::new();
    opt.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    let mut f = opt.open(path)?;
    let mut data = format::json(v, true);
    data.push('\n');
    f.write_all(data.as_bytes())?;
    Ok(())
}
fn put(dir: &Path, v: &Value) -> Result<String> {
    let hash = digest(format::json(v, true).as_bytes());
    let mark = dir.join(".indexed").join(&hash);
    if !mark.try_exists()? {
        append(&dir.join("blobs.jsonl"), &json!({"h":hash,"v":v}))?;
        settings::write(&mark, b"")?;
    }
    Ok(hash)
}
#[derive(Default)]
pub struct Reader {
    pub requests: BTreeMap<u64, Value>,
    pub outcomes: BTreeMap<u64, Vec<Value>>,
    pub edits: Vec<Value>,
    blobs: BTreeMap<String, Value>,
}
impl Reader {
    pub fn open(dir: &Path) -> Result<Self> {
        let mut r = Self::default();
        let mut prev = Vec::new();
        lines(&dir.join("requests.jsonl"), |mut v| {
            let n = v["n"].as_u64().unwrap_or_default();
            match v["kind"].as_str() {
                Some("request") => {
                    let keep = v["keep"].as_u64().context("missing trace prefix length")? as usize;
                    ensure!(keep <= prev.len(), "invalid prefix length in request {n}");
                    prev.truncate(keep);
                    prev.extend(
                        v["add"]
                            .as_array()
                            .context("invalid trace additions")?
                            .iter()
                            .cloned(),
                    );
                    v["list"] = json!(prev);
                    r.requests.insert(n, v);
                }
                Some("response") => r.outcomes.entry(n).or_default().push(v),
                Some("edit") => r.edits.push(v),
                _ => {}
            }
            Ok(())
        })?;
        lines(&dir.join("blobs.jsonl"), |v| {
            if let Some(h) = v["h"].as_str() {
                r.blobs.insert(h.into(), v["v"].clone());
            }
            Ok(())
        })?;
        Ok(r)
    }
    pub fn body(&self, n: u64) -> Result<Value> {
        let rec = self.requests.get(&n).context("missing trace request")?;
        let blob = |k: &Value| {
            self.blobs
                .get(k.as_str().context("invalid blob reference")?)
                .cloned()
                .context("missing trace blob")
        };
        let mut frame = blob(&rec["frame"])?;
        let mut items = rec["list"]
            .as_array()
            .unwrap()
            .iter()
            .map(blob)
            .collect::<Result<Vec<_>>>()?;
        for v in rec["cache_points"].as_array().into_iter().flatten() {
            let i = v.as_u64().context("invalid cache point")? as usize;
            let block = items
                .get_mut(i)
                .and_then(|v| v["content"].as_array_mut())
                .and_then(|a| a.last_mut())
                .context("missing cached content block")?;
            block["cache_control"] = json!({"type":"ephemeral"});
        }
        frame[rec["key"].as_str().context("invalid trace key")?] = json!(items);
        Ok(frame)
    }
    pub fn valid(&self, n: u64, body: &Value) -> bool {
        self.requests[&n]["sha"] == digest(format::json(body, false).as_bytes())
    }
}
pub fn begin(dir: &Path, body: &Value, turn: u64, min_next: u64) -> Result<u64> {
    let log = dir.join("requests.jsonl");
    let cursor_path = dir.join(".last-request.json");
    let size = fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    let cursor = settings::optional(&cursor_path)?;
    let (previous, last) = if cursor["size"].as_u64() == Some(size) {
        (
            cursor["list"].as_array().cloned().unwrap_or_default(),
            cursor["n"].as_u64().unwrap_or(0),
        )
    } else {
        let mut list = vec![];
        let mut last = 0;
        lines(&log, |v| {
            if v["kind"] == "request" {
                let keep = v["keep"].as_u64().context("missing prefix")? as usize;
                ensure!(keep <= list.len(), "invalid trace prefix");
                list.truncate(keep);
                list.extend(
                    v["add"]
                        .as_array()
                        .context("invalid additions")?
                        .iter()
                        .cloned(),
                );
                last = v["n"].as_u64().context("missing request number")?;
            }
            Ok(())
        })?;
        (list, last)
    };
    let n = min_next.max(last + 1);
    let key = if body.get("input").is_some() {
        "input"
    } else {
        "messages"
    };
    let mut frame = body.clone();
    frame[key] = json!("<items>");
    let hashes = body[key]
        .as_array()
        .context("missing trace items")?
        .iter()
        .map(|v| put(dir, v).map(Value::from))
        .collect::<Result<Vec<_>>>()?;
    let keep = hashes
        .iter()
        .zip(previous.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let data = format::json(body, false);
    append(
        &log,
        &json!({"kind":"request","n":n,"ts":auth::now(),"turn":turn,"frame":put(dir,&frame)?,"key":key,"keep":keep,"add":&hashes[keep..],"items":hashes.len(),"bytes":data.len(),"sha":digest(data.as_bytes())}),
    )?;
    settings::save(
        &cursor_path,
        &json!({"size":fs::metadata(log)?.len(),"n":n,"list":hashes}),
    )?;
    Ok(n)
}
pub fn finish(dir: &Path, n: u64, outcome: Value) -> Result<()> {
    let data = &outcome["response"];
    let mut usage = data["usage"].clone();
    if usage["prompt_tokens"].is_number() {
        usage["input_tokens"] = usage["prompt_tokens"].clone();
        usage["output_tokens"] = usage["completion_tokens"].clone();
    }
    let output = if let Some(v) = data["output"].as_array() {
        v.clone()
    } else if data["choices"][0]["message"].is_object() {
        vec![data["choices"][0]["message"].clone()]
    } else {
        data["content"].as_array().cloned().unwrap_or_default()
    };
    let ok = matches!(outcome["status"].as_str(), Some("websocket" | "received"));
    let mut rec = json!({"kind":"response","n":n,"ts":auth::now(),"ok":ok});
    if ok {
        rec["usage"] = usage;
        rec["output"] = json!(
            output
                .iter()
                .map(|v| put(dir, v))
                .collect::<Result<Vec<_>>>()?
        )
    } else {
        rec["status"] = outcome["code"].clone();
        rec["error_type"] = outcome["status"].clone();
    }
    append(&dir.join("requests.jsonl"), &rec)?;
    // Updating the cursor after a response avoids rereading the append-only log on the usual path.
    let p = dir.join(".last-request.json");
    let mut cursor = settings::optional(&p)?;
    if cursor["n"] == n {
        cursor["size"] = json!(fs::metadata(dir.join("requests.jsonl"))?.len());
        settings::save(&p, &cursor)?;
    }
    Ok(())
}

pub fn record_edit(dir: &Path, turn: u64, when: &str, old: &[Value], new: &[Value]) -> Result<()> {
    use std::collections::HashSet;
    let old = old
        .iter()
        .map(|v| put(dir, v))
        .collect::<Result<Vec<_>>>()?;
    let new = new
        .iter()
        .map(|v| put(dir, v))
        .collect::<Result<Vec<_>>>()?;
    let before: HashSet<_> = old.iter().collect();
    let after: HashSet<_> = new.iter().collect();
    append(
        &dir.join("requests.jsonl"),
        &json!({"kind":"edit","turn":turn,"when":when,"ts":auth::now(),"removed":old.iter().filter(|v|!after.contains(v)).collect::<Vec<_>>(),"added":new.iter().filter(|v|!before.contains(v)).collect::<Vec<_>>(),"after":new}),
    )
}

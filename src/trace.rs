use crate::{session, settings};
pub mod format;
mod shared;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn load_blob(dir: &Path, h: &Value) -> Result<Value> {
    let h = h.as_str().context("missing trace hash")?;
    ensure!(
        h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()),
        "bad blob hash"
    );
    let bytes = fs::read(dir.join("blobs").join(h))?;
    ensure!(digest(&bytes) == h, "corrupt trace blob {h}");
    Ok(serde_json::from_slice(&bytes)?)
}
pub struct Attempt {
    dir: PathBuf,
    pub number: u64,
}
fn numbers(dir: &Path) -> Result<Vec<u64>> {
    let mut nums = Vec::new();
    if dir.is_dir() {
        for e in fs::read_dir(dir)? {
            let name = e?.file_name();
            if let Some(s) = name.to_str().and_then(|s| s.strip_suffix(".request.json"))
                && let Ok(n) = s.parse()
            {
                nums.push(n)
            }
        }
    }
    nums.sort_unstable();
    Ok(nums)
}
impl Attempt {
    pub fn begin(home: &Path, id: &str, body: &Value) -> Result<Option<Self>> {
        if !home.join("sessions").join(id).is_dir() {
            return Ok(None);
        }
        let dir = home.join("trace").join(id);
        let guard = settings::lock(&dir, "trace.lock", true)?;
        let min_next = numbers(&dir)?.last().copied().unwrap_or(0) + 1;
        let meta = settings::optional(&home.join("sessions").join(id).join(".state/meta.json"))?;
        let number = shared::begin(&dir, body, meta["turn"].as_u64().unwrap_or(0) + 1, min_next)?;
        drop(guard);
        Ok(Some(Self { dir, number }))
    }
    pub fn finish(&self, outcome: Value) -> Result<()> {
        let _lock = settings::lock(&self.dir, "trace.lock", true)?;
        shared::finish(&self.dir, self.number, outcome)
    }
}
fn rebuild(dir: &Path, n: u64) -> Result<Value> {
    let v = settings::read(&dir.join(format!("{n}.request.json")))?;
    let mut body = load_blob(dir, &v["frame"])?;
    let items = v["items"]
        .as_array()
        .context("missing trace items")?
        .iter()
        .map(|h| load_blob(dir, h))
        .collect::<Result<Vec<_>>>()?;
    body[v["key"].as_str().context("missing item key")?] = json!(items);
    ensure!(
        v["sha"] == digest(&serde_json::to_vec(&body)?),
        "request {n} differs from recorded SHA-256"
    );
    Ok(body)
}
pub fn show(
    home: &Path,
    cwd: &Path,
    id: Option<&str>,
    request: Option<u64>,
    verify: bool,
    output: Option<&Path>,
) -> Result<()> {
    let entry = match id {
        Some(s) => session::find(home, s)?,
        None => session::entries(home)?
            .into_iter()
            .find(|e| e.cwd == cwd)
            .ok_or_else(|| {
                crate::CommandExit(1, "No session here yet (pass a session ID).".into())
            })?,
    };
    let dir = home.join("trace").join(&entry.id);
    let reader = shared::Reader::open(&dir)?;
    let mut ns = numbers(&dir)?;
    ns.extend(reader.requests.keys().copied());
    ns.sort();
    ns.dedup();
    if ns.is_empty() {
        return Err(crate::CommandExit(
            1,
            format!(
                "{} has no call trace: sessions record one from this version of Freehand on.",
                entry.id
            ),
        )
        .into());
    }
    let body = |n| {
        if reader.requests.contains_key(&n) {
            reader.body(n)
        } else {
            rebuild(&dir, n)
        }
    };
    let valid = |n, v: &Value| !reader.requests.contains_key(&n) || reader.valid(n, v);
    if let Some(n) = request {
        if !ns.contains(&n) {
            return Err(crate::CommandExit(
                1,
                format!(
                    "No request {n}; this session has 1 to {}.",
                    ns.last().unwrap()
                ),
            )
            .into());
        }
        let v = body(n)?;
        let text = crate::mcp::output::pretty(&v)? + "\n";
        if let Some(p) = output {
            settings::write(&std::path::absolute(p)?, text.as_bytes())?;
            println!(
                "Request {n} written to {}{}",
                p.display(),
                if valid(n, &v) {
                    ""
                } else {
                    " (it does NOT match the recorded hash)"
                }
            );
        } else {
            print!("{text}")
        }
    } else if verify {
        let bad: Vec<_> = ns
            .iter()
            .filter(|n| !body(**n).is_ok_and(|v| valid(**n, &v)))
            .map(ToString::to_string)
            .collect();
        println!(
            "{} of {} requests rebuild exactly as sent{}",
            ns.len() - bad.len(),
            ns.len(),
            if bad.is_empty() {
                String::new()
            } else {
                format!("; these do not: {}", bad.join(", "))
            }
        );
        if !bad.is_empty() {
            return Err(crate::CommandExit(1, String::new()).into());
        }
    } else {
        let failed = reader
            .outcomes
            .values()
            .flatten()
            .filter(|v| v["ok"] == false)
            .count();
        let size: u64 = fs::read_dir(&dir)?
            .flatten()
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .sum();
        println!(
            "{} · {} requests ({failed} failed) · {} context edits · trace {:.1} MB",
            entry.id,
            ns.len(),
            reader.edits.len(),
            size as f64 / 1e6
        );
        println!(
            "{:>4}  {:>4}  {:>5}  {:>4}  outcome",
            "#", "turn", "items", "new"
        );
        for n in ns {
            if let Some(rec) = reader.requests.get(&n) {
                let o = reader.outcomes.get(&n).and_then(|v| v.last());
                let what = match o {
                    Some(v) if v["ok"] == true => format!(
                        "ok · {} in, {} out",
                        crate::presentation::number(
                            v["usage"]["input_tokens"].as_u64().unwrap_or(0)
                        ),
                        crate::presentation::number(
                            v["usage"]["output_tokens"].as_u64().unwrap_or(0)
                        )
                    ),
                    Some(v) => format!(
                        "failed: {}",
                        v["status"]
                            .as_u64()
                            .map(|v| v.to_string())
                            .or_else(|| v["error_type"].as_str().map(str::to_owned))
                            .unwrap_or("no answer".into())
                    ),
                    None => "no outcome (cut short)".into(),
                };
                println!(
                    "{n:>4}  {:>4}  {:>5}  {:>4}  {what}",
                    rec["turn"].as_u64().unwrap_or(0),
                    rec["items"].as_u64().unwrap_or(0),
                    rec["add"].as_array().map(Vec::len).unwrap_or(0)
                );
            } else {
                println!("{n:>4}  legacy Rust request");
            }
        }
        println!(
            "freehand trace ID --request N prints a request exactly as sent; --verify checks them all."
        );
    }
    Ok(())
}

pub fn edit(session_dir: &Path, turn: u64, when: &str, old: &[Value], new: &[Value]) -> Result<()> {
    let home = session_dir
        .parent()
        .and_then(Path::parent)
        .context("invalid session directory")?;
    let dir = home
        .join("trace")
        .join(session_dir.file_name().context("invalid session ID")?);
    let _lock = settings::lock(&dir, "trace.lock", true)?;
    shared::record_edit(&dir, turn, when, old, new)
}

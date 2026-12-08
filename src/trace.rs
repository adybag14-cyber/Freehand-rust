use crate::{auth, session, settings};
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
fn blob(dir: &Path, v: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(v)?;
    let hash = digest(&bytes);
    let path = dir.join("blobs").join(&hash);
    if !path.try_exists()? {
        settings::write(&path, &bytes)?
    }
    Ok(hash)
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
        let number = numbers(&dir)?.last().copied().unwrap_or_default() + 1;
        let mut frame = body.clone();
        let key = if frame.get("input").is_some() {
            "input"
        } else {
            "messages"
        };
        let list = std::mem::take(frame.get_mut(key).context("missing request items")?);
        let hashes = list
            .as_array()
            .context("invalid request items")?
            .iter()
            .map(|v| blob(&dir, v))
            .collect::<Result<Vec<_>>>()?;
        let bytes = serde_json::to_vec(body)?;
        settings::save(
            &dir.join(format!("{number}.request.json")),
            &json!({"ts":auth::now(),"key":key,"items":hashes,"frame":blob(&dir,&frame)?,"sha":digest(&bytes),"bytes":bytes.len()}),
        )?;
        drop(guard);
        Ok(Some(Self { dir, number }))
    }
    pub fn finish(&self, outcome: Value) -> Result<()> {
        settings::save(
            &self.dir.join(format!("{}.response.json", self.number)),
            &outcome,
        )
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
            .context("no session in this directory")?,
    };
    let dir = home.join("trace").join(&entry.id);
    let ns = numbers(&dir)?;
    if let Some(n) = request {
        let body = rebuild(&dir, n)?;
        if let Some(p) = output {
            settings::save(&std::path::absolute(p)?, &body)?
        } else {
            println!("{}", serde_json::to_string_pretty(&body)?)
        }
    } else {
        ensure!(output.is_none(), "-o requires --request");
        for n in &ns {
            let v = settings::read(&dir.join(format!("{n}.request.json")))?;
            if verify {
                rebuild(&dir, *n)?;
            }
            let outcome = settings::optional(&dir.join(format!("{n}.response.json")))?;
            println!(
                "{n}\t{} bytes\t{}",
                v["bytes"],
                outcome["status"].as_str().unwrap_or("interrupted")
            );
        }
        if verify {
            println!("Verified {} request hashes", ns.len())
        }
    }
    Ok(())
}

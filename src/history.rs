use crate::{session, settings};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};
const NAME: &str = "history.jsonl";
pub fn append(dir: &Path, values: &[Value]) -> Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(dir.join(NAME))?;
    let mut data = serde_json::to_vec(values)?;
    data.push(b'\n');
    file.write_all(&data)?;
    Ok(())
}
pub fn seed(dir: &Path, values: &[Value]) -> Result<()> {
    if !dir.join(NAME).try_exists()? {
        append(dir, values)?
    }
    Ok(())
}
pub fn read(dir: &Path) -> Result<Vec<Value>> {
    if !dir.join(NAME).is_file() {
        return session::items(settings::read(&dir.join("transcript.json"))?);
    }
    let file = fs::File::open(dir.join(NAME))?;
    let mut items = vec![];
    let mut reader = BufReader::new(file);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if line.ends_with('\n') {
            items.extend(serde_json::from_str::<Vec<Value>>(&line)?);
        }
    }
    Ok(items)
}
pub fn fork(from: &Path, to: &Path) -> Result<()> {
    for name in [NAME, "prompt.md", "snapshot-excludes.json"] {
        let src = from.join(name);
        if src.is_file() {
            fs::copy(src, to.join(name))?;
        }
    }
    for folder in ["snapshots", "attachments", "images"] {
        let src = from.join(folder);
        if !src.is_dir() || fs::symlink_metadata(&src)?.file_type().is_symlink() {
            continue;
        }
        let dst = to.join(folder);
        fs::create_dir_all(&dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            if e.file_type()?.is_file() {
                fs::copy(e.path(), dst.join(e.file_name()))?;
            }
        }
    }
    Ok(())
}
pub fn length(dir: &Path) -> u64 {
    fs::metadata(dir.join(NAME)).map(|m| m.len()).unwrap_or(0)
}
pub fn truncate(dir: &Path, len: u64) -> Result<()> {
    if dir.join(NAME).is_file() {
        let file = fs::OpenOptions::new().write(true).open(dir.join(NAME))?;
        ensure!(
            file.metadata()?.len() >= len,
            "session history is shorter than this checkpoint"
        );
        file.set_len(len)?;
    }
    Ok(())
}
pub fn text(item: &Value) -> String {
    if let Some(t) = item["content"].as_str() {
        return t.into();
    }
    item["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

use crate::{session, settings};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};
pub mod journal;
const NAME: &str = "history.jsonl";
pub fn append(dir: &Path, values: &[Value]) -> Result<()> {
    let first = length(dir) == 0;
    write_history(dir, values)?;
    journal::append(dir, values, first)
}
fn write_history(dir: &Path, values: &[Value]) -> Result<()> {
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
        write_history(
            dir,
            &crate::presentation::journal(dir)?.unwrap_or_else(|| values.to_vec()),
        )?
    }
    Ok(())
}
pub fn read(dir: &Path) -> Result<Vec<Value>> {
    if !dir.join(NAME).is_file() {
        if let Some(rows) = crate::presentation::journal(dir)? {
            return Ok(rows);
        }
        if dir.join("transcript.json").is_file() {
            return session::items(settings::read(&dir.join("transcript.json"))?);
        }
        return Ok(vec![]);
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
    for name in [
        NAME,
        "prompt.md",
        "task.md",
        "snapshot-excludes.json",
        "snapshots.json",
        "messages.json",
    ] {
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
    if from.join("snapshots.git/HEAD").is_file() {
        let src = from.join("snapshots.git");
        ensure!(
            src.canonicalize()? == from.canonicalize()?.join("snapshots.git"),
            "unexpected legacy snapshot location"
        );
        let out = std::process::Command::new("git")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(["clone", "--bare", "--no-hardlinks", "--local", "--"])
            .arg(src)
            .arg(to.join("snapshots.git"))
            .output()?;
        ensure!(
            out.status.success(),
            "could not copy the session's private Git checkpoints"
        );
    }
    let rows = read(from)?;
    if !to.join(NAME).is_file() {
        write_history(to, &rows)?;
    }
    journal::append(to, &rows, true)?;
    Ok(())
}
pub fn length(dir: &Path) -> u64 {
    fs::metadata(dir.join(NAME)).map(|m| m.len()).unwrap_or(0)
}
pub fn rewrite(dir: &Path, rows: &[Value]) -> Result<()> {
    let mut data = serde_json::to_vec(rows)?;
    data.push(b'\n');
    settings::write(&dir.join(NAME), &data)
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

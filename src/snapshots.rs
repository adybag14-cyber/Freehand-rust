use crate::{session::Session, settings};
use anyhow::{Context, Result, ensure};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::Command,
};

const LIMIT: u64 = 1 << 20;
#[cfg(test)]
mod tests;
type Tree = BTreeMap<String, Version>;
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Version {
    hash: String,
    mode: u32,
    #[serde(default)]
    link: Option<bool>,
}
#[derive(Serialize, Deserialize)]
struct Checkpoint {
    #[serde(default)]
    history_bytes: Option<u64>,
    before: Tree,
    after: Option<Tree>,
    transcript: Vec<Value>,
}
fn store(s: &Session) -> Result<PathBuf> {
    let home = s
        .dir
        .parent()
        .and_then(Path::parent)
        .context("invalid session directory")?;
    let hash = format!("{:x}", Sha256::digest(s.cwd.to_string_lossy().as_bytes()));
    Ok(home.join("snapshots").join(&hash[..24]))
}
fn regular(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    m.is_file() && !m.file_type().is_symlink()
}
fn mode(m: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        u32::from(m.permissions().readonly())
    }
}
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let mut p = fs::metadata(path)?.permissions();
        p.set_readonly(mode != 0);
        fs::set_permissions(path, p)?;
    }
    Ok(())
}
fn snapshot(s: &Session) -> Result<Tree> {
    let store = store(s)?;
    // Walks operate on regular files only and never enter the state directory or a linked directory.
    let home = s.dir.parent().and_then(Path::parent).unwrap().to_owned();
    let mut ignored: BTreeSet<String> = if s.dir.join("snapshot-excludes.json").is_file() {
        serde_json::from_value(settings::read(&s.dir.join("snapshot-excludes.json"))?)?
    } else {
        BTreeSet::new()
    };
    let previous = ignored.len();
    let mut tree = Tree::new();
    let mut builder = WalkBuilder::new(&s.cwd);
    builder
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .filter_entry(move |e| {
            !e.path().starts_with(&home)
                && !matches!(
                    e.file_name().to_str(),
                    Some(
                        ".git"
                            | "node_modules"
                            | ".venv"
                            | "venv"
                            | "__pycache__"
                            | ".mypy_cache"
                            | ".pytest_cache"
                            | ".ruff_cache"
                            | ".tox"
                            | ".DS_Store"
                            | "target"
                    )
                )
        });
    for entry in builder.build() {
        let e = entry?;
        if !e.file_type().is_some_and(|t| t.is_file() || t.is_symlink()) {
            continue;
        }
        let p = e.path();
        let Some(name) = p.strip_prefix(&s.cwd)?.to_str() else {
            continue;
        };
        if ignored.contains(name) {
            continue;
        }
        let m = fs::symlink_metadata(p)?;
        let (data, link) = if m.file_type().is_symlink() {
            let target = fs::read_link(p)?;
            #[cfg(windows)]
            let directory = {
                use std::os::windows::fs::FileTypeExt;
                m.file_type().is_symlink_dir()
            };
            #[cfg(not(windows))]
            let directory = false;
            (link_bytes(&target), Some(directory))
        } else {
            if !regular(&m) {
                continue;
            }
            if m.len() > LIMIT {
                ignored.insert(name.into());
                continue;
            }
            let mut data = Vec::new();
            fs::File::open(p)?.take(LIMIT + 1).read_to_end(&mut data)?;
            (data, None)
        };
        if data.len() as u64 > LIMIT {
            ignored.insert(name.into());
            continue;
        }
        let hash = format!("{:x}", Sha256::digest(&data));
        let blob = store.join("blobs").join(&hash);
        if !blob.try_exists()? {
            settings::write(&blob, &data)?
        }
        tree.insert(
            name.into(),
            Version {
                hash,
                mode: mode(&m),
                link,
            },
        );
    }
    if previous != ignored.len() {
        settings::save(&s.dir.join("snapshot-excludes.json"), &ignored)?
    }
    Ok(tree)
}
fn entries(s: &Session) -> Result<Vec<PathBuf>> {
    let dir = s.dir.join("snapshots");
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    let mut files = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    files.retain(|p| p.extension().is_some_and(|e| e == "json"));
    files.sort();
    Ok(files)
}
pub fn start(s: &Session) -> Result<Option<PathBuf>> {
    if std::env::home_dir().as_deref() == Some(s.cwd.as_path()) {
        return Ok(None);
    }
    let store = store(s)?;
    settings::write(&store.join("workdir"), s.cwd.to_string_lossy().as_bytes())?;
    let n = entries(s)?.len() + 1;
    let p = s.dir.join("snapshots").join(format!("{n:09}.json"));
    settings::save(
        &p,
        &Checkpoint {
            history_bytes: Some(crate::history::length(&s.dir)),
            before: snapshot(s)?,
            after: None,
            transcript: s.items.clone(),
        },
    )?;
    Ok(Some(p))
}
pub fn finish(s: &Session, path: &Path) -> Result<()> {
    let mut cp: Checkpoint = serde_json::from_value(settings::read(path)?)?;
    cp.after = Some(snapshot(s)?);
    settings::save(path, &cp)
}
fn changed(before: &Tree, after: &Tree) -> BTreeSet<String> {
    before
        .keys()
        .chain(after.keys())
        .filter(|k| before.get(*k) != after.get(*k))
        .cloned()
        .collect()
}
fn check_path(cwd: &Path, name: &str) -> Result<PathBuf> {
    let name = Path::new(name);
    ensure!(
        name.components()
            .all(|c| matches!(c,Component::Normal(n) if n!=".git")),
        "invalid snapshot path"
    );
    let mut p = cwd.to_owned();
    for c in name.components() {
        p.push(c);
        if let Ok(m) = fs::symlink_metadata(&p) {
            if p == cwd.join(name) && m.file_type().is_symlink() {
                continue;
            }
            ensure!(
                !m.file_type().is_symlink(),
                "refusing to follow a symlink: {}",
                p.display()
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(m.file_attributes() & 0x400 == 0, "refusing a reparse point");
            }
        }
    }
    Ok(p)
}
fn bytes(s: &Session, v: Option<&Version>) -> Result<Vec<u8>> {
    let Some(v) = v else { return Ok(vec![]) };
    ensure!(
        v.hash.len() == 64 && v.hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid snapshot hash"
    );
    let data = fs::read(store(s)?.join("blobs").join(&v.hash))?;
    ensure!(
        format!("{:x}", Sha256::digest(&data)) == v.hash,
        "corrupt snapshot blob"
    );
    Ok(data)
}
pub fn diff(s: &Session, arg: &str) -> Result<String> {
    let files = entries(s)?;
    let cp = if arg == "all" {
        files.first()
    } else {
        files.last()
    }
    .context("no snapshots for this session")?;
    let cp: Checkpoint = serde_json::from_value(settings::read(cp)?)?;
    let now = snapshot(s)?;
    let mut result = String::new();
    let detail = !arg.is_empty() && arg != "all";
    for name in changed(&cp.before, &now) {
        let left = cp.before.get(&name);
        let right = now.get(&name);
        result.push_str(&format!(
            "{} {name}\n",
            if left.is_none() {
                "A"
            } else if right.is_none() {
                "D"
            } else {
                "M"
            }
        ));
        if detail && name == arg {
            let dir = tempfile::tempdir()?;
            let a = dir.path().join("before");
            let b = dir.path().join("after");
            fs::write(&a, bytes(s, left)?)?;
            fs::write(&b, bytes(s, right)?)?;
            let output = Command::new("git")
                .args(["diff", "--no-index", "--no-ext-diff", "--no-textconv", "--"])
                .args([a, b])
                .output()?;
            ensure!(
                matches!(output.status.code(), Some(0 | 1)),
                "git diff failed"
            );
            result.push_str(&String::from_utf8_lossy(&output.stdout));
        }
    }
    Ok(result)
}
pub fn undo(s: &mut Session) -> Result<usize> {
    let files = entries(s)?;
    let latest = files.last().context("no snapshot to undo")?;
    rewind(s, latest, true, true)
}
pub fn choices(s: &Session) -> Result<Vec<(PathBuf, String)>> {
    let mut rows = vec![];
    for (i, p) in entries(s)?.into_iter().enumerate() {
        let cp: Checkpoint = serde_json::from_value(settings::read(&p)?)?;
        let next = if let Some(offset) = cp.history_bytes {
            use std::io::{BufRead, BufReader, Seek, SeekFrom};
            fs::File::open(s.dir.join("history.jsonl"))
                .ok()
                .and_then(|mut f| {
                    f.seek(SeekFrom::Start(offset)).ok()?;
                    let mut line = String::new();
                    BufReader::new(f).read_line(&mut line).ok()?;
                    let group: Vec<Value> = serde_json::from_str(&line).ok()?;
                    let text = crate::history::text(group.first()?);
                    Some(text.rsplit("</context>").next()?.trim().to_owned())
                })
        } else {
            None
        };
        rows.push((p, next.unwrap_or_else(|| format!("Turn {}", i + 1))));
    }
    Ok(rows)
}
pub fn rewind(
    s: &mut Session,
    selected: &Path,
    restore_files: bool,
    restore_history: bool,
) -> Result<usize> {
    let files = entries(s)?;
    let index = files
        .iter()
        .position(|p| p == selected)
        .context("snapshot no longer exists")?;
    let cp: Checkpoint = serde_json::from_value(settings::read(selected)?)?;
    let now = if restore_files {
        snapshot(s)?
    } else {
        Tree::new()
    };
    let excluded_path = s.dir.join("snapshot-excludes.json");
    let excluded: BTreeSet<String> = if excluded_path.is_file() {
        serde_json::from_value(settings::read(&excluded_path)?)?
    } else {
        BTreeSet::new()
    };
    let mut restored = now.clone();
    let mut conflicts = BTreeSet::new();
    if restore_files {
        for checkpoint in files[index..].iter().rev() {
            let turn: Checkpoint = serde_json::from_value(settings::read(checkpoint)?)?;
            let after = turn
                .after
                .as_ref()
                .context("interrupted turn has no after snapshot")?;
            for name in changed(&turn.before, after) {
                if excluded.contains(&name) {
                    continue;
                }
                let before = turn.before.get(&name);
                let after = after.get(&name);
                let current = restored.get(&name);
                if current == before {
                    continue;
                }
                let mut desired = before.cloned();
                if current != after {
                    if let (Some(a), Some(c), Some(b)) = (after, current, before)
                        && a.link.is_none()
                        && b.link.is_none()
                        && c.link.is_none()
                    {
                        let temp = tempfile::tempdir()?;
                        let paths = ["current", "after", "before"].map(|f| temp.path().join(f));
                        for (p, v) in paths.iter().zip([c, a, b]) {
                            fs::write(p, bytes(s, Some(v))?)?
                        }
                        let out = Command::new("git")
                            .args(["merge-file", "-p", "--"])
                            .args(&paths)
                            .output()?;
                        if out.status.success() {
                            let hash = format!("{:x}", Sha256::digest(&out.stdout));
                            settings::write(&store(s)?.join("blobs").join(&hash), &out.stdout)?;
                            desired = Some(Version {
                                hash,
                                link: None,
                                mode: if a.mode == b.mode { c.mode } else { b.mode },
                            });
                        } else {
                            conflicts.insert(name);
                            continue;
                        }
                    } else {
                        conflicts.insert(name);
                        continue;
                    }
                }
                if let Some(version) = desired {
                    restored.insert(name, version);
                } else {
                    restored.remove(&name);
                }
            }
        }
    }
    let mut updates = Vec::new();
    for name in changed(&now, &restored) {
        let path = check_path(&s.cwd, &name)?;
        if !now.contains_key(&name) && path.try_exists()? {
            conflicts.insert(name);
            continue;
        }
        let orig = now.get(&name).cloned();
        let dest = restored.get(&name);
        if let Some(v) = dest {
            bytes(s, Some(v))?;
        }
        updates.push((path, dest.cloned(), orig));
    }
    let conflicts = conflicts.into_iter().collect::<Vec<_>>();
    ensure!(
        conflicts.is_empty(),
        "undo conflict: {}",
        conflicts.join(", ")
    );
    let mut applied = Vec::new();
    for (path, dest, original) in &updates {
        let result = restore(s, path, dest.as_ref());
        if let Err(e) = result {
            restore(s, path, original.as_ref())?;
            for (p, old) in applied.into_iter().rev() {
                restore(s, p, old)?;
            }
            return Err(e);
        }
        applied.push((path.as_path(), original.as_ref()));
    }
    if restore_history {
        if let Some(len) = cp.history_bytes {
            crate::history::truncate(&s.dir, len)?;
        }
        s.items = cp.transcript;
        s.accept()?;
        s.persist()?;
        for file in &files[index..] {
            fs::remove_file(file)?
        }
    }
    Ok(updates.len())
}
fn restore(s: &Session, p: &Path, old: Option<&Version>) -> Result<()> {
    // Remove the link object without following it, including a dangling directory link.
    if let Ok(m) = fs::symlink_metadata(p)
        && m.file_type().is_symlink()
    {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            if m.file_type().is_symlink_dir() {
                fs::remove_dir(p)?
            } else {
                fs::remove_file(p)?
            }
        }
        #[cfg(not(windows))]
        fs::remove_file(p)?;
    }
    if let Some(v) = old {
        let data = bytes(s, Some(v))?;
        if let Some(directory) = v.link {
            if p.try_exists()? {
                ensure!(
                    fs::symlink_metadata(p)?.is_file(),
                    "cannot replace directory"
                );
                fs::remove_file(p)?
            }
            fs::create_dir_all(p.parent().context("missing link parent")?)?;
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let _ = directory;
                std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(&data), p)?;
            }
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStringExt;
                ensure!(data.len() % 2 == 0, "invalid stored link name");
                let units = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_le_bytes(*b))
                    .collect::<Vec<_>>();
                let target = std::ffi::OsString::from_wide(&units);
                if directory {
                    std::os::windows::fs::symlink_dir(target, p)?
                } else {
                    std::os::windows::fs::symlink_file(target, p)?
                }
            }
        } else {
            settings::write(p, &data)?;
            set_mode(p, v.mode)?
        }
    } else if p.try_exists()? {
        fs::remove_file(p)?
    }
    Ok(())
}
fn link_bytes(p: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    }
}

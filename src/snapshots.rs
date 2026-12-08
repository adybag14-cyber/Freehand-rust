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
}
#[derive(Serialize, Deserialize)]
struct Checkpoint {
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
        if !e.file_type().is_some_and(|t| t.is_file()) {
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
        if !regular(&m) {
            continue;
        }
        if m.len() > LIMIT {
            ignored.insert(name.into());
            continue;
        }
        let mut data = Vec::new();
        fs::File::open(p)?.take(LIMIT + 1).read_to_end(&mut data)?;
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
    let cp: Checkpoint = serde_json::from_value(settings::read(latest)?)?;
    let after = cp
        .after
        .as_ref()
        .context("interrupted turn has no after snapshot; inspect the files before undoing")?;
    let now = snapshot(s)?;
    let mut updates = vec![];
    let mut conflicts = vec![];
    for name in changed(&cp.before, after) {
        let before = cp.before.get(&name);
        let after = after.get(&name);
        let current = now.get(&name);
        if current == before {
            continue;
        }
        let path = check_path(&s.cwd, &name)?;
        if current.is_none() && path.try_exists()? {
            conflicts.push(name);
            continue;
        }
        let mut new = before.map(|b| bytes(s, Some(b))).transpose()?;
        if current != after {
            // Invert the turn as a three-way merge to keep unrelated edits made after it.
            if let (Some(a), Some(c), Some(b)) = (after, current, before) {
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
                    new = Some(out.stdout)
                } else {
                    conflicts.push(name);
                    continue;
                }
            } else {
                conflicts.push(name);
                continue;
            }
        }
        updates.push((path, new, before.map(|v| v.mode), current.cloned()));
    }
    ensure!(
        conflicts.is_empty(),
        "undo conflict: {}",
        conflicts.join(", ")
    );
    let mut applied = Vec::new();
    for (path, data, mode, original) in &updates {
        let result = (|| -> Result<()> {
            if let Some(data) = data {
                settings::write(path, data)?;
                set_mode(path, mode.unwrap())?
            } else {
                fs::remove_file(path)?
            }
            Ok(())
        })();
        if let Err(e) = result {
            for (p, old) in applied.into_iter().rev() {
                restore(s, p, old)?;
            }
            return Err(e);
        }
        applied.push((path.as_path(), original.as_ref()));
    }
    s.items = cp.transcript;
    s.accept()?;
    s.persist()?;
    fs::remove_file(latest)?;
    Ok(updates.len())
}
fn restore(s: &Session, p: &Path, old: Option<&Version>) -> Result<()> {
    if let Some(v) = old {
        settings::write(p, &bytes(s, Some(v))?)?;
        set_mode(p, v.mode)?
    } else if p.try_exists()? {
        fs::remove_file(p)?
    }
    Ok(())
}

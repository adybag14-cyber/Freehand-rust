use super::{Checkpoint, Tree, Version, bytes, store};
use crate::{auth, session::Session, settings};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn disk_name(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
        }
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}
fn repository(s: &Session) -> Result<PathBuf> {
    let home = s
        .dir
        .parent()
        .and_then(Path::parent)
        .context("invalid session path")?;
    let legacy = s.dir.join("snapshots.git");
    let repo = if legacy.join("HEAD").is_file() {
        legacy
    } else {
        let cwd = s.cwd.canonicalize()?;
        let key = format!("{:x}", Sha256::digest(disk_name(&cwd)));
        home.join("snapshots").join(format!(
            "{}-{}",
            cwd.file_name().and_then(|v| v.to_str()).unwrap_or("root"),
            &key[..16]
        ))
    };
    let base = home.canonicalize()?;
    let mut parent = base.clone();
    for part in repo.strip_prefix(home)?.components() {
        ensure!(
            matches!(part, std::path::Component::Normal(_)),
            "invalid snapshot directory"
        );
        parent.push(part);
        if let Ok(m) = std::fs::symlink_metadata(&parent) {
            ensure!(
                m.is_dir() && !m.file_type().is_symlink() && parent.canonicalize()? == parent,
                "unexpected snapshot directory"
            );
        }
    }
    Ok(parent)
}
fn git(repo: &Path) -> Command {
    let mut g = Command::new("git");
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            g.env_remove(k);
        }
    }
    g.env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "gc.auto=0",
            "-c",
            "core.hooksPath=",
        ])
        .arg("--git-dir")
        .arg(disk_name(repo));
    g
}
fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output().context("run Git for a file checkpoint")?;
    ensure!(
        out.status.success(),
        "snapshot Git command failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}
pub fn nested_head(directory: &Path) -> Result<Option<String>> {
    let result = git(&directory.join(".git"))
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()?;
    if !result.status.success() {
        return Ok(None);
    }
    let sha = std::str::from_utf8(&result.stdout)?.trim();
    ensure!(hash(sha), "invalid nested Git revision");
    Ok(Some(sha.to_owned()))
}
fn hash(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn quoted(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => q.push_str("\\\\"),
            '"' => q.push_str("\\\""),
            '\n' => q.push_str("\\n"),
            '\r' => q.push_str("\\r"),
            '\t' => q.push_str("\\t"),
            v => q.push(v),
        }
    }
    q.push('"');
    q
}
fn git_data(s: &Session, version: &Version) -> Result<Vec<u8>> {
    let data = bytes(s, Some(version))?;
    #[cfg(windows)]
    if version.link.is_some() {
        ensure!(data.len().is_multiple_of(2), "invalid Windows link target");
        let units = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|u| u16::from_le_bytes(*u))
            .collect::<Vec<_>>();
        return Ok(String::from_utf16(&units)?.into_bytes());
    }
    Ok(data)
}
pub fn commit(s: &Session, tree: &Tree, label: &str) -> Result<String> {
    let repo = repository(s)?;
    let _lock = settings::lock(&repo, "freehand.lock", true)?;
    if !repo.join("HEAD").is_file() {
        output(git(&repo).args(["init", "--bare", "-q"]))?;
        settings::write(
            &repo.join("info/exclude"),
            b"node_modules/\n.venv/\nvenv/\n__pycache__/\n*.pyc\n.mypy_cache/\n.pytest_cache/\n.ruff_cache/\n.tox/\n.DS_Store\n",
        )?;
        settings::write(
            &repo.join("workdir"),
            format!("{}\n", disk_name(&s.cwd.canonicalize()?)).as_bytes(),
        )?;
    }
    let branch = String::from_utf8(output(git(&repo).args(["symbolic-ref", "HEAD"]))?)?;
    let branch = branch.trim();
    ensure!(
        branch.starts_with("refs/heads/") && !branch.contains(['\r', '\n']),
        "invalid private snapshot branch"
    );
    let head = git(&repo)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()?;
    let mut input = tempfile::tempfile()?;
    let msg = label.as_bytes();
    writeln!(
        input,
        "commit {branch}\ncommitter freehand <freehand@localhost> {} +0000\ndata {}",
        auth::now(),
        msg.len()
    )?;
    input.write_all(msg)?;
    writeln!(input)?;
    let mut previous = Tree::new();
    let cache = repo.join("freehand-rust-tree.json");
    if head.status.success() {
        let sha = std::str::from_utf8(&head.stdout)?.trim();
        ensure!(hash(sha), "invalid snapshot parent");
        writeln!(input, "from {sha}")?;
        let cached = settings::optional(&cache)?;
        if cached["head"] == sha {
            previous = serde_json::from_value(cached["tree"].clone())?;
        } else {
            writeln!(input, "deleteall")?;
        }
    } else {
        writeln!(input, "deleteall")?
    }
    for removed in previous.keys().filter(|name| !tree.contains_key(*name)) {
        let path = if cfg!(windows) {
            removed.replace('\\', "/")
        } else {
            removed.clone()
        };
        writeln!(input, "D {}", quoted(&path))?;
    }
    for (name, version) in tree {
        if previous.get(name) == Some(version) {
            continue;
        }
        let path = if cfg!(windows) {
            name.replace('\\', "/")
        } else {
            name.clone()
        };
        if version.mode == super::GITLINK {
            ensure!(hash(&version.hash), "invalid nested Git revision");
            writeln!(input, "M 160000 {} {}", version.hash, quoted(&path))?;
            continue;
        }
        let mode = if version.link.is_some() {
            "120000"
        } else if cfg!(unix) && version.mode & 0o111 != 0 {
            "100755"
        } else {
            "100644"
        };
        let data = git_data(s, version)?;
        writeln!(
            input,
            "M {mode} inline {}\ndata {}",
            quoted(&path),
            data.len()
        )?;
        input.write_all(&data)?;
        writeln!(input)?;
    }
    writeln!(input, "\ndone")?;
    input.rewind()?;
    output(
        git(&repo)
            .args(["fast-import", "--quiet", "--done"])
            .stdin(input),
    )?;
    let head = String::from_utf8(output(git(&repo).args(["rev-parse", "HEAD"]))?)?;
    let sha = head.trim();
    ensure!(hash(sha), "invalid snapshot hash");
    settings::save(&cache, &json!({"head":sha,"tree":tree}))?;
    Ok(sha.into())
}
fn read_tree(s: &Session, repo: &Path, commit: &str) -> Result<Tree> {
    ensure!(hash(commit), "invalid saved Git commit");
    let raw = output(git(repo).args(["ls-tree", "-rz", "--full-tree", commit]))?;
    let mut tree = Tree::new();
    let mut objects = Vec::new();
    for row in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let at = row
            .iter()
            .position(|b| *b == b'\t')
            .context("invalid Git tree")?;
        let header = std::str::from_utf8(&row[..at])?
            .split_whitespace()
            .collect::<Vec<_>>();
        ensure!(header.len() == 3 && hash(header[2]), "invalid Git object");
        let name = std::str::from_utf8(&row[at + 1..])?;
        ensure!(
            Path::new(name).components().all(
                |c| matches!(c,std::path::Component::Normal(n) if !n.eq_ignore_ascii_case(".git"))
            ),
            "invalid tree path"
        );
        let name = if cfg!(windows) {
            name.replace('/', "\\")
        } else {
            name.into()
        };
        if header[0] == "160000" && header[1] == "commit" {
            tree.insert(
                name,
                Version {
                    mode: super::GITLINK,
                    hash: header[2].to_owned(),
                    link: None,
                },
            );
        } else if header[1] == "blob" {
            objects.push((name, header[0], header[2]));
        }
    }
    if objects.is_empty() {
        return Ok(tree);
    }
    let mut child = git(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| -> Result<Tree> {
        let mut input = child.stdin.take().context("missing Git stdin")?;
        let mut reader = BufReader::new(child.stdout.take().context("missing Git stdout")?);
        let mut known = HashMap::new();
        for (name, mode, oid) in objects {
            let link = mode == "120000";
            let key = (oid, link);
            let digest = if let Some(v) = known.get(&key) {
                String::clone(v)
            } else {
                writeln!(input, "{oid}")?;
                input.flush()?;
                let mut line = String::new();
                reader.read_line(&mut line)?;
                let fields = line.split_whitespace().collect::<Vec<_>>();
                ensure!(
                    fields.len() == 3 && fields[0] == oid && fields[1] == "blob",
                    "missing Git blob"
                );
                let len = fields[2].parse::<u64>()?;
                let dir = store(s)?.join("blobs");
                std::fs::create_dir_all(&dir)?;
                let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
                let mut digest = Sha256::new();
                let mut buf = [0u8; 65536];
                let mut payload = (&mut reader).take(len);
                #[cfg(windows)]
                if link {
                    ensure!(len <= 65536, "invalid link length");
                    let mut raw = Vec::new();
                    payload.read_to_end(&mut raw)?;
                    let native = super::link_bytes(Path::new(std::str::from_utf8(&raw)?));
                    tmp.write_all(&native)?;
                    digest.update(&native);
                }
                loop {
                    let n = payload.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    tmp.write_all(&buf[..n])?;
                    digest.update(&buf[..n]);
                }
                ensure!(payload.limit() == 0, "short Git blob");
                let mut nl = [0];
                reader.read_exact(&mut nl)?;
                ensure!(nl == *b"\n", "invalid blob terminator");
                let sha = format!("{:x}", digest.finalize());
                if let Err(e) = tmp.persist_noclobber(dir.join(&sha))
                    && e.error.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(e.error.into());
                }
                known.insert(key, sha.clone());
                sha
            };
            #[cfg(windows)]
            let is_directory = link && s.cwd.join(&name).is_dir();
            #[cfg(not(windows))]
            let is_directory = false;
            let disk_mode = std::fs::symlink_metadata(s.cwd.join(&name))
                .ok()
                .filter(super::regular)
                .as_ref()
                .map(super::mode);
            let file_mode = if cfg!(windows) {
                disk_mode.unwrap_or(0)
            } else if link {
                0o777
            } else {
                // Git stores only the executable bit. Retain private read/write permissions.
                let access = disk_mode.unwrap_or(0o644) & 0o666;
                access
                    | if mode == "100755" {
                        (access & 0o444) >> 2
                    } else {
                        0
                    }
            };
            tree.insert(
                name,
                Version {
                    hash: digest,
                    mode: file_mode,
                    link: link.then_some(is_directory),
                },
            );
        }
        Ok(tree)
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    ensure!(status.success(), "could not read saved Git objects");
    result
}
pub fn read_index(s: &Session) -> Result<Vec<Value>> {
    let path = s.dir.join("snapshots.json");
    if path.is_file() {
        return Ok(serde_json::from_value(settings::read(&path)?)?);
    }
    Ok(Vec::new())
}
pub fn entries(s: &Session) -> Result<Vec<PathBuf>> {
    let mut paths = vec![];
    for (i, row) in read_index(s)?.into_iter().enumerate() {
        if let Some(name) = row["rust_snapshot"].as_str().filter(|n| {
            n.starts_with("git-") && Path::new(n).file_name().and_then(|v| v.to_str()) == Some(*n)
        }) {
            let p = s.dir.join("snapshots").join(name);
            if p.is_file() {
                paths.push(p);
                continue;
            }
        }
        let rev = row["commit"]
            .as_str()
            .context("missing checkpoint commit")?;
        ensure!(hash(rev), "invalid checkpoint commit");
        let p = s
            .dir
            .join(".state/git-checkpoints")
            .join(format!("{i}-{rev}.ref"));
        settings::save(&p, &row)?;
        paths.push(p);
    }
    Ok(paths)
}
pub fn load(s: &Session, p: &Path) -> Result<Checkpoint> {
    if p.extension().is_none_or(|e| e != "ref") {
        return Ok(serde_json::from_value(settings::read(p)?)?);
    }
    let row = settings::read(p)?;
    let repo = repository(s)?;
    let _lock = settings::lock(&repo, "freehand.lock", true)?;
    let before = read_tree(
        s,
        &repo,
        row["commit"].as_str().context("missing checkpoint")?,
    )?;
    let after = row["end"]
        .as_str()
        .map(|v| read_tree(s, &repo, v))
        .transpose()?;
    let records = s.dir.join("messages.json");
    let cut = if records.is_file() {
        settings::read(&records)?
            .as_array()
            .and_then(|a| a.iter().find(|v| v["commit"] == row["commit"]))
            .and_then(|v| v["items"].as_u64())
    } else {
        None
    };
    Ok(Checkpoint {
        before,
        after,
        history_bytes: None,
        transcript: s.items[..(cut.unwrap_or(0) as usize).min(s.items.len())].to_vec(),
    })
}
pub fn add(s: &Session, p: &Path, sha: &str, label: &str) -> Result<()> {
    let mut rows = read_index(s)?;
    rows.push(json!({"commit":sha,"label":label.chars().take(200).collect::<String>(),"time":chrono::Utc::now().timestamp_micros() as f64/1e6,"owner":s.id,"rust_snapshot":p.file_name().unwrap().to_string_lossy()}));
    let messages_path = s.dir.join("messages.json");
    let mut records: Vec<Value> = if messages_path.is_file() {
        serde_json::from_value(settings::read(&messages_path)?)?
    } else {
        Vec::new()
    };
    records.push(json!({"items":s.items.len(),"commit":sha,"text":label.chars().take(4000).collect::<String>(),"time":chrono::Utc::now().timestamp_micros() as f64/1e6}));
    settings::save(&messages_path, &records)?;
    settings::save(&s.dir.join("snapshots.json"), &rows)
}
pub fn end(s: &Session, p: &Path, sha: &str) -> Result<()> {
    let mut rows = read_index(s)?;
    let name = p.file_name().unwrap().to_string_lossy();
    let row = rows
        .iter_mut()
        .rev()
        .find(|v| v["rust_snapshot"].as_str() == Some(&name))
        .context("checkpoint no longer present")?;
    row["end"] = sha.into();
    row["end_time"] = json!(chrono::Utc::now().timestamp_micros() as f64 / 1e6);
    settings::save(&s.dir.join("snapshots.json"), &rows)
}
pub fn rewind_history(s: &Session, selected: &Path, history_bytes: Option<u64>) -> Result<()> {
    let path = s.dir.join("messages.json");
    let mut records: Vec<Value> = if path.is_file() {
        serde_json::from_value(settings::read(&path)?)?
    } else {
        Vec::new()
    };
    let name = selected.file_name().unwrap_or_default().to_string_lossy();
    let sha = if selected.extension().is_some_and(|v| v == "ref") {
        settings::read(selected)?["commit"].clone()
    } else {
        read_index(s)?
            .into_iter()
            .find(|v| v["rust_snapshot"].as_str() == Some(&name))
            .map(|v| v["commit"].clone())
            .unwrap_or_default()
    };
    if let Some(n) = records
        .iter()
        .position(|r| sha.is_string() && r["commit"] == sha)
    {
        records.truncate(n);
        crate::history::journal::write(
            &s.dir,
            &[json!({"kind":"rewind","users":n,"ts":auth::now()})],
        )?;
        settings::save(&path, &records)?;
        if history_bytes.is_none()
            && let Some(rows) = crate::presentation::journal(&s.dir)?
        {
            crate::history::rewrite(&s.dir, &rows)?;
        }
    }
    if let Some(len) = history_bytes {
        crate::history::truncate(&s.dir, len)?;
    }
    Ok(())
}
pub fn drop_tail(s: &Session, paths: &[PathBuf]) -> Result<()> {
    let index = s.dir.join("snapshots.json");
    if !index.exists() {
        return Ok(());
    }
    let n = paths
        .iter()
        .filter(|p| {
            p.extension().is_some_and(|e| e == "ref")
                || p.file_name()
                    .is_some_and(|v| v.to_string_lossy().starts_with("git-"))
        })
        .count();
    let mut rows = read_index(s)?;
    if n > rows.len() {
        bail!("checkpoint index changed during rewind")
    }
    rows.truncate(rows.len() - n);
    settings::save(&index, &rows)
}

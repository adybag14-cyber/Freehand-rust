use anyhow::{Context, Result, bail};
use command_group::CommandGroup;
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);
pub static IN_COMMAND: AtomicBool = AtomicBool::new(false);
struct Running;
impl Drop for Running {
    fn drop(&mut self) {
        IN_COMMAND.store(false, Ordering::SeqCst);
    }
}

pub fn bash() -> PathBuf {
    if let Some(path) = std::env::var_os("FREEHAND_BASH") {
        return path.into();
    }
    #[cfg(windows)]
    {
        for key in ["ProgramW6432", "ProgramFiles", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(key) {
                for suffix in ["Git/bin/bash.exe", "Programs/Git/bin/bash.exe"] {
                    let path = PathBuf::from(&dir).join(suffix);
                    if path.is_file() {
                        return path;
                    }
                }
            }
        }
    }
    "bash".into()
}
pub fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        let s = text.trim_start_matches(r"\\?\").replace('\\', "/");
        if s.as_bytes().get(1) == Some(&b':') {
            return format!("/{}{}", s[..1].to_ascii_lowercase(), &s[2..]);
        }
        s
    }
    #[cfg(not(windows))]
    {
        text.into_owned()
    }
}
// Read the ends directly from the log. Pipeline output can be much larger than memory.
fn excerpt(path: &Path, limit: usize) -> Result<String> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let limit64 = u64::try_from(limit).unwrap_or(u64::MAX);
    let head = limit / 2;
    let tail = limit - head;
    let (start, end) = if limit == 0 || size <= limit64.saturating_mul(4) {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        if limit == 0 || text.chars().count() <= limit {
            return Ok(text.into_owned());
        }
        (
            text.chars().take(head).collect::<String>(),
            text.chars()
                .rev()
                .take(tail)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>(),
        )
    } else {
        let mut a = Vec::new();
        let mut b = Vec::new();
        (&mut file).take((head as u64) * 4).read_to_end(&mut a)?;
        file.seek(SeekFrom::Start(size - (tail as u64) * 4))?;
        file.read_to_end(&mut b)?;
        (
            String::from_utf8_lossy(&a).chars().take(head).collect(),
            String::from_utf8_lossy(&b)
                .chars()
                .rev()
                .take(tail)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
        )
    };
    Ok(format!(
        "{start}\n[output truncated; full log: {}]\n{end}",
        display_path(path)
    ))
}
fn filter_environment(cmd: &mut Command, policy: &serde_json::Value) -> Result<()> {
    if !policy.is_object() {
        return Ok(());
    }
    let patterns = |name: &str| -> Result<globset::GlobSet> {
        let mut set = globset::GlobSetBuilder::new();
        if let Some(list) = policy[name].as_array() {
            for s in list.iter().filter_map(|v| v.as_str()) {
                set.add(
                    globset::GlobBuilder::new(s)
                        .case_insensitive(true)
                        .build()?,
                );
            }
        }
        Ok(set.build()?)
    };
    let exclude = patterns("exclude")?;
    let only = patterns("include_only")?;
    let core = [
        "HOME",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "LOGNAME",
        "PATH",
        "SHELL",
        "TERM",
        "TMPDIR",
        "USER",
        "TZ",
        "FREEHAND_HOME",
        "FREEHAND_SESSION",
        "SYSTEMROOT",
        "TEMP",
        "TMP",
        "USERPROFILE",
    ];
    cmd.env_clear();
    for (k, v) in std::env::vars_os() {
        let key = k.to_string_lossy();
        let upper = key.to_uppercase();
        if policy["inherit"] == "none"
            || (policy["inherit"] == "core" && !core.contains(&upper.as_str()))
        {
            continue;
        }
        if policy["ignore_default_excludes"] == false
            && ["KEY", "TOKEN", "SECRET"].iter().any(|s| upper.contains(s))
        {
            continue;
        }
        if exclude.is_match(key.as_ref()) || (!only.is_empty() && !only.is_match(key.as_ref())) {
            continue;
        }
        cmd.env(k, v);
    }
    if let Some(values) = policy["set"].as_object() {
        for (k, v) in values {
            if let Some(s) = v.as_str() {
                cmd.env(k, s);
            }
        }
    }
    Ok(())
}
pub struct Output {
    pub code: i32,
    pub text: String,
}
impl std::fmt::Display for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}
pub fn run(
    command: &str,
    cwd: &Path,
    session: &Path,
    timeout: u64,
    limit: usize,
    policy: &serde_json::Value,
    mut display: Option<&mut dyn FnMut(&str)>,
) -> Result<Output> {
    let logdir = session.join("log");
    fs::create_dir_all(&logdir)?;
    let log = logdir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
    let out = File::create(&log)?;
    let err = out.try_clone()?;
    let mut monitor = if display.is_some() {
        Some(File::open(&log)?)
    } else {
        None
    };
    let mut preview = Vec::new();
    let mut cmd = Command::new(bash());
    filter_environment(&mut cmd, policy)?;
    cmd.args(["-lc", command])
        .current_dir(cwd)
        .env("FREEHAND_SESSION", display_path(session))
        .env("FREEHAND_RUST_SESSION", session)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    // Git Bash's login profile otherwise changes to the user's home on some installations.
    #[cfg(windows)]
    cmd.env("CHERE_INVOKING", "1");
    IN_COMMAND.store(true, Ordering::SeqCst);
    let _running = Running;
    let mut process = cmd
        .group_spawn()
        .context("launch Bash (on Windows install Git for Windows or set FREEHAND_BASH)")?;
    let start = Instant::now();
    let (code, status) = loop {
        if let (Some(f), Some(callback)) = (&mut monitor, display.as_mut()) {
            let bytes_left = 80_000usize.saturating_sub(preview.len());
            if bytes_left > 0
                && f.take(bytes_left as u64)
                    .read_to_end(&mut preview)
                    .is_ok_and(|n| n > 0)
            {
                let valid = match std::str::from_utf8(&preview) {
                    Err(e) if e.error_len().is_none() => &preview[..e.valid_up_to()],
                    _ => preview.as_slice(),
                };
                let text = String::from_utf8_lossy(valid)
                    .chars()
                    .take(20_000)
                    .collect::<String>();
                callback(&text);
                if text.chars().count() >= 20_000 {
                    monitor = None;
                }
            }
        }
        if let Some(exit) = process.try_wait()? {
            let code = exit.code().unwrap_or(-1);
            break (
                code,
                format!("[exit {code}, {:.1}s]", start.elapsed().as_secs_f64()),
            );
        }
        let interrupted = INTERRUPTED.load(Ordering::Relaxed);
        if interrupted || start.elapsed() >= Duration::from_secs(timeout) {
            let _ = process.kill();
            process.wait()?;
            if interrupted {
                bail!("interrupted");
            }
            break (124, format!("[killed after {timeout}s timeout]"));
        }
        thread::sleep(Duration::from_millis(20));
    };
    let output = excerpt(&log, limit)?;
    let text = if output.trim().is_empty() {
        status
    } else {
        format!("{}\n{status}", output.trim_end_matches('\n'))
    };
    Ok(Output { code, text })
}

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
    let budget = u64::try_from(limit).unwrap_or(u64::MAX).max(1);
    if size <= budget {
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        return Ok(String::from_utf8_lossy(&buf).into_owned());
    }
    let head = budget / 2;
    let tail = budget - head;
    let mut start = Vec::new();
    (&mut file).take(head).read_to_end(&mut start)?;
    file.seek(SeekFrom::Start(size - tail))?;
    let mut end = Vec::new();
    file.read_to_end(&mut end)?;
    Ok(format!(
        "{}\n[output truncated; full log: {}]\n{}",
        String::from_utf8_lossy(&start),
        display_path(path),
        String::from_utf8_lossy(&end)
    ))
}
pub fn run(
    command: &str,
    cwd: &Path,
    session: &Path,
    timeout: u64,
    limit: usize,
) -> Result<String> {
    let logdir = session.join("log");
    fs::create_dir_all(&logdir)?;
    let log = logdir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
    let out = File::create(&log)?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(bash());
    cmd.args(["-lc", command])
        .current_dir(cwd)
        .env("FREEHAND_SESSION", display_path(session))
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
    let status = loop {
        if let Some(exit) = process.try_wait()? {
            break format!("exit code {}", exit.code().unwrap_or(-1));
        }
        let interrupted = INTERRUPTED.load(Ordering::Relaxed);
        if interrupted || start.elapsed() >= Duration::from_secs(timeout) {
            let _ = process.kill();
            process.wait()?;
            if interrupted {
                bail!("interrupted");
            }
            break format!("timed out after {timeout}s");
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(format!("[{status}]\n{}", excerpt(&log, limit)?))
}

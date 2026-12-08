use crate::{session::Session, settings, shell};
use anyhow::{Context, Result};
use command_group::CommandGroup;
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn event(
    home: &Path,
    session: &Session,
    name: &str,
    mut info: Value,
) -> Result<Option<String>> {
    let config = settings::optional(&home.join("config.json"))?;
    let value = &config["hooks"][name];
    let list = if let Some(arr) = value.as_array() {
        arr.as_slice()
    } else {
        std::slice::from_ref(value)
    };
    info["event"] = name.into();
    info["session"] = session.id.clone().into();
    info["cwd"] = session.cwd.to_string_lossy().into_owned().into();
    for spec in list {
        let Some(cmd) = spec
            .as_str()
            .or(spec["command"].as_str())
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let timeout = spec["timeout_s"].as_f64().unwrap_or(15.).clamp(1., 120.);
        let mut input = tempfile::tempfile()?;
        writeln!(input, "{info}")?;
        input.rewind()?;
        let out = tempfile::tempfile()?;
        let err = tempfile::tempfile()?;
        let mut proc = Command::new(shell::bash());
        proc.args(["-lc", cmd])
            .current_dir(&session.cwd)
            .env("CHERE_INVOKING", "1")
            .stdin(input)
            .stdout(Stdio::from(out.try_clone()?))
            .stderr(Stdio::from(err.try_clone()?));
        let mut child = proc
            .group_spawn()
            .context("could not start lifecycle hook")?;
        let start = Instant::now();
        let problem = loop {
            if let Some(exit) = child.try_wait()? {
                break if exit.success() {
                    None
                } else {
                    Some(message(err, out, exit.code().unwrap_or(-1))?)
                };
            }
            if start.elapsed() >= Duration::from_secs_f64(timeout) {
                let _ = child.kill();
                child.wait()?;
                break Some(format!("hook timed out after {timeout}s"));
            }
            thread::sleep(Duration::from_millis(15));
        };
        if name == "pre_bash" && problem.is_some() {
            return Ok(problem);
        }
        if let Some(p) = problem {
            eprintln!("{name} hook: {p}");
        }
    }
    Ok(None)
}
fn message(err: File, out: File, code: i32) -> Result<String> {
    for mut f in [err, out] {
        f.seek(SeekFrom::Start(0))?;
        let mut b = Vec::new();
        f.take(65536).read_to_end(&mut b)?;
        let s = String::from_utf8_lossy(&b);
        if !s.trim().is_empty() {
            return Ok(s.trim().chars().take(1000).collect());
        }
    }
    Ok(format!("hook exited with code {code}"))
}

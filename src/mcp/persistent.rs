use super::{Rpc, expand};
use crate::settings;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn identity(home: &Path, name: &str, spec: &Value) -> Result<(String, PathBuf)> {
    let mut normalized = spec.clone();
    for key in ["env", "headers"] {
        if let Some(map) = normalized[key].as_object_mut() {
            for (_, val) in map {
                if let Some(s) = val.as_str() {
                    *val = json!(expand(s));
                }
            }
        }
    }
    let hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!([name, normalized]))?)
    );
    let path = home.join("mcp").join(&hash);
    Ok((hash, path))
}
fn connect(dir: &Path) -> Result<Option<(TcpStream, Value)>> {
    let path = dir.join("endpoint.json");
    if !path.is_file() {
        return Ok(None);
    }
    let info = settings::read(&path)?;
    let port = info["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .context("bad local port")?;
    let socket = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    Ok(
        TcpStream::connect_timeout(&socket, Duration::from_millis(400))
            .ok()
            .map(|s| (s, info)),
    )
}
fn frame(stream: &TcpStream) -> Result<Value> {
    const MAX: u64 = 16 * 1024 * 1024;
    let mut raw = vec![];
    let n = BufReader::new(stream)
        .take(MAX + 1)
        .read_until(b'\n', &mut raw)?;
    ensure!(n > 0 && n as u64 <= MAX, "invalid MCP broker frame");
    Ok(serde_json::from_slice(&raw)?)
}
pub fn invoke(
    home: &Path,
    name: &str,
    spec: &Value,
    request: Value,
    timeout: u64,
) -> Result<Value> {
    ensure!((1..=86400).contains(&timeout), "invalid timeout");
    let (hash, dir) = identity(home, name, spec)?;
    let (mut sock, info) = {
        let _start = settings::lock(&dir, "start.lock", true)?;
        if let Some(conn) = connect(&dir)? {
            conn
        } else {
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.args(["mcp", "_daemon", name, &hash])
                .env("FREEHAND_HOME", home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                use windows_sys::Win32::{
                    Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
                    System::Console::{
                        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
                    },
                };
                // With a piped caller Windows can otherwise pass its original stdout/stderr
                // handles as well as the three NUL handles requested for the detached broker.
                for kind in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                    // SAFETY: these are borrowed process handles. No handle is closed or used as memory.
                    let h = unsafe { GetStdHandle(kind) };
                    if !h.is_null() && h != INVALID_HANDLE_VALUE {
                        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
                    }
                }
                cmd.creation_flags(0x08000000);
            }
            let mut child = cmd.spawn()?;
            let start = Instant::now();
            loop {
                if let Some(conn) = connect(&dir)? {
                    break conn;
                }
                if let Some(status) = child.try_wait()? {
                    bail!("MCP broker exited before startup ({status})")
                }
                if start.elapsed() > Duration::from_secs(8) {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("MCP broker startup timed out")
                }
                thread::sleep(Duration::from_millis(30));
            }
        }
    };
    sock.set_read_timeout(Some(Duration::from_secs(timeout + 4)))?;
    sock.set_write_timeout(Some(Duration::from_secs(5)))?;
    writeln!(
        sock,
        "{}",
        json!({"auth":info["auth"],"request":request,"timeout":timeout})
    )?;
    let v = frame(&sock)?;
    ensure!(
        v["ok"] == true,
        "persistent MCP server failed; tool calls are never replayed after a lost response"
    );
    v.get("result")
        .cloned()
        .context("missing MCP broker result")
}
pub fn serve(home: &Path, name: &str, expected: &str) -> Result<()> {
    let settings_path = home.join("config.json");
    let cfg = settings::optional(&settings_path)?;
    let spec = cfg["mcp_servers"]
        .get(name)
        .context("missing MCP server")?
        .clone();
    ensure!(
        spec["persistent"] == true && spec["command"].is_string(),
        "expected a persistent stdio server"
    );
    let (hash, dir) = identity(home, name, &spec)?;
    ensure!(hash == expected, "server definition changed");
    let _owner = settings::lock(&dir, "owner.lock", false)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let auth = uuid::Uuid::new_v4().to_string() + &uuid::Uuid::new_v4().to_string();
    let path = dir.join("endpoint.json");
    settings::save(
        &path,
        &json!({"port":listener.local_addr()?.port(),"auth":auth}),
    )?;
    let mut last = Instant::now();
    let mut validate = last;
    let mut rpc: Option<Rpc> = None;
    while last.elapsed() < Duration::from_secs(300) {
        if validate.elapsed() >= Duration::from_secs(1) {
            if settings::optional(&settings_path)?["mcp_servers"][name] != spec {
                break;
            }
            validate = Instant::now();
        }
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let Ok(q) = frame(&stream) else { continue };
        if q["auth"] != auth {
            continue;
        }
        let timeout = q["timeout"].as_u64().unwrap_or(120).clamp(1, 86400);
        let result = (|| -> Result<Value> {
            if rpc.is_none() {
                rpc = Some(Rpc::new(&spec, timeout)?);
            }
            let rpc = rpc.as_mut().unwrap();
            rpc.timeout = Duration::from_secs(timeout);
            let req = &q["request"];
            match req["method"].as_str() {
                Some("tools/list") => Ok(json!(rpc.tools()?)),
                Some("tools/call") => rpc.request("tools/call", req["params"].clone()),
                _ => bail!("unknown MCP operation"),
            }
        })();
        let v = match result {
            Ok(result) => json!({"ok":true,"result":result}),
            Err(_) => {
                rpc = None;
                json!({"ok":false})
            }
        };
        let _ = writeln!(stream, "{v}");
        last = Instant::now();
    }
    let _ = fs::remove_file(path);
    Ok(())
}

use super::Rpc;
use crate::settings;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};
const MAX: u64 = 16 * 1024 * 1024;
fn reserved(marker: &Value) -> Result<BTreeSet<String>> {
    if marker.is_array() {
        return Ok(serde_json::from_value(marker.clone())?);
    }
    let names = marker["names"]
        .as_array()
        .context("invalid session MCP binding; reconnect the ACP client")?;
    Ok(names
        .iter()
        .chain(marker["removed"].as_array().into_iter().flatten())
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect())
}
pub struct Broker {
    route: Value,
    stop: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Broker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
fn headers(v: &Value) -> Result<Value> {
    let mut map = Map::new();
    for item in v.as_array().context("expected array of name/value pairs")? {
        let k = item["name"].as_str().context("missing name")?;
        let value = item["value"].as_str().context("missing value")?;
        ensure!(
            !k.is_empty() && map.insert(k.into(), json!(value)).is_none(),
            "duplicate or empty name"
        );
    }
    Ok(map.into())
}
pub(crate) fn validate(raw: &Value, cwd: &Path, global: &Value) -> Result<BTreeMap<String, Value>> {
    let mut specs = BTreeMap::new();
    if raw.is_null() {
        return Ok(specs);
    }
    let list = raw.as_array().context("invalid mcpServers")?;
    ensure!(list.len() <= 64, "too many MCP servers");
    for item in list {
        let name = item["name"].as_str().context("missing MCP name")?;
        ensure!(
            !name.is_empty()
                && name.len() <= 128
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid MCP name"
        );
        ensure!(
            global.get(name).is_none() && !specs.contains_key(name),
            "duplicate MCP name"
        );
        let spec = match item["type"].as_str() {
            None | Some("stdio") => {
                let cmd = item["command"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("invalid MCP command")?;
                let args = item["args"].as_array().context("missing MCP arguments")?;
                ensure!(args.iter().all(|s| s.is_string()), "invalid MCP arguments");
                json!({"command":cmd,"args":args,"env":headers(&item["env"])?,"cwd":cwd,"literal":true})
            }
            Some("http") => {
                let url = reqwest::Url::parse(item["url"].as_str().context("missing MCP URL")?)?;
                ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && url.username().is_empty()
                        && url.password().is_none(),
                    "invalid MCP URL"
                );
                let h = headers(&item["headers"])?;
                for (k, v) in h.as_object().unwrap() {
                    reqwest::header::HeaderName::from_bytes(k.as_bytes())?;
                    reqwest::header::HeaderValue::from_str(v.as_str().unwrap())?;
                }
                json!({"url":url.as_str(),"headers":h,"literal":true})
            }
            _ => bail!("unsupported MCP binding"),
        };
        specs.insert(name.to_owned(), spec);
    }
    Ok(specs)
}
fn read(s: &TcpStream) -> Result<Value> {
    let mut data = Vec::new();
    let n = BufReader::new(s)
        .take(MAX + 1)
        .read_until(b'\n', &mut data)?;
    ensure!(n > 0 && n as u64 <= MAX, "invalid MCP frame");
    Ok(serde_json::from_slice(&data)?)
}
struct Slot {
    spec: Value,
    rpc: Mutex<Option<Rpc>>,
}
impl Broker {
    pub fn start(dir: &Path, specs: BTreeMap<String, Value>) -> Result<Self> {
        let names: Vec<_> = specs.keys().cloned().collect();
        let slots: Arc<BTreeMap<_, _>> = Arc::new(
            specs
                .into_iter()
                .map(|(n, s)| {
                    (
                        n,
                        Slot {
                            spec: s,
                            rpc: Mutex::new(None),
                        },
                    )
                })
                .collect(),
        );
        let p = dir.join(".state/acp-mcp.json");
        let mut seen: BTreeSet<String> = if p.is_file() {
            reserved(&settings::read(&p)?)?
        } else {
            BTreeSet::new()
        };
        seen.extend(names.iter().cloned());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let secret = uuid::Uuid::new_v4().to_string() + &uuid::Uuid::new_v4().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));
        let route = json!({"port":port,"secret":secret,"names":names,"reserved":seen});
        settings::save(
            &p,
            &json!({"names":names,"removed":seen.iter().filter(|n|!names.contains(*n)).collect::<Vec<_>>(),"socket":""}),
        )?;
        let stopped = Arc::clone(&stop);
        let epoch = Arc::clone(&generation);
        let t = thread::spawn(move || {
            let mut active = Vec::<thread::JoinHandle<()>>::new();
            while !stopped.load(Ordering::Acquire) {
                active.retain(|t| !t.is_finished());
                let Ok((s, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                };
                if active.len() >= 64 {
                    continue;
                }
                let slots = Arc::clone(&slots);
                let key = secret.clone();
                let epoch = Arc::clone(&epoch);
                active.push(thread::spawn(move || {
                    if s.set_nonblocking(false).is_err() {
                        return;
                    }
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
                    let Ok(req) = read(&s) else { return };
                    if req["secret"] != key {
                        return;
                    }
                    let result = (|| -> Result<Value> {
                        let slot = slots
                            .get(req["name"].as_str().context("no name")?)
                            .context("unbound")?;
                        let mut guard = slot.rpc.try_lock().map_err(|_| anyhow::anyhow!("busy"))?;
                        let timeout = req["timeout"].as_u64().unwrap_or(120).clamp(1, 120);
                        let generation_at_start = epoch.load(Ordering::Acquire);
                        if guard.is_none() {
                            *guard = Some(Rpc::new(&slot.spec, timeout)?);
                        }
                        let rpc = guard.as_mut().unwrap();
                        rpc.timeout = Duration::from_secs(timeout);
                        rpc.cancel = Some((Arc::clone(&epoch), generation_at_start));
                        let op = &req["request"];
                        let result = match op["method"].as_str() {
                            Some("tools/list") => rpc.tools().map(|a| json!(a)),
                            Some("tools/call") => rpc.request("tools/call", op["params"].clone()),
                            _ => bail!("unknown method"),
                        };
                        if epoch.load(Ordering::Acquire) != generation_at_start {
                            *guard = None;
                            bail!("cancelled")
                        }
                        if result.is_err() {
                            *guard = None;
                        }
                        result
                    })();
                    let _ = writeln!(
                        &s,
                        "{}",
                        match result {
                            Ok(v) => json!({"result":v}),
                            Err(_) =>
                                json!({"error":"MCP request failed, was cancelled or is busy"}),
                        }
                    );
                }));
            }
            for t in active {
                let _ = t.join();
            }
        });
        Ok(Self {
            route,
            stop,
            generation,
            thread: Some(t),
        })
    }
    pub fn env(&self, c: &mut Command) {
        c.env("FREEHAND_ACP_ROUTE", self.route.to_string());
    }
    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}
pub fn environment() -> Result<Value> {
    match std::env::var("FREEHAND_ACP_ROUTE") {
        Ok(v) => Ok(serde_json::from_str(&v)?),
        Err(_) => Ok(Value::Null),
    }
}
pub fn names() -> Vec<String> {
    environment()
        .ok()
        .and_then(|r| r["names"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}
pub fn invoke(name: &str, request: Value, timeout: u64) -> Result<Option<Value>> {
    let route = environment()?;
    let is_reserved = route["reserved"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == name));
    if !is_reserved {
        if let Some(dir) = std::env::var_os("FREEHAND_RUST_SESSION")
            .or_else(|| std::env::var_os("FREEHAND_SESSION"))
        {
            let p = PathBuf::from(dir).join(".state/acp-mcp.json");
            if p.is_file() && reserved(&settings::read(&p)?)?.contains(name) {
                return Err(crate::CommandExit(
                    1,
                    "Session MCP binding expired; reconnect the ACP client.".into(),
                )
                .into());
            }
        }
        return Ok(None);
    }
    ensure!(
        route["names"]
            .as_array()
            .is_some_and(|v| v.iter().any(|n| n == name)),
        "session MCP binding removed"
    );
    let port = u16::try_from(route["port"].as_u64().context("missing MCP route")?)?;
    let mut sock =
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(2))?;
    sock.set_read_timeout(Some(Duration::from_secs(timeout.clamp(1, 120) + 3)))?;
    sock.set_write_timeout(Some(Duration::from_secs(2)))?;
    writeln!(
        sock,
        "{}",
        json!({"secret":route["secret"],"name":name,"request":request,"timeout":timeout})
    )?;
    let res = read(&sock)?;
    Ok(Some(
        res.get("result")
            .cloned()
            .context("session MCP request failed or was cancelled")?,
    ))
}

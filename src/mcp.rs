use crate::settings;
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use command_group::{CommandGroup, GroupChild};
use reqwest::blocking::Client;
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

pub(crate) mod output;
mod persistent;
pub mod scoped;
type Cancel = (std::sync::Arc<std::sync::atomic::AtomicU64>, u64);
const VERSION: &str = "2025-06-18";
#[derive(Subcommand)]
pub enum McpCommand {
    List,
    #[command(name = "_daemon", hide = true)]
    Daemon {
        name: String,
        fingerprint: String,
    },
    Add {
        #[arg(long)]
        persistent: bool,
        name: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        header: Vec<String>,
        #[arg(long)]
        env: Vec<String>,
        #[arg(last = true)]
        argv: Vec<String>,
    },
    Remove {
        name: String,
    },
    Tools {
        name: String,
        tool: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    Call {
        name: String,
        tool: String,
        #[arg(default_value = "{}")]
        arguments: String,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
}
fn pairs(entries: &[String]) -> Result<Value> {
    let mut pairs = Map::new();
    for e in entries {
        let (k, v) = e.split_once('=').context("expected NAME=VALUE")?;
        ensure!(!k.is_empty(), "empty name");
        pairs.insert(k.into(), json!(v));
    }
    Ok(Value::Object(pairs))
}
fn expand(s: &str) -> String {
    let mut result = String::new();
    let mut rest = s;
    while let Some((prefix, after)) = rest.split_once("\u{24}{") {
        result.push_str(prefix);
        let Some((k, tail)) = after.split_once('}') else {
            result.push_str("\u{24}{");
            rest = after;
            break;
        };
        result.push_str(&std::env::var(k).unwrap_or_default());
        rest = tail;
    }
    result + rest
}
struct ChildServer {
    child: GroupChild,
    input: ChildStdin,
    rx: Receiver<Value>,
}
impl Drop for ChildServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
struct HttpServer {
    version: String,
    client: Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    session: Option<String>,
}
enum Transport {
    Stdio(ChildServer),
    Http(HttpServer),
}
impl Transport {
    fn connect(spec: &Value, timeout: Duration) -> Result<Self> {
        let value = |s: &str| {
            if spec["literal"] == true {
                s.to_owned()
            } else {
                expand(s)
            }
        };
        if let Some(url) = spec["url"].as_str() {
            let mut headers = reqwest::header::HeaderMap::new();
            if let Some(h) = spec["headers"].as_object() {
                for (k, v) in h {
                    headers.insert(
                        reqwest::header::HeaderName::from_bytes(k.as_bytes())?,
                        value(v.as_str().context("invalid MCP header")?).parse()?,
                    );
                }
            }
            let client = Client::builder()
                .timeout(timeout)
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            return Ok(Self::Http(HttpServer {
                version: VERSION.into(),
                client,
                url: url.to_owned(),
                headers,
                session: None,
            }));
        }
        let mut cmd = Command::new(spec["command"].as_str().context("missing MCP command")?);
        if let Some(args) = spec["args"].as_array() {
            for a in args {
                cmd.arg(a.as_str().context("invalid MCP argument")?);
            }
        }
        if let Some(env) = spec["env"].as_object() {
            for (k, v) in env {
                cmd.env(k, value(v.as_str().context("invalid MCP env value")?));
            }
        }
        cmd.env_remove("FREEHAND_ACP_ROUTE");
        if let Some(cwd) = spec["cwd"].as_str() {
            cmd.current_dir(cwd);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .group_spawn()?;
        let input = child.inner().stdin.take().context("missing MCP stdin")?;
        let out = child.inner().stdout.take().context("missing MCP stdout")?;
        let (tx, rx) = mpsc::sync_channel(64);
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        Ok(Self::Stdio(ChildServer { child, input, rx }))
    }
    fn send(&mut self, req: Value, timeout: Duration, cancel: Option<&Cancel>) -> Result<Value> {
        let id = req.get("id");
        let mut messages = Vec::new();
        match self {
            Self::Stdio(s) => {
                writeln!(s.input, "{req}")?;
                s.input.flush()?;
                if id.is_none() {
                    return Ok(Value::Null);
                }
                let deadline = Instant::now() + timeout;
                loop {
                    if let Some((epoch, g)) = cancel {
                        ensure!(
                            epoch.load(std::sync::atomic::Ordering::Acquire) == *g,
                            "MCP request cancelled"
                        );
                    }
                    let left = deadline.saturating_duration_since(Instant::now());
                    ensure!(!left.is_zero(), "MCP request timed out");
                    let msg = match s.rx.recv_timeout(left.min(Duration::from_millis(75))) {
                        Ok(v) => v,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => bail!("MCP server closed"),
                    };
                    if msg.get("method").is_some() {
                        if let Some(other) = msg.get("id") {
                            writeln!(
                                s.input,
                                "{}",
                                json!({"jsonrpc":"2.0","id":other,"error":{"code":-32601,"message":"Client method unavailable"}})
                            )?;
                            s.input.flush()?;
                        }
                    } else if msg.get("id") == id {
                        messages.push(msg);
                        break;
                    }
                }
            }
            Self::Http(s) => {
                let mut builder = s
                    .client
                    .post(&s.url)
                    .headers(s.headers.clone())
                    .header("accept", "application/json, text/event-stream")
                    .json(&req);
                if req["method"] != "initialize" {
                    builder = builder.header("MCP-Protocol-Version", &s.version);
                }
                if let Some(key) = &s.session {
                    builder = builder.header("Mcp-Session-Id", key);
                }
                let resp = builder.send()?.error_for_status()?;
                if let Some(key) = resp.headers().get("mcp-session-id") {
                    s.session = Some(key.to_str()?.into());
                }
                if id.is_none() {
                    return Ok(Value::Null);
                }
                if resp
                    .headers()
                    .get("content-type")
                    .and_then(|s| s.to_str().ok())
                    .is_some_and(|s| s.starts_with("text/event-stream"))
                {
                    let mut data = String::new();
                    for line in BufReader::new(resp)
                        .lines()
                        .chain(std::iter::once(Ok(String::new())))
                    {
                        let line = line?;
                        if let Some(part) = line.strip_prefix("data:") {
                            data.push_str(part.trim_start());
                            data.push('\n')
                        } else if line.is_empty() && !data.is_empty() {
                            let msg: Value = serde_json::from_str(&data)?;
                            data.clear();
                            if !msg["method"].is_string() && msg.get("id") == id {
                                messages.push(msg);
                                break;
                            }
                        }
                    }
                } else {
                    let mut body = Vec::new();
                    resp.take(32 * 1024 * 1024 + 1).read_to_end(&mut body)?;
                    ensure!(body.len() <= 32 * 1024 * 1024, "MCP response too large");
                    messages.push(serde_json::from_slice(&body)?);
                }
            }
        }
        let msg = messages
            .first()
            .context("MCP response ended before the result")?;
        ensure!(
            msg.get("id") == id && msg["jsonrpc"] == "2.0",
            "invalid MCP response"
        );
        if let Some(err) = msg.get("error") {
            bail!("MCP error: {}", err["message"])
        }
        msg.get("result").cloned().context("missing MCP result")
    }
}
struct Rpc {
    cancel: Option<Cancel>,
    io: Transport,
    id: u64,
    timeout: Duration,
}
impl Rpc {
    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.io.send(
            json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.id}),
            self.timeout,
            self.cancel.as_ref(),
        )
    }
    fn new(spec: &Value, seconds: u64) -> Result<Self> {
        ensure!(
            (1..=86400).contains(&seconds),
            "timeout must be 1 to 86400 seconds"
        );
        let timeout = Duration::from_secs(seconds);
        let mut rpc = Self {
            cancel: None,
            io: Transport::connect(spec, timeout)?,
            id: 0,
            timeout,
        };
        let hello=rpc.request("initialize",json!({"protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"freehand-rust","version":env!("CARGO_PKG_VERSION")}}))?;
        let version = hello["protocolVersion"]
            .as_str()
            .context("missing MCP protocol version")?;
        ensure!(
            matches!(version, "2025-06-18" | "2025-03-26" | "2024-11-05"),
            "unsupported MCP protocol {version}"
        );
        if let Transport::Http(http) = &mut rpc.io {
            http.version = version.into();
        }
        rpc.io.send(
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            timeout,
            rpc.cancel.as_ref(),
        )?;
        Ok(rpc)
    }
    fn tools(&mut self) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        let mut cursors = HashSet::new();
        let mut params = json!({});
        loop {
            let res = self.request("tools/list", params)?;
            all.extend(
                res["tools"]
                    .as_array()
                    .context("expected MCP tool list")?
                    .iter()
                    .cloned(),
            );
            let Some(cursor) = res["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            ensure!(
                cursors.insert(cursor.to_owned()),
                "server repeated its pagination cursor"
            );
            params = json!({"cursor":cursor});
        }
        Ok(all)
    }
}
fn describe(spec: &Value) -> String {
    spec["url"].as_str().map(str::to_owned).unwrap_or_else(|| {
        std::iter::once(spec["command"].as_str().unwrap_or(""))
            .chain(
                spec["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .collect::<Vec<_>>()
            .join(" ")
    })
}
pub fn run(home: &Path, cmd: Option<&McpCommand>) -> Result<()> {
    let path = home.join("config.json");
    let writing = matches!(
        cmd,
        Some(McpCommand::Add { .. } | McpCommand::Remove { .. })
    );
    let _guard = if writing {
        Some(settings::lock(home, "config.lock", true)?)
    } else {
        None
    };
    let mut cfg = settings::optional(&path)?;
    match cmd {
        Some(McpCommand::Daemon { name, fingerprint }) => {
            persistent::serve(home, name, fingerprint)?
        }
        None | Some(McpCommand::List) => {
            let local = scoped::names();
            if local.is_empty() && cfg["mcp_servers"].as_object().is_none_or(|m| m.is_empty()) {
                println!(
                    "No MCP servers. Add one with `freehand mcp add NAME -- COMMAND [ARGS...]` or `freehand mcp add NAME --url URL`."
                );
            }
            for name in local {
                println!("{name}  ACP session server")
            }
            if let Some(m) = cfg["mcp_servers"].as_object() {
                for (name, spec) in m {
                    println!(
                        "{name}  {}{}",
                        describe(spec),
                        if spec["persistent"] == true {
                            " (persistent)"
                        } else {
                            ""
                        }
                    );
                }
            }
        }
        Some(McpCommand::Add {
            persistent,
            name,
            url,
            header,
            env,
            argv,
        }) => {
            ensure!(!name.trim().is_empty(), "missing server name");
            let mut spec = if let Some(url) = url {
                ensure!(!persistent, "persistent mode applies to stdio servers");
                ensure!(
                    argv.is_empty() && env.is_empty(),
                    "HTTP servers use URL and headers"
                );
                let parsed = reqwest::Url::parse(url)?;
                ensure!(
                    matches!(parsed.scheme(), "http" | "https"),
                    "expected HTTP(S) URL"
                );
                json!({"url":url,"headers":pairs(header)?})
            } else {
                ensure!(header.is_empty(), "stdio servers use environment variables");
                let (exe, args) = argv.split_first().context("supply a command after --")?;
                json!({"command":exe,"args":args,"env":pairs(env)?})
            };
            if *persistent {
                spec["persistent"] = true.into()
            }
            if let Some(m) = spec.as_object_mut() {
                m.retain(|_, v| !v.is_object() || v.as_object().is_some_and(|o| !o.is_empty()));
            }
            let label = describe(&spec);
            cfg["mcp_servers"][name] = spec;
            settings::save(&path, &cfg)?;
            println!(
                "Added {name}: {label}\nNew sessions are told about it; `freehand mcp tools {name}` checks that it answers."
            );
        }
        Some(McpCommand::Remove { name }) => {
            if cfg["mcp_servers"]
                .as_object_mut()
                .and_then(|m| m.remove(name))
                .is_none()
            {
                return Err(
                    crate::CommandExit(1, format!("No MCP server is called '{name}'.")).into(),
                );
            }
            settings::save(&path, &cfg)?;
            println!("Removed {name}.");
        }
        Some(McpCommand::Tools {
            name,
            tool,
            json,
            timeout,
        }) => {
            let all: Vec<Value> = serde_json::from_value(invoke(
                home,
                &cfg,
                name,
                json!({"method":"tools/list"}),
                *timeout,
            )?)?;
            if *json {
                println!("{}", output::pretty(&all)?);
            } else if let Some(wanted) = tool {
                let Some(t) = all.iter().find(|t| t["name"] == *wanted) else {
                    let available = all
                        .iter()
                        .filter_map(|t| t["name"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(crate::CommandExit(
                        1,
                        format!("{name} has no tool '{wanted}'; it has: {available}."),
                    )
                    .into());
                };
                println!(
                    "{wanted}\n{}\n\nInput schema:\n{}",
                    t["description"].as_str().unwrap_or("").trim(),
                    output::pretty(t.get("inputSchema").unwrap_or(&serde_json::json!({})))?
                );
            } else {
                if all.is_empty() {
                    println!("{name} offers no tools.")
                }
                for t in all {
                    println!(
                        "{}  {}",
                        t["name"].as_str().unwrap_or(""),
                        t["description"]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(160)
                            .collect::<String>()
                    );
                }
            }
        }
        Some(McpCommand::Call {
            name,
            tool,
            arguments,
            timeout,
        }) => {
            let mut stdin = String::new();
            let raw = if arguments == "-" {
                std::io::stdin().read_to_string(&mut stdin)?;
                stdin.as_str()
            } else {
                arguments
            };
            let args: Value = serde_json::from_str(if raw.is_empty() { "{}" } else { raw })
                .context("The arguments are not valid JSON")?;
            ensure!(args.is_object(), "expected JSON arguments object");
            let v = invoke(
                home,
                &cfg,
                name,
                json!({"method":"tools/call","params":{"name":tool,"arguments":args}}),
                *timeout,
            )?;
            println!("{}", output::text(&v)?);
            if v["isError"] == true {
                return Err(crate::CommandExit(1, String::new()).into());
            }
        }
    }
    Ok(())
}

fn invoke(home: &Path, cfg: &Value, name: &str, q: Value, timeout: u64) -> Result<Value> {
    if let Some(v) = scoped::invoke(name, q.clone(), timeout)? {
        return Ok(v);
    }
    let spec = cfg["mcp_servers"].get(name).ok_or_else(|| {
        let names = cfg["mcp_servers"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys().cloned())
            .collect::<Vec<_>>();
        crate::CommandExit(
            2,
            format!(
                "No MCP server is called '{name}'{}",
                if names.is_empty() {
                    "; none is set up (`freehand mcp add`).".into()
                } else {
                    format!("; there are: {}.", names.join(", "))
                }
            ),
        )
    })?;
    if spec["persistent"] == true {
        return persistent::invoke(home, name, spec, q, timeout);
    }
    let mut rpc = Rpc::new(spec, timeout)?;
    if q["method"] == "tools/list" {
        return Ok(json!(rpc.tools()?));
    }
    rpc.request("tools/call", q["params"].clone())
}

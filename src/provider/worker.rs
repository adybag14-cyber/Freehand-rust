use super::{Endpoint, HttpFailure, Reply, client};
use crate::{settings::Config, shell};
use anyhow::{Context, Result, bail, ensure};
use command_group::CommandGroup;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{atomic::Ordering, mpsc},
    thread,
    time::Duration,
};
pub fn serve(home: &Path) -> Result<()> {
    let mut frame = String::new();
    io::stdin().read_line(&mut frame)?;
    let request: Value = serde_json::from_str(&frame)?;
    let mut cfg: Config = serde_json::from_value(request["config"].clone())?;
    cfg.resolve()?;
    let http = client(&cfg)?;
    let endpoint = Endpoint {
        ends: std::cell::RefCell::new(serde_json::from_value(request["ends"].clone())?),
        http: &http,
        home,
        config: &cfg,
        id: request["id"].as_str().context("no session ID")?,
        live: None,
    };
    let r = endpoint.with_tools(
        request["prompt"].as_str().context("no prompt")?,
        request["items"].as_array().context("no items")?,
        request["tools"] == true,
        &mut |v| println!("{}", json!({"event":v})),
    );
    match r {
        Ok(r) => println!("{}", json!({"reply":r})),
        Err(e) => println!(
            "{}",
            json!({"error":format!("{e:#}"),"status":e.downcast_ref::<HttpFailure>().map(|e|e.0)})
        ),
    }
    Ok(())
}
pub fn invoke(
    endpoint: &Endpoint<'_>,
    prompt: &str,
    items: &[Value],
    tools: bool,
    event: &mut dyn FnMut(Value),
) -> Result<Reply> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("__provider")
        .env("FREEHAND_HOME", endpoint.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.group_spawn()?;
    let result = (|| -> Result<Reply> {
        {
            let mut input = child
                .inner()
                .stdin
                .take()
                .context("missing provider stdin")?;
            writeln!(
                input,
                "{}",
                json!({"ends":*endpoint.ends.borrow(),"config":endpoint.config,"id":endpoint.id,"items":items,"prompt":prompt,"tools":tools})
            )?;
        }
        let output = child
            .inner()
            .stdout
            .take()
            .context("missing provider stdout")?;
        let (tx, rx) = mpsc::sync_channel(64);
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        loop {
            ensure!(!shell::INTERRUPTED.load(Ordering::Acquire), "interrupted");
            match rx.recv_timeout(Duration::from_millis(35)) {
                Ok(v) if v["event"].is_object() => event(v["event"].clone()),
                Ok(v) if v["reply"].is_object() => {
                    return Ok(serde_json::from_value(v["reply"].clone())?);
                }
                Ok(v) => {
                    let msg = v["error"].as_str().unwrap_or("provider failed").to_owned();
                    if let Some(n) = v["status"].as_u64() {
                        return Err(anyhow::Error::new(HttpFailure(u16::try_from(n)?)).context(msg));
                    }
                    bail!("{msg}");
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => bail!("provider worker closed before returning a reply"),
            }
        }
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

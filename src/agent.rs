use crate::{
    context,
    provider::{self, Call, Endpoint, HttpFailure},
    session::Session,
    settings, shell,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::atomic::Ordering,
};

pub struct Run<'a> {
    pub home: &'a Path,
    pub allowed: &'a [String],
    pub interactive: bool,
    pub json: bool,
}
impl Run<'_> {
    pub fn event(&self, v: Value) {
        if self.json {
            println!("{v}");
            let _ = io::stdout().flush();
        } else {
            match v["type"].as_str() {
                Some("tool_start") => eprintln!(
                    "bash  {}",
                    v["args"]["description"]
                        .as_str()
                        .unwrap_or("Run command")
                        .escape_debug()
                ),
                Some("context_edit") => {
                    eprintln!("Context edited ({} → {} items).", v["before"], v["after"])
                }
                Some("retry") => eprintln!("Retrying in {}s.", v["wait_s"]),
                _ => {}
            }
        }
    }
    fn execute(&self, s: &Session, call: &Call) -> Result<String> {
        if call.name != "bash" {
            return Ok(format!("Unknown tool: {}", call.name));
        }
        let Some(cmd) = call.args["command"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok("bash: expected a command string; nothing was run".into());
        };
        let seconds = match call.args.get("timeout_s") {
            None => s.config.bash_timeout_s,
            Some(v) => match v.as_u64() {
                Some(n) if n > 0 => n,
                _ => {
                    return Ok(
                        "bash: timeout_s must be a positive integer; nothing was run".into(),
                    );
                }
            },
        };
        if !self.allowed.iter().any(|allowed| allowed == cmd) {
            if !self.interactive {
                return Ok(
                    "Command was not approved for this headless run; no process was started."
                        .into(),
                );
            }
            eprint!(
                "Run this command in {}?\n  {}\n[y/N] ",
                s.cwd.display(),
                cmd.escape_debug()
            );
            io::stderr().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                return Ok("User declined the command; nothing was run.".into());
            }
        }
        let result = shell::run(cmd, &s.cwd, &s.dir, seconds, s.config.tool_output_max_chars);
        if shell::INTERRUPTED.load(Ordering::Relaxed) {
            bail!("interrupted")
        }
        Ok(result.unwrap_or_else(|e| format!("bash failed: {e:#}")))
    }

    pub fn turn(&self, s: &mut Session, task: &str) -> Result<String> {
        ensure!(!task.trim().is_empty(), "task is empty");
        s.edit(&mut |v| self.event(v))?;
        // A previous process may have died during a shell call. Never re-run a pending command.
        let recovery = s.dir.join(".state/inflight.json");
        if recovery.try_exists()? {
            let record = settings::read(&recovery)?;
            if record["turn"].as_u64().is_some_and(|n| n > s.meter.turn) {
                let note = "[harness] the previous turn was interrupted during tool execution. Inspect the workspace before retrying.";
                s.items.push(s.config.provider.message(note, true));
            }
            fs::remove_file(&recovery)?;
        }
        let first = s.items.is_empty();
        let text = if first {
            context::initial(self.home, &s.cwd, s.trusted)? + task
        } else {
            task.to_owned()
        };
        let user = s.config.provider.message(&text, false);
        if let Some(good) = &mut s.last_good {
            good.push(user.clone());
            settings::save(&s.dir.join(".state/rollback.json"), good)?;
        }
        s.items.push(user);
        s.persist()?;
        let http = provider::client(&s.config)?;
        let cfg = s.config.clone();
        let session_id = uuid::Uuid::parse_str(&s.id)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
        let endpoint = Endpoint {
            home: self.home,
            config: &cfg,
            id: &session_id,
            http: &http,
        };
        let prompt = fs::read_to_string(s.dir.join("prompt.md"))?
            .replace(
                "{transcript_path}",
                &shell::display_path(&s.dir.join("transcript.json")),
            )
            .replace("{image_part}", cfg.provider.image_part());
        let start = s.meter.turn;
        let mut empty = 0;
        loop {
            ensure!(
                cfg.max_turns == 0 || s.meter.turn - start < cfg.max_turns,
                "max_turns={} reached",
                cfg.max_turns
            );
            if let Some(limit) = cfg.max_cost_usd {
                ensure!(
                    s.meter
                        .cost_usd
                        .context("a cost limit requires known pricing")?
                        < limit,
                    "max_cost_usd reached"
                );
            }
            s.edit(&mut |v| self.event(v))?;
            self.event(json!({"type":"model_call","turn":s.meter.turn+1}));
            let reply = match endpoint.request(&prompt, &s.items, |v| self.event(v)) {
                Ok(r) => r,
                Err(e)
                    if s.last_good.is_some()
                        && matches!(
                            e.downcast_ref::<HttpFailure>(),
                            Some(HttpFailure(400 | 422))
                        ) =>
                {
                    s.items = s.last_good.clone().unwrap();
                    s.items.push(cfg.provider.message("[harness] the API rejected the transcript edit. The previous context was restored.",true));
                    s.persist()?;
                    s.accept()?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            s.accept()?;
            s.meter.account(&cfg, &reply.usage);
            let has_calls = !reply.calls.is_empty();
            let mut tail = reply.items;
            if has_calls {
                settings::save(&recovery, &json!({"turn":s.meter.turn}))?;
                let mut outputs = Vec::new();
                for call in reply.calls {
                    self.event(json!({"type":"tool_start","name":call.name,"args":call.args}));
                    let output = self.execute(s, &call)?;
                    self.event(json!({"type":"tool_end","name":call.name,"result":output}));
                    outputs.push((call.id, output));
                }
                tail.extend(cfg.provider.results(&outputs));
            }
            let done = !has_calls && !reply.text.trim().is_empty();
            s.edit(&mut |v| self.event(v))?;
            if !done && !has_calls {
                empty += 1;
                s.persist()?;
                if empty >= 3 {
                    bail!("provider returned three empty replies")
                }
                self.event(
                    json!({"type":"retry","reason":"empty reply","attempt":empty,"wait_s":0}),
                );
                continue;
            }
            empty = 0;
            tail.push(cfg.provider.message(&s.meter.line(), true));
            if let Some(good) = &mut s.last_good {
                good.extend(tail.iter().cloned());
                settings::save(&s.dir.join(".state/rollback.json"), good)?;
            }
            s.items.extend(tail);
            s.persist()?;
            if has_calls {
                fs::remove_file(&recovery)?
            }
            if done {
                return Ok(reply.text);
            }
        }
    }
}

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
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub struct Run<'a> {
    pub editor: bool,
    pub live: Option<&'a crate::live::Input>,
    pub home: &'a Path,
    pub allowed: &'a [String],
    pub allow_all: &'a AtomicBool,
    pub interactive: bool,
    pub json: bool,
}
#[derive(Debug)]
pub struct Stop(pub &'static str, pub String);
impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for Stop {}
impl Run<'_> {
    pub fn event(&self, v: Value) {
        if let Some(live) = self.live {
            match v["type"].as_str() {
                Some("model_call") => {
                    live.streamed.store(false, Ordering::Release);
                    live.first_thought.store(true, Ordering::Release);
                    live.partial.lock().unwrap().clear();
                }
                Some("reasoning") if live.thinking != "off" => {
                    let t = v["delta"].as_str().unwrap_or("");
                    if live.thinking == "full" {
                        eprint!("{}", t.replace('\n', "\r\n"));
                    } else if live.first_thought.swap(false, Ordering::AcqRel) {
                        eprintln!(
                            "Thinking: {}",
                            t.lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(100)
                                .collect::<String>()
                        );
                    }
                }
                Some("text") => {
                    if let Some(t) = v["delta"].as_str().filter(|s| !s.is_empty()) {
                        live.streamed.store(true, Ordering::Release);
                        live.partial.lock().unwrap().push_str(t);
                        eprint!("{}", t.replace('\n', "\r\n"));
                        let _ = io::stderr().flush();
                    }
                }
                _ => {}
            }
        }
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
            None | Some(Value::Null) => s.config.bash_timeout_s,
            Some(v) => match v.as_f64().map(f64::trunc).or_else(|| {
                let s = v.as_str()?.trim();
                s.bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| s.parse::<f64>().ok())
                    .flatten()
            }) {
                Some(n) if (1.0..=86400.0).contains(&n) => n as u64,
                _ => {
                    return Ok(
                        "bash: timeout_s must be between 1 and 86400 seconds; nothing was run"
                            .into(),
                    );
                }
            },
        };
        if !self.allow_all.load(Ordering::Relaxed)
            && !self.allowed.iter().any(|allowed| allowed == cmd)
        {
            if !self.interactive {
                return Ok(
                    "Command was not approved for this headless run; no process was started."
                        .into(),
                );
            }
            let approval = if let Some(live) = self.live {
                live.approve(&s.cwd, cmd)?
            } else {
                eprint!(
                    "Run this command in {}?\n  {}\n{} ",
                    s.cwd.display(),
                    cmd.escape_debug(),
                    crate::live::APPROVAL_OPTIONS
                );
                io::stderr().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                crate::live::Approval::parse(&answer)
            };
            match approval {
                crate::live::Approval::Once => {}
                crate::live::Approval::Session => {
                    self.allow_all.store(true, Ordering::Relaxed);
                    eprintln!("All Bash commands approved for this session.");
                }
                crate::live::Approval::Deny => {
                    return Ok("User declined the command; nothing was run.".into());
                }
            }
        }
        if let Some(reason) = crate::hooks::event(self.home, s, "pre_bash", json!({"command":cmd}))?
        {
            return Ok(format!("Command blocked by pre_bash hook: {reason}"));
        }
        let start = std::time::Instant::now();
        let mut display = |text: &str| self.event(json!({"type":"tool_output","output":text}));
        let result = shell::run(
            cmd,
            &s.cwd,
            &s.dir,
            seconds,
            s.config.tool_output_max_chars,
            &s.config.shell_environment_policy,
            if self.editor {
                Some(&mut display)
            } else {
                None
            },
        );
        let code = result.as_ref().map(|v| v.code).unwrap_or(-1);
        crate::hooks::event(
            self.home,
            s,
            "post_bash",
            json!({"command":cmd,"exit_code":code,"duration_s":start.elapsed().as_secs_f64()}),
        )?;
        if shell::INTERRUPTED.load(Ordering::Relaxed) {
            bail!("interrupted")
        }
        Ok(result
            .map(|v| v.text)
            .unwrap_or_else(|e| format!("bash failed: {e:#}")))
    }

    pub fn turn(
        &self,
        s: &mut Session,
        task: &str,
        content: &crate::content::Content,
    ) -> Result<String> {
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
        crate::history::seed(&s.dir, &s.items)?;
        if crate::recovery::repair(&mut s.items, s.config.provider) {
            s.persist()?;
        }
        let first = s.items.is_empty();
        let text = if first {
            context::initial(self.home, &s.cwd, s.trusted)?
                + task
                + if self.interactive || self.editor {
                    ""
                } else {
                    "\n"
                }
        } else if self.editor && std::env::var_os("FREEHAND_ACP_REFRESH").is_some() {
            format!(
                "<context>\nMCP connections have been refreshed for this session. The current server list replaces the earlier list.\n{}\n</context>\n\n{task}",
                context::mcp_note(self.home)?.unwrap_or("No MCP servers.".into())
            )
        } else {
            task.to_owned()
        };
        if first && !self.interactive && !self.editor {
            settings::write(&s.dir.join("task.md"), text.as_bytes())?;
        }
        let mut user = s.config.provider.message(&text, false);
        content.append_images(s.config.provider, &mut user);
        if let Some(good) = &mut s.last_good {
            good.push(user.clone());
            settings::save(&s.dir.join(".state/rollback.json"), good)?;
        }
        crate::history::append(&s.dir, std::slice::from_ref(&user))?;
        s.items.push(user);
        s.persist()?;
        let http = provider::client(&s.config)?;
        let cfg = s.config.clone();
        let endpoint = Endpoint {
            ends: Default::default(),
            live: self.live,
            home: self.home,
            config: &cfg,
            id: &s.id.clone(),
            http: &http,
        };
        let mut prompt = fs::read_to_string(s.dir.join("prompt.md"))?
            .replace(
                "{transcript_path}",
                &shell::display_path(&s.dir.join("transcript.json")),
            )
            .replace("{image_part}", cfg.provider.image_part());
        let progress = cfg
            .progress_updates
            .unwrap_or(self.interactive || self.editor);
        if (self.interactive || self.editor)
            && !prompt.contains(crate::compaction::note("interactive"))
        {
            prompt.push_str(crate::compaction::note("interactive"));
        }
        if progress {
            prompt.push_str(crate::compaction::note("progress"));
        }
        let mut silent = 0;
        let mut reminders = 0;
        let mut since = std::time::Instant::now();
        let mut overflow = false;
        let start = s.meter.turn;
        let mut empty = 0;
        loop {
            ensure!(!shell::INTERRUPTED.load(Ordering::Acquire), "interrupted");
            if let Some(live) = self.live {
                let queued = live.drain();
                if !queued.is_empty() {
                    for text in queued {
                        s.items.push(cfg.provider.message(&text, false));
                    }
                    s.persist()?;
                }
            }
            if cfg.max_turns > 0 && s.meter.turn - start >= cfg.max_turns {
                return Err(Stop(
                    "stopped_max_turns",
                    format!("max_turns={} reached", cfg.max_turns),
                )
                .into());
            }
            if let Some(limit) = cfg.max_cost_usd
                && s.meter
                    .cost_usd
                    .context("a cost limit requires known pricing")?
                    >= limit
            {
                return Err(
                    Stop("stopped_max_cost", format!("max_cost_usd={limit} reached")).into(),
                );
            }
            if let Some(note) = s.adopt_edit("before the call", 0, &mut |v| self.event(v))? {
                provider::append_note(&mut s.items, &cfg, &note);
            }
            if !overflow {
                crate::compaction::compact(s, &endpoint, false, |v| self.event(v))?;
            }
            if progress
                && silent > 0
                && reminders < 3
                && (silent >= 5 || since.elapsed().as_secs() >= 60)
            {
                s.items.push(
                    cfg.provider
                        .message(crate::compaction::note("reminder"), true),
                );
                s.persist()?;
                reminders += 1;
                silent = 0;
                since = std::time::Instant::now();
            }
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
                Err(e)
                    if !overflow
                        && (e.to_string().contains("context_length_exceeded")
                            || e.to_string().contains("context length")
                            || e.to_string().contains("context window"))
                        && crate::compaction::compact(s, &endpoint, true, |v| self.event(v))? =>
                {
                    overflow = true;
                    continue;
                }
                Err(e)
                    if matches!(
                        e.downcast_ref::<HttpFailure>(),
                        Some(HttpFailure(400 | 422))
                    ) && crate::recovery::sanitize_unsupported(&mut s.items, &e.to_string()) =>
                {
                    s.items.push(cfg.provider.message("[harness] the provider rejected earlier context. The unsupported content was removed.",true));
                    s.persist()?;
                    continue;
                }
                Err(e) => {
                    if shell::INTERRUPTED.load(Ordering::Acquire)
                        && let Some(live) = self.live
                    {
                        let partial = live.partial.lock().unwrap().clone();
                        if !partial.trim().is_empty() {
                            let it = cfg.provider.assistant(&partial);
                            crate::history::append(&s.dir, std::slice::from_ref(&it))?;
                            s.items.push(it);
                            s.persist()?;
                        }
                    }
                    return Err(e);
                }
            };
            s.accept()?;
            overflow = false;
            if reply.text.trim().is_empty() {
                silent += 1
            } else {
                silent = 0;
                reminders = 0;
                since = std::time::Instant::now();
            }
            s.meter.account(&cfg, &reply.usage);
            if let Some(reason) = reply.refusal {
                s.persist()?;
                return Err(Stop("stopped_refusal", reason).into());
            }
            let has_calls = !reply.calls.is_empty();
            let mut tail = reply.items;
            if has_calls {
                settings::save(&recovery, &json!({"turn":s.meter.turn}))?;
                let mut outputs = Vec::new();
                for call in reply.calls {
                    s.meter.tool_calls += 1;
                    self.event(json!({"type":"tool_start","name":call.name,"args":call.args}));
                    let output = self.execute(s, &call)?;
                    self.event(json!({"type":"tool_end","name":call.name,"result":output}));
                    outputs.push((call.id, output));
                }
                tail.extend(cfg.provider.results(&outputs));
            }
            let done = !reply.incomplete && !has_calls && !reply.text.trim().is_empty();
            if let Some(note) = s.adopt_edit("mid-turn", tail.len(), &mut |v| self.event(v))? {
                provider::append_note(&mut tail, &cfg, &note);
            }
            if !done && !has_calls && !reply.incomplete {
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
            if reply.incomplete {
                tail.push(cfg.provider.message("[harness] the response reached its output limit. Continue from where it ended.",true));
            }
            if cfg.status_line {
                provider::append_note(&mut tail, &cfg, &s.meter.status_line(cfg.context_window));
            }
            if let Some(good) = &mut s.last_good {
                good.extend(tail.iter().cloned());
                settings::save(&s.dir.join(".state/rollback.json"), good)?;
            }
            crate::history::append(&s.dir, &tail)?;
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

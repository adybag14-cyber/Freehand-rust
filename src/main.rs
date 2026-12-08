mod acp;
mod agent;
mod auth;
mod catalog;
mod compaction;
mod content;
mod context;
mod copilot;
mod effort;
mod hooks;
mod maintenance;
mod mcp;
mod provider;
mod services;
mod session;
mod settings;
mod shell;
mod snapshots;
mod streams;
mod terminal;
mod trace;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use settings::{Config, Provider};
use std::{
    fs,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::atomic::Ordering,
};

#[derive(Parser)]
#[command(
    name = "freehand",
    version,
    about = "Microsoft Freehand terminal agent, ported to Rust"
)]
struct Args {
    /// Run a task headlessly (use - for standard input).
    #[arg(short = 'p', long = "print", value_name = "TASK")]
    task: Option<String>,
    #[arg(long, hide = true, requires = "task")]
    content_blocks: bool,
    /// Emit JSON Lines for a headless run.
    #[arg(long, requires = "task")]
    json: bool,
    /// Continue the most recent session in this directory.
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    cont: bool,
    /// Resume a session by ID or unique prefix.
    #[arg(long, value_name = "ID", num_args=0..=1, default_missing_value="")]
    resume: Option<String>,
    /// Start a new session from the selected history.
    #[arg(long, alias = "fork-session")]
    fork: bool,
    #[arg(long, global = true, value_enum)]
    provider: Option<Provider>,
    #[arg(long, global = true)]
    model: Option<String>,
    #[arg(long, global = true)]
    api_base: Option<String>,
    #[arg(long, global = true)]
    api_key_env: Option<String>,
    #[arg(long,global=true,value_parser=["auto","api_key","chatgpt","none"])]
    auth: Option<String>,
    #[arg(long,value_parser=["none","low","medium","high","xhigh","max"])]
    effort: Option<String>,
    /// Permit this exact Bash command for this invocation (repeatable).
    #[arg(long, value_name = "COMMAND")]
    allow_command: Vec<String>,
    #[command(subcommand)]
    action: Option<Action>,
    /// Initial message for the interactive session.
    message: Vec<String>,
}
#[derive(Subcommand)]
enum Action {
    /// Sign in with ChatGPT or store an API key.
    Login(services::Login),
    /// Remove a locally stored account or API key.
    Logout {
        #[arg(default_value = "chatgpt")]
        service: String,
        #[arg(long)]
        key_env: Option<String>,
    },
    /// Show credential availability without making a request.
    Status,
    /// List models advertised by the configured endpoint.
    Models {
        #[arg(long)]
        sync: bool,
        #[arg(long)]
        catalog_url: Option<String>,
    },
    /// Send a small live request to the configured model.
    Check { service: Option<String> },
    /// Check Bash and the local configuration.
    Doctor,
    /// Serve Agent Client Protocol v1 over stdin/stdout for editor clients.
    Acp,
    #[command(name = "__copilot", hide = true)]
    CopilotWorker,
    /// Inspect or verify recorded model requests.
    Trace {
        id: Option<String>,
        #[arg(long)]
        request: Option<u64>,
        #[arg(long)]
        verify: bool,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// List skill files available to this project.
    Skills,
    /// Manage and call MCP tool servers over stdio or HTTP.
    Mcp {
        #[command(subcommand)]
        command: Option<mcp::McpCommand>,
    },
    /// Include or exclude repository instructions and skills.
    Trust {
        #[arg(long)]
        revoke: bool,
    },
    /// List, export or move sessions to the local trash.
    Sessions {
        #[command(subcommand)]
        command: Option<SessionCommand>,
        #[arg(long, global = true)]
        all: bool,
        #[arg(long, default_value_t = 30, global = true)]
        limit: usize,
    },
    /// Aggregate recorded session token counts.
    Stats {
        #[arg(long, default_value_t = 7.0)]
        days: f64,
        #[arg(long)]
        by_model: bool,
    },
    /// Clean expired trash and unreferenced session data.
    Gc {
        #[arg(long, default_value_t = 30.0)]
        days: f64,
        #[arg(long)]
        dry_run: bool,
    },
    /// Upgrade an installation made with Cargo.
    Update,
}
#[derive(Subcommand)]
enum SessionCommand {
    List,
    Export {
        id: String,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        html: bool,
    },
    Rm {
        id: String,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}
fn config(home: &Path, args: &Args, need_model: bool) -> Result<Config> {
    let raw = settings::optional(&home.join("config.json"))?;
    let mut c: Config = serde_json::from_value(raw).context("invalid Freehand configuration")?;
    if let Some(p) = args.provider.filter(|p| *p != c.provider) {
        c.provider = p;
        c.model.clear();
        c.api_base.clear();
        c.api_key_env.clear();
        c.auth = "auto".into();
        c.request_extra = Value::Null;
        c.service_tier = None;
    }
    if let Some(v) = &args.model {
        c.model = v.clone()
    }
    if let Some(v) = &args.api_base {
        c.api_base = v.clone()
    }
    if let Some(v) = &args.api_key_env {
        c.api_key_env = v.clone()
    }
    if let Some(v) = &args.auth {
        c.auth = v.clone()
    }
    if let Some(v) = &args.effort {
        c.reasoning_effort = Some(v.clone())
    }
    if !need_model && c.model.is_empty() && c.provider == Provider::OpenaiChat {
        c.model = "(model discovery)".into()
    }
    c.resolve()?;
    let catalog = settings::optional(&home.join("models.json"))?;
    if c.pricing_per_token.is_null() {
        c.pricing_per_token = catalog["models"][&c.model]["pricing"].clone();
    }
    if c.context_window.is_none() {
        c.context_window = catalog["models"][&c.model]["context_window"].as_u64();
    }
    Ok(c)
}
fn confirm(prompt: &str) -> Result<bool> {
    eprint!("{prompt} [y/N] ");
    io::stderr().flush()?;
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    Ok(matches!(s.trim(), "y" | "Y" | "yes"))
}
fn list(home: &Path, cwd: &Path, all: bool, limit: usize) -> Result<()> {
    for e in session::entries(home)?
        .iter()
        .filter(|e| all || e.cwd == cwd)
        .take(limit)
    {
        println!("{}\t{}", e.id, e.cwd.display());
    }
    Ok(())
}
fn status(home: &Path) -> Result<()> {
    let data = settings::optional(&home.join("auth.json"))?;
    println!(
        "ChatGPT sign-in: {}",
        if data["active"].as_str().is_some() {
            "present"
        } else {
            "absent"
        }
    );
    for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY"] {
        let present = std::env::var_os(key).is_some() || data["api_keys"][key].as_str().is_some();
        println!("{key}: {}", if present { "present" } else { "absent" });
    }
    Ok(())
}
fn export(home: &Path, id: &str, html: bool) -> Result<String> {
    let e = session::find(home, id)?;
    let rows = session::items(settings::read(&e.dir.join("transcript.json"))?)?;
    let mut out = format!("# Freehand session {}\n", e.id);
    for item in rows {
        let role = item["role"]
            .as_str()
            .or(item["type"].as_str())
            .unwrap_or("item");
        let body = match &item["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) if parts.iter().all(|p| p["text"].is_string()) => parts
                .iter()
                .map(|p| p["text"].as_str().unwrap())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => serde_json::to_string_pretty(&item)?,
        };
        out.push_str(&format!("\n## {role}\n\n{body}\n"));
    }
    if html {
        out = format!(
            "<!doctype html><meta charset=\"utf-8\"><title>Freehand session</title><pre>{}</pre>\n",
            out.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
    }
    Ok(out)
}
fn dispatch(action: &Action, home: &Path, cwd: &Path, args: &Args) -> Result<()> {
    match action {
        Action::CopilotWorker => copilot::worker(home)?,
        Action::Acp => acp::serve(home, args)?,
        Action::Login(login) => login.run(home)?,
        Action::Logout { service, key_env } => services::logout(home, service, key_env.as_deref())?,
        Action::Status => status(home)?,
        Action::Mcp { command } => mcp::run(home, command.as_ref())?,
        Action::Trace {
            id,
            request,
            verify,
            output,
        } => trace::show(
            home,
            cwd,
            id.as_deref(),
            *request,
            *verify,
            output.as_deref(),
        )?,
        Action::Models {
            sync: true,
            catalog_url,
        } => {
            println!(
                "Synced {} model entries.",
                catalog::sync(home, catalog_url.as_deref())?
            );
        }
        Action::Models { .. } => {
            for m in provider::models(home, &config(home, args, false)?)? {
                println!("{m}")
            }
        }
        Action::Check { service } => {
            let mut c = config(home, args, false)?;
            if let Some(name) = service {
                let preset = services::SERVICES
                    .get(name)
                    .context("unknown provider preset")?;
                if args.provider.is_none() {
                    c.provider = serde_json::from_value(preset["provider"].clone())?
                }
                if args.model.is_none() {
                    c.model = preset["model"]
                        .as_str()
                        .unwrap_or(c.provider.model())
                        .into();
                }
                if args.api_key_env.is_none() {
                    c.api_key_env = preset["api_key_env"]
                        .as_str()
                        .unwrap_or(c.provider.key())
                        .into();
                }
                if args.api_base.is_none() {
                    c.api_base = preset["api_base"]
                        .as_str()
                        .unwrap_or(c.provider.api_base())
                        .replace(
                            "{region}",
                            &std::env::var("AWS_REGION").unwrap_or("us-east-1".into()),
                        );
                }
                ensure!(
                    !c.api_base.contains('{'),
                    "supply --api-base for this account-specific endpoint"
                );
                c.resolve()?;
            }
            match provider::models(home, &c) {
                Ok(names) => println!("{} models listed", names.len()),
                Err(e) => eprintln!("Model discovery: {e}"),
            }
            c.max_turns = 6;
            let temp = tempfile::tempdir()?;
            let project = temp.path().join("project");
            fs::create_dir(&project)?;
            let proof = uuid::Uuid::new_v4().to_string();
            fs::write(project.join("check_token.txt"), &proof)?;
            let mut s = session::Session::new(temp.path(), &project, c, false)?;
            let cmd = "echo freehand-check && cat check_token.txt";
            let allow = vec![cmd.to_owned()];
            let runner = agent::Run {
                home,
                allowed: &allow,
                interactive: false,
                json: false,
            };
            let reply=runner.turn(&mut s,&format!("Call bash with exactly this command: {cmd}. Then respond with the check token you read."),&content::Content::default())?;
            ensure!(
                reply.contains(&proof),
                "the model did not return the token from the Bash tool result"
            );
            println!(
                "Verified model request, Bash tool call and result round trip ({} calls).",
                s.meter.turn
            );
        }
        Action::Doctor => {
            let _ = config(home, args, false)?;
            let out = Command::new(shell::bash())
                .arg("--version")
                .output()
                .context("Bash unavailable; install Git for Windows or set FREEHAND_BASH")?;
            ensure!(out.status.success(), "Bash failed");
            println!(
                "Freehand {}\nHome: {}\n{}",
                env!("CARGO_PKG_VERSION"),
                home.display(),
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .next()
                    .unwrap_or("Bash")
            );
        }
        Action::Skills => {
            for (n, s) in context::skills(home, cwd, context::trusted(home, cwd)?)? {
                println!("{n}\t{}\t{}", s.description, s.path.display())
            }
        }
        Action::Trust { revoke } => {
            let _guard = settings::lock(home, "config.lock", true)?;
            let path = home.join("config.json");
            let mut v = settings::optional(&path)?;
            let root = context::root(cwd);
            v["projects"][root.to_string_lossy().as_ref()] =
                json!(if *revoke { "untrusted" } else { "trusted" });
            settings::save(&path, &v)?;
            println!(
                "Project instructions {} for {}",
                if *revoke { "disabled" } else { "enabled" },
                root.display()
            );
        }
        Action::Sessions {
            command,
            all,
            limit,
        } => match command {
            None | Some(SessionCommand::List) => list(home, cwd, *all, *limit)?,
            Some(SessionCommand::Export { id, output, html }) => {
                let fmt = *html
                    || output
                        .as_ref()
                        .and_then(|p| p.extension())
                        .is_some_and(|v| v == "html");
                let content = export(home, id, fmt)?;
                if let Some(p) = output {
                    settings::write(&std::path::absolute(p)?, content.as_bytes())?
                } else {
                    print!("{content}")
                }
            }
            Some(SessionCommand::Rm { id, yes }) => {
                let e = session::find(home, id)?;
                if *yes || confirm(&format!("Move session {} to trash?", e.id))? {
                    let _guard = settings::lock(&e.dir, "session.lock", false)?;
                    let trash = home.join("trash");
                    fs::create_dir_all(&trash)?;
                    settings::write(&e.dir.join(".trashed-at"), b"")?;
                    fs::rename(&e.dir, trash.join(e.id))?;
                }
            }
        },
        Action::Stats { days, by_model } => maintenance::stats(home, *days, *by_model)?,
        Action::Gc { days, dry_run } => maintenance::gc(home, *days, *dry_run)?,
        Action::Update => {
            let exe = std::env::current_exe()?;
            let root = exe
                .parent()
                .and_then(Path::parent)
                .context("cannot locate installation root")?;
            ensure!(
                root.join(".crates.toml").is_file(),
                "update this standalone binary from the latest workflow artifact, or rebuild the source checkout with Cargo"
            );
            let status = Command::new("cargo")
                .args([
                    "install",
                    "--locked",
                    "--git",
                    env!("CARGO_PKG_REPOSITORY"),
                    "--root",
                ])
                .arg(root)
                .status()?;
            ensure!(status.success(), "Cargo update failed");
        }
    }
    Ok(())
}
fn run(args: &Args) -> Result<u8> {
    let home = settings::home()?;
    let cwd = std::env::current_dir()?;
    if let Some(action) = &args.action {
        dispatch(action, &home, &cwd, args)?;
        return Ok(0);
    }
    let mut task = args.task.clone();
    let mut content = content::Content::default();
    if task.as_deref() == Some("-") {
        let mut s = String::new();
        if args.content_blocks {
            io::stdin().read_line(&mut s)?;
            std::thread::spawn(|| {
                let mut b = [0; 1];
                let _ = io::stdin().read(&mut b);
                if shell::IN_COMMAND.load(Ordering::SeqCst) {
                    shell::INTERRUPTED.store(true, Ordering::SeqCst)
                } else {
                    std::process::exit(130)
                }
            });
        } else {
            io::stdin().read_to_string(&mut s)?;
        }
        if args.content_blocks {
            content = content::Content::parse(&serde_json::from_str(&s)?)?;
            task = Some(if content.text.trim().is_empty() {
                "[Attached image]".into()
            } else {
                content.text.clone()
            });
        } else {
            task = Some(s);
        }
    }
    if let Some(s) = &task {
        ensure!(!s.trim().is_empty(), "no task supplied")
    }
    let interactive = task.is_none();
    if interactive {
        ensure!(
            io::stdin().is_terminal(),
            "use -p TASK or -p - for non-interactive input"
        )
    }
    let prior = if let Some(id) = args.resume.as_deref().filter(|s| !s.is_empty()) {
        Some(session::find(&home, id)?)
    } else if interactive && args.resume.as_deref() == Some("") {
        terminal::pick(&home, &cwd, false)?
    } else if args.cont || args.fork || args.resume.is_some() {
        session::entries(&home)?.into_iter().find(|e| e.cwd == cwd)
    } else {
        None
    };
    let resumed = prior.is_some() && !args.fork;
    let mut session = if let Some(entry) = prior {
        let mut s = session::Session::open(entry)?;
        s.edit(&mut |_| {})?;
        if let Some(v) = &args.model {
            s.config.model = v.clone()
        }
        if let Some(v) = &args.effort {
            s.config.reasoning_effort = Some(v.clone())
        }
        if args.fork {
            let mut copy = session::Session::new(&home, &s.cwd, s.config.clone(), s.trusted)?;
            copy.items = s.items;
            copy.meter = s.meter;
            copy.persist()?;
            copy
        } else {
            s
        }
    } else {
        ensure!(!args.fork, "no session to fork");
        let c = config(&home, args, true)?;
        if !interactive {
            auth::credential(&home, &c)?;
        } else if (cwd.join("AGENTS.md").is_file()
            || cwd.join("CLAUDE.md").is_file()
            || cwd.join(".agents").is_dir()
            || cwd.join(".freehand").is_dir())
            && settings::optional(&home.join("config.json"))?["projects"]
                [context::root(&cwd).to_string_lossy().as_ref()]
            .is_null()
        {
            dispatch(
                &Action::Trust {
                    revoke: !confirm("Trust this project's instructions and skills?")?,
                },
                &home,
                &cwd,
                args,
            )?;
        }
        session::Session::new(&home, &cwd, c, context::trusted(&home, &cwd)?)?
    };
    let runner = agent::Run {
        home: &home,
        allowed: &args.allow_command,
        interactive,
        json: args.json,
    };
    hooks::event(&home, &session, "on_session_start", json!({}))?;
    runner.event(json!({"type":"session","schema":1,"id":session.id,"path":session.dir,"version":env!("CARGO_PKG_VERSION"),"resumed":resumed}));
    if interactive {
        eprintln!("Freehand • {} • /help for commands", session.config.model);
    }
    if interactive && !args.message.is_empty() {
        task = Some(args.message.join(" "));
    }
    let mut editor = interactive
        .then(|| terminal::line_editor(&home, &session))
        .transpose()?;
    loop {
        let text = if let Some(s) = task.take() {
            s
        } else {
            let Some(text) =
                terminal::input(editor.as_mut().context("missing terminal")?, &session)?
            else {
                break;
            };
            text
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let (cmd, arg) = text.split_once(' ').unwrap_or((text, ""));
        let skill;
        let text = match cmd {
            "/resume" if interactive => {
                let selected = if arg.is_empty() {
                    terminal::pick(&home, &session.cwd, false)?
                } else {
                    Some(session::find(&home, arg)?)
                };
                if let Some(e) = selected.filter(|e| e.id != session.id) {
                    session = session::Session::open(e)?;
                    editor = Some(terminal::line_editor(&home, &session)?);
                }
                continue;
            }
            "/fork" | "/branch" if interactive => {
                let mut copy = session::Session::new(
                    &home,
                    &session.cwd,
                    session.config.clone(),
                    session.trusted,
                )?;
                copy.items = session.items.clone();
                copy.meter = session.meter.clone();
                copy.persist()?;
                session = copy;
                editor = Some(terminal::line_editor(&home, &session)?);
                println!("Forked into {}", session.id);
                continue;
            }
            "/rename" if interactive => {
                if arg.is_empty() {
                    eprintln!("Use /rename TITLE");
                    continue;
                }
                let p = session.dir.join("session.json");
                let mut meta = settings::read(&p)?;
                meta["title"] = json!(arg);
                settings::save(&p, &meta)?;
                continue;
            }
            "/effort" if interactive => {
                if matches!(arg, "none" | "low" | "medium" | "high" | "xhigh" | "max") {
                    session.config.reasoning_effort = Some(arg.into());
                    settings::save(&session.dir.join("config.json"), &session.config)?;
                }
                println!(
                    "{}",
                    session
                        .config
                        .reasoning_effort
                        .as_deref()
                        .unwrap_or("default")
                );
                continue;
            }
            "/copy" if interactive => {
                if let Err(e) = terminal::copy(&session, arg) {
                    eprintln!("{e:#}")
                }
                continue;
            }
            "/vim" | "/mouse" | "/theme" | "/thinking" if interactive => {
                if let Err(e) = terminal::display_setting(&home, cmd, arg) {
                    eprintln!("{e:#}")
                }
                editor = Some(terminal::line_editor(&home, &session)?);
                continue;
            }
            "/login" | "/logout" | "/mcp" if interactive => {
                let mut words = vec![String::from("freehand"), cmd[1..].to_owned()];
                if cmd == "/mcp" && !arg.is_empty() {
                    words.push("tools".into())
                }
                words.extend(shell_words::split(arg)?);
                match Args::try_parse_from(words) {
                    Ok(other) => {
                        if let Some(action) = &other.action
                            && let Err(e) = dispatch(action, &home, &session.cwd, &other)
                        {
                            eprintln!("{e:#}")
                        }
                    }
                    Err(e) => eprintln!("{e}"),
                }
                continue;
            }
            "/undo" if interactive => {
                match snapshots::undo(&mut session) {
                    Ok(n) => println!("Restored {n} paths."),
                    Err(e) => eprintln!("{e:#}"),
                }
                continue;
            }
            "/diff" if interactive => {
                match snapshots::diff(&session, arg) {
                    Ok(s) => print!("{s}"),
                    Err(e) => eprintln!("{e:#}"),
                }
                continue;
            }
            "/quit" | "/exit" if interactive => break,
            "/help" if interactive => {
                eprintln!("{}", terminal::COMMANDS);
                continue;
            }
            "/status" | "/usage" if interactive => {
                eprintln!("{}\n{}", session.id, session.meter.line());
                continue;
            }
            "/context" if interactive => {
                if let Err(e) = terminal::edit(&session.dir.join("transcript.json")) {
                    eprintln!("{e:#}")
                }
                continue;
            }
            "/model" if interactive => {
                if !arg.is_empty() {
                    session.config.model = arg.into();
                    settings::save(&session.dir.join("config.json"), &session.config)?
                }
                println!("{}", session.config.model);
                continue;
            }
            "/export" if interactive => {
                let path = if arg.is_empty() {
                    session.dir.join("export.html")
                } else {
                    std::path::absolute(arg)?
                };
                settings::write(
                    &path,
                    export(
                        &home,
                        &session.id,
                        path.extension().is_some_and(|v| v == "html"),
                    )?
                    .as_bytes(),
                )?;
                println!("{}", path.display());
                continue;
            }
            "/skills" if interactive => {
                dispatch(&Action::Skills, &home, &session.cwd, args)?;
                continue;
            }
            "/new" | "/clear" if interactive => {
                session = session::Session::new(
                    &home,
                    &session.cwd,
                    session.config.clone(),
                    session.trusted,
                )?;
                continue;
            }
            s if s.starts_with('/') => {
                if let Some(expanded) = terminal::expand(&home, &session, s, arg)? {
                    skill = expanded;
                    &skill
                } else if interactive {
                    eprintln!("Unknown command. Use /help.");
                    continue;
                } else {
                    text
                }
            }
            _ => text,
        };
        let snapshot = snapshots::start(&session)?;
        let result = runner.turn(&mut session, text, &content);
        hooks::event(
            &home,
            &session,
            "post_turn",
            json!({"status":if result.is_ok(){"done"}else{"error"},"summary":result.as_deref().unwrap_or("")}),
        )?;
        if let Some(p) = snapshot {
            snapshots::finish(&session, &p)?;
        }
        match result {
            Ok(answer) => {
                if args.json {
                    runner.event(json!({"type":"result","status":"done","summary":answer,"session":session.id,"model":session.config.model,"usage":session.meter}));
                } else {
                    println!("{answer}");
                }
            }
            Err(e) => {
                let interrupted = shell::INTERRUPTED.swap(false, Ordering::Relaxed);
                runner.event(json!({"type":"result","status":"error","summary":format!("{e:#}"),"session":session.id,"model":session.config.model,"usage":session.meter}));
                eprintln!("{e:#}");
                if !interactive {
                    return Ok(if interrupted { 130 } else { 1 });
                }
            }
        }
        if !interactive {
            break;
        }
    }
    Ok(0)
}
fn main() -> ExitCode {
    let args = Args::parse();
    if let Err(e) = ctrlc::set_handler(|| {
        if shell::IN_COMMAND.load(Ordering::SeqCst) {
            shell::INTERRUPTED.store(true, Ordering::SeqCst)
        } else {
            std::process::exit(130)
        }
    }) {
        eprintln!("{e}");
        return ExitCode::FAILURE;
    }
    match run(&args) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            if args.json {
                println!(
                    "{}",
                    json!({"type":"result","status":"error","summary":format!("{e:#}")})
                );
            }
            eprintln!("{e:#}");
            ExitCode::from(2)
        }
    }
}

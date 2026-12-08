mod agent;
mod auth;
mod context;
mod mcp;
mod provider;
mod session;
mod settings;
mod shell;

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
    /// Emit JSON Lines for a headless run.
    #[arg(long, requires = "task")]
    json: bool,
    /// Continue the most recent session in this directory.
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    cont: bool,
    /// Resume a session by ID or unique prefix.
    #[arg(long, value_name = "ID")]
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
    Login {
        #[arg(default_value="chatgpt",value_parser=["chatgpt","openai","anthropic"])]
        service: String,
        #[arg(long)]
        key_env: Option<String>,
        #[arg(long, default_value_t = 1455)]
        port: u16,
        #[arg(long)]
        no_browser: bool,
    },
    /// Remove a locally stored account or API key.
    Logout {
        #[arg(default_value="chatgpt",value_parser=["chatgpt","openai","anthropic"])]
        service: String,
        #[arg(long)]
        key_env: Option<String>,
    },
    /// Show credential availability without making a request.
    Status,
    /// List models advertised by the configured endpoint.
    Models,
    /// Send a small live request to the configured model.
    Check,
    /// Check Bash and the local configuration.
    Doctor,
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
    Stats,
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
fn key_name(service: &str) -> &str {
    if service == "anthropic" {
        "ANTHROPIC_API_KEY"
    } else {
        "OPENAI_API_KEY"
    }
}
fn dispatch(action: &Action, home: &Path, cwd: &Path, args: &Args) -> Result<()> {
    match action {
        Action::Login {
            service,
            key_env,
            port,
            no_browser,
        } => {
            if service == "chatgpt" && key_env.is_none() {
                auth::login(home, *port, *no_browser)?
            } else {
                auth::key(home, key_env.as_deref().unwrap_or(key_name(service)), false)?
            }
        }
        Action::Logout { service, key_env } => {
            if service == "chatgpt" && key_env.is_none() {
                auth::logout(home)?
            } else {
                auth::key(home, key_env.as_deref().unwrap_or(key_name(service)), true)?
            }
        }
        Action::Status => status(home)?,
        Action::Mcp { command } => mcp::run(home, command.as_ref())?,
        Action::Models => {
            for m in provider::models(home, &config(home, args, false)?)? {
                println!("{m}")
            }
        }
        Action::Check => {
            let c = config(home, args, true)?;
            let http = provider::client(&c)?;
            let id = uuid::Uuid::new_v4().to_string();
            let endpoint = provider::Endpoint {
                http: &http,
                home,
                config: &c,
                id: &id,
            };
            let r = endpoint.request(
                "Answer the user directly.",
                &[c.provider.message("Reply with OK.", false)],
                |_| {},
            )?;
            ensure!(
                r.calls.is_empty() && !r.text.is_empty(),
                "check received no final text"
            );
            println!("{}", r.text);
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
                    fs::rename(&e.dir, trash.join(e.id))?;
                }
            }
        },
        Action::Stats => {
            let mut total = (0, 0, 0);
            for e in session::entries(home)? {
                let v = settings::optional(&e.dir.join(".state/meta.json"))?;
                total.0 += v["turn"].as_u64().unwrap_or(0);
                total.1 += v["input_tokens"].as_u64().unwrap_or(0);
                total.2 += v["output_tokens"].as_u64().unwrap_or(0);
            }
            println!(
                "{} model calls, {} input tokens, {} output tokens",
                total.0, total.1, total.2
            );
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
    if task.as_deref() == Some("-") {
        let mut s = String::new();
        io::stdin().read_to_string(&mut s)?;
        task = Some(s);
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
    let prior = if let Some(id) = &args.resume {
        Some(session::find(&home, id)?)
    } else if args.cont || args.fork {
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
        auth::credential(&home, &c)?;
        session::Session::new(&home, &cwd, c, context::trusted(&home, &cwd)?)?
    };
    let runner = agent::Run {
        home: &home,
        allowed: &args.allow_command,
        interactive,
        json: args.json,
    };
    runner.event(json!({"type":"session","schema":1,"id":session.id,"path":session.dir,"version":env!("CARGO_PKG_VERSION"),"resumed":resumed}));
    if interactive {
        eprintln!("Freehand • {} • /help for commands", session.config.model);
    }
    if interactive && !args.message.is_empty() {
        task = Some(args.message.join(" "));
    }
    loop {
        let text = if let Some(s) = task.take() {
            s
        } else {
            eprint!("> ");
            io::stderr().flush()?;
            let mut s = String::new();
            if io::stdin().read_line(&mut s)? == 0 {
                break;
            }
            s
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let (cmd, arg) = text.split_once(' ').unwrap_or((text, ""));
        let skill;
        let text = match cmd {
            "/quit" | "/exit" if interactive => break,
            "/help" if interactive => {
                eprintln!(
                    "/help /quit /status /context /model NAME /skills /export /new /init /review"
                );
                continue;
            }
            "/status" if interactive => {
                eprintln!("{}\n{}", session.id, session.meter.line());
                continue;
            }
            "/context" if interactive => {
                println!("{}", session.dir.join("transcript.json").display());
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
                print!("{}", export(&home, &session.id, false)?);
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
            "/init" => "Read this project and write an AGENTS.md for future coding agents.",
            "/review" => "Review the uncommitted changes in this repository.",
            s if s.starts_with('/') => {
                if let Some(info) =
                    context::skills(&home, &session.cwd, session.trusted)?.get(&s[1..])
                {
                    skill = format!("{}\n\n{arg}", fs::read_to_string(&info.path)?);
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
        match runner.turn(&mut session, text) {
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

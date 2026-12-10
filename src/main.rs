mod acp;
mod agent;
mod auth;
mod catalog;
mod compaction;
mod content;
mod context;
mod copilot;
mod diagnostics;
mod effort;
mod history;
mod hooks;
mod live;
mod maintenance;
mod mcp;
mod presentation;
mod provider;
use presentation::export;
mod recovery;
mod routing;
mod services;
mod session;
mod settings;
mod shell;
mod snapshots;
mod socket;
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
    sync::atomic::{AtomicBool, Ordering},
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
    #[arg(long,global=true,value_parser=["none","low","medium","high","xhigh","max"])]
    effort: Option<String>,
    /// Permit this exact Bash command for this invocation (repeatable).
    #[arg(long, value_name = "COMMAND")]
    allow_command: Vec<String>,
    /// Allow all Bash commands for this invocation. Pre-Bash hooks still run.
    #[arg(long, global = true)]
    allow_all_commands: bool,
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
    #[command(name = "__provider", hide = true)]
    ProviderWorker,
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
    let mut c: Config = Config::from_value(raw).context("invalid Freehand configuration")?;
    // The transport override belongs to an existing session; new sessions start streaming.
    c.stream = true;
    c.max_turns = Config::default().max_turns;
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
    if args.provider.is_none() && args.api_base.is_none() {
        c.gateway()?
    } else {
        c.gateway = Value::Null;
    }
    c.resolve()?;
    let catalog = settings::optional(&home.join("models.json"))?;
    if c.pricing_per_token.is_null() {
        c.pricing_per_token = catalog["models"][&c.model]["pricing"].clone();
    }
    if c.context_window.is_none() {
        let known: serde_json::Value =
            serde_json::from_str(include_str!("../assets/windows.json"))?;
        c.context_window = catalog["models"][&c.model]["context_window"]
            .as_u64()
            .or_else(|| known[&c.model].as_u64());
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
    let rows = session::entries(home)?;
    let found = rows.iter().any(|e| all || e.cwd == cwd);
    for e in rows.iter().filter(|e| all || e.cwd == cwd).take(limit) {
        let meta = settings::optional(&e.dir.join(".state/meta.json"))?;
        let when: chrono::DateTime<chrono::Local> = e.updated.into();
        let title = presentation::title(&e.dir)?;
        let title = if title.is_empty() {
            "(untitled)"
        } else {
            &title
        };
        println!(
            "{}  {}  {:>4} calls  {:>6.2}M in  {}{}",
            e.id,
            when.format("%Y-%m-%d %H:%M"),
            meta["model_calls"].as_u64().unwrap_or_default(),
            meta["input_tokens"].as_u64().unwrap_or_default() as f64 / 1e6,
            title.chars().take(60).collect::<String>(),
            if all {
                format!("  {}", e.cwd.display())
            } else {
                String::new()
            }
        );
    }
    if !found {
        println!(
            "{}",
            if all {
                "No sessions yet."
            } else {
                "No sessions here yet."
            }
        )
    }
    Ok(())
}
#[derive(Debug)]
struct CommandExit(u8, String);
impl std::fmt::Display for CommandExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for CommandExit {}
fn dispatch(action: &Action, home: &Path, cwd: &Path, args: &Args) -> Result<()> {
    match action {
        Action::ProviderWorker => provider::worker::serve(home)?,
        Action::CopilotWorker => copilot::worker(home)?,
        Action::Acp => acp::serve(home, args)?,
        Action::Login(login) => login.run(home)?,
        Action::Logout { service, key_env } => services::logout(home, service, key_env.as_deref())?,
        Action::Status => {
            if !diagnostics::status(home)? {
                return Err(CommandExit(1, String::new()).into());
            }
        }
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
            let n = catalog::sync(home, catalog_url.as_deref())?;
            if n > 0 {
                println!(
                    "Synced {n} model entries into {}.",
                    home.join("models.json").display()
                );
            } else {
                println!(
                    "Catalog sync is disabled (`model_catalog_url` is empty/null) or returned no entries."
                );
            }
        }
        Action::Models { .. } => {
            for (id, name) in provider::model_details(home, &config(home, args, false)?)? {
                if id == name {
                    println!("{id}")
                } else {
                    println!("{id}  ({name})")
                }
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
            c.reasoning_effort = Some(args.effort.clone().unwrap_or_else(|| "low".into()));
            fs::write(project.join("check_token.txt"), "ok\n")?;
            let mut s = session::Session::new(temp.path(), &project, c, false)?;
            let cmd = "echo freehand-check && cat check_token.txt";
            let allow = vec![cmd.to_owned()];
            let runner = agent::Run {
                editor: false,
                live: None,
                home,
                allowed: &allow,
                allow_all: &AtomicBool::new(false),
                interactive: false,
                json: false,
            };
            runner.turn(&mut s,&format!("This is a connectivity check of the Freehand harness. Call the bash tool with command '{cmd}' right now, then reply with its output."),&content::Content::default()).map_err(|e|CommandExit(1,e.to_string()))?;
            let ran = s.items.iter().any(|v| {
                let is_result = v["type"] == "function_call_output" || v["role"] == "tool";
                (is_result
                    && v["output"]
                        .as_str()
                        .or(v["content"].as_str())
                        .is_some_and(|t| t.contains("freehand-check")))
                    || v["content"].as_array().into_iter().flatten().any(|b| {
                        b["type"] == "tool_result"
                            && b["content"]
                                .as_str()
                                .is_some_and(|s| s.contains("freehand-check"))
                    })
            });
            if !ran {
                return Err(CommandExit(
                    1,
                    "The model did not execute the connectivity check command.".into(),
                )
                .into());
            }
            println!(
                "Verified model request, Bash tool call and result round trip ({} calls).",
                s.meter.model_calls
            );
        }
        Action::Doctor => {
            if !diagnostics::doctor(home, &config(home, args, false)?)? {
                return Err(CommandExit(1, String::new()).into());
            }
        }
        Action::Skills => {
            let trusted = context::trusted(home, cwd)?;
            let found = context::skills(home, cwd, trusted)?;
            if found.is_empty() {
                println!(
                    "No skills. A skill is a directory with a SKILL.md that opens with `name:` and `description:`, in:"
                );
                for p in context::skill_dirs(home, cwd, trusted) {
                    println!("  {}", p.display())
                }
            }
            for (n, s) in found {
                println!(
                    "{n}  {}\n    {}",
                    s.description.chars().take(100).collect::<String>(),
                    s.path.display()
                )
            }
            if !trusted {
                println!("This folder is not trusted, so its own skills are left out.");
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
                session::find(home, id).map_err(|_| {
                    CommandExit(
                        1,
                        format!("No single session matches '{id}' (see `freehand sessions`)."),
                    )
                })?;
                let content = export(home, id, fmt)?;
                if let Some(p) = output {
                    settings::write(&std::path::absolute(p)?, content.as_bytes())?;
                    println!("Exported to {}", p.display());
                } else {
                    println!("{content}")
                }
            }
            Some(SessionCommand::Rm { id, yes }) => {
                let e = session::find(home, id).map_err(|_| {
                    CommandExit(
                        1,
                        format!("No single session matches '{id}' (see `freehand sessions`)."),
                    )
                })?;
                if !*yes
                    && !confirm(&format!(
                        "Delete session {} ({})?",
                        e.id,
                        presentation::title(&e.dir)?
                    ))?
                {
                    return Err(CommandExit(1, String::new()).into());
                }
                session::remove(home, &e)?;
                println!("Deleted {}", e.id);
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
            if !root.join(".crates.toml").is_file() {
                println!(
                    "Freehand {} runs from a source checkout or standalone binary. Update the checkout with Git and rebuild with Cargo, or download a new binary.",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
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
            if !status.success() {
                return Err(CommandExit(
                    status
                        .code()
                        .and_then(|n| u8::try_from(n).ok())
                        .unwrap_or(1),
                    String::new(),
                )
                .into());
            }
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
                    terminal::screen::restore();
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
        ensure!(
            !s.trim().is_empty(),
            "No task: give it after -p, or use `-p -` and write it to standard input."
        )
    }
    let interactive = task.is_none();
    if interactive {
        ensure!(
            io::stdin().is_terminal(),
            "The interactive session needs a terminal; use `freehand -p \"<task>\"` for scripts."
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
    if prior.is_none() && !interactive && (args.cont || args.resume.as_deref() == Some("")) {
        eprintln!("No earlier session in this directory; starting a new one.");
    }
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
            let mut copy =
                session::Session::create(&home, &s.cwd, s.config.clone(), s.trusted, interactive)?;
            history::fork(&s.dir, &copy.dir)?;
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
            let trusted = context::trusted(&home, &cwd)?;
            if !trusted
                && (cwd
                    .ancestors()
                    .take_while(|p| p.starts_with(context::root(&cwd)))
                    .any(|p| p.join("AGENTS.md").is_file() || p.join("CLAUDE.md").is_file())
                    || context::skills(&home, &cwd, true)?
                        .keys()
                        .ne(context::skills(&home, &cwd, false)?.keys()))
            {
                eprintln!(
                    "This folder is not trusted, so its AGENTS.md and project skills are left out. To load them, run `freehand` here once and trust the folder."
                );
            }
        } else if settings::optional(&home.join("config.json"))?["projects"]
            [context::root(&cwd).to_string_lossy().as_ref()]
        .is_null()
        {
            let rows = ["Yes, I trust this folder".into(), "No".into()];
            match terminal::menu::select("Do you trust the files in this folder?", &rows, false)? {
                terminal::menu::Select::Choose(i) => {
                    dispatch(&Action::Trust { revoke: i != 0 }, &home, &cwd, args)?
                }
                _ => return Ok(0),
            }
        }
        session::Session::create(&home, &cwd, c, context::trusted(&home, &cwd)?, interactive)?
    };
    if interactive && resumed {
        terminal::screen::replay(&session)?;
    }
    if interactive && !diagnostics::credentials_ready(&home, &session.config)? {
        let choices = [
            "Continue with ChatGPT",
            "Paste an OpenAI API key",
            "Paste an Anthropic API key",
            "Another service: OpenRouter, DeepSeek, Gemini…",
            "Continue with GitHub Copilot",
        ]
        .map(str::to_owned);
        if let terminal::menu::Select::Choose(i) =
            terminal::menu::select("Set up Freehand", &choices, false)?
        {
            let name = if i == 3 {
                let services = services::SERVICES
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                terminal::menu::value("Which service?", &services)?
            } else {
                Some(["chatgpt", "openai", "anthropic", "", "copilot"][i].into())
            };
            if let Some(name) = name {
                let login =
                    Args::try_parse_from(["freehand", "login", name.as_str(), "--default"])?;
                if let Some(action) = login.action.as_ref() {
                    dispatch(action, &home, &cwd, &login)?;
                }
                session.config = config(&home, args, true)?;
                session.save_config()?;
            }
        }
    }
    let allow_all = AtomicBool::new(args.allow_all_commands);
    let runner = agent::Run {
        editor: args.content_blocks,
        live: None,
        home: &home,
        allowed: &args.allow_command,
        allow_all: &allow_all,
        interactive,
        json: args.json,
    };
    hooks::event(&home, &session, "on_session_start", json!({}))?;
    runner.event(json!({"type":"session","schema":1,"id":session.id,"path":session.dir,"version":env!("CARGO_PKG_VERSION"),"resumed":resumed}));
    if interactive {
        eprintln!("Freehand • {} • /help for commands", session.config.model);
    }
    if interactive && !args.message.is_empty() {
        let initial = args.message.join(" ");
        terminal::screen::print_message(&initial, true);
        task = Some(initial);
    }
    let mut queued = std::collections::VecDeque::new();
    let mut editor = interactive
        .then(|| terminal::line_editor(&home, &session))
        .transpose()?;
    loop {
        let text = if let Some(s) = task.take().or_else(|| queued.pop_front()) {
            s
        } else {
            session.release_for_input()?;
            let Some(text) = terminal::input(
                editor.as_mut().context("missing terminal")?,
                &session,
                &home,
            )?
            else {
                break;
            };
            text
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if interactive {
            if matches!(text, "/quit" | "/exit") {
                break;
            }
            if let Err(e) = session.resume_operation() {
                eprintln!("{e:#}");
                continue;
            }
        }
        if interactive && let Some(command) = text.strip_prefix('!') {
            let (share, cmd) = match command.strip_prefix('!') {
                Some(c) => (false, c),
                None => (true, command),
            };
            if !cmd.trim().is_empty() {
                let result = shell::run(
                    cmd.trim(),
                    &session.cwd,
                    &session.dir,
                    session.config.bash_timeout_s,
                    session.config.tool_output_max_chars,
                    &session.config.shell_environment_policy,
                    None,
                )?;
                println!("{result}");
                if share {
                    let user = session
                        .config
                        .provider
                        .message(&format!("I ran: {cmd}\n{result}"), false);
                    history::append(&session.dir, std::slice::from_ref(&user))?;
                    session.items.push(user);
                    session.persist()?;
                }
            }
            continue;
        }
        let (cmd, arg) = text.split_once(' ').unwrap_or((text, ""));
        let skill;
        let text = match cmd {
            "/find" if interactive => {
                let mut words = arg.to_owned();
                if words.is_empty() {
                    eprint!("Search: ");
                    io::stderr().flush()?;
                    io::stdin().read_line(&mut words)?;
                }
                let q = words.trim().to_lowercase();
                if !q.is_empty() {
                    let rows: Vec<_> = history::read(&session.dir)?
                        .iter()
                        .map(history::text)
                        .filter(|t| t.to_lowercase().contains(&q))
                        .collect();
                    if let Some(v) = terminal::menu::value("Conversation search", &rows)? {
                        println!("{v}")
                    }
                }
                continue;
            }
            "/outputs" if interactive => {
                let rows: Vec<_> = history::read(&session.dir)?
                    .into_iter()
                    .filter(|i| {
                        i["role"] == "tool"
                            || i["type"] == "function_call_output"
                            || i["content"][0]["type"] == "tool_result"
                    })
                    .map(|i| {
                        i["output"]
                            .as_str()
                            .or(i["content"].as_str())
                            .or(i["content"][0]["content"].as_str())
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect();
                if let Some(v) = terminal::menu::value("Command output", &rows)? {
                    println!("{v}")
                }
                continue;
            }
            "/resume" if interactive => {
                let selected = if arg.is_empty() {
                    terminal::pick(&home, &session.cwd, false)?
                } else {
                    Some(session::find(&home, arg)?)
                };
                if let Some(e) = selected.filter(|e| e.id != session.id) {
                    session = session::Session::open(e)?;
                    allow_all.store(args.allow_all_commands, Ordering::Relaxed);
                    editor = Some(terminal::line_editor(&home, &session)?);
                    terminal::screen::replay(&session)?;
                }
                continue;
            }
            "/fork" | "/branch" if interactive => {
                let mut copy = session::Session::create(
                    &home,
                    &session.cwd,
                    session.config.clone(),
                    session.trusted,
                    true,
                )?;
                history::fork(&session.dir, &copy.dir)?;
                copy.items = session.items.clone();
                copy.meter = session.meter.clone();
                copy.persist()?;
                session = copy;
                allow_all.store(args.allow_all_commands, Ordering::Relaxed);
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
                meta["auto_title"] = false.into();
                settings::save(&p, &meta)?;
                continue;
            }
            "/effort" if interactive => {
                let choice = if arg.is_empty() {
                    terminal::menu::value(
                        "Reasoning effort",
                        &["none", "low", "medium", "high", "xhigh", "max"].map(str::to_owned),
                    )?
                } else {
                    Some(arg.into())
                };
                let Some(arg) = choice.as_deref() else {
                    continue;
                };
                if matches!(arg, "none" | "low" | "medium" | "high" | "xhigh" | "max") {
                    session.config.reasoning_effort = Some(arg.into());
                    session.save_config()?;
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
                let options = if cmd == "/theme" {
                    Some(vec!["auto", "dark", "light"])
                } else if cmd == "/thinking" {
                    Some(vec!["titles", "full", "off"])
                } else {
                    None
                };
                let choice = if arg.is_empty()
                    && let Some(opts) = options
                {
                    terminal::menu::value(
                        cmd,
                        &opts.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                    )?
                } else {
                    Some(arg.into())
                };
                let Some(arg) = choice.as_deref() else {
                    continue;
                };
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
            "/rewind" if interactive => {
                let choices = snapshots::choices(&session)?;
                let labels = choices
                    .iter()
                    .map(|(_, label)| label.clone())
                    .collect::<Vec<_>>();
                if let terminal::menu::Select::Choose(i) =
                    terminal::menu::select("Rewind to before a message", &labels, false)?
                {
                    let modes = [
                        "Restore files and conversation",
                        "Restore conversation",
                        "Restore files",
                    ]
                    .map(str::to_owned);
                    if let terminal::menu::Select::Choose(m) =
                        terminal::menu::select("Restore", &modes, false)?
                    {
                        match terminal::reviewed_restore(
                            &mut session,
                            Some(&choices[i].0),
                            m != 1,
                            m != 2,
                        ) {
                            Ok(n) => println!("Rewound, {n} files restored."),
                            Err(e) => eprintln!("{e:#}"),
                        }
                    }
                }
                continue;
            }
            "/undo" if interactive => {
                if let Some(backup) = session.overwritten.as_ref() {
                    let title = format!(
                        "Put back your changes to {} that the rewind replaced?",
                        backup.names()
                    );
                    let rows = [
                        "No, undo the last turn instead".into(),
                        "Yes, put them back".into(),
                    ];
                    if matches!(
                        terminal::menu::select(&title, &rows, false)?,
                        terminal::menu::Select::Choose(1)
                    ) {
                        match snapshots::put_back(&mut session) {
                            Ok(n) => eprintln!("Put back {n} file(s)."),
                            Err(e) => eprintln!("{e:#}"),
                        }
                        continue;
                    }
                    session.overwritten = None;
                }
                match snapshots::diff(&session, "") {
                    Err(_) => eprintln!("Nothing to undo in this session."),
                    Ok(changes) => {
                        if !changes.is_empty() {
                            println!("{changes}");
                            let options =
                                ["No, keep them".into(), "Yes, restore these files".into()];
                            if !matches!(
                                terminal::menu::select("Undo these changes?", &options, false)?,
                                terminal::menu::Select::Choose(1)
                            ) {
                                eprintln!("Kept.");
                                continue;
                            }
                        }
                        match terminal::reviewed_restore(&mut session, None, true, false) {
                            Ok(n) => {
                                if n > 0 {
                                    let note = session.config.provider.message(
                                        &format!(
                                            "[harness] the user undid file changes: {}",
                                            changes.lines().collect::<Vec<_>>().join(", ")
                                        ),
                                        true,
                                    );
                                    session.items.push(note);
                                    session.persist()?;
                                }
                                println!("Restored {n} paths.")
                            }
                            Err(e) => eprintln!("{e:#}"),
                        }
                    }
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
                let groups: Vec<(String, Value)> =
                    serde_json::from_str(include_str!("../assets/command-help.json"))?;
                for (group, rows) in groups {
                    println!("{group}");
                    if let Some(rows) = rows.as_object() {
                        for (cmd, desc) in rows {
                            println!("  {cmd:<12} {}", desc.as_str().unwrap_or(""));
                        }
                    }
                }
                println!("Keys  ? opens keyboard shortcuts");
                continue;
            }
            "/status" | "/usage" if interactive => {
                let m = &session.meter;
                let c = &session.config;
                if cmd == "/status" {
                    println!(
                        "Model        {} · {} · {}",
                        c.model,
                        c.reasoning_effort.as_deref().unwrap_or("default"),
                        serde_json::to_value(c.provider)?.as_str().unwrap_or("")
                    );
                    println!("Account      {}", c.auth);
                    println!(
                        "Credentials  {}",
                        if diagnostics::credentials_ready(&home, c)? {
                            "configured"
                        } else {
                            "none: /login"
                        }
                    );
                    println!(
                        "Context      {} tokens{}",
                        presentation::number(m.last_context_tokens),
                        c.context_window
                            .map(|v| format!(" of {}", presentation::number(v)))
                            .unwrap_or_default()
                    );
                    println!(
                        "This session model calls {} · tool calls {} · context edits {}",
                        m.model_calls, m.tool_calls, m.transcript_edits
                    );
                    println!(
                        "Session      {}\nWorkdir      {}",
                        session.dir.display(),
                        session.cwd.display()
                    );
                    println!(
                        "Skills       {}",
                        context::skills(&home, &session.cwd, session.trusted)?.len()
                    );
                    let global = settings::optional(&home.join("config.json"))?;
                    println!(
                        "MCP          {}",
                        global["mcp_servers"]
                            .as_object()
                            .map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))
                            .filter(|s| !s.is_empty())
                            .unwrap_or("none".into())
                    );
                }
                println!("Usage        {}", m.status_line(c.context_window));
                continue;
            }
            "/context" if interactive => {
                if let Err(e) = terminal::edit(&session.dir.join("transcript.json")) {
                    eprintln!("{e:#}")
                }
                continue;
            }
            "/model" if interactive => {
                let choice = if arg.is_empty() {
                    let mut models = provider::models(&home, &session.config).unwrap_or_default();
                    if models.is_empty() {
                        models.push(session.config.model.clone());
                    }
                    terminal::menu::value("Select a model", &models)?
                } else {
                    Some(arg.into())
                };
                if let Some(model) = choice {
                    routing::switch(&mut session, &model)?;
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
                session = session::Session::create(
                    &home,
                    &session.cwd,
                    session.config.clone(),
                    session.trusted,
                    true,
                )?;
                allow_all.store(args.allow_all_commands, Ordering::Relaxed);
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
        if interactive {
            content = terminal::paste::attachments(&session, text)?;
        }
        let began = std::time::Instant::now();
        let snapshot = if interactive || args.content_blocks {
            match snapshots::start(&session, text) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("Undo unavailable for this turn: {e:#}");
                    None
                }
            }
        } else {
            None
        };
        let console = interactive
            .then(|| live::Console::start(&home))
            .transpose()?;
        let running = agent::Run {
            live: console.as_ref().map(|c| c.input.as_ref()),
            ..runner
        };
        let result = running.turn(&mut session, text, &content);
        let streamed = console
            .as_ref()
            .is_some_and(|c| c.input.streamed.load(Ordering::Acquire));
        if let Some(c) = &console {
            queued.extend(c.input.drain());
        }
        drop(console);
        if interactive && streamed {
            eprintln!();
        }

        hooks::event(
            &home,
            &session,
            "post_turn",
            json!({"status":if result.is_ok(){"done"}else{"error"},"summary":result.as_deref().unwrap_or("")}),
        )?;
        if let Some(p) = snapshot
            && let Err(e) = snapshots::finish(&session, &p)
        {
            eprintln!("Could not finish file checkpoint: {e:#}");
        }
        match result {
            Ok(answer) => {
                if interactive {
                    let elapsed = began.elapsed();
                    terminal::title::finish(&home, &session, text, &answer, elapsed)?;
                    // A client may resume the moment it sees the completion message.
                    if queued.is_empty() {
                        session.release_for_input()?;
                    }
                    eprintln!("Worked for {:.1}s", elapsed.as_secs_f64());
                }
                if args.json {
                    runner.event(json!({"type":"result","status":if resumed{"replied"}else{"done"},"summary":answer,"session":session.dir,"model":session.config.model,"usage":session.meter.usage()}));
                } else {
                    if !streamed {
                        println!("{answer}");
                    }
                }
            }
            Err(e) => {
                if let Some(stop) = e.downcast_ref::<agent::Stop>() {
                    if args.json {
                        runner.event(json!({"type":"result","status":stop.0,"summary":stop.1,"session":session.dir,"model":session.config.model,"usage":session.meter.usage()}));
                    } else {
                        println!("{}", stop.1);
                    }
                    if !interactive {
                        return Ok(if stop.0 == "stopped_usage_limit" {
                            1
                        } else {
                            0
                        });
                    }
                    continue;
                }
                let interrupted = shell::INTERRUPTED.swap(false, Ordering::Relaxed);
                runner.event(json!({"type":"result","status":"error","summary":format!("{e:#}"),"session":session.dir,"model":session.config.model,"usage":session.meter.usage()}));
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
    drop(editor);
    if interactive {
        println!("Session saved · freehand --resume {}", session.id);
    }
    Ok(0)
}
fn main() -> ExitCode {
    let args = Args::parse();
    if let Err(e) = ctrlc::set_handler(|| {
        if shell::IN_COMMAND.load(Ordering::SeqCst) {
            shell::INTERRUPTED.store(true, Ordering::SeqCst)
        } else {
            terminal::screen::restore();
            std::process::exit(130)
        }
    }) {
        eprintln!("{e}");
        return ExitCode::FAILURE;
    }
    match run(&args) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            if let Some(exit) = e.downcast_ref::<CommandExit>() {
                if !exit.1.is_empty() {
                    eprintln!("{}", exit.1)
                }
                return ExitCode::from(exit.0);
            }
            if args.json {
                let status = if args.content_blocks && e.downcast_ref::<settings::Busy>().is_some()
                {
                    "not_sent"
                } else {
                    "error"
                };
                println!(
                    "{}",
                    json!({"type":"result","status":status,"summary":format!("{e:#}")})
                );
            }
            eprintln!("{e:#}");
            ExitCode::from(2)
        }
    }
}

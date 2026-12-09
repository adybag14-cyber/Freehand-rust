use crate::{
    context,
    session::{self, Session},
    settings,
};
use anyhow::{Context, Result, bail, ensure};
use reedline::{
    ColumnarMenu, DefaultCompleter, DefaultPrompt, DefaultPromptSegment, EditCommand, Emacs,
    FileBackedHistory, KeyCode, KeyModifiers, MenuBuilder, MouseClickMode, Reedline, ReedlineEvent,
    ReedlineMenu, Signal, Vi, default_emacs_keybindings,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

mod completion;
pub mod menu;
pub mod paste;
mod prompt;
pub mod screen;
pub mod title;
pub const COMMANDS: &str = "/help /quit /exit /status /usage /model /effort /thinking /theme /resume /new /clear /rename /context /skills /mcp /undo /rewind /diff /copy /fork /branch /export /vim /mouse /login /logout /init /review";
fn dirs(home: &Path, cwd: &Path, trusted: bool) -> Vec<PathBuf> {
    let mut d = vec![home.join("commands")];
    if trusted {
        for p in [context::root(cwd), cwd] {
            let c = p.join(".freehand/commands");
            if !d.contains(&c) {
                d.push(c)
            }
        }
    }
    d
}
pub fn expand(home: &Path, s: &Session, cmd: &str, args: &str) -> Result<Option<String>> {
    let name = cmd.trim_start_matches('/').to_ascii_lowercase();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Ok(None);
    }
    let builtin: Value = serde_json::from_str(include_str!("../assets/commands.json"))?;
    let mut body = builtin[&name][1].as_str().map(str::to_owned);
    if let Some(skill) = context::skills(home, &s.cwd, s.trusted)?.get(&name) {
        body = Some(format!(
            "Use the {name} skill: read {} first and follow it.\n\n$ARGUMENTS",
            crate::shell::display_path(&skill.path)
        ));
    }
    for d in dirs(home, &s.cwd, s.trusted) {
        let p = d.join(format!("{name}.md"));
        if p.is_file() {
            let text = fs::read_to_string(p)?;
            let mut lines = text.lines();
            body = Some(if lines.next().is_some_and(|x| x.trim() == "---") {
                if let Some(i) = lines.position(|l| l.trim() == "---") {
                    text.lines().skip(i + 2).collect::<Vec<_>>().join("\n")
                } else {
                    text
                }
            } else {
                text
            });
        }
    }
    Ok(body
        .map(|s| {
            if s.contains("$ARGUMENTS") {
                s.replace("$ARGUMENTS", args)
            } else {
                format!("{s}\n\n{args}")
            }
        })
        .map(|s| s.trim().into()))
}
fn editor_program(path: &Path) -> Command {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| {
            if cfg!(windows) {
                "notepad.exe".into()
            } else {
                "vi".into()
            }
        });
    let words = shell_words::split(&editor).unwrap_or_else(|_| vec![editor.clone()]);
    let mut cmd = if Path::new(&editor).is_file() {
        Command::new(editor)
    } else {
        let mut cmd = Command::new(words.first().map(String::as_str).unwrap_or("vi"));
        cmd.args(&words[1..]);
        cmd
    };
    cmd.arg(path);
    cmd
}
pub fn edit(path: &Path) -> Result<()> {
    ensure!(editor_program(path).status()?.success(), "editor failed");
    Ok(())
}
pub fn option(home: &Path, key: &str, v: Value) -> Result<()> {
    let _guard = settings::lock(home, "config.lock", true)?;
    let path = home.join("config.json");
    let mut opts = settings::optional(&path)?;
    opts[key] = v;
    settings::save(&path, &opts)
}
pub fn line_editor(home: &Path, s: &Session) -> Result<Reedline> {
    let cfg = settings::optional(&home.join("config.json"))?;
    let mut words: Vec<String> = COMMANDS.split_whitespace().map(str::to_owned).collect();
    words.extend(
        context::skills(home, &s.cwd, s.trusted)?
            .into_keys()
            .map(|n| format!("/{n}")),
    );
    for d in dirs(home, &s.cwd, s.trusted) {
        if d.is_dir() {
            for e in fs::read_dir(d)? {
                let p = e?.path();
                if p.extension().is_some_and(|x| x == "md")
                    && let Some(n) = p.file_stem()
                {
                    words.push(format!("/{}", n.to_string_lossy()))
                }
            }
        }
    }
    let history = FileBackedHistory::with_file(2000, home.join("history"))?;
    let mut keys = default_emacs_keybindings();
    for (modifier, key, command) in [
        (KeyModifiers::ALT, 'p', "/model"),
        (KeyModifiers::CONTROL, 'f', "/find"),
        (KeyModifiers::CONTROL, 'o', "/outputs"),
    ] {
        keys.add_binding(
            modifier,
            KeyCode::Char(key),
            ReedlineEvent::ExecuteHostCommand(command.into()),
        );
    }
    keys.add_binding(
        KeyModifiers::NONE,
        KeyCode::Tab,
        ReedlineEvent::UntilFound(vec![
            ReedlineEvent::Menu("commands".into()),
            ReedlineEvent::MenuNext,
        ]),
    );
    keys.add_binding(
        KeyModifiers::ALT,
        KeyCode::Enter,
        ReedlineEvent::Edit(vec![EditCommand::InsertNewline]),
    );
    keys.add_binding(
        KeyModifiers::CONTROL,
        KeyCode::Char('g'),
        ReedlineEvent::OpenEditor,
    );
    let tmp = s.dir.join("draft.txt");
    let mode: Box<dyn reedline::EditMode> = if cfg["editor_mode"] == "vim" {
        Box::new(Vi::default())
    } else {
        Box::new(Emacs::new(keys))
    };
    let editor = Reedline::create()
        .with_history(Box::new(history))
        .with_completer(Box::new(completion::Names {
            commands: DefaultCompleter::new_with_wordlen(words, 1),
            cwd: s.cwd.clone(),
        }))
        .with_menu(ReedlineMenu::EngineCompleter(Box::new(
            ColumnarMenu::default().with_name("commands"),
        )))
        .with_buffer_editor(editor_program(&tmp), tmp)
        .with_edit_mode(Box::new(paste::Keys {
            inner: mode,
            last_escape: None,
            session: s.dir.clone(),
        }))
        .with_mouse_click(if cfg["mouse"] == false {
            MouseClickMode::Disabled
        } else {
            MouseClickMode::Enabled
        })
        .use_bracketed_paste(true);
    Ok(editor)
}
pub fn input(editor: &mut Reedline, s: &Session, home: &Path) -> Result<Option<String>> {
    let prompt = DefaultPrompt::new(
        DefaultPromptSegment::Basic(format!("{} · Ask anything", s.config.model)),
        DefaultPromptSegment::Basic(s.meter.line()),
    );
    let cfg = settings::optional(&home.join("config.json"))?;
    let light = match cfg["theme"].as_str() {
        Some("light") => true,
        Some("dark") => false,
        _ => std::env::var("COLORFGBG")
            .ok()
            .and_then(|s| s.split(';').next_back()?.parse::<u8>().ok())
            .is_some_and(|bg| bg >= 7 && bg != 8),
    };
    let prompt = prompt::Palette {
        base: prompt,
        light,
    };
    loop {
        match editor.read_line(&prompt)? {
            Signal::HostCommand(cmd) if cmd == "/?key" => {
                if editor.current_buffer_contents().is_empty() {
                    if screen::shortcuts()? {
                        return Ok(None);
                    }
                    screen::replay(s)?;
                } else {
                    editor.run_edit_commands(&[EditCommand::InsertChar('?')]);
                }
            }
            Signal::Success(text) | Signal::HostCommand(text) => return Ok(Some(text)),
            Signal::CtrlD => return Ok(None),
            _ => return Ok(Some(String::new())),
        }
    }
}
pub fn pick(home: &Path, cwd: &Path, all: bool) -> Result<Option<session::Entry>> {
    let mut all = all;
    loop {
        let entries: Vec<_> = session::entries(home)?
            .into_iter()
            .filter(|e| all || e.cwd == cwd)
            .collect();
        let mut labels = Vec::new();
        for e in &entries {
            let meta = settings::read(&e.dir.join("session.json"))?;
            labels.push(format!(
                "{}  {}  {}",
                e.id,
                meta["title"].as_str().unwrap_or(""),
                e.cwd.display()
            ));
        }
        match menu::select("Resume a session", &labels, true)? {
            menu::Select::Choose(i) => return Ok(entries.into_iter().nth(i)),
            menu::Select::All => all = !all,
            menu::Select::Cancel => return Ok(None),
            menu::Select::Rename(i) => {
                eprint!("New title: ");
                io::stderr().flush()?;
                let mut title = String::new();
                io::stdin().read_line(&mut title)?;
                if !title.trim().is_empty() {
                    let p = entries[i].dir.join("session.json");
                    let mut m = settings::read(&p)?;
                    m["title"] = title.trim().into();
                    settings::save(&p, &m)?;
                }
            }
            menu::Select::Delete(i) => {
                let entry = &entries[i];
                if crate::confirm(&format!("Move {} to the local trash?", entry.id))? {
                    let guard = settings::lock(&entry.dir, "session.lock", false);
                    if let Ok(_guard) = guard {
                        let trash = home.join("trash");
                        fs::create_dir_all(&trash)?;
                        settings::write(&entry.dir.join(".trashed-at"), b"")?;
                        fs::rename(&entry.dir, trash.join(&entry.id))?;
                    } else {
                        eprintln!("This session is open.");
                    }
                }
            }
        }
    }
}
pub fn copy(s: &Session, arg: &str) -> Result<()> {
    let history = crate::history::read(&s.dir)?;
    let replies: Vec<_> = history
        .iter()
        .filter(|it| it["role"] == "assistant")
        .filter_map(|it| {
            let v = &it["content"];
            let text = if let Some(t) = v.as_str() {
                t.into()
            } else {
                v.as_array()?
                    .iter()
                    .filter_map(|x| x["text"].as_str())
                    .collect::<String>()
            };
            (!text.trim().is_empty()).then_some(text)
        })
        .collect();
    let n = match arg {
        "" | "code" => 1,
        _ => arg.parse::<usize>()?,
    };
    ensure!(n > 0 && n <= replies.len(), "no matching reply");
    let mut txt = replies[replies.len() - n].clone();
    if arg == "code" {
        let (_, body) = txt
            .split_once("\u{60}\u{60}\u{60}")
            .context("no fenced code block")?;
        let (_, body) = body.split_once('\n').context("no fenced code block")?;
        txt = body
            .split("\u{60}\u{60}\u{60}")
            .next()
            .unwrap_or(body)
            .into()
    }
    arboard::Clipboard::new()?.set_text(txt)?;
    Ok(())
}
pub fn display_setting(home: &Path, cmd: &str, arg: &str) -> Result<()> {
    let cfg = settings::optional(&home.join("config.json"))?;
    match cmd {
        "/vim" => option(
            home,
            "editor_mode",
            json!(if cfg["editor_mode"] == "vim" {
                "emacs"
            } else {
                "vim"
            }),
        ),
        "/mouse" => option(home, "mouse", json!(cfg["mouse"] == false)),
        "/theme" if matches!(arg, "dark" | "light" | "auto") => option(home, "theme", json!(arg)),
        "/thinking" if matches!(arg, "off" | "titles" | "full") => {
            option(home, "show_thinking", json!(arg))
        }
        "/theme" => bail!("use /theme dark, light or auto"),
        _ => bail!("use /thinking off, titles or full"),
    }
}

pub fn reviewed_restore(
    s: &mut Session,
    p: Option<&Path>,
    files: bool,
    history: bool,
) -> Result<usize> {
    let result = match p {
        Some(p) => crate::snapshots::rewind(s, p, files, history),
        None => crate::snapshots::undo(s),
    };
    if let Err(error) = &result
        && error.is::<crate::snapshots::Conflict>()
    {
        eprintln!("{error}");
        let rows = ["No, keep my changes".into(), "Yes, overwrite them".into()];
        if matches!(
            menu::select("Overwrite those changes too?", &rows, false)?,
            menu::Select::Choose(1)
        ) {
            return crate::snapshots::overwrite(s, p, files, history);
        }
    }
    result
}

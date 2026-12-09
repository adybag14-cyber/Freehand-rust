use crate::{settings, shell};
use anyhow::Result;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub fn root(cwd: &Path) -> &Path {
    cwd.ancestors()
        .find(|p| p.join(".git").exists())
        .unwrap_or(cwd)
}
pub fn trusted(home: &Path, cwd: &Path) -> Result<bool> {
    Ok(settings::optional(&home.join("config.json"))?["projects"]
        [root(cwd).to_string_lossy().as_ref()]
        == "trusted")
}
fn prefix(path: &Path, max: u64) -> Result<String> {
    let mut data = Vec::new();
    fs::File::open(path)?.take(max).read_to_end(&mut data)?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}
pub struct Skill {
    pub description: String,
    pub path: PathBuf,
    pub visible: bool,
}
fn metadata(text: &str) -> HashMap<String, String> {
    let mut lines = text.lines();
    let mut map = HashMap::<String, String>::new();
    if lines.next().map(str::trim) != Some("---") {
        return map;
    }
    let mut last = String::new();
    for line in lines.take_while(|l| l.trim() != "---") {
        if line.starts_with([' ', '\t']) {
            if let Some(s) = map.get_mut(&last) {
                s.push(' ');
                s.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            last = k.trim().into();
            map.insert(
                last.clone(),
                v.trim().trim_matches(['\'', '"', '>', '|']).to_owned(),
            );
        }
    }
    map
}
pub fn skill_dirs(home: &Path, cwd: &Path, project: bool) -> Vec<PathBuf> {
    let mut dirs = vec![home.join("skills")];
    if project {
        for p in [root(cwd), cwd] {
            for d in [".agents/skills", ".freehand/skills"] {
                let dir = p.join(d);
                if !dirs.contains(&dir) {
                    dirs.push(dir)
                }
            }
        }
    }
    dirs
}
pub fn skills(home: &Path, cwd: &Path, project: bool) -> Result<BTreeMap<String, Skill>> {
    let dirs = skill_dirs(home, cwd, project);
    let mut result = BTreeMap::new();
    for dir in dirs {
        if dir.is_dir() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path().join("SKILL.md");
                if !path.is_file() {
                    continue;
                }
                let meta = metadata(&prefix(&path, 8000)?);
                let name = meta.get("name").cloned().unwrap_or_else(|| {
                    path.parent()
                        .unwrap()
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                });
                result.insert(
                    name,
                    Skill {
                        description: meta.get("description").cloned().unwrap_or_default(),
                        path,
                        visible: !matches!(
                            meta.get("disable-model-invocation")
                                .map(|s| s.trim().to_lowercase())
                                .as_deref(),
                            Some("true" | "yes" | "1")
                        ),
                    },
                );
            }
        }
    }
    Ok(result)
}
pub fn initial(home: &Path, cwd: &Path, project: bool) -> Result<String> {
    let system = match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        s => s,
    };
    let release = if cfg!(target_os = "macos") {
        crate::diagnostics::command_text("sw_vers", &["-productVersion"])
    } else {
        crate::diagnostics::command_text("uname", &["-r"])
    };
    let machine = crate::diagnostics::command_text("uname", &["-m"])
        .unwrap_or_else(|| std::env::consts::ARCH.into());
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "bash".into()
            } else {
                "sh".into()
            }
        });
    let os = release
        .map(|v| format!("{system} {v}"))
        .unwrap_or_else(|| system.into());
    let mut s = format!(
        "<context>\n<environment>\ncwd: {}\nos: {os} ({machine})\nshell: {shell} (commands run in bash -lc)\ndate: {}",
        shell::display_path(cwd),
        chrono::Local::now().format("%Y-%m-%d")
    );
    if root(cwd).join(".git").exists() {
        s.push_str(&format!(
            "\ngit repository: {}",
            shell::display_path(root(cwd))
        ));
    }
    s.push_str("\n</environment>\n");
    let mut files = vec![("user_instructions", home.join("AGENTS.md"))];
    if project {
        let mut ancestors = cwd
            .ancestors()
            .take_while(|p| p.starts_with(root(cwd)))
            .collect::<Vec<_>>();
        ancestors.reverse();
        for p in ancestors {
            if let Some(f) = ["AGENTS.md", "CLAUDE.md"]
                .iter()
                .map(|n| p.join(n))
                .find(|p| p.is_file())
            {
                files.push(("project_instructions", f));
            }
        }
    }
    for (tag, p) in files {
        if p.is_file() {
            s.push_str(&format!(
                "<{tag} path=\"{}\">\n{}\n</{tag}>\n",
                shell::display_path(&p),
                prefix(&p, 40000)?.trim()
            ));
        }
    }
    let list: Vec<_> = skills(home, cwd, project)?
        .into_iter()
        .filter(|(_, s)| s.visible)
        .map(|(n, s)| {
            format!(
                "- {n}: {} ({})",
                s.description,
                shell::display_path(&s.path)
            )
        })
        .collect();
    if !list.is_empty() {
        s.push_str(&format!("<skills>\nInstructions the person keeps for particular kinds of task, one file each. Read a file when your task matches its description.\n{}\n</skills>\n", list.join("\n")));
    }
    if let Some(note) = mcp_note(home)? {
        s.push_str(&note);
        s.push('\n');
    }
    s.push_str("</context>\n\n");
    Ok(s)
}

pub fn mcp_note(home: &Path) -> Result<Option<String>> {
    let cfg = settings::optional(&home.join("config.json"))?;
    let mut names = crate::mcp::scoped::names();
    if let Some(servers) = cfg["mcp_servers"].as_object() {
        names.extend(servers.keys().cloned());
    }
    if names.is_empty() {
        return Ok(None);
    }
    names.sort();
    names.dedup();
    let path = crate::shell::display_path(&std::env::current_exe()?);
    let cmd = format!("{} mcp", shell_words::quote(&path));
    Ok(Some(format!(
        "<mcp_servers>\nMCP servers the person has set up, reached from bash: `{cmd} tools <server>` lists a server's tools, `{cmd} tools <server> <tool>` shows one with its input schema, and `{cmd} call <server> <tool> '<JSON arguments>'` calls it.\n- {}\n</mcp_servers>",
        names.join("\n- ")
    )))
}

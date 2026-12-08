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
pub fn skills(home: &Path, cwd: &Path, project: bool) -> Result<BTreeMap<String, Skill>> {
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
    let mut s = format!(
        "<context>\n<environment>\ncwd: {}\nos: {} ({})\nshell: bash -lc\n</environment>\n",
        shell::display_path(cwd),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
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
        s.push_str(&format!("<skills>\n{}\n</skills>\n", list.join("\n")));
    }
    let cfg = settings::optional(&home.join("config.json"))?;
    let mut names = crate::mcp::scoped::names();
    if let Some(servers) = cfg["mcp_servers"].as_object() {
        names.extend(servers.keys().cloned());
    }
    if !names.is_empty() {
        names.sort();
        names.dedup();
        let names = names.join(", ");
        let cmd = crate::shell::display_path(&std::env::current_exe()?);
        let cmd = shell_words::quote(&cmd);
        s.push_str(&format!("<mcp_servers>Available servers: {names}. Use {cmd} mcp tools NAME to list tools, then {cmd} mcp call NAME TOOL 'JSON arguments'.</mcp_servers>\n"));
    }
    s.push_str("</context>\n\n");
    Ok(s)
}

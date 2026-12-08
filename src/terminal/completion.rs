use reedline::{Completer, DefaultCompleter, Span, Suggestion};
use std::path::PathBuf;
pub struct Names {
    pub commands: DefaultCompleter,
    pub cwd: PathBuf,
}
impl Completer for Names {
    fn complete(&mut self, line: &str, pos: usize) -> Vec<Suggestion> {
        let before = &line[..pos];
        let start = before
            .rfind(char::is_whitespace)
            .map(|n| n + before[n..].chars().next().unwrap().len_utf8())
            .unwrap_or(0);
        let Some(query) = before[start..].strip_prefix('@') else {
            return self.commands.complete(line, pos);
        };
        let q = query.to_lowercase();
        let mut matches = vec![];
        for e in ignore::WalkBuilder::new(&self.cwd)
            .require_git(false)
            .filter_entry(|e| {
                !matches!(
                    e.file_name().to_str(),
                    Some(".git" | "target" | "node_modules" | ".venv")
                )
            })
            .build()
            .flatten()
        {
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Ok(path) = e.path().strip_prefix(&self.cwd) else {
                continue;
            };
            let n = path.to_string_lossy().replace('\\', "/");
            if n.to_lowercase().contains(&q) {
                matches.push(Suggestion {
                    value: format!("@{n}"),
                    span: Span::new(start, pos),
                    append_whitespace: true,
                    ..Default::default()
                });
                if matches.len() >= 100 {
                    break;
                }
            }
        }
        matches.sort_by(|a, b| a.value.cmp(&b.value));
        matches
    }
}

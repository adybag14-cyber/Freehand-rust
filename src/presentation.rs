use crate::{history, session, settings};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
};

pub fn user_text(s: &str) -> &str {
    s.strip_prefix("<context>")
        .map(|v| v.split_once("</context>").map_or("", |(_, rest)| rest))
        .unwrap_or(s)
        .trim()
}
pub fn title(dir: &Path) -> Result<String> {
    let info = settings::read(&dir.join("session.json"))?;
    if let Some(t) = info["title"].as_str().filter(|s| !s.is_empty()) {
        return Ok(t.into());
    }
    let path = dir.join("transcript.json");
    if path.is_file() {
        for row in session::items(settings::read(&path)?)? {
            if row["role"] == "user" {
                let s = history::text(&row);
                let t = user_text(&s);
                if !t.is_empty() && !t.starts_with("[harness]") {
                    return Ok(t.lines().next().unwrap_or("").chars().take(100).collect());
                }
            }
        }
    }
    Ok(String::new())
}
pub fn number(n: u64) -> String {
    let s = n.to_string();
    let mut result = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            result.push(',')
        }
        result.push(c)
    }
    result
}
// Older Microsoft sessions keep replayable history in the journal even after the
// model has compacted its editable transcript. Convert only human-visible entries.
pub fn journal(dir: &Path) -> Result<Option<Vec<Value>>> {
    let p = dir.join("log/journal.jsonl");
    if !p.is_file() {
        return Ok(None);
    }
    let mut out = Vec::new();
    let mut users = Vec::new();
    let mut pending = None;
    let mut seq = 0u64;
    for line in BufReader::new(fs::File::open(p)?).lines() {
        let Ok(e) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        let text = e["text"].as_str().unwrap_or("");
        match e["kind"].as_str() {
            Some("user") => {
                if e["queued"] != true && e["context_only"] != true {
                    users.push(out.len())
                }
                out.push(json!({"role":"user","content":user_text(text),"queued":e["queued"],"shared":e["context_only"]}));
                pending = None;
            }
            Some("assistant") => {
                if !text.is_empty() {
                    out.push(json!({"role":"assistant","content":text}));
                }
                pending = None;
            }
            Some("tool_call") => {
                seq += 1;
                let id = format!("journal-{seq}");
                out.push(json!({"type":"function_call","call_id":id,"name":e["tool"],"arguments":e["args"]}));
                let command = if let Some(raw) = e["args"].as_str() {
                    serde_json::from_str::<Value>(raw).unwrap_or_default()["command"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned()
                } else {
                    e["args"]["command"].as_str().unwrap_or("").to_owned()
                };
                pending = Some((id, command));
            }
            Some("tool_result") => {
                if let Some((id, command)) = pending.take() {
                    let log = e["output"].as_str().map(Path::new);
                    let output = log
                        .and_then(|p| {
                            let p = if p.is_absolute() {
                                p.to_owned()
                            } else {
                                dir.join(p)
                            };
                            let file = p.canonicalize().ok()?;
                            let logs = dir.join("log").canonicalize().ok()?;
                            if !file.starts_with(logs) || !file.is_file() {
                                return None;
                            }
                            fs::read_to_string(file).ok()
                        })
                        .unwrap_or_default();
                    let output = output
                        .strip_prefix(&format!("$ {command}\n"))
                        .unwrap_or(&output);
                    let code = e["exit_code"].as_i64().unwrap_or(-1);
                    let duration = e["duration_s"].as_f64().unwrap_or(0.);
                    out.push(json!({"type":"function_call_output","call_id":id,"output":format!("{}{}[exit {code}, {duration:.1}s]",output.trim_end_matches('\n'),if output.trim().is_empty(){""}else{"\n"})}));
                }
            }
            Some("rewind") => {
                if let Some(n) = e["users"].as_u64().map(|n| n as usize) {
                    if let Some(i) = users.get(n) {
                        out.truncate(*i);
                        users.truncate(n);
                    }
                    pending = None;
                }
            }
            Some("interrupt") => {
                out.push(json!({"type":"interrupt"}));
                pending = None;
            }
            _ => {}
        }
    }
    Ok(Some(out))
}
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
pub(crate) fn visit_history(
    dir: &Path,
    include_initial: bool,
    mut show: impl FnMut(&str, &str, bool),
) -> Result<()> {
    let mut first = true;
    let mut calls = std::collections::HashMap::<String, String>::new();
    for row in history::read(dir)? {
        let log_call =
            |calls: &mut std::collections::HashMap<String, String>, id: &Value, args: &Value| {
                let raw = args
                    .as_str()
                    .and_then(|v| serde_json::from_str(v).ok())
                    .unwrap_or_else(|| args.clone());
                calls.insert(
                    id.as_str().unwrap_or("").to_owned(),
                    raw["command"].as_str().unwrap_or("").into(),
                );
            };
        let log_result =
            |calls: &mut std::collections::HashMap<String, String>, id: &Value, output: &Value| {
                let cmd = calls.remove(id.as_str().unwrap_or("")).unwrap_or_default();
                format!("$ {cmd}\n{}", output.as_str().unwrap_or("").trim_end())
            };
        if row["type"] == "function_call" {
            log_call(&mut calls, &row["call_id"], &row["arguments"]);
            continue;
        }
        if row["type"] == "function_call_output" {
            show(
                "Bash",
                &log_result(&mut calls, &row["call_id"], &row["output"]),
                true,
            );
            continue;
        }
        if row["role"] == "tool" {
            show(
                "Bash",
                &log_result(&mut calls, &row["tool_call_id"], &row["content"]),
                true,
            );
            continue;
        }
        let text = history::text(&row);
        if row["role"] == "user" && !text.starts_with("[harness]") {
            // In a fresh -p run Microsoft stores the initial task in task.md and
            // uses it as the title. Later human messages are journal entries.
            if !(!include_initial
                && first
                && dir.join("task.md").is_file()
                && text.starts_with("<context>"))
            {
                show(
                    if row["queued"] == true {
                        "You (queued while the model worked)"
                    } else if row["shared"] == true {
                        "You (shared)"
                    } else {
                        "You"
                    },
                    user_text(&text),
                    false,
                );
            }
            first = false;
        } else if row["role"] == "assistant" {
            show("Model", &text, false);
        }
        for call in row["tool_calls"].as_array().into_iter().flatten() {
            log_call(&mut calls, &call["id"], &call["function"]["arguments"]);
        }
        for b in row["content"].as_array().into_iter().flatten() {
            match b["type"].as_str() {
                Some("tool_use") => log_call(&mut calls, &b["id"], &b["input"]),
                Some("tool_result") => show(
                    "Bash",
                    &log_result(&mut calls, &b["tool_use_id"], &b["content"]),
                    true,
                ),
                _ => {}
            }
        }
    }
    Ok(())
}

pub fn export(home: &Path, id: &str, html: bool) -> Result<String> {
    let e = session::find(home, id)?;
    let meta = settings::optional(&e.dir.join(".state/meta.json"))?;
    let info = settings::read(&e.dir.join("session.json"))?;
    let cfg = settings::read(&e.dir.join("config.json"))?;
    let mut title = title(&e.dir)?;
    if title.is_empty() {
        title = e.id.clone()
    }
    let sub = format!(
        "Freehand session \u{60}{}\u{60} · {} · {} {} · started {}",
        e.id,
        e.cwd.display(),
        cfg["provider"].as_str().unwrap_or("openai-responses"),
        cfg["model"].as_str().unwrap_or(""),
        info["created"].as_str().unwrap_or("None")
    );
    let mut md = format!("# {title}\n\n{sub}\n\n");
    let mut web = html_header(&title, &e, &info, &cfg, &meta);
    let show = |label: &str, text: &str, code: bool| {
        if text.is_empty() {
            return;
        }
        if code {
            md.push_str(&format!(
                "\u{60}\u{60}\u{60}\u{60}console\n{text}\n\u{60}\u{60}\u{60}\u{60}\n\n"
            ));
        } else {
            md.push_str(&format!("## {label}\n\n{text}\n\n"));
        }
        if label == "Model" {
            web.push_str(&format!(
                "<div class=\"entry reply\">{}</div>",
                markdown_html(text)
            ));
        } else if code {
            let (cmd, output) = text.split_once('\n').unwrap_or((text, ""));
            let (body, tail) = output.rsplit_once('\n').unwrap_or(("", output));
            let status = tail.trim_matches(['[', ']']).replace(", ", " · ");
            web.push_str(&format!("<div class=\"entry\"><details class=\"tool {}\"><summary><span class=\"dot\">●</span><span class=\"name\">Bash</span><span class=\"arg\">{}</span><span class=\"side\">{}</span></summary><div class=\"body\"><pre class=\"out\"><code>{}</code></pre><pre class=\"out\">{}</pre></div></details></div>",if tail.starts_with("[exit 0,"){""}else{"bad"},esc(cmd.trim_start_matches("$ ")),esc(&status),esc(cmd),esc(body)));
        } else {
            web.push_str(&format!("<div class=\"entry\"><div class=\"label\">{}</div><div class=\"you\">{}</div></div>",esc(label),esc(text)));
        }
    };
    visit_history(&e.dir, false, show)?;
    if meta.as_object().is_some_and(|m| !m.is_empty()) {
        let n = |k: &str| meta[k].as_u64().unwrap_or_default();
        let input = n("input_tokens");
        let cached = if input == 0 {
            0.
        } else {
            100. * n("cached_tokens") as f64 / input as f64
        };
        let cost = meta["cost_usd"]
            .as_f64()
            .filter(|_| meta["cost_known"] != false)
            .map(|c| format!("\u{24}{c:.2} at API prices"))
            .unwrap_or_else(|| "cost unknown".into());
        let summary = format!(
            "{} model calls · {} tool calls · input {} tokens ({cached:.0}% cached) · output {} · {cost}",
            n("model_calls"),
            n("tool_calls"),
            number(input),
            number(n("output_tokens"))
        );
        md.push_str(&format!("---\n\n{summary}\n"));
    }
    web.push_str(&format!(
        "<footer>Exported from Freehand {} on {} · session {}</footer></main></body></html>\n",
        env!("CARGO_PKG_VERSION"),
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        esc(&e.id)
    ));
    Ok(if html { web } else { md })
}

fn markdown_html(text: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let events = Parser::new_ext(text, opts).map(|mut ev| {
        if let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = &mut ev
            && let Ok(url) = reqwest::Url::parse(dest_url)
            && !matches!(url.scheme(), "http" | "https" | "mailto")
        {
            *dest_url = "".into();
        }
        match ev {
            Event::Html(s) | Event::InlineHtml(s) => Event::Text(s),
            other => other,
        }
    });
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events);
    html
}
fn html_header(title: &str, e: &session::Entry, info: &Value, cfg: &Value, meta: &Value) -> String {
    let started = info["created"].as_str().unwrap_or("").replace('T', " ");
    let n = |k: &str| meta[k].as_u64().unwrap_or_default();
    let input = n("input_tokens");
    let mut head = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{} · Freehand</title><style>{}</style></head><body><main><header><h1>{}</h1><div class=\"meta\">{} · {} · {} · started {}</div></header><div class=\"stats\">",
        esc(title),
        include_str!("../assets/export.css"),
        esc(title),
        esc(cfg["model"].as_str().unwrap_or("")),
        esc(cfg["reasoning_effort"].as_str().unwrap_or("")),
        esc(&e.cwd.to_string_lossy()),
        esc(&started.chars().take(16).collect::<String>())
    );
    let stats = [
        ("Model calls", n("model_calls").to_string()),
        ("Tool calls", n("tool_calls").to_string()),
        ("Input tokens", number(input)),
        (
            "Cached",
            if input > 0 {
                format!("{:.0}%", 100. * n("cached_tokens") as f64 / input as f64)
            } else {
                "–".into()
            },
        ),
        ("Output tokens", number(n("output_tokens"))),
        (
            "Cost",
            meta["cost_usd"]
                .as_f64()
                .filter(|_| meta["cost_known"] != false)
                .map(|v| format!("${v:.2}"))
                .unwrap_or("unknown".into()),
        ),
        ("Context edits", n("transcript_edits").to_string()),
    ];
    for (label, value) in stats {
        head.push_str(&format!("<div class=\"stat\"><b>{value}</b>{label}</div>"));
    }
    head.push_str("</div>");
    head
}

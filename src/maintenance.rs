use crate::{auth, session, settings};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn children(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.try_exists()? {
        return Ok(vec![]);
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || linked(&meta) {
        return Ok(vec![]);
    }
    Ok(fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?)
}
fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
fn old(p: &Path, cutoff: u64) -> bool {
    fs::symlink_metadata(p)
        .and_then(|s| s.modified())
        .is_ok_and(|t| seconds(t) < cutoff)
}
fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
fn cutoff(days: f64) -> Result<u64> {
    ensure!(
        days.is_finite() && days >= 0.,
        "days must be finite and non-negative"
    );
    Ok(auth::now().saturating_sub((days * 86400.) as u64))
}
pub fn gc(home: &Path, days: f64, dry: bool) -> Result<()> {
    let cutoff = cutoff(days)?;
    let mut candidates = vec![];
    let mut known = HashSet::new();
    for p in children(&home.join("trash"))? {
        let m = fs::symlink_metadata(&p)?;
        if linked(&m) {
            continue;
        }
        let mark = p.join(".trashed-at");
        if old(if mark.exists() { &mark } else { &p }, cutoff) {
            candidates.push(p)
        } else {
            known.insert(p.file_name().unwrap().to_owned());
        }
    }
    for p in children(&home.join("sessions"))? {
        known.insert(p.file_name().unwrap().to_owned());
        if linked(&fs::symlink_metadata(&p)?) {
            continue;
        }
        if old(&p.join(".state/meta.json"), cutoff)
            && let Ok(_guard) = settings::lock(&p, "session.lock", false)
        {
            for f in children(&p.join("log"))? {
                let m = fs::symlink_metadata(&f)?;
                if linked(&m) {
                    continue;
                }
                if m.is_file()
                    && f.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("bash-")
                {
                    if !dry {
                        fs::remove_file(&f)?
                    }
                    println!(
                        "{} {}",
                        if dry { "Would remove" } else { "Removed" },
                        f.display()
                    );
                }
            }
        }
    }
    for p in children(&home.join("trace"))? {
        if !known.contains(p.file_name().unwrap()) {
            candidates.push(p)
        }
    }
    for p in children(&home.join("snapshots"))? {
        if !linked(&fs::symlink_metadata(&p)?)
            && old(&p, cutoff)
            && let Ok(w) = fs::read_to_string(p.join("workdir"))
            && !Path::new(w.trim()).try_exists()?
        {
            candidates.push(p)
        }
    }
    for p in children(home)? {
        if p.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("web.log.")
            && p.is_file()
        {
            candidates.push(p)
        }
    }
    for p in candidates {
        let m = fs::symlink_metadata(&p)?;
        if linked(&m) {
            continue;
        }
        if !dry {
            if m.is_dir() {
                fs::remove_dir_all(&p)?
            } else {
                fs::remove_file(&p)?
            }
        }
        println!(
            "{} {}",
            if dry { "Would remove" } else { "Removed" },
            p.display()
        );
    }
    Ok(())
}

#[derive(Default)]
struct Totals {
    calls: u64,
    input: u64,
    cache: u64,
    output: u64,
    sessions: BTreeSet<PathBuf>,
    cost: f64,
    unpriced: bool,
}
fn events(path: &Path, mut visit: impl FnMut(Value)) -> Result<()> {
    for line in BufReader::new(fs::File::open(path)?).lines() {
        if let Ok(v) = serde_json::from_str(&line?) {
            visit(v)
        }
    }
    Ok(())
}
fn logs(dir: &Path, cutoff: u64, prefix: &str, out: &mut Vec<PathBuf>) -> Result<()> {
    for p in children(dir)? {
        let m = fs::symlink_metadata(&p)?;
        if linked(&m) {
            continue;
        }
        if m.is_dir() {
            logs(&p, cutoff, prefix, out)?
        } else if p.extension().is_some_and(|e| e == "jsonl")
            && p.file_name().unwrap().to_string_lossy().starts_with(prefix)
            && !old(&p, cutoff)
        {
            out.push(p)
        }
    }
    Ok(())
}
fn num(v: &Value) -> u64 {
    v.as_u64().unwrap_or_default()
}
pub fn stats(home: &Path, days: f64, by_model: bool) -> Result<()> {
    let cutoff = cutoff(days)?;
    let mut totals = BTreeMap::<String, Totals>::new();
    let group = |tool: &str, model: &str| {
        if by_model {
            format!("{tool} · {model}")
        } else {
            tool.to_owned()
        }
    };
    for e in session::entries(home)? {
        if seconds(e.updated) < cutoff {
            continue;
        }
        let cfg = settings::read(&e.dir.join("config.json"))?;
        let v = settings::optional(&e.dir.join(".state/meta.json"))?;
        let g = totals
            .entry(group("Freehand", cfg["model"].as_str().unwrap_or("?")))
            .or_default();
        g.calls += num(&v["turn"]);
        g.input += num(&v["input_tokens"]);
        g.cache += num(&v["cached_tokens"]);
        g.output += num(&v["output_tokens"]);
        g.sessions.insert(e.dir);
        if let Some(cost) = v["cost_usd"].as_f64() {
            g.cost += cost
        } else {
            g.unpriced = true
        }
    }
    let home_dir = std::env::home_dir().unwrap_or_else(|| home.to_owned());
    let mut files = vec![];
    logs(
        &home_dir.join(".codex/sessions"),
        cutoff,
        "rollout-",
        &mut files,
    )?;
    for p in files.drain(..) {
        let mut model = String::from("?");
        let mut u = Value::Null;
        let mut calls = 0;
        events(&p, |v| {
            let ev = &v["payload"];
            if v["type"] == "turn_context"
                && let Some(m) = ev["model"].as_str()
            {
                model = m.into()
            }
            if ev["type"] == "token_count" && ev["info"]["total_token_usage"].is_object() {
                calls += 1;
                u = ev["info"]["total_token_usage"].clone()
            }
        })?;
        if u.is_null() {
            continue;
        }
        let g = totals.entry(group("Codex", &model)).or_default();
        g.calls += calls;
        g.sessions.insert(p);
        add(
            g,
            &model,
            num(&u["input_tokens"]),
            num(&u["cached_input_tokens"]),
            num(&u["cache_write_input_tokens"]),
            num(&u["output_tokens"]),
        );
    }
    logs(&home_dir.join(".claude/projects"), cutoff, "", &mut files)?;
    for p in files {
        let mut seen = HashSet::new();
        events(&p, |v| {
            let m = &v["message"];
            let u = &m["usage"];
            if v["type"] != "assistant" || !u.is_object() {
                return;
            }
            if !seen.insert((m["id"].to_string(), v["requestId"].to_string())) {
                return;
            }
            let model = m["model"].as_str().unwrap_or("?");
            let g = totals.entry(group("Claude Code", model)).or_default();
            g.sessions.insert(p.clone());
            g.calls += 1;
            let cache = num(&u["cache_read_input_tokens"]);
            let write = num(&u["cache_creation_input_tokens"]);
            add(
                g,
                model,
                num(&u["input_tokens"]) + cache + write,
                cache,
                write,
                num(&u["output_tokens"]),
            );
        })?;
    }
    println!("Tool\tSessions\tCalls\tInput\tCached\tOutput\tEstimated USD");
    for (name, g) in totals {
        println!(
            "{name}\t{}\t{}\t{}\t{}\t{}\t{:.4}{}",
            g.sessions.len(),
            g.calls,
            g.input,
            g.cache,
            g.output,
            g.cost,
            if g.unpriced { " + unpriced" } else { "" }
        )
    }
    Ok(())
}
fn add(g: &mut Totals, model: &str, input: u64, cache: u64, write: u64, output: u64) {
    let mut meter = session::Meter {
        cost_usd: Some(0.),
        ..Default::default()
    };
    let c = settings::Config {
        model: model.into(),
        ..Default::default()
    };
    meter.account(&c,&json!({"input_tokens":input,"input_tokens_details":{"cached_tokens":cache,"cache_write_tokens":write},"output_tokens":output}));
    g.input += input;
    g.cache += cache;
    g.output += output;
    if let Some(cost) = meter.cost_usd {
        g.cost += cost
    } else {
        g.unpriced = true
    }
}
